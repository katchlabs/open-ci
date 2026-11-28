"""Fail-closed expiry janitor for open-ci BYOC AWS runners and detached volumes."""

import os
import time
import boto3

ec2 = boto3.client("ec2")


def is_expired(tags, created_dt, max_ceiling, now):
    if tags.get("open-ci-managed") != "true":
        return False
    raw = tags.get("open-ci-expires-at")
    try:
        deadline = int(raw) if raw is not None else -1
    except ValueError:
        return True
    if deadline <= 0:
        return True
    if created_dt is not None:
        deadline = min(deadline, int(created_dt.timestamp()) + max_ceiling)
    return now >= deadline


def handler(_event, _context):
    now = int(time.time())
    max_ceiling = max(300, int(os.environ.get("MAX_LIFETIME_SECONDS", "2400")))
    terminated, deleted, errors = [], [], []

    inst_pages = ec2.get_paginator("describe_instances").paginate(
        Filters=[
            {"Name": "tag:open-ci-managed", "Values": ["true"]},
            {"Name": "instance-state-name", "Values": ["pending", "running", "stopping", "stopped"]},
        ]
    )
    for page in inst_pages:
        for res in page.get("Reservations", []):
            for inst in res.get("Instances", []):
                tags = {t["Key"]: t["Value"] for t in inst.get("Tags", [])}
                if not is_expired(tags, inst.get("LaunchTime"), max_ceiling, now):
                    continue
                iid = inst["InstanceId"]
                try:
                    ec2.terminate_instances(InstanceIds=[iid])
                    terminated.append(iid)
                except Exception as exc:
                    errors.append({"instance": iid, "error": str(exc)})

    vol_pages = ec2.get_paginator("describe_volumes").paginate(
        Filters=[
            {"Name": "tag:open-ci-managed", "Values": ["true"]},
            {"Name": "status", "Values": ["available"]},
        ]
    )
    for page in vol_pages:
        for vol in page.get("Volumes", []):
            tags = {t["Key"]: t["Value"] for t in vol.get("Tags", [])}
            if not is_expired(tags, vol.get("CreateTime"), max_ceiling, now):
                continue
            vid = vol["VolumeId"]
            try:
                ec2.delete_volume(VolumeId=vid)
                deleted.append(vid)
            except Exception as exc:
                errors.append({"volume": vid, "error": str(exc)})

    return {"terminated": terminated, "deleted_volumes": deleted, "errors": errors}
