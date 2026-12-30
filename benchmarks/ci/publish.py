#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Add one result from run.py to the history on the gh-pages branch.

Usage: GH_TOKEN=... GITHUB_REPOSITORY=<owner/name> python3 publish.py <design>.json
The history goes in bench-data/<design>.json.
"""

import base64
import datetime
import json
import os
import subprocess
import sys
import time
from pathlib import Path

KEEP = 200


def gh(*args: str, body: dict | None = None) -> subprocess.CompletedProcess[str]:
    cmd = ["gh", "api", *args] + (["--input", "-"] if body else [])
    return subprocess.run(
        cmd, input=body and json.dumps(body), capture_output=True, text=True
    )


def main() -> None:
    result = Path(sys.argv[1])
    history_path = f"bench-data/{result.name}"
    entry = json.loads(result.read_text())
    entry["date"] = datetime.datetime.now(datetime.timezone.utc).date().isoformat()
    url = f"repos/{os.environ['GITHUB_REPOSITORY']}/contents/{history_path}"
    for attempt in range(5):
        got = gh(f"{url}?ref=gh-pages")
        if got.returncode == 0:
            file = json.loads(got.stdout)
            history, sha = (
                json.loads(base64.b64decode(file["content"])),
                {"sha": file["sha"]},
            )
        elif "HTTP 404" in got.stderr:
            history, sha = [], {}
        else:
            # Don't take a failed read for an empty history, which would erase it.
            print(got.stderr, file=sys.stderr)
            time.sleep(10 * (attempt + 1))
            continue
        history = [e for e in history if e["commit"] != entry["commit"]] + [entry]
        content = base64.b64encode(
            (json.dumps(history[-KEEP:], indent=1) + "\n").encode()
        )
        message = f"bench: {result.stem} at {entry['commit'][:8]}"
        body = {
            "message": message,
            "branch": "gh-pages",
            "content": content.decode(),
            **sha,
        }
        # This fails if something else wrote to the file or the branch in between.
        put = gh("--method", "PUT", url, body=body)
        if put.returncode == 0:
            print(f"{len(history)} results in {history_path}")
            return
        print(put.stderr, file=sys.stderr)
        time.sleep(10 * (attempt + 1))
    sys.exit("could not update the history")


if __name__ == "__main__":
    main()
