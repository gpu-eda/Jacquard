#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Keep one issue for each architecture that got slower (Decision 0039).

Usage: GH_TOKEN=... GITHUB_REPOSITORY=<owner/name> python3 slowdowns.py <dir> [--dry-run]
<dir> has one weekly run's results, as for publish.py. What it knows from earlier runs is in
bench-data/slowdowns.json on the gh-pages branch.

To accept a slowdown, comment `expected <design>: <reason>` on the issue.
"""

import copy
import json
import os
import re
import sys
from collections.abc import Iterable
from datetime import date, timedelta
from pathlib import Path
from typing import Any

from designs import DESIGNS
from publish import gh, read_results, update_file

STATE = "bench-data/slowdowns.json"
RAW = "Accept: application/vnd.github.raw+json"
# How much slower than its reference a design can be, in percent, before it counts.
NOISE_PERCENT = {"cuda": 5, "hip": 5, "metal": 10, "cpu-arm64": 10, "cpu-x64": 10}
TITLES = {
    "cuda": "CUDA",
    "hip": "HIP",
    "metal": "Metal",
    "cpu-arm64": "the CPU backend on arm64",
    "cpu-x64": "the CPU backend on x86-64",
}
# By the number of weeks that the longest slowdown has lasted. The last one stays.
PRIORITIES = ["priority:low", "priority:medium", "priority:high"]
LABEL = "regression"
ASSIGNEE = "robtaylor"
# GitHub may not give us a processor again, and then nothing can show that its speed is back.
FORGET_AFTER = timedelta(weeks=8)

# What is known of one design on one machine:
#   run, day, commit, speed: its last run with a valid result
#   reference: the speed to compare with, once there have been two runs
#   good: the commit of the last run that was fast enough
#   slow: the day and commit of the first run that wasn't, or None
Series = dict[str, Any]


def add_run(series: Series | None, entry: dict, speed: float, noise: int) -> Series:
    """What is known after one more run."""
    latest = {
        "run": int(entry["run"]),
        "day": entry["date"],
        "commit": entry["commit"],
        "speed": speed,
    }
    if series is None:
        return latest | {"reference": None, "good": entry["commit"], "slow": None}
    if latest["run"] <= series["run"]:
        # Someone started an old run again.
        return series
    # Of two runs in a row, the slower one counts, so that a lucky one doesn't set the bar.
    of_two = max(speed, series["speed"])
    if series["reference"] is None:
        return latest | {"reference": of_two, "good": entry["commit"], "slow": None}
    if speed > series["reference"] * (1 + noise / 100):
        slow = series["slow"] or {"day": entry["date"], "commit": entry["commit"]}
        return series | latest | {"slow": slow}
    # It never moves to a slower speed by itself, or a slow creep would go unnoticed.
    reference = min(series["reference"], of_two)
    return latest | {"reference": reference, "good": entry["commit"], "slow": None}


def accept(series: Series) -> Series:
    """Compare with the latest speed from now on, which is the one that the issue shows."""
    if not series["slow"]:
        return series
    return series | {
        "reference": series["speed"],
        "good": series["commit"],
        "slow": None,
    }


def weeks_slow(series: Series) -> int:
    days = date.fromisoformat(series["day"]) - date.fromisoformat(series["slow"]["day"])
    # A run can start a day late.
    return round(days / timedelta(weeks=1)) + 1


def slowdowns(arch_state: dict, today: date) -> dict[str, Series]:
    """Those to list in the issue, by design and machine, the longest first."""
    found = {
        f"{design} | {machine}": series
        for design, machines in sorted(arch_state["designs"].items())
        for machine, series in sorted(machines.items())
        if series["slow"] and today - date.fromisoformat(series["day"]) <= FORGET_AFTER
    }
    return dict(sorted(found.items(), key=lambda item: -weeks_slow(item[1])))


def priority(slow: dict[str, Series]) -> str:
    weeks = max(weeks_slow(series) for series in slow.values())
    return PRIORITIES[min(weeks, len(PRIORITIES)) - 1]


def issue_body(arch: str, slow: dict[str, Series], repo: str) -> str:
    rows = [
        f"| {name} | {s['reference']:.2f} | {s['speed']:.2f} "
        f"| +{100 * (s['speed'] / s['reference'] - 1):.0f}% | {weeks_slow(s)} "
        f"| [{s['good'][:8]}...{s['slow']['commit'][:8]}]"
        f"(https://github.com/{repo}/compare/{s['good']}...{s['slow']['commit']}) |"
        for name, s in slow.items()
    ]
    return "\n".join(
        [
            f"The weekly benchmarks found designs that run slower on {TITLES[arch]}. Times are in µs per cycle.",
            "",
            "| Design | Machine | Before | Now | Change | Weeks slow | Started in |",
            "|---|---|---:|---:|---:|---:|---|",
            *rows,
            "",
            "Each weekly run rewrites this table. A design leaves it when its speed is back, and the issue closes "
            "when it's empty. The priority goes up each week.",
            "",
            "If a slowdown is expected, comment `expected <design>: <reason>`. From the next weekly run on, its speed "
            "in this table is then the one to compare with.",
        ]
    )


def what_changed(old: dict[str, Series], new: dict[str, Series]) -> str:
    """The comment for a change that someone should hear about, or nothing."""

    def names(keys: Iterable[str]) -> str:
        return ", ".join(key.replace(" | ", " on ") for key in keys)

    lines = []
    if joined := [key for key in new if key not in old]:
        lines.append(f"Slower: {names(joined)}.")
    if left := [key for key in old if key not in new]:
        lines.append(
            f"No longer slower, accepted, or not run for weeks: {names(left)}."
        )
    if new and old and priority(new) != priority(old):
        lines.append(f"The priority is now `{priority(new)}`.")
    return "\n".join(lines)


def read_acceptances(text: str, designs: Iterable[str]) -> tuple[list[str], list[str]]:
    """The designs that a comment accepts, and what's wrong with its other lines of that form."""
    accepted, wrong = [], []
    form = r"^[ \t]*expected[ \t]+([\w-]+)[ \t]*:[ \t]*(.*?)\s*$"
    for design, reason in re.findall(form, text, re.IGNORECASE | re.MULTILINE):
        if design not in designs:
            wrong.append(f"there's no design `{design}`")
        elif not reason:
            wrong.append(f"`{design}` has no reason")
        else:
            accepted.append(design)
    return accepted, wrong


def api(*args: str, body: dict | None = None) -> Any:
    done = gh(*args, body=body)
    if done.returncode != 0:
        raise RuntimeError(f"gh api {' '.join(args)}: {done.stderr}")
    return json.loads(done.stdout) if done.stdout.strip() else None


def can_write(repo: str, user: str) -> bool:
    try:
        answer = api(f"repos/{repo}/collaborators/{user}/permission")
    except RuntimeError as e:
        # Any other error mustn't count as a refusal.
        if "HTTP 404" in str(e):
            return False
        raise
    return answer["permission"] in ("admin", "write")


def read_comments(repo: str, arch_state: dict) -> tuple[list[str], list[str]]:
    """What the issue's new comments accept, and what's wrong with some of them. Comments from
    people who can't write to the repository are passed over, so strangers can't make this
    script post."""
    accepted, wrong = [], []
    url = f"repos/{repo}/issues/{arch_state['issue']}/comments?per_page=100"
    for page in api("--paginate", "--slurp", url):
        for comment in page:
            if comment["id"] <= arch_state["comment"]:
                continue
            arch_state["comment"] = comment["id"]
            good, bad = read_acceptances(comment["body"] or "", DESIGNS)
            user = (comment["user"] or {}).get("login")
            if (good or bad) and user and can_write(repo, user):
                accepted += good
                wrong += bad
    return accepted, wrong


def update_issue(
    repo: str, arch: str, arch_state: dict, slow: dict[str, Series], comment: str
) -> None:
    """Open, rewrite or close the architecture's issue."""
    title = f"Slower on {TITLES[arch]}"
    if slow and not arch_state["issue"]:
        # The state can be lost after an issue is opened.
        issues = api(f"repos/{repo}/issues?labels={LABEL}&state=open&per_page=100")
        same = (issue["number"] for issue in issues if issue["title"] == title)
        arch_state["issue"] = next(same, None)
    number = arch_state["issue"]
    if not number:
        if slow:
            change = {
                "title": title,
                "body": issue_body(arch, slow, repo),
                "labels": [LABEL, priority(slow)],
                "assignees": [ASSIGNEE],
            }
            issue = api("--method", "POST", f"repos/{repo}/issues", body=change)
            arch_state["issue"] = issue["number"]
        return
    url = f"repos/{repo}/issues/{number}"
    if slow:
        kept = [x["name"] for x in api(url)["labels"]]
        labels = {LABEL, priority(slow), *(x for x in kept if x not in PRIORITIES)}
        # This opens it again if someone closed it.
        change = {"state": "open", "labels": sorted(labels)}
        change["body"] = issue_body(arch, slow, repo)
    else:
        change = {"state": "closed", "state_reason": "completed"}
        arch_state["issue"] = None
    api("--method", "PATCH", url, body=change)
    if comment:
        api("--method", "POST", f"{url}/comments", body={"body": comment})


def step(
    repo: str,
    arch: str,
    old: dict | None,
    results: dict[str, list[dict]],
    dry_run: bool,
) -> dict:
    """Take in one weekly run. Returns what is known after it."""
    state = copy.deepcopy(old) or {"issue": None, "comment": 0, "designs": {}}
    entries = [
        (design, entry)
        for design, of_design in results.items()
        for entry in of_design
        # A run without a valid result changes nothing.
        if entry["results"].get(arch, {}).get("runs")
    ]
    today = max(
        date.fromisoformat(e["date"]) for entries in results.values() for e in entries
    )
    before = slowdowns(state, today)
    # Comments come first, because they're about the speeds that the issue shows.
    accepted, wrong = read_comments(repo, state) if state["issue"] else ([], [])
    for design in accepted:
        machines = state["designs"].get(design, {})
        for machine in machines:
            machines[machine] = accept(machines[machine])
    for design, entry in entries:
        machines = state["designs"].setdefault(design, {})
        speed = min(entry["results"][arch]["runs"])
        machine = entry["machine"]
        machines[machine] = add_run(
            machines.get(machine), entry, speed, NOISE_PERCENT[arch]
        )
    slow = slowdowns(state, today)
    comment = what_changed(before, slow)
    if wrong:
        comment += f"\nThese didn't accept a slowdown: {'; '.join(wrong)}."
    print(f"{arch}: {len(slow)} slower\n{comment}".strip())
    if dry_run:
        if slow:
            print(f"{priority(slow)}\n{issue_body(arch, slow, repo)}")
    else:
        update_issue(repo, arch, state, slow, comment.strip())
    return state


def main() -> None:
    repo = os.environ["GITHUB_REPOSITORY"]
    dry_run = "--dry-run" in sys.argv
    results = read_results(Path(sys.argv[1]))
    got = gh(f"repos/{repo}/contents/{STATE}?ref=gh-pages", "-H", RAW)
    if got.returncode != 0 and "HTTP 404" not in got.stderr:
        sys.exit(f"can't read {STATE}: {got.stderr}")
    state = json.loads(got.stdout) if got.returncode == 0 else {}
    failed = False
    for arch in TITLES:
        # An architecture that fails keeps its old state, so that the next run tries again.
        try:
            state[arch] = step(repo, arch, state.get(arch), results, dry_run)
        except RuntimeError as e:
            print(f"::error::{arch}: {e}")
            failed = True
    if not dry_run:
        failed |= not update_file(STATE, "bench: slowdowns", lambda _: state)
    sys.exit(failed)


if __name__ == "__main__":
    main()
