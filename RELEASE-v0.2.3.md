# v0.2.3 security release draft

Status: **not released**. Publishing the tag, GitHub release, container, and runner images requires owner approval.

Release source: `security/core-integration` at `b795d0b` or a reviewed descendant containing no additional product changes.

## Security changes

- The runner agent receives its usage credential from the successful one-time bootstrap response. It still accepts the legacy envelope credential during rollout.
- The agent removes cloud-init user data and every `/var/lib/cloud/instances/*/scripts/*` entry before starting the job.
- After bootstrap, the agent blocks IPv4 `169.254.169.254` and IPv6 `fd00:ec2::254` for every local UID, with iptables/ip6tables and nftables fallback.
- GCP BYOC roles condition sensitive Compute permissions to open-ci resources, use firewall priorities that preserve cache access and runner isolation, and remove broad cache-bucket object administration.
- Cache passthrough authenticates GitHub Actions runtime tokens instead of forwarding unauthenticated requests.
- AWS BYOC policies constrain network and instance operations, produce a machine-readable connection bundle, and add a 40-minute expiry janitor for orphaned resources.

## Reproducible release build

Release CI is authoritative. It builds each target in `amazonlinux:2023` with Rust 1.89.0 and the locked dependency graph.

Run these commands independently for each target:

```bash
target=aarch64-unknown-linux-gnu # repeat with x86_64-unknown-linux-gnu

cargo build --release --locked \
  --target "${target}" \
  --bin open-ci \
  --bin open-ci-aws-janitor

for bin in open-ci open-ci-aws-janitor; do
  symbols="$(objdump -T "target/${target}/release/${bin}")"
  if [[ "${symbols}" == *GLIBC_PRIVATE* ]]; then
    echo "${bin} links non-portable GLIBC_PRIVATE symbols" >&2
    exit 1
  fi
  required="$({ grep -Eo 'GLIBC_[0-9]+(\.[0-9]+)+' <<< "${symbols}" || true; } | sort -V -u | tail -1)"
  test -n "${required}"
  test "$(sort -V <<< "${required}"$'\n'GLIBC_2.34 | tail -1)" = "GLIBC_2.34"
done

mkdir -p dist lambda
tar -C "target/${target}/release" -czf "dist/open-ci-${target}.tar.gz" open-ci
tar -C "target/${target}/release" -czf "dist/open-ci-aws-janitor-${target}.tar.gz" open-ci-aws-janitor
install -m 0755 "target/${target}/release/open-ci-aws-janitor" lambda/bootstrap
(cd lambda && zip -X -q "../dist/open-ci-aws-janitor-lambda-${target}.zip" bootstrap)
```

After both target jobs complete:

```bash
cd dist
sha256sum *.tar.gz *.zip | sort -k2 > SHA256SUMS.txt
cat SHA256SUMS.txt
```

Local comparison hashes are pending the owner-authorized release build. This workstation has no cached `amazonlinux:2023` image or amd64 Rust builder, and the security review forbids pulling a new external build environment. Do not substitute hashes from a different OS/toolchain or guess them.

| Artifact | Local comparison SHA-256 | Published verification |
|---|---|---|
| `open-ci-x86_64-unknown-linux-gnu.tar.gz` | pending | must match both the GitHub asset digest and `SHA256SUMS.txt` |
| `open-ci-aarch64-unknown-linux-gnu.tar.gz` | pending | must match both the GitHub asset digest and `SHA256SUMS.txt` |
| `open-ci-aws-janitor-x86_64-unknown-linux-gnu.tar.gz` | pending | must match both the GitHub asset digest and `SHA256SUMS.txt` |
| `open-ci-aws-janitor-aarch64-unknown-linux-gnu.tar.gz` | pending | must match both the GitHub asset digest and `SHA256SUMS.txt` |
| `open-ci-aws-janitor-lambda-x86_64-unknown-linux-gnu.zip` | pending | must match both the GitHub asset digest and `SHA256SUMS.txt` |
| `open-ci-aws-janitor-lambda-aarch64-unknown-linux-gnu.zip` | pending | must match both the GitHub asset digest and `SHA256SUMS.txt` |

## Deployment order

1. Obtain owner approval, tag the reviewed core integration commit as `v0.2.3`, and let release CI publish the Linux archives, janitor zips, checksum file, and container.
2. Compare every published GitHub asset digest with `SHA256SUMS.txt`. Stop on any mismatch.
3. Bake and validate x64 and arm64 runner images containing the v0.2.3 agent. Confirm the agent reads `x-openci-usage-token`, removes cloud-init scripts, and installs both metadata-address blocks.
4. Update the cloud control plane's `RUNNER_RELEASES.openCi` tag and x64/arm64 SHA-256 values to the verified v0.2.3 release assets. Keep actions/runner pinned to its independently verified version and hashes.
5. Run `pnpm gate` and the local Worker/agent protocol tests on the exact cloud commit.
6. Apply D1 migration `0003_worker_route_nonce.sql`. Existing routes receive an empty nonce and intentionally fail closed.
7. Deploy the Worker only after the new images are the configured defaults. Verify new worker metadata has no usage token and a successful bootstrap returns the usage header.

Never deploy the new Worker while any configured image still contains v0.2.2: that agent requires `usage_token` in startup metadata and cannot complete the new protocol.

## Rollback

- Before step 7, rollback is unnecessary: no request traffic has changed. The additive D1 nonce column may remain.
- To roll back after the Worker deploy, first pause job intake and terminate or let all v0.2.3-protocol workers finish. Workers launched with nonce-bound bootstrap tokens cannot bootstrap through the old Worker token format.
- Roll the Worker back only after no new-protocol workers remain. Keep migration `0003`; the extra column is backward-compatible.
- v0.2.3 images may remain during a Worker rollback because the agent accepts the legacy envelope usage token. Roll images back to v0.2.2 only with the old Worker protocol.
- Do not automatically roll customer GCP/AWS stacks back to broader IAM policies or remove expiry janitors. Use a forward fix for IaC defects.
- If a release artifact digest differs from `SHA256SUMS.txt`, do not deploy or republish in place. Rebuild from the reviewed commit, issue a new tag, and repeat digest verification.

## Verification completed before release

- Cloud control plane: `pnpm gate` passed with 150 Worker tests and 79 app tests.
- Combined core integration `b795d0b`: `./scripts/verify.sh` passed all seven gates, including workspace tests, loopback wire contracts, real compiled-binary HTTP/SQLite proof, official `@actions/cache` E2E, IaC/ShellCheck policy checks, and route/document parity.
