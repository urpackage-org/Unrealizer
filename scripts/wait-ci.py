#!/usr/bin/env python3
"""Quiet GitHub Actions watcher: prints only state transitions to save context tokens.

Replaces verbose `gh run watch` ANSI redraws with 1-line status updates when jobs
change state, plus failed log tails on non-zero completion.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import time
from typing import Any

OK_CONCLUSIONS = {"success", "skipped", "neutral"}


def validate_run_id(run_id: str) -> str:
    if not run_id.isdigit():
        raise ValueError(f"run id must be numeric: {run_id!r}")
    return run_id


def format_job_state(job: dict[str, Any]) -> str:
    """Format a compact status token for one GitHub Actions job."""
    status = str(job.get("status") or "unknown")
    conclusion = str(job.get("conclusion") or "")
    return f"{status}:{conclusion}" if conclusion else status


def diff_job_states(
    run_id: str,
    run_data: dict[str, Any],
    prev_states: dict[str, str],
) -> tuple[list[str], dict[str, str]]:
    """Return short lines for any changed job states plus the updated state map."""
    wf = str(run_data.get("workflowName") or "workflow")
    lines: list[str] = []
    updated = dict(prev_states)
    for idx, job in enumerate(run_data.get("jobs", [])):
        name = str(job.get("name") or f"job-{idx}")
        jid = str(job.get("databaseId") or idx)
        key = f"{run_id}:{jid}:{name}"
        state = format_job_state(job)
        if updated.get(key) != state:
            updated[key] = state
            lines.append(f"[{wf} #{run_id}] {name} -> {state}")
    return lines, updated


def summarize_runs(runs: dict[str, dict[str, Any]]) -> tuple[bool, bool, list[str]]:
    """Return (all_done, all_ok, failed_ids) for tracked workflow runs."""
    all_done = True
    all_ok = True
    failed_ids: list[str] = []
    for run_id, data in runs.items():
        if data.get("status") != "completed":
            all_done = False
            continue
        conclusion = str(data.get("conclusion") or "")
        if conclusion not in OK_CONCLUSIONS:
            all_ok = False
            failed_ids.append(run_id)
    return all_done, all_ok, failed_ids


def fetch_run(repo: str, run_id: str) -> dict[str, Any]:
    validate_run_id(run_id)
    try:
        res = subprocess.run(
            [
                "gh",
                "run",
                "view",
                run_id,
                "--repo",
                repo,
                "--json",
                "status,conclusion,workflowName,url,jobs",
            ],
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
    except (FileNotFoundError, subprocess.TimeoutExpired) as exc:
        raise RuntimeError(f"failed invoking gh: {exc}") from exc
    if res.returncode != 0:
        raise RuntimeError((res.stderr or res.stdout).strip() or f"gh run view exited {res.returncode}")
    try:
        return json.loads(res.stdout)
    except json.JSONDecodeError as exc:
        raise RuntimeError(f"invalid JSON from gh: {exc}") from exc


def print_failed_tail(repo: str, run_id: str, max_lines: int = 40) -> None:
    try:
        res = subprocess.run(
            ["gh", "run", "view", run_id, "--repo", repo, "--log-failed"],
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        lines = (res.stdout or res.stderr).splitlines()
    except (FileNotFoundError, subprocess.TimeoutExpired) as exc:
        lines = [f"(could not fetch failed logs: {exc})"]
    print(f"--- failed log tail for {run_id} ---")
    for line in lines[-max_lines:]:
        print(line)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Quietly wait for GitHub Actions workflow runs.")
    parser.add_argument("run_ids", nargs="+", help="One or more GitHub Actions run IDs.")
    parser.add_argument("--repo", required=True, help="Repository slug (owner/name).")
    parser.add_argument("--interval", type=int, default=20, help="Poll interval seconds (default: 20).")
    parser.add_argument("--timeout", type=int, default=900, help="Max wait seconds (default: 900).")
    parser.add_argument("--retries", type=int, default=3, help="Consecutive transient errors tolerated.")
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    for run_id in args.run_ids:
        try:
            validate_run_id(run_id)
        except ValueError as exc:
            print(f"Error: {exc}", file=sys.stderr)
            return 2

    deadline = time.monotonic() + max(1, args.timeout)
    prev_states: dict[str, str] = {}
    consecutive_errors = 0
    last_known: dict[str, dict[str, Any]] = {}

    while True:
        latest: dict[str, dict[str, Any]] = {}
        poll_error = False
        for run_id in args.run_ids:
            try:
                data = fetch_run(args.repo, run_id)
            except RuntimeError as exc:
                poll_error = True
                consecutive_errors += 1
                print(
                    f"Warning querying run {run_id} ({consecutive_errors}/{args.retries}): {exc}",
                    file=sys.stderr,
                )
                if consecutive_errors > args.retries:
                    return 2
                break
            latest[run_id] = data
            last_known[run_id] = data
            lines, prev_states = diff_job_states(run_id, data, prev_states)
            for line in lines:
                print(line, flush=True)

        if not poll_error:
            consecutive_errors = 0
            all_done, all_ok, failed_ids = summarize_runs(latest)
            if all_done:
                if all_ok:
                    for run_id, data in latest.items():
                        print(f"OK [{data.get('workflowName')} #{run_id}] {data.get('url')}")
                    return 0
                for run_id in failed_ids:
                    print_failed_tail(args.repo, run_id)
                return 1

        if time.monotonic() >= deadline:
            print("Timed out waiting for GitHub Actions runs.", file=sys.stderr)
            for key, state in sorted(prev_states.items()):
                print(f"  last state {key}: {state}", file=sys.stderr)
            return 3
        time.sleep(max(1, args.interval))


if __name__ == "__main__":
    raise SystemExit(main())
