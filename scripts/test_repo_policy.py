#!/usr/bin/env python3
"""Repository rules that are checked instead of written down.

Each test replaces a prose rule that used to live in AGENTS.md or
CONTRIBUTING.md. The tests use only the standard library.
"""
import ast
import re
import subprocess
import unittest
from pathlib import Path

import check_commit_messages

REPO = Path(__file__).resolve().parent.parent
PLUGIN = REPO / "qgis_plugin" / "netweevil_qgis"
COMPAT = "compat.py"

# Bindings that exist for one Qt major version only. `qgis.PyQt` is the shim
# that works on both.
VERSIONED_QT_MODULES = ("PyQt5", "PyQt6", "PySide2", "PySide6", "sip")
# `Qt`, `Qgis` and classes such as `QMessageBox` or `QgsWkbTypes`.
QT_NAMESPACE = re.compile(r"^(Qt|Qgis|Q[A-Z]\w*)$")
MAX_TRACKED_BYTES = 2 * 1024 * 1024
# A change under one of these paths is visible to users.
USER_FACING = re.compile(
    r"^(crates/[^/]+/src/|qgis_plugin/netweevil_qgis/|frontend/src/)"
)
NO_CHANGELOG_TRAILER = "Changelog: none"


def needs_changelog(changed_files, commit_messages):
    """Return the user-facing files that changed without a changelog entry."""
    if "CHANGELOG.md" in changed_files:
        return []
    if any(NO_CHANGELOG_TRAILER.lower() in message.lower() for message in commit_messages):
        return []
    return sorted(name for name in changed_files if USER_FACING.match(name))


def qt_compat_problems(source, filename="<source>"):
    """Return Qt 5/6 and QGIS 3/4 portability problems in plugin `source`.

    Enum members moved between Qt 5 (`Qt.AlignLeft`) and Qt 6
    (`Qt.AlignmentFlag.AlignLeft`), and QGIS 4 removed old enum aliases. Only
    `compat.py` may name an enum member; other modules call its helpers.
    """
    problems = []

    def report(node, message):
        problems.append("{}:{}: {}".format(filename, node.lineno, message))

    for node in ast.walk(ast.parse(source, filename)):
        if isinstance(node, ast.Import):
            modules = [alias.name for alias in node.names]
        elif isinstance(node, ast.ImportFrom):
            modules = [node.module or ""]
        else:
            modules = []
        for module in modules:
            if module.split(".")[0] in VERSIONED_QT_MODULES:
                report(node, "import {} through qgis.PyQt, not directly".format(module))
        if isinstance(node, ast.Attribute):
            if node.attr == "exec_":
                report(node, "exec_() is gone in Qt 6; call exec()")
            elif (
                isinstance(node.value, ast.Name)
                and QT_NAMESPACE.match(node.value.id)
                and node.attr[:1].isupper()
            ):
                report(
                    node,
                    "{}.{} is an enum or nested type whose place differs between "
                    "Qt 5/6 or QGIS 3/4; add a helper to compat.py and call "
                    "that".format(node.value.id, node.attr),
                )
    return problems


class QgisPluginCompatTests(unittest.TestCase):
    def test_modules_compile(self):
        for path in sorted(PLUGIN.glob("*.py")):
            with self.subTest(module=path.name):
                compile(path.read_text(encoding="utf-8"), str(path), "exec")

    def test_version_differences_stay_in_compat(self):
        problems = []
        for path in sorted(PLUGIN.glob("*.py")):
            if path.name == COMPAT:
                continue
            problems += qt_compat_problems(
                path.read_text(encoding="utf-8"), str(path.relative_to(REPO))
            )
        self.assertEqual([], problems, "\n" + "\n".join(problems))

    def test_lint_finds_each_kind_of_problem(self):
        cases = {
            "from PyQt5.QtWidgets import QLabel": "through qgis.PyQt",
            "import PyQt6.QtCore": "through qgis.PyQt",
            "x = Qt.AlignRight": "compat.py",
            "x = Qt.AlignmentFlag.AlignRight": "compat.py",
            "x = QMessageBox.Yes": "compat.py",
            "x = Qgis.Warning": "compat.py",
            "dialog.exec_()": "exec()",
        }
        for source, expected in cases.items():
            with self.subTest(source=source):
                problems = qt_compat_problems(source)
                self.assertEqual(1, len(problems), problems)
                self.assertIn(expected, problems[0])

    def test_lint_accepts_portable_code(self):
        source = "\n".join(
            [
                "from qgis.PyQt.QtCore import QTimer",
                "from qgis.core import QgsProject",
                "from .compat import qt_orientation",
                "QTimer.singleShot(0, callback)",
                "project = QgsProject.instance()",
                "orientation = qt_orientation('Horizontal')",
                "dialog.exec()",
            ]
        )
        self.assertEqual([], qt_compat_problems(source))


class TrackedFileTests(unittest.TestCase):
    """Generated state and large bundles stay out of version control."""

    def tracked(self):
        listing = subprocess.run(
            ["git", "-C", str(REPO), "ls-files", "-z"],
            check=False,
            capture_output=True,
        )
        if listing.returncode != 0:
            self.skipTest("not a git checkout")
        return [name for name in listing.stdout.decode().split("\0") if name]

    def test_no_local_state_is_tracked(self):
        state = [name for name in self.tracked() if ".netweevil/" in "/" + name]
        self.assertEqual([], state, "remove .netweevil/ state from version control")

    def test_no_large_file_is_tracked(self):
        large = []
        for name in self.tracked():
            path = REPO / name
            if path.is_file() and path.stat().st_size > MAX_TRACKED_BYTES:
                large.append("{} ({} bytes)".format(name, path.stat().st_size))
        self.assertEqual(
            [],
            large,
            "datasets and derived bundles do not belong in version control; "
            "the limit is {} bytes".format(MAX_TRACKED_BYTES),
        )


class CommitMessageTests(unittest.TestCase):
    def test_good_subjects(self):
        for subject in [
            "Serve a dedicated readiness probe on /readyz",
            "Add `netweevil dataset fetch` to download OSM extracts",
            "Fixtures: parse each request example",
        ]:
            with self.subTest(subject=subject):
                self.assertEqual([], check_commit_messages.subject_problems(subject))

    def test_bad_subjects(self):
        cases = {
            "feat: add a probe": "type prefix",
            "fix(api): handle setup mode": "type prefix",
            "add a probe": "capital letter",
            "Add a probe.": "period",
            "Add " + "a" * 80: "limit",
            "": "empty",
        }
        for subject, expected in cases.items():
            with self.subTest(subject=subject):
                problems = check_commit_messages.subject_problems(subject)
                self.assertTrue(
                    any(expected in problem for problem in problems), problems
                )

    def test_commits_on_this_branch(self):
        revision_range = check_commit_messages.default_range()
        if revision_range is None:
            self.skipTest("no main branch to compare with")
        found = check_commit_messages.range_problems(revision_range)
        self.assertEqual(
            [], found, "amend these commit subjects (see check_commit_messages.py)"
        )


class ChangelogTests(unittest.TestCase):
    """A branch that changes what users see adds a CHANGELOG.md entry."""

    def test_rule(self):
        source = ["crates/api/src/lib.rs", "docs/index.md"]
        self.assertEqual(["crates/api/src/lib.rs"], needs_changelog(source, []))
        self.assertEqual([], needs_changelog(source + ["CHANGELOG.md"], []))
        self.assertEqual([], needs_changelog(source, ["Rename a module\n\nChangelog: none"]))
        self.assertEqual([], needs_changelog(["crates/cli/tests/x.rs", "scripts/check.sh"], []))

    def test_this_branch(self):
        revision_range = check_commit_messages.default_range()
        if revision_range is None:
            self.skipTest("no main branch to compare with")
        base = check_commit_messages.git("merge-base", *revision_range.split(".."))
        if base.returncode != 0:
            self.skipTest("no merge base with main")
        # Committed and uncommitted changes since the branch left main.
        changed = check_commit_messages.git("diff", "--name-only", base.stdout.strip())
        messages = check_commit_messages.git("log", "--format=%B%x00", revision_range)
        missing = needs_changelog(
            changed.stdout.split("\n"), messages.stdout.split("\0")
        )
        self.assertEqual(
            [],
            missing,
            "these changes are visible to users: add an entry under 'Unreleased' in "
            "CHANGELOG.md, or put the line '{}' in a commit message when users see "
            "no difference".format(NO_CHANGELOG_TRAILER),
        )


if __name__ == "__main__":
    unittest.main()
