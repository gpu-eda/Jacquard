#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Add results from run.py to the histories on the gh-pages branch.

Usage: GH_TOKEN=... GITHUB_REPOSITORY=<owner/name> python3 publish.py <dir>
The results are <dir>/<design>.<runner>.json. Each design's history goes in
bench-data/<design>.json, with one entry for each weekly run and runner.
"""

import base64
import json
import os
import subprocess
import sys
import time
from pathlib import Path

# GitHub's API can't read a file over 1 MB, and an entry takes about 1 KB.
KEEP = 500


def gh(*args: str, body: dict | None = None) -> subprocess.CompletedProcess[str]:
    cmd = ["gh", "api", *args] + (["--input", "-"] if body else [])
    return subprocess.run(
        cmd, input=body and json.dumps(body), capture_output=True, text=True
    )


def merge(history: list[dict], new: list[dict]) -> list[dict]:
    """Add `new`, in place of any from the same workflow run and runner."""

    def key(entry: dict) -> tuple[str | None, str | None]:
        # Results from before the weekly run have neither.
        return entry.get("run"), entry.get("runner")

    replaced = {key(entry) for entry in new}
    merged = [e for e in history if key(e) not in replaced] + new
    # A run that's started again keeps its place.
    merged.sort(key=lambda entry: int(entry.get("run") or 0))
    return merged[-KEEP:]


def publish(design: str, new: list[dict]) -> bool:
    """False if it couldn't update the history."""
    history_path = f"bench-data/{design}.json"
    url = f"repos/{os.environ['GITHUB_REPOSITORY']}/contents/{history_path}"
    for attempt in range(5):
        got = gh(f"{url}?ref=gh-pages")
        if got.returncode == 0:
            file = json.loads(got.stdout)
            history = json.loads(base64.b64decode(file["content"]))
            sha = {"sha": file["sha"]}
        elif "HTTP 404" in got.stderr:
            history, sha = [], {}
        else:
            # Don't take a failed read for an empty history, which would erase it.
            print(got.stderr, file=sys.stderr)
            time.sleep(10 * (attempt + 1))
            continue
        history = merge(history, new)
        content = base64.b64encode((json.dumps(history, indent=1) + "\n").encode())
        body = {
            "message": f"bench: {design} at {new[0]['commit'][:8]}",
            "branch": "gh-pages",
            "content": content.decode(),
            **sha,
        }
        # This fails if something else wrote to the file or the branch in between.
        put = gh("--method", "PUT", url, body=body)
        if put.returncode == 0:
            print(f"{len(new)} new of {len(history)} results in {history_path}")
            return True
        print(put.stderr, file=sys.stderr)
        time.sleep(10 * (attempt + 1))
    print(f"::error::could not update {history_path}")
    return False


def main() -> None:
    results: dict[str, list[dict]] = {}
    for path in sorted(Path(sys.argv[1]).glob("*.json")):
        design = path.name.split(".")[0]
        results.setdefault(design, []).append(json.loads(path.read_text()))
    if not results:
        sys.exit(f"no results in {sys.argv[1]}")
    found = {e["tools"].get("verilator") for new in results.values() for e in new}
    if len(versions := found - {None}) > 1:
        print(f"::warning::the runners have different Verilators: {sorted(versions)}")
    if not all([publish(design, new) for design, new in results.items()]):
        sys.exit(1)


if __name__ == "__main__":
    main()
