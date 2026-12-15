#!/usr/bin/env python3
"""Read-only release gate for the exact commit CI run.

Contract:
- Query GitHub Actions for CI runs of ``ci.yml`` on ``develop`` triggered by
  ``push`` for exactly one full 40-hex commit SHA.
- Fail closed on API/CLI errors, malformed responses, no matching run, a run
  for another commit, an incomplete run, or a non-successful conclusion.
- Never create, cancel, rerun, or otherwise mutate workflow or release state.
- Print the run URL for diagnosis on failure and on success.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys

REPOSITORY_RE = re.compile(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+")
COMMIT_RE = re.compile(r"[0-9a-fA-F]{40}")
REQUIRED_FIELDS = ("headSha", "headBranch", "event", "status", "conclusion", "url")


class ReleaseCIError(Exception):
    """A contract violation. Rendered directly as the CLI error."""


def validate_inputs(repository: str, commit: str) -> str:
    if not REPOSITORY_RE.fullmatch(repository):
        raise ReleaseCIError(f"repository '{repository}' is not OWNER/REPO")
    if not COMMIT_RE.fullmatch(commit):
        raise ReleaseCIError(f"commit '{commit}' is not a full 40-hex SHA")
    return commit.lower()


def _gh(*args: str) -> str:
    try:
        result = subprocess.run(
            ["gh", *args],
            check=False,
            capture_output=True,
            text=True,
        )
    except FileNotFoundError as error:
        raise ReleaseCIError("gh executable not found") from error
    if result.returncode != 0:
        detail = result.stderr.strip() or result.stdout.strip() or "no output"
        raise ReleaseCIError(f"gh {' '.join(args[:3])} failed: {detail}")
    return result.stdout


def check_release_ci(repository: str, commit: str) -> tuple[str, str]:
    expected = validate_inputs(repository, commit)
    output = _gh(
        "run",
        "list",
        "--repo",
        repository,
        "--workflow",
        "ci.yml",
        "--branch",
        "develop",
        "--event",
        "push",
        "--commit",
        expected,
        "--limit",
        "1",
        "--json",
        ",".join(REQUIRED_FIELDS),
    )
    try:
        runs = json.loads(output)
    except json.JSONDecodeError as error:
        raise ReleaseCIError(f"gh returned invalid JSON: {error}") from error
    if not isinstance(runs, list):
        raise ReleaseCIError("gh returned a non-list run response")
    if not runs:
        raise ReleaseCIError(
            f"no push CI run found for {expected} on develop"
        )
    if len(runs) != 1:
        raise ReleaseCIError(f"expected one CI run for {expected}, got {len(runs)}")
    run = runs[0]
    if not isinstance(run, dict):
        raise ReleaseCIError("gh returned a malformed CI run entry")
    for field in REQUIRED_FIELDS:
        if field not in run:
            raise ReleaseCIError(f"gh run entry is missing '{field}'")

    head_sha = run["headSha"]
    head_branch = run["headBranch"]
    event = run["event"]
    status = run["status"]
    conclusion = run["conclusion"]
    url = run["url"]
    if not all(isinstance(value, str) for value in (head_sha, head_branch, event, status, url)):
        raise ReleaseCIError("gh run entry has non-string fields")
    if conclusion is not None and not isinstance(conclusion, str):
        raise ReleaseCIError("gh run entry has non-string conclusion")
    if not url:
        raise ReleaseCIError("gh run entry has no URL")

    if head_sha.lower() != expected:
        raise ReleaseCIError(
            f"CI run is for commit {head_sha}, expected {expected} ({url})"
        )
    if head_branch != "develop":
        raise ReleaseCIError(
            f"CI run for {expected} ran on branch {head_branch}, expected develop ({url})"
        )
    if event != "push":
        raise ReleaseCIError(
            f"CI run for {expected} was triggered by {event}, expected push ({url})"
        )
    if status != "completed":
        raise ReleaseCIError(
            f"CI run for {expected} is not completed: status={status} ({url})"
        )
    if conclusion != "success":
        raise ReleaseCIError(
            f"CI run for {expected} did not succeed: "
            f"conclusion={conclusion or 'none'} ({url})"
        )
    return expected, url


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Require a successful develop push CI run for an exact commit."
    )
    parser.add_argument("--repository", required=True, metavar="OWNER/REPO")
    parser.add_argument("--commit", required=True, metavar="FULL_SHA")
    args = parser.parse_args(argv)
    try:
        commit, url = check_release_ci(args.repository, args.commit)
    except ReleaseCIError as error:
        print(f"release CI gate failed: {error}", file=sys.stderr)
        return 1
    print(f"release CI passed for {commit}: {url}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
