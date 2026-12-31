"""Offline paired accuracy diagnostic for one frozen public-set compressor contrast."""
import argparse
import json
import math
from pathlib import Path
from statistics import NormalDist

import contextdoctor as cd
from contextdoctor import require


def balanced_schedule(task_ids, seed, workers, block_size=10):
    """One paired trial per task, balanced within each worker and time block."""
    require(type(workers) is int and workers > 0 and type(block_size) is int
            and block_size > 0 and block_size % 2 == 0, "invalid worker or block size")
    require(task_ids and len(set(task_ids)) == len(task_ids)
            and len(task_ids) % (workers * block_size) == 0, "duplicate tasks or incomplete block")
    tasks = sorted(task_ids, key=lambda task: cd.canonical_digest([seed, "task", task]))
    schedule = []
    for start in range(0, len(tasks), block_size):
        block, worker = divmod(start // block_size, workers)
        batch = tasks[start:start + block_size]
        first = set(sorted(batch, key=lambda task: cd.canonical_digest([seed, "arm", task]))[:block_size // 2])
        for task in batch:
            order = ["baseline", "candidate"] if task in first else ["candidate", "baseline"]
            schedule.append(dict(worker=worker, block=block, task_id=task, order=order))
    return schedule


def delta_interval(gains, losses, n):
    # Bonferroni difference of two 97.5% Wilson score intervals, not a bootstrap
    # that would report zero uncertainty when there were no discordant pairs.
    z = NormalDist().inv_cdf(0.9875)

    def bounds(count):
        p = count / n
        center = count + z*z/2
        radius = z * math.sqrt(count*(1-p) + z*z/4)
        return max(0, (center-radius)/(n+z*z)), min(1, (center+radius)/(n+z*z))

    lo, hi = bounds(gains)
    lower_loss, upper_loss = bounds(losses)
    return [lo - upper_loss, hi - lower_loss]


def evaluate(manifest, records, observations):
    m, _ = cd.load_manifest(manifest)
    tasks = m["tasks"]
    n = len(tasks)
    require(n == len(m["schedule"]) == len({t["snapshot_hash"] for t in tasks}),
            "need one distinct snapshot and one scheduled trial per task")
    require(m["arms"]["baseline"]["transformation"] == "identity" and
            m["arms"]["candidate"]["transformation"] == "tokenfold" and
            m["arms"]["baseline"]["config_hash"] != m["arms"]["candidate"]["config_hash"],
            "expected an identity versus Tokenfold contrast")
    require(m["verifier"]["reference_health"] == "passed", "invalid references")
    imported, rows = cd.legacy_evidence(m, records)
    require(imported["claim_blockers"] == ["legacy_verification_and_ledger_missing"] and
            imported["records_retained"] == 2*n and len(imported["groups"]) == 1,
            "unresolved, missing, duplicate or mismatched paired records")
    group = imported["groups"][0]
    require(group["paired_count"] == group["task_count"] == n, "incomplete pairing")
    outcomes = {(r["task_id"], r["arm"]): r["outcome"] == "success" for r in rows}

    data = cd.read_bytes(observations)
    seen = set()
    active = 0
    by_answerability = {"answerable": [], "unanswerable": []}
    for line in data.splitlines():
        if not line.strip():
            continue
        row = cd.parse_json(line)
        require(isinstance(row, dict) and isinstance(row.get("case"), str), "missing case")
        task = row["case"]
        require(task not in seen and type(row.get("changed")) is bool, "duplicate or invalid case")
        seen.add(task)
        for key, arm in (("baseline", "raw"), ("candidate", "candidate")):
            require(type(row.get(key)) is bool and row[key] is outcomes.get((task, arm)),
                    "case outcome disagrees with paired evidence")
        active += row["changed"]
        if "unanswerable" in row:
            require(type(row["unanswerable"]) is bool, "invalid answerability label")
            label = "unanswerable" if row["unanswerable"] else "answerable"
            by_answerability[label].append(int(row["candidate"]) - int(row["baseline"]))
    require(len(seen) == n, "missing case observations")
    require(sum(map(len, by_answerability.values())) in (0, n), "partial answerability labels")
    cells = group["paired_outcomes"]
    gains = cells["raw_failure_candidate_success"]
    losses = cells["raw_success_candidate_failure"]
    interval = delta_interval(gains, losses, n)
    result = {
        "diagnostic_only": True, "experiment_id": m["experiment_id"],
        "manifest_hash": m["content_hash"], "records_hash": imported["source_hash"],
        "observations_hash": cd.hash_bytes(data), "model": m["pins"]["model"],
        "candidate_config_hash": m["arms"]["candidate"]["config_hash"],
        "evidence_class": tasks[0]["provenance"]["class"],
        "families": sorted({t["provenance"]["family"] for t in tasks}),
        "tasks": n, "reported_active": active, "reported_no_op": n-active,
        "sample_floor_met": active >= 100 and n >= m["analysis"]["min_tasks"] and m["analysis"]["min_trials"] == 1,
        "paired_outcomes": cells, "success_delta": (gains-losses)/n,
        "wilson_difference_ci95": interval, "lower_bound_at_least_minus_2pp": interval[0] >= -0.02,
        "conditional_failure_rate": group["conditional_failure_rate"],
        "claim_blockers": imported["claim_blockers"],
    }
    for label, deltas in by_answerability.items():
        if deltas:
            gains, losses = deltas.count(1), deltas.count(-1)
            result.setdefault("by_reported_answerability", {})[label] = {
                "tasks": len(deltas), "gains": gains, "losses": losses,
                "success_delta": (gains-losses)/len(deltas),
                "wilson_difference_ci95": delta_interval(gains, losses, len(deltas)),
            }
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("manifest", "records", "observations"):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    try:
        print(json.dumps(evaluate(**vars(args)), sort_keys=True, indent=2))
    except (OSError, ValueError) as error:
        parser.error(str(error))
