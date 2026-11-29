//! Pure worker lifecycle state machine, retirement evaluation, and placement scheduling.

use crate::config::{Placement, PoolConfig};
use crate::error::DomainError;
use crate::models::{
    ControlMode, Job, JobStatus, PlacementBackoff, ProviderKind, Worker, WorkerPhase,
};
use std::collections::BTreeMap;

/// Reason an active worker should transition to [`WorkerPhase::Retiring`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetireReason {
    LifetimeExpired,
    IdleExpired,
    DrainingIdle,
    JobCompleted,
    InstanceTerminated,
    BootstrapFailed,
    CreateFailed,
}

impl RetireReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LifetimeExpired => "lifetime_expired",
            Self::IdleExpired => "idle_expired",
            Self::DrainingIdle => "draining_idle",
            Self::JobCompleted => "job_completed",
            Self::InstanceTerminated => "instance_terminated",
            Self::BootstrapFailed => "bootstrap_failed",
            Self::CreateFailed => "create_failed",
        }
    }
}

/// Transitions a worker phase, enforcing monotonic lifecycle progression.
pub fn transition_phase(
    worker: &mut Worker,
    next: WorkerPhase,
    now: u64,
) -> Result<(), DomainError> {
    if !worker.phase.can_transition_to(next) {
        return Err(DomainError::InvalidPhaseTransition {
            from: worker.phase,
            to: next,
        });
    }
    worker.phase = next;
    worker.updated_at = now;
    Ok(())
}

/// Window after launch in which a cloud API may not yet list a new instance.
///
/// EC2 is eventually consistent: `DescribeInstances` can return
/// `InvalidInstanceID.NotFound` for an instance `RunInstances` just created.
pub const LAUNCH_VISIBILITY_GRACE_SECONDS: u64 = 90;

/// Whether an instance the provider cannot list has really been lost.
///
/// A bootstrapped worker already proved its instance existed, so its absence
/// (including AWS filtering out `terminated` Spot instances) is a loss at once.
/// An unbootstrapped launch is only lost after the visibility grace elapses.
pub const fn missing_instance_is_lost(worker: &Worker, now_unix: u64) -> bool {
    worker.bootstrap_used
        || now_unix
            >= worker
                .created_at
                .saturating_add(LAUNCH_VISIBILITY_GRACE_SECONDS)
}

/// Minimum grace window after `idle_seconds` for a bootstrapped ephemeral or
/// admission-scoped worker to claim a job and be observed by job polling.
pub const BOOTSTRAP_CLAIM_GRACE_MIN_SECONDS: u64 = 60;

/// Returns `true` when a worker can still claim an unassigned queued job.
pub const fn worker_can_claim_job(worker: &Worker) -> bool {
    matches!(
        worker.phase,
        WorkerPhase::Planned | WorkerPhase::Creating | WorkerPhase::Live
    ) && worker.job_id.is_none()
}

/// Evaluates whether a live/creating worker must retire based on authoritative state.
pub fn evaluate_retirement(
    pool: &PoolConfig,
    worker: &Worker,
    assigned_job: Option<&Job>,
    mode: ControlMode,
    now_unix: u64,
) -> Option<RetireReason> {
    if matches!(worker.phase, WorkerPhase::Retiring | WorkerPhase::Gone) {
        return None;
    }

    if now_unix >= worker.created_at.saturating_add(pool.lifetime_seconds) {
        return Some(RetireReason::LifetimeExpired);
    }

    if let Some(job) = assigned_job {
        if job.status == JobStatus::Completed {
            return Some(RetireReason::JobCompleted);
        }
        return None;
    }

    if mode == ControlMode::Draining && !worker.bootstrap_used {
        return Some(RetireReason::DrainingIdle);
    }

    if !worker.bootstrap_used && now_unix >= worker.created_at.saturating_add(pool.idle_seconds) {
        return Some(RetireReason::IdleExpired);
    }

    let keep_warm_after_bootstrap =
        worker.bootstrap_used && worker.admission_id.is_none() && pool.min_idle_instances > 0;
    if worker.bootstrap_used && !keep_warm_after_bootstrap {
        let claim_grace = pool
            .job_poll_seconds
            .saturating_mul(3)
            .max(BOOTSTRAP_CLAIM_GRACE_MIN_SECONDS);
        let orphan_deadline = worker
            .created_at
            .saturating_add(pool.idle_seconds)
            .saturating_add(claim_grace);
        if now_unix >= orphan_deadline {
            return Some(RetireReason::IdleExpired);
        }
    }

    None
}

/// Computes how many new workers should be created for a pool on the current tick.
pub fn plan_scale_up(
    pool: &PoolConfig,
    mode: ControlMode,
    active_workers: usize,
    total_launched: usize,
    queued_jobs: usize,
    unassigned_workers: usize,
) -> usize {
    if !mode.allows_new_workers() {
        return 0;
    }

    let idle_deficit = pool.min_idle_instances.saturating_sub(unassigned_workers);
    let queue_deficit = queued_jobs.saturating_sub(unassigned_workers);
    let needed = idle_deficit.max(queue_deficit);
    if needed == 0 {
        return 0;
    }

    let remaining_concurrent = pool.max_instances.saturating_sub(active_workers);
    let remaining_lifetime = pool
        .max_total_instances
        .map_or(usize::MAX, |limit| limit.saturating_sub(total_launched));

    needed
        .min(remaining_concurrent)
        .min(remaining_lifetime)
        .min(pool.creates_per_tick)
}

/// Returns `true` if a placement is currently in backoff due to quota or stockout.
pub fn is_placement_backed_off(
    placement: &Placement,
    backoffs: &[PlacementBackoff],
    now_unix: u64,
) -> bool {
    backoffs.iter().any(|b| b.blocks(placement, now_unix))
}

/// Selects the next ready placement index according to pool weights, cheapest-first,
/// or round-robin cursor, advancing the cursor when a placement is selected.
pub fn select_placement(
    pool: &PoolConfig,
    backoffs: &[PlacementBackoff],
    cursor: &mut u64,
    now_unix: u64,
) -> Option<usize> {
    if pool.placements.is_empty() {
        return None;
    }

    let ready_indices: Vec<usize> = pool
        .placements
        .iter()
        .enumerate()
        .filter(|(_, p)| !is_placement_backed_off(p, backoffs, now_unix))
        .map(|(idx, _)| idx)
        .collect();

    if ready_indices.is_empty() {
        return None;
    }

    if !pool.provider_weights.is_empty() {
        let mut weighted_providers = Vec::new();
        for (provider, weight) in &pool.provider_weights {
            if ready_indices.iter().any(|&idx| {
                pool.placements
                    .get(idx)
                    .is_some_and(|p| p.provider == *provider)
            }) {
                for _ in 0..*weight {
                    weighted_providers.push(*provider);
                }
            }
        }
        if !weighted_providers.is_empty() {
            let slot = usize::try_from(*cursor).unwrap_or(0) % weighted_providers.len();
            *cursor = cursor.wrapping_add(1);
            if let Some(&chosen_provider) = weighted_providers.get(slot) {
                let provider_ready: Vec<usize> = ready_indices
                    .iter()
                    .copied()
                    .filter(|&idx| {
                        pool.placements
                            .get(idx)
                            .is_some_and(|p| p.provider == chosen_provider)
                    })
                    .collect();
                if pool.prefer_cheapest {
                    return provider_ready.first().copied();
                }
                if !provider_ready.is_empty() {
                    let sub_slot = usize::try_from(*cursor).unwrap_or(0) % provider_ready.len();
                    return provider_ready.get(sub_slot).copied();
                }
            }
        }
    }

    if pool.prefer_cheapest {
        return ready_indices.first().copied();
    }

    let len = pool.placements.len();
    let start = usize::try_from(*cursor).unwrap_or(0) % len;
    for offset in 0..len {
        let idx = (start + offset) % len;
        if ready_indices.contains(&idx) {
            *cursor = u64::try_from((idx + 1) % len).unwrap_or(0);
            return Some(idx);
        }
    }
    None
}

/// Plans the admission scopes (`Some(admission_id)` or `None`) for each new worker
/// to launch on the current tick, matching unassigned workers strictly within their
/// own `admission_id` scope so orphaned or retiring workers never starve newer runs.
pub fn plan_scale_up_targets(
    pool: &PoolConfig,
    mode: ControlMode,
    workers: &[Worker],
    jobs: &[Job],
    total_launched: usize,
) -> Vec<Option<String>> {
    if !mode.allows_new_workers() {
        return Vec::new();
    }

    let active_workers = workers.iter().filter(|w| w.phase.is_active()).count();
    let cap = pool
        .max_instances
        .saturating_sub(active_workers)
        .min(
            pool.max_total_instances
                .map_or(usize::MAX, |limit| limit.saturating_sub(total_launched)),
        )
        .min(pool.creates_per_tick);
    if cap == 0 {
        return Vec::new();
    }

    let mut unassigned_by_scope: BTreeMap<Option<&str>, usize> = BTreeMap::new();
    for worker in workers.iter().filter(|w| worker_can_claim_job(w)) {
        *unassigned_by_scope
            .entry(worker.admission_id.as_deref())
            .or_insert(0) += 1;
    }

    let mut queued_by_scope: BTreeMap<Option<&str>, usize> = BTreeMap::new();
    for job in jobs.iter().filter(|j| j.status == JobStatus::Queued) {
        *queued_by_scope
            .entry(job.admission_id.as_deref())
            .or_insert(0) += 1;
    }

    let mut targets = Vec::new();
    for (scope, queued) in &queued_by_scope {
        let available = unassigned_by_scope.get(scope).copied().unwrap_or(0);
        let deficit = queued.saturating_sub(available);
        for _ in 0..deficit {
            if targets.len() >= cap {
                return targets;
            }
            targets.push(scope.map(str::to_owned));
        }
    }

    if pool.min_idle_instances > 0 {
        let unscoped_available = unassigned_by_scope.get(&None).copied().unwrap_or(0);
        let unscoped_queued = queued_by_scope.get(&None).copied().unwrap_or(0);
        let unscoped_queue_deficit = unscoped_queued.saturating_sub(unscoped_available);
        let unscoped_idle_deficit = pool.min_idle_instances.saturating_sub(unscoped_available);
        let extra_warm = unscoped_idle_deficit.saturating_sub(unscoped_queue_deficit);
        for _ in 0..extra_warm {
            if targets.len() >= cap {
                break;
            }
            targets.push(None);
        }
    }

    targets
}

/// Counts queued jobs and unassigned active workers for scaling math.
pub fn demand_summary(workers: &[Worker], jobs: &[Job]) -> (usize, usize, usize) {
    let active_workers = workers.iter().filter(|w| w.phase.is_active()).count();
    let unassigned_workers = workers.iter().filter(|w| worker_can_claim_job(w)).count();
    let queued_jobs = jobs
        .iter()
        .filter(|j| j.status == JobStatus::Queued)
        .count();
    (active_workers, unassigned_workers, queued_jobs)
}

/// Computes a per-provider active worker count map for metrics and UI summaries.
pub fn active_workers_by_provider(workers: &[Worker]) -> BTreeMap<ProviderKind, usize> {
    let mut counts = BTreeMap::new();
    for worker in workers.iter().filter(|w| w.phase.is_active()) {
        *counts.entry(worker.provider).or_insert(0) += 1;
    }
    counts
}
