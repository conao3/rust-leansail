#!/usr/bin/env python3
"""Run the leanassay audit and compare its results with the table in AGENTS.md."""

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SUMMARY = re.compile(
    r"^(\d+) mutants: (\d+) killed, (\d+) holes, (\d+) untested, "
    r"(\d+) equivalent, (\d+) timed out, (\d+) stillborn"
    r"(?:, (\d+) unwired, (\d+) errors)?$"
)
MUTANT = re.compile(r"^(\w+):?(?: :=)? ")
ROW = re.compile(r"^\| `(\w+)` \| (\d+) \| (\d+) \| (\d+) \| (\d+) \|$", re.MULTILINE)
TOTAL = re.compile(
    r"(\d+) mutants: (\d+) refuted, (\d+) holes, (\d+) untested, "
    r"(\d+) equivalent, (\d+) timed out and (\d+) rejected during typechecking"
)


def audited(output):
    """Map each audited function to its summary counts."""
    results = {}
    function = None
    in_mutants = False
    for line in output.splitlines():
        if line.startswith("mutant "):
            in_mutants = True
        elif match := SUMMARY.match(line):
            assert function is not None and function not in results, line
            groups = list(map(int, match.groups(default="0")))
            assert groups[7] == 0 and groups[8] == 0, line
            results[function] = tuple(groups[:7])
            function = None
            in_mutants = False
        elif in_mutants and (match := MUTANT.match(line)):
            function = match[1]
    return results


def differences(output, document):
    """Describe every mismatch between the audit output and the document."""
    results = audited(output)
    if not results:
        return ["the audit printed no results"]
    rows = {name: tuple(map(int, counts)) for name, *counts in ROW.findall(document)}
    problems = []
    for name in sorted(results.keys() | rows.keys()):
        counts = results.get(name)
        expected = counts and (counts[0], counts[1], counts[4], counts[6])
        if rows.get(name) != expected:
            problems.append(f"{name}: audit {expected}, table {rows.get(name)}")
    total = tuple(map(sum, zip(*results.values(), strict=True)))
    stated = TOTAL.search(" ".join(document.split()))
    if stated is None or tuple(map(int, stated.groups())) != total:
        problems.append(f"total: audit {total}, text {stated and stated[0]}")
    return problems


def main():
    # Lake replays the messages of modules that are already built.
    result = subprocess.run(
        ["lake", "-d", "audit", "build", "--wfail"],
        cwd=ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        check=False,
    )
    print(result.stdout, end="")
    if result.returncode != 0:
        sys.exit(result.returncode)
    if problems := differences(result.stdout, (ROOT / "AGENTS.md").read_text()):
        sys.exit("AGENTS.md differs from the audit:\n" + "\n".join(problems))
    print("The audit matches AGENTS.md")


if __name__ == "__main__":
    main()
