"""Check that a cosim run resumed from a checkpoint matches an uninterrupted run.

Decision 0024 makes resume equivalence a contract: a run checkpointed at edge K
and resumed must produce the same output, from edge K on, as a run that never
stopped.

  vcd STRAIGHT RESUMED
      RESUMED is the output VCD of the resumed run. It has the same header as
      STRAIGHT, then one timestamp block dumping every restored value, then the
      edges from K on. That remainder must be a byte-identical suffix of
      STRAIGHT, starting at a timestamp line.

  events STRAIGHT FIRST SECOND
      Events JSON files: the UART payloads of FIRST (run up to the checkpoint)
      followed by SECOND (the resumed run) must equal STRAIGHT's. Timestamps
      are not compared, because an event is stamped with its batch's start edge
      and the checkpoint run's batches are clipped at K.

  csv STRAIGHT FIRST SECOND
      Bus-trace CSVs: FIRST's rows followed by SECOND's must equal STRAIGHT's,
      under the same header. Rows carry the GPU's own edge counter, which the
      checkpoint restores, so they compare exactly.

Exits 0 on a match and 1 with a reason otherwise.
"""

import json
import sys
from pathlib import Path


def split_header(text: str) -> tuple[str, str]:
    """Split a VCD at its first timestamp line: (header, rest)."""
    if text.startswith("#"):
        return "", text
    idx = text.find("\n#")
    if idx < 0:
        raise ValueError("no timestamp line")
    return text[: idx + 1], text[idx + 1 :]


def check_vcd(straight_path: str, resumed_path: str) -> str | None:
    straight = Path(straight_path).read_text()
    resumed = Path(resumed_path).read_text()
    s_header, _ = split_header(straight)
    r_header, r_rest = split_header(resumed)
    if s_header != r_header:
        return "headers differ"
    # Drop the restored-values block: the first timestamp and its changes.
    idx = r_rest.find("\n#")
    if idx < 0:
        return "resumed VCD has no edges after the restored-values block"
    body = r_rest[idx + 1 :]
    if not straight.endswith(body):
        return "resumed body is not a suffix of the straight VCD"
    prefix = straight[: len(straight) - len(body)]
    if not prefix.endswith("\n"):
        return "resumed body does not start on a line boundary of the straight VCD"
    return None


def payloads(path: str) -> list[int]:
    data = json.loads(Path(path).read_text())
    return [e["payload"] for e in data["events"]]


def check_events(straight: str, first: str, second: str) -> str | None:
    want = payloads(straight)
    got = payloads(first) + payloads(second)
    if want != got:
        return f"payloads differ: straight {len(want)} events, checkpoint+resume {len(got)}"
    if not want:
        return "no events: the fixture exercises nothing"
    return None


def check_csv(straight: str, first: str, second: str) -> str | None:
    s = Path(straight).read_text().splitlines()
    a = Path(first).read_text().splitlines()
    b = Path(second).read_text().splitlines()
    if not (s and a and b) or not (s[0] == a[0] == b[0]):
        return "CSV headers differ or a file is empty"
    if s[1:] != a[1:] + b[1:]:
        return f"rows differ: straight {len(s) - 1}, checkpoint+resume {len(a) + len(b) - 2}"
    if not a[1:] or not b[1:]:
        return "a half has no rows: the split exercises nothing"
    return None


def main() -> int:
    if len(sys.argv) >= 2 and sys.argv[1] == "vcd" and len(sys.argv) == 4:
        err = check_vcd(sys.argv[2], sys.argv[3])
    elif len(sys.argv) >= 2 and sys.argv[1] == "events" and len(sys.argv) == 5:
        err = check_events(sys.argv[2], sys.argv[3], sys.argv[4])
    elif len(sys.argv) >= 2 and sys.argv[1] == "csv" and len(sys.argv) == 5:
        err = check_csv(sys.argv[2], sys.argv[3], sys.argv[4])
    else:
        print(__doc__, file=sys.stderr)
        return 2
    if err:
        print(f"FAIL: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
