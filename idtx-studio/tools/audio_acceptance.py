#!/usr/bin/env python3
"""Compare controlled FR-010 native traces; hardware counters remain a separate gate."""
import argparse
import json
import math
from pathlib import Path


def quantiles(values):
    values = sorted(values)
    if not values:
        raise ValueError("trace has no usable frames")
    result = {name: values[max(0, math.ceil(len(values) * rank) - 1)]
              for name, rank in [("p50", .5), ("p95", .95), ("p99", .99), ("p99.9", .999)]}
    result["max"] = values[-1]
    return result


def load(path, warmup):
    with Path(path).open(encoding="utf-8") as source:
        rows = [json.loads(line) for line in source if line.strip()]
    if not rows:
        raise ValueError(f"{path}: empty trace")
    header = rows[0]
    frames = [row for row in rows if "timestamp_ns" in row]
    if not frames:
        raise ValueError(f"{path}: no frames")
    cutoff = frames[0]["timestamp_ns"] + int(warmup * 1e9)
    frames = [row for row in frames if row["timestamp_ns"] >= cutoff]
    if not frames:
        raise ValueError(f"{path}: warmup consumed the entire trace")
    return header, frames


def summarize(frames, display_period):
    return {
        "frames": len(frames),
        "seconds": (frames[-1]["timestamp_ns"] - frames[0]["timestamp_ns"]) / 1e9,
        "cpu_frame_ns": quantiles([r["cpu_frame_ns"] for r in frames]),
        "audio_handoff_ns": quantiles([r["audio_handoff_ns"] for r in frames]),
        "presentation_interval_ns": quantiles([r["presentation_interval_ns"] for r in frames]),
        "cpu_deadline_misses": sum(r["cpu_frame_ns"] > display_period for r in frames),
        "lost_trace_records": max(r["lost_trace_records"] for r in frames),
        "last_audio_counters": {k: frames[-1][k] for k in
                                ["dropped_audio_frames", "underrun_audio_frames", "queued_audio_frames"]},
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline")
    parser.add_argument("active")
    parser.add_argument("--display-hz", required=True, type=float)
    parser.add_argument("--uncertainty-ns", required=True, type=int,
                        help="Predeclared uncertainty from repeated controlled baselines")
    parser.add_argument("--warmup-seconds", type=float, default=30)
    parser.add_argument("--minimum-seconds", type=float, default=600)
    args = parser.parse_args()
    if args.display_hz <= 0 or args.uncertainty_ns < 0 or args.warmup_seconds < 0:
        parser.error("refresh, uncertainty and warmup must be valid nonnegative values")
    try:
        bh, baseline = load(args.baseline, args.warmup_seconds)
        ah, active = load(args.active, args.warmup_seconds)
        if any(bh.get(k) != ah.get(k) for k in ["schema", "os", "arch", "backend"]):
            raise ValueError("baseline and active trace platform/backend metadata differ")
        period = 1e9 / args.display_hz
        b, a = summarize(baseline, period), summarize(active, period)
        ceiling = min(100_000, period * .01)
        checks = {
            "sustained_duration": min(a["seconds"], b["seconds"]) >= args.minimum_seconds,
            "complete_traces": not (a["lost_trace_records"] or b["lost_trace_records"]),
            "handoff_ceiling": a["audio_handoff_ns"]["p99"] <= ceiling,
            "cpu_tail_non_regression": all(a["cpu_frame_ns"][q] <= b["cpu_frame_ns"][q] + args.uncertainty_ns
                                           for q in ["p50", "p95", "p99", "p99.9"]),
            "no_additional_cpu_deadline_misses": a["cpu_deadline_misses"] / a["frames"] <= b["cpu_deadline_misses"] / b["frames"],
        }
        print(json.dumps({"baseline": b, "active": a, "handoff_ceiling_ns": ceiling, "checks": checks,
                          "cpu_gate_passed": all(checks.values()),
                          "hardware_release_gate": "pending: GPU/presentation/reprojection, thermal, latency and device acceptance evidence"}, indent=2))
        return 0 if all(checks.values()) else 1
    except (ValueError, OSError, KeyError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    raise SystemExit(main())
