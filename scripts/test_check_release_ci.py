import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).parent))
import check_release_ci

COMMIT = "0123456789abcdef0123456789abcdef01234567"
OTHER = "fedcba9876543210fedcba9876543210fedcba98"
URL = "https://github.com/owner/repo/actions/runs/123"


class CheckReleaseCITests(unittest.TestCase):
    def fake_gh(self, root, *, exit_code=0, response=None, stderr=""):
        binary = root / "bin"
        binary.mkdir()
        capture = root / "gh-args.json"
        gh = binary / "gh"
        gh.write_text(
            f"#!{sys.executable}\n"
            "import json, os, pathlib, sys\n"
            "pathlib.Path(os.environ['FAKE_GH_CAPTURE']).write_text("
            "json.dumps(sys.argv[1:]))\n"
            "sys.stdout.write(os.environ.get('FAKE_GH_STDOUT', ''))\n"
            "sys.stderr.write(os.environ.get('FAKE_GH_STDERR', ''))\n"
            "sys.exit(int(os.environ.get('FAKE_GH_EXIT', '0')))\n"
        )
        gh.chmod(0o755)
        env = {key: value for key, value in os.environ.items()
               if key not in ("GH_TOKEN", "GITHUB_TOKEN")}
        env.update(
            PATH=str(binary),
            FAKE_GH_CAPTURE=str(capture),
            FAKE_GH_EXIT=str(exit_code),
            FAKE_GH_STDERR=stderr,
        )
        if response is not None:
            env["FAKE_GH_STDOUT"] = (
                response if isinstance(response, str) else json.dumps(response)
            )
        return env, capture

    def run_cli(self, env, *, repository="owner/repo", commit=COMMIT):
        return subprocess.run(
            [sys.executable, str(Path(check_release_ci.__file__).resolve()),
             "--repository", repository, "--commit", commit],
            env=env, capture_output=True, text=True,
        )

    def test_success_queries_exact_read_only_ci_run(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            env, capture = self.fake_gh(root, response=[{
                "headSha": COMMIT,
                "headBranch": "develop",
                "event": "push",
                "status": "completed",
                "conclusion": "success",
                "url": URL,
            }])
            result = self.run_cli(env)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn(URL, result.stdout)
            args = json.loads(capture.read_text())
            self.assertEqual(args[:2], ["run", "list"])
            self.assertIn("--repo", args)
            self.assertEqual(args[args.index("--repo") + 1], "owner/repo")
            self.assertEqual(args[args.index("--workflow") + 1], "ci.yml")
            self.assertEqual(args[args.index("--branch") + 1], "develop")
            self.assertEqual(args[args.index("--event") + 1], "push")
            self.assertEqual(args[args.index("--commit") + 1], COMMIT)
            self.assertEqual(args[args.index("--limit") + 1], "1")
            fields = args[args.index("--json") + 1].split(",")
            self.assertEqual(
                set(fields),
                {"headSha", "headBranch", "event", "status", "conclusion", "url"},
            )
            for forbidden in ("rerun", "dispatch", "cancel", "delete", "create", "view"):
                self.assertNotIn(forbidden, args)

    def test_fails_on_missing_running_failed_wrong_sha_and_malformed(self):
        base = {
            "headSha": COMMIT,
            "headBranch": "develop",
            "event": "push",
            "status": "completed",
            "conclusion": "success",
            "url": URL,
        }
        cases = {
            "missing": ({"response": []}, "no push CI run"),
            "running": ({"response": [{**base, "status": "in_progress", "conclusion": ""}]}, "not completed"),
            "running-null-conclusion": ({"response": [{**base, "status": "queued", "conclusion": None}]}, "not completed"),
            "failed": ({"response": [{**base, "conclusion": "failure"}]}, "did not succeed"),
            "wrong-sha": ({"response": [{**base, "headSha": OTHER}]}, "expected " + COMMIT),
            "wrong-branch": ({"response": [{**base, "headBranch": "feature"}]}, "expected develop"),
            "wrong-event": ({"response": [{**base, "event": "pull_request"}]}, "expected push"),
            "missing-field": ({"response": [{k: v for k, v in base.items() if k != "url"}]}, "missing 'url'"),
            "malformed-json": ({"response": "not json"}, "invalid JSON"),
            "api-error": ({"exit_code": 1, "stderr": "HTTP 500"}, "HTTP 500"),
        }
        for name, (setup, expected) in cases.items():
            with self.subTest(case=name), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                env, _ = self.fake_gh(root, **setup)
                result = self.run_cli(env)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(expected, result.stderr)
                if name in ("running", "running-null-conclusion", "failed", "wrong-sha", "wrong-branch", "wrong-event"):
                    self.assertIn(URL, result.stderr)

    def test_fails_before_gh_on_invalid_repository_or_non_full_sha(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            env, capture = self.fake_gh(root, response=[])
            for repository, commit in (
                ("owner", COMMIT),
                ("owner/repo/extra", COMMIT),
                ("owner/repo", COMMIT[:12]),
                ("owner/repo", COMMIT + "\n"),
                ("owner/repo", "g" * 40),
            ):
                with self.subTest(repository=repository, commit=commit):
                    result = self.run_cli(env, repository=repository, commit=commit)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertFalse(capture.exists())


if __name__ == "__main__":
    unittest.main()
