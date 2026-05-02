#!/usr/bin/env python3
"""Run yamllint's Python rule tests against the Rust binary.

The upstream rule tests already encode the expected line/column/rule triples.
This runner keeps that oracle and swaps only the lint engine with
``target/debug/yamllint`` so parity can be measured while porting.
"""

from __future__ import annotations

import argparse
import locale
import os
from pathlib import Path
import re
import subprocess
import sys
import unittest

import yaml

from yamllint import linter
from yamllint.config import YamlLintConfig
from yamllint.rules import new_lines


ROOT = Path(__file__).resolve().parents[1]
DEFAULT_TEST_MODULES = [
    "tests.rules.test_trailing_spaces",
    "tests.rules.test_new_line_at_end_of_file",
    "tests.rules.test_new_lines",
    "tests.rules.test_empty_lines",
    "tests.rules.test_line_length",
    "tests.rules.test_comments",
    "tests.rules.test_document_start",
    "tests.rules.test_document_end",
    "tests.rules.test_colons",
    "tests.rules.test_commas",
    "tests.rules.test_hyphens",
    "tests.rules.test_braces",
    "tests.rules.test_brackets",
    "tests.rules.test_anchors",
    "tests.rules.test_key_duplicates",
    "tests.rules.test_key_ordering",
    "tests.rules.test_truthy",
    "tests.rules.test_octal_values",
    "tests.rules.test_float_values",
    "tests.rules.test_empty_values",
    "tests.rules.test_quoted_strings",
    "tests.rules.test_comments_indentation",
    "tests.rules.test_indentation",
    "tests.test_syntax_errors",
    "tests.test_yamllint_directives",
]
RULE_IDS = {
    "anchors",
    "braces",
    "brackets",
    "colons",
    "commas",
    "comments",
    "comments-indentation",
    "document-end",
    "document-start",
    "empty-lines",
    "empty-values",
    "float-values",
    "hyphens",
    "indentation",
    "key-duplicates",
    "key-ordering",
    "line-length",
    "new-line-at-end-of-file",
    "new-lines",
    "octal-values",
    "quoted-strings",
    "trailing-spaces",
    "truthy",
}
PARSABLE_RE = re.compile(r"^stdin:(\d+):(\d+): \[(?:warning|error)\] (.*)$")


def plain(value):
    if isinstance(value, bool) or value is None:
        return value
    if isinstance(value, (int, float, str)):
        return value
    if isinstance(value, list):
        return [plain(item) for item in value]
    if isinstance(value, tuple):
        return [plain(item) for item in value]
    if isinstance(value, dict):
        return {
            str(key): plain(val)
            for key, val in value.items()
            if key not in {"ignore", "ignore-from-file"}
        }
    return None


def config_to_yaml(conf: YamlLintConfig) -> str:
    rules = {}
    for rule_id, value in conf.rules.items():
        if value is False:
            rules[rule_id] = "disable"
        else:
            rules[rule_id] = plain(value)
    if isinstance(rules.get("new-lines"), dict) and rules["new-lines"].get("type") == "platform":
        rules["new-lines"]["type"] = "dos" if new_lines.linesep == "\r\n" else "unix"
    data = {
        "yaml-files": ["*.yaml", "*.yml", ".yamllint"],
        "rules": rules,
    }
    if conf.locale is not None:
        data["locale"] = conf.locale
    return yaml.safe_dump(data, sort_keys=True)


def parse_problem(line: str) -> linter.LintProblem | None:
    match = PARSABLE_RE.match(line)
    if not match:
        return None
    lineno = int(match.group(1))
    column = int(match.group(2))
    message = match.group(3)
    rule = None
    suffix = re.search(r" \(([^()]+)\)$", message)
    if suffix and suffix.group(1) in RULE_IDS:
        rule = suffix.group(1)
    return linter.LintProblem(lineno, column, rule=rule)


def rust_run(source, conf, filepath=None):
    binary = Path(os.environ.get("YAMLLINT_RUST_BIN", ROOT / "target/debug/yamllint"))
    config = config_to_yaml(conf)
    if (isinstance(source, bytes) and b"\x1b" in source) or (
        not isinstance(source, bytes) and "\x1b" in str(source)
    ):
        raise yaml.reader.ReaderError(
            "<unicode string>",
            0,
            "\x1b",
            "unicode",
            "special characters are not allowed",
        )
    if isinstance(source, bytes):
        stdin = source
    else:
        stdin = str(source).encode("utf-8")
    env = os.environ.copy()
    current_locale = locale.setlocale(locale.LC_COLLATE)
    if current_locale not in ("C", "POSIX", "C.UTF-8"):
        env["LC_COLLATE"] = current_locale
    proc = subprocess.run(
        [str(binary), "-f", "parsable", "-d", config, "-"],
        input=stdin,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        cwd=ROOT,
        env=env,
        check=False,
    )
    if proc.returncode not in (0, 1, 2):
        raise AssertionError(
            f"rust yamllint failed with {proc.returncode}\n"
            f"stdout:\n{proc.stdout.decode(errors='replace')}\n"
            f"stderr:\n{proc.stderr.decode(errors='replace')}"
        )
    problems = [
        problem
        for problem in (
            parse_problem(line)
            for line in proc.stdout.decode(errors="replace").splitlines()
        )
        if problem is not None
    ]
    return iter(problems)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("modules", nargs="*", default=DEFAULT_TEST_MODULES)
    parser.add_argument("--build", action="store_true")
    args = parser.parse_args()

    if args.build:
        subprocess.run(["cargo", "build", "--quiet"], cwd=ROOT, check=True)

    linter.run = rust_run
    suite = unittest.defaultTestLoader.loadTestsFromNames(args.modules)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
