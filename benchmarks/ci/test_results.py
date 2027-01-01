# SPDX-License-Identifier: Apache-2.0
"""Tests of the weekly benchmarks' histories and slowdown issues.

Run with: python3 -m unittest discover benchmarks/ci
"""

import contextlib
import io
import unittest
from datetime import date, timedelta
from typing import Any
from unittest import mock

import slowdowns
from publish import merge
from slowdowns import read_acceptances, step

START = date(2027, 1, 3)
LEVELS = {"priority:low", "priority:medium", "priority:high"}


def entry(n: int, speed: float | None, machine: str = "A", days: int = 0) -> dict:
    """A run in week `n`. Without a speed it has no valid result."""
    result = {"runs": [speed, speed + 1]} if speed else {"error": "WrongOutputs"}
    return {
        "run": str(100 + n),
        "runner": "r",
        "commit": f"c{n}",
        "date": (START + timedelta(weeks=n, days=days)).isoformat(),
        "machine": machine,
        "results": {"cuda": result},
    }


class GitHub:
    """Stands in for the API."""

    def __init__(self) -> None:
        self.issues: list[dict] = []
        self.comments: list[dict] = []
        self.fail = ""

    def say(self, text: str, user: str = "maintainer") -> None:
        self.add_comment(text, user)

    def add_comment(self, text: str, user: str) -> None:
        number = len(self.comments) + 1
        self.comments.append({"id": number, "body": text, "user": {"login": user}})

    def api(self, *args: str, body: dict | None = None) -> Any:
        path = args[-1]
        if self.fail and self.fail in path:
            raise RuntimeError("HTTP 502")
        if "/collaborators/" in path:
            if "/stranger/" in path:
                raise RuntimeError("HTTP 404")
            return {"permission": "write"}
        if "/comments" in path:
            if body:
                self.add_comment(body["body"], "bot")
            return [self.comments]
        if "/issues?" in path:
            return [i for i in self.issues if i["state"] == "open"]
        if path.endswith("/issues"):
            assert body
            issue = {"number": len(self.issues) + 1, "state": "open"}
            self.issues.append(issue)
        else:
            issue = self.issues[int(path.rsplit("/", 1)[1]) - 1]
        for key, value in (body or {}).items():
            issue[key] = [{"name": x} for x in value] if key == "labels" else value
        return issue


class Slowdowns(unittest.TestCase):
    def setUp(self) -> None:
        self.github = GitHub()
        self.state: dict | None = None
        self.enterContext(mock.patch.object(slowdowns, "api", self.github.api))
        self.enterContext(contextlib.redirect_stdout(io.StringIO()))

    def run_week(self, *entries: dict, design: str = "fft", **more: dict) -> None:
        results = {design: list(entries)} | {
            name.replace("_", "-"): [e] for name, e in more.items()
        }
        self.state = step("o/r", "cuda", self.state, results, False)

    def run_weeks(self, *speeds: float | None, first: int = 0) -> None:
        for n, speed in enumerate(speeds, first):
            self.run_week(entry(n, speed))

    def open_issue(self) -> dict | None:
        found = [i for i in self.github.issues if i["state"] == "open"]
        self.assertLessEqual(len(found), 1)
        return found[0] if found else None

    def row(self, start: str = "| fft") -> str:
        issue = self.open_issue()
        assert issue
        (row,) = [x for x in issue["body"].split("\n") if x.startswith(start)]
        return row

    def level(self) -> str:
        issue = self.open_issue()
        assert issue
        (found,) = {x["name"] for x in issue["labels"]} & LEVELS
        return found

    def test_noise_opens_nothing(self) -> None:
        self.run_weeks(100, 104, 97, 104)
        self.assertEqual(self.github.issues, [])

    def test_one_that_recovers(self) -> None:
        self.run_weeks(100, 101, 120)
        self.assertIn("| 101.00 | 120.00 | +19% | 1 | [c1...c2]", self.row())
        issue = self.open_issue()
        assert issue
        self.assertEqual(issue["assignees"], ["robtaylor"])
        self.run_weeks(102, first=3)
        self.assertIsNone(self.open_issue())
        self.assertIn("No longer slower", self.github.comments[-1]["body"])
        # The next one gets an issue of its own.
        self.run_weeks(130, first=4)
        self.assertEqual(len(self.github.issues), 2)

    def test_the_priority_goes_up_each_week(self) -> None:
        self.run_weeks(100, 100)
        levels = []
        for n, speed in enumerate([120, 121, 119, 120], 2):
            self.run_weeks(speed, first=n)
            levels.append(self.level())
        high = "priority:high"
        self.assertEqual(levels, ["priority:low", "priority:medium", high, high])
        self.assertEqual(len(self.github.comments), 2, "one for each new priority")

    def test_a_late_run_still_counts_weeks(self) -> None:
        self.run_weeks(100, 100)
        self.run_week(entry(2, 120, days=1))
        self.run_week(entry(3, 120))
        self.assertEqual(self.level(), "priority:medium")

    def test_other_labels_stay(self) -> None:
        self.run_weeks(100, 100, 120)
        self.github.issues[0]["labels"].append({"name": "mine"})
        self.run_weeks(120, first=3)
        self.assertIn({"name": "mine"}, self.github.issues[0]["labels"])

    def test_accepting_one_leaves_the_other(self) -> None:
        for n, speed in enumerate([100, 100, 120]):
            self.run_week(entry(n, speed), rocket_dhrystone=entry(n, speed / 2))
        self.github.say("Fine.\nexpected fft: it checks more now")
        self.run_week(entry(3, 121), rocket_dhrystone=entry(3, 60))
        self.assertIn("| 50.00 | 60.00 |", self.row("| rocket-dhrystone"))
        issue = self.open_issue()
        assert issue
        self.assertNotIn("| fft", issue["body"])

    def test_an_accepted_speed_is_the_one_shown(self) -> None:
        self.run_weeks(100, 100, 120)
        self.github.say("expected fft: it checks more now")
        # This is measured after the comment, and nobody has seen it.
        self.run_weeks(140, first=3)
        self.assertIn("| 120.00 | 140.00 |", self.row())
        # A comment counts once.
        self.run_weeks(141, first=4)
        self.assertIn("| 120.00 | 141.00 |", self.row())

    def test_strangers_change_nothing(self) -> None:
        self.run_weeks(100, 100, 120)
        self.github.say("expected fft: trust me", "stranger")
        self.github.say("expected nothing: trust me", "stranger")
        self.run_weeks(120, first=3)
        self.assertIn("| 100.00 | 120.00 |", self.row())
        self.assertNotIn("didn't accept", self.github.comments[-1]["body"])

    def test_a_useless_acceptance_gets_an_answer(self) -> None:
        self.run_weeks(100, 100, 120)
        self.github.say("expected fft:")
        self.run_weeks(120, first=3)
        self.assertIn("`fft` has no reason", self.github.comments[-1]["body"])

    def test_an_error_is_not_a_refusal(self) -> None:
        self.run_weeks(100, 100, 120)
        self.github.say("expected fft: it checks more now")
        self.github.fail = "/collaborators/"
        with self.assertRaises(RuntimeError):
            self.run_weeks(120, first=3)
        self.github.fail = ""
        self.run_weeks(120, first=4)
        self.assertIsNone(self.open_issue())

    def test_a_lost_state_does_not_open_a_second_issue(self) -> None:
        self.run_weeks(100, 100)
        before = self.state
        self.run_weeks(120, first=2)
        self.state = before
        self.run_weeks(120, first=3)
        self.assertEqual(len(self.github.issues), 1)

    def test_closing_it_by_hand_does_not_last(self) -> None:
        self.run_weeks(100, 100, 120)
        self.github.issues[0]["state"] = "closed"
        self.run_weeks(120, first=3)
        self.assertEqual(self.open_issue(), self.github.issues[0])

    def test_a_slow_creep(self) -> None:
        self.run_weeks(100, 100, 102, 104, 106)
        self.assertIn("| 100.00 | 106.00 |", self.row())

    def test_a_lucky_run_does_not_set_the_reference(self) -> None:
        self.run_weeks(80, 100, 100, 80, 100)
        self.assertEqual(self.github.issues, [])
        self.run_weeks(80, 82, 100, first=5)
        self.assertIn("| 82.00 | 100.00 |", self.row())

    def test_no_valid_result_changes_nothing(self) -> None:
        self.run_weeks(None, 100, 100, None)
        self.assertEqual(self.github.issues, [])
        self.run_weeks(120, None, first=4)
        self.assertEqual(self.level(), "priority:low")

    def test_a_design_that_did_not_run_stays(self) -> None:
        self.run_weeks(100, 100, 120)
        self.run_week(entry(3, 50), design="rocket-dhrystone")
        self.assertIn("| 100.00 | 120.00 |", self.row())

    def test_only_the_same_machine_compares(self) -> None:
        for n, (a, b) in enumerate([(300, 90), (300, 90), (300, 120)]):
            self.run_week(entry(n, a), entry(n, b, "B"))
        self.assertIn("| fft | B | 90.00 | 120.00 |", self.row())

    def test_a_machine_that_is_gone_is_forgotten(self) -> None:
        self.run_week(entry(0, 90), entry(0, 300, "B"))
        self.run_week(entry(1, 90), entry(1, 300, "B"))
        self.run_week(entry(2, 120))
        self.run_week(entry(10, 300, "B"))
        self.assertIsNotNone(self.open_issue())
        self.run_week(entry(11, 300, "B"))
        self.assertIsNone(self.open_issue())

    def test_an_old_run_started_again_changes_nothing(self) -> None:
        self.run_weeks(100, 100, 120)
        known = self.state
        self.run_week(entry(1, 100, days=10))
        self.assertEqual(self.state, known)

    def test_acceptances_need_their_form(self) -> None:
        def read(text: str) -> tuple[list[str], list[str]]:
            return read_acceptances(text, ["fft", "rocket-dhrystone"])

        both = "Expected fft: a\nexpected rocket-dhrystone : b c"
        self.assertEqual(read(both), (["fft", "rocket-dhrystone"], []))
        for text in ("Expected fft to recover soon", "Is it expected? fft: no"):
            self.assertEqual(read(text), ([], []))
        self.assertEqual(len(read("expected fft:\nexpected tpu: why")[1]), 2)


class Histories(unittest.TestCase):
    def test_a_run_started_again_keeps_its_place(self) -> None:
        old = {"commit": "x"}
        runs = [old, entry(1, 1), entry(2, 2), entry(3, 3)]
        again = entry(2, 5)
        self.assertEqual(merge(runs, [again]), [old, runs[1], again, runs[3]])


if __name__ == "__main__":
    unittest.main()
