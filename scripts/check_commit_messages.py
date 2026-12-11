#!/usr/bin/env python3
"""Check commit subjects against the commit message rules.

Usage:
    scripts/check_commit_messages.py              # commits on HEAD not on main
    scripts/check_commit_messages.py A..B         # a revision range

Rules for a subject line:
    - 72 characters or less
    - starts with a capital letter
    - does not end with a period
    - has no type prefix such as `feat:` or `fix(api):`

Merge commits are not checked.
"""
import re
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
MAX_SUBJECT = 72
TYPE_PREFIX = re.compile(
    r"^(feat|fix|chore|docs|doc|refactor|perf|test|tests|build|ci|style|revert)"
    r"(\([^)]*\))?!?:",
    re.IGNORECASE,
)


def subject_problems(subject):
    """Return the rules that `subject` breaks, as messages."""
    problems = []
    if not subject.strip():
        return ["the subject is empty"]
    if len(subject) > MAX_SUBJECT:
        problems.append(
            "the subject has {} characters; the limit is {}".format(
                len(subject), MAX_SUBJECT
            )
        )
    if TYPE_PREFIX.match(subject):
        problems.append("remove the type prefix; write an imperative sentence")
    elif not subject[0].isupper():
        problems.append("start the subject with a capital letter")
    if subject.endswith("."):
        problems.append("do not end the subject with a period")
    return problems


def git(*args):
    return subprocess.run(
        ["git", "-C", str(REPO), *args],
        check=False,
        capture_output=True,
        text=True,
    )


def default_range():
    """`<main>..HEAD` for the first main ref that exists, or None."""
    for base in ("origin/main", "main"):
        if git("rev-parse", "--verify", "--quiet", base).returncode == 0:
            return "{}..HEAD".format(base)
    return None


def range_problems(revision_range):
    """Return `(short sha, subject, problem)` for each broken rule."""
    log = git("log", "--no-merges", "--format=%h%x09%s", revision_range)
    if log.returncode != 0:
        raise RuntimeError(log.stderr.strip())
    found = []
    for line in log.stdout.splitlines():
        sha, _, subject = line.partition("\t")
        for problem in subject_problems(subject):
            found.append((sha, subject, problem))
    return found


def main(argv):
    revision_range = argv[1] if len(argv) > 1 else default_range()
    if revision_range is None:
        print("no main branch found; give a revision range", file=sys.stderr)
        return 2
    found = range_problems(revision_range)
    for sha, subject, problem in found:
        print("{} {!r}: {}".format(sha, subject, problem), file=sys.stderr)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
