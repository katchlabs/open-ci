locals {
  common_labels = merge(
    {
      "open-ci-managed" = "true"
      "open-ci-role"    = "byoc"
    },
    var.labels,
  )
  provisioner_role_id     = replace("${var.name_prefix}_byoc_provisioner", "-", "_")
  mutator_role_id         = replace("${var.name_prefix}_byoc_mutator", "-", "_")
  network_role_id         = replace("${var.name_prefix}_byoc_network", "-", "_")
  cleaner_role_id         = replace("${var.name_prefix}_byoc_cleaner", "-", "_")
  runner_network_tag      = "${var.name_prefix}-runner"
  cache_network_tag       = "${var.name_prefix}-cache"
  network_name            = var.create_network ? google_compute_network.runners[0].id : var.existing_network
  subnetwork_path         = var.create_network ? "projects/${var.project_id}/regions/${var.region}/subnetworks/${google_compute_subnetwork.runners[0].name}" : var.existing_subnetwork
  instance_disk_condition = "(resource.type == 'compute.googleapis.com/Instance' && resource.name.extract('/instances/{name}').startsWith('${var.name_prefix}-')) || (resource.type == 'compute.googleapis.com/Disk' && resource.name.extract('/disks/{name}').startsWith('${var.name_prefix}-'))"
  subnetwork_condition    = "resource.type == 'compute.googleapis.com/Subnetwork' && resource.name.extract('/subnetworks/{name}').startsWith('${var.name_prefix}-runners-')"
}

resource "google_service_account" "runner_manager" {
  project      = var.project_id
  account_id   = "${var.name_prefix}-byoc"
  display_name = "open-ci BYOC Runner Manager"
  description  = "Impersonated keylessly by the open-ci control plane to launch zero-IAM ephemeral Spot runners."
}

resource "google_service_account_iam_member" "control_plane_impersonation" {
  service_account_id = google_service_account.runner_manager.name
  role               = "roles/iam.serviceAccountTokenCreator"
  member             = "serviceAccount:${var.hosted_control_plane_sa_email}"
}

resource "google_project_iam_custom_role" "runner_provisioner" {
  project     = var.project_id
  role_id     = local.provisioner_role_id
  title       = "open-ci BYOC Runner Discovery"
  description = "Read-only Compute Engine discovery permissions without iam.serviceAccounts.actAs so runners have zero IAM."

  permissions = [
    "compute.disks.get",
    "compute.disks.list",
    "compute.firewalls.get",
    "compute.firewalls.list",
    "compute.images.get",
    "compute.images.getFromFamily",
    "compute.images.useReadOnly",
    "compute.instances.get",
    "compute.instances.list",
    "compute.networks.list",
    "compute.regions.get",
    "compute.routers.list",
    "compute.subnetworks.list",
    "compute.zoneOperations.get",
    "compute.zones.get",
  ]
}

resource "google_project_iam_custom_role" "runner_mutator" {
  project     = var.project_id
  role_id     = local.mutator_role_id
  title       = "open-ci BYOC Runner Mutator"
  description = "Scoped Compute Engine VM and disk creation/metadata permissions bound via IAM Condition to prefixed resources."

  permissions = [
    "compute.disks.create",
    "compute.disks.setLabels",
    "compute.disks.use",
    "compute.instances.create",
    "compute.instances.setLabels",
    "compute.instances.setMetadata",
    "compute.instances.setTags",
  ]
}

resource "google_project_iam_custom_role" "runner_network" {
  project     = var.project_id
  role_id     = local.network_role_id
  title       = "open-ci BYOC Runner Network"
  description = "Scoped subnetwork attachment permissions bound via IAM Condition to runner subnetworks."

  permissions = [
    "compute.subnetworks.use",
    "compute.subnetworks.useExternalIp",
  ]
}

resource "google_project_iam_custom_role" "runner_cleaner" {
  project     = var.project_id
  role_id     = local.cleaner_role_id
  title       = "open-ci BYOC Runner Cleaner"
  description = "Scoped delete permissions bound via IAM Condition to prefixed ephemeral instances and disks."

  permissions = [
    "compute.disks.delete",
    "compute.instances.delete",
  ]
}

resource "google_project_iam_member" "runner_provisioner_binding" {
  project = var.project_id
  role    = google_project_iam_custom_role.runner_provisioner.name
  member  = "serviceAccount:${google_service_account.runner_manager.email}"
}

resource "google_project_iam_member" "runner_mutator_binding" {
  project = var.project_id
  role    = google_project_iam_custom_role.runner_mutator.name
  member  = "serviceAccount:${google_service_account.runner_manager.email}"

  condition {
    title       = "OnlyOpenCiPrefixedResources"
    description = "Restrict VM and disk creation/mutation exclusively to ${var.name_prefix}-* resources."
    expression  = local.instance_disk_condition
  }
}

resource "google_project_iam_member" "runner_network_binding" {
  project = var.project_id
  role    = google_project_iam_custom_role.runner_network.name
  member  = "serviceAccount:${google_service_account.runner_manager.email}"

  condition {
    title       = "OnlyOpenCiRunnerSubnetworks"
    description = "Restrict subnetwork attachment exclusively to ${var.name_prefix}-runners-* subnetworks."
    expression  = local.subnetwork_condition
  }
}

resource "google_project_iam_member" "runner_cleaner_binding" {
  project = var.project_id
  role    = google_project_iam_custom_role.runner_cleaner.name
  member  = "serviceAccount:${google_service_account.runner_manager.email}"

  condition {
    title       = "OnlyOpenCiPrefixedResources"
    description = "Restrict VM and disk deletion exclusively to ${var.name_prefix}-* ephemeral runner resources."
    expression  = local.instance_disk_condition
  }
}

resource "google_compute_network" "runners" {
  count                   = var.create_network ? 1 : 0
  project                 = var.project_id
  name                    = "${var.name_prefix}-runners-vpc"
  auto_create_subnetworks = false
}

resource "google_compute_subnetwork" "runners" {
  count                    = var.create_network ? 1 : 0
  project                  = var.project_id
  name                     = "${var.name_prefix}-runners-${var.region}"
  region                   = var.region
  network                  = google_compute_network.runners[0].id
  ip_cidr_range            = var.subnet_cidr
  private_ip_google_access = true
}

resource "google_compute_router" "nat" {
  count   = var.create_network ? 1 : 0
  project = var.project_id
  name    = "${var.name_prefix}-nat-router-${var.region}"
  region  = var.region
  network = google_compute_network.runners[0].id
}

resource "google_compute_router_nat" "runners" {
  count                              = var.create_network ? 1 : 0
  project                            = var.project_id
  name                               = "${var.name_prefix}-nat-${var.region}"
  router                             = google_compute_router.nat[0].name
  region                             = var.region
  nat_ip_allocate_option             = "AUTO_ONLY"
  source_subnetwork_ip_ranges_to_nat = "LIST_OF_SUBNETWORKS"

  subnetwork {
    name                    = google_compute_subnetwork.runners[0].id
    source_ip_ranges_to_nat = ["ALL_IP_RANGES"]
  }

  log_config {
    enable = true
    filter = "ERRORS_ONLY"
  }
}

resource "google_compute_firewall" "deny_runner_ingress" {
  project     = var.project_id
  name        = "${var.name_prefix}-deny-runner-ingress"
  network     = local.network_name
  direction   = "INGRESS"
  priority    = 100
  target_tags = [local.runner_network_tag, local.cache_network_tag]

  deny {
    protocol = "all"
  }

  source_ranges = ["0.0.0.0/0"]

  lifecycle {
    precondition {
      condition     = var.create_network || (var.existing_network != "" && var.existing_subnetwork != "")
      error_message = "When create_network is false, both existing_network and existing_subnetwork must be specified."
    }
  }
}

resource "google_compute_firewall" "allow_runner_to_cache" {
  project     = var.project_id
  name        = "${var.name_prefix}-allow-runner-to-cache"
  network     = local.network_name
  direction   = "INGRESS"
  priority    = 90
  target_tags = [local.cache_network_tag]

  allow {
    protocol = "tcp"
    ports    = ["8090"]
  }

  source_ranges = [var.subnet_cidr]

  lifecycle {
    precondition {
      condition     = var.create_network || (var.existing_network != "" && var.existing_subnetwork != "")
      error_message = "When create_network is false, both existing_network and existing_subnetwork must be specified."
    }
  }
}

resource "google_storage_bucket" "cache" {
  count                       = var.create_cache_bucket ? 1 : 0
  project                     = var.project_id
  name                        = "${var.project_id}-${var.name_prefix}-cache-${var.region}"
  location                    = var.region
  uniform_bucket_level_access = true
  public_access_prevention    = "enforced"
  labels                      = local.common_labels

  lifecycle_rule {
    action {
      type = "Delete"
    }
    condition {
      age = var.cache_retention_days
    }
  }
}
