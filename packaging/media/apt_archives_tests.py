import hashlib
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


HELPER = Path(__file__).with_name("apt-archives.sh").resolve()
SNAPSHOT = "20260920T000000Z"
ARCHIVES = "/var/cache/apt/archives"
SNAPSHOT_ROOT = f"https://snapshot.ubuntu.com/ubuntu/{SNAPSHOT}"
FILES = {"a_1%3a2_amd64.deb": "AAAA", "b_2+3~4_all.deb": "BBBB"}


def digest(text):
    return hashlib.sha256(text.encode()).hexdigest()


class AptArchivesTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.log = self.root / "calls"
        self.archives = self.root / "archives"
        self.archives.mkdir()
        self.cache = self.root / "cache"
        self.cache.mkdir()
        self.plan = self.root / "plan"
        self.lines = [
            f"'{SNAPSHOT_ROOT}/pool/main/{name[0]}/{name[0]}/"
            f"{name.replace('1%3a', '').replace('+', '%2b').replace('~', '%7e')}' "
            f"{name} {len(data)} SHA256:{digest(data)}"
            for name, data in reversed(FILES.items())
        ]
        self.write_plan(*self.lines)
        self.receipt = digest("".join(
            f"{digest(data)}  {ARCHIVES}/{name}\n" for name, data in sorted(FILES.items())
        ))
        self.command("apt-get", r'''
            [[ "${@: -3:1}" == -- && "${@: -2:1}" == a && "${@: -1}" == b ]] || exit 99
            for arg in "$@"; do
                case "$arg" in
                    --print-uris) print_plan=yes ;;
                    Dir::Cache::archives=*) archive=${arg#*=} ;;
                esac
            done
            [[ "$archive" != "$live" ]] || exit 99
            if [[ ${print_plan:-} ]]; then
                printf 'plan\n' >> "$calls"
                cat "$plan"
            else
                printf 'canonical\n' >> "$calls"
                if [[ ${expect_mirror_b:-} ]]; then
                    [[ ! -e "$archive/a_1%3a2_amd64.deb" && -f "$archive/b_2+3~4_all.deb" ]] || exit 99
                fi
                if [[ ${mirror_inode:-} ]]; then
                    printf XXXX > "$mirror_inode"
                fi
                [[ -f "$archive/a_1%3a2_amd64.deb" ]] ||
                    printf '%s' "${canonical_a:-AAAA}" > "$archive/a_1%3a2_amd64.deb"
                [[ -f "$archive/b_2+3~4_all.deb" ]] || printf BBBB > "$archive/b_2+3~4_all.deb"
            fi
        ''')
        self.mirror = self.command("apt-helper", r'''
            while [[ "$1" == -o ]]; do shift 2; done
            [[ "$1" == download-file ]] || exit 99
            case "$2" in
                https://mirrors.edge.kernel.org/ubuntu/pool/main/a/a/a_2_amd64.deb) pkg=a ;;
                https://mirrors.edge.kernel.org/ubuntu/pool/main/b/b/b_2%2b3%7e4_all.deb) pkg=b ;;
                *) exit 99 ;;
            esac
            printf 'mirror %s\n' "$pkg" >> "$calls"
            case "$pkg:${mirror_mode:-}" in
                a:missing|a:hardlink) printf AA > "$3"; exit 100 ;;
                b:hardlink) ln -- "$mirror_inode" "$3" ;;
                a:wrong) printf XXXX > "$3" ;;
                a:short) printf A > "$3" ;;
                a:failed_full) printf XXXX > "$3"; exit 100 ;;
                a:*) printf AAAA > "$3" ;;
                b:*) printf BBBB > "$3" ;;
            esac
        ''')

    def command(self, name, script):
        path = self.root / name
        path.write_text("#!/usr/bin/env bash\nset -euo pipefail\n" + script)
        path.chmod(0o700)
        return path

    def write_plan(self, *lines):
        self.plan.write_text("\n".join(lines) + "\n")

    def download(self, **overrides):
        self.log.write_text("")
        return subprocess.run(
            ["bash", "-euo", "pipefail", "-c", 'source "$1"; _furami_apt_download "$2" "$3" "$4" mkdir a b',
             "bash", str(HELPER), str(self.archives), str(self.cache), str(self.mirror)],
            env={**os.environ, "PATH": f"{self.root}:{os.environ['PATH']}", "plan": str(self.plan),
                 "live": str(self.archives), "calls": str(self.log), "APT_SNAPSHOT": SNAPSHOT,
                 "APT_DEBS_SHA256": self.receipt, **overrides},
            cwd=self.root, capture_output=True, text=True, timeout=5,
        )

    def assert_archives(self):
        self.assertEqual({entry.name: entry.read_text() for entry in self.archives.iterdir()}, FILES)

    def assert_empty(self):
        self.assertEqual(list(self.archives.iterdir()), [])
        self.assertEqual(list(self.cache.iterdir()), [])

    def test_transport_failure_fills_only_missing_archives(self):
        result = self.download(mirror_mode="missing", expect_mirror_b="yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertCountEqual(self.log.read_text().splitlines(), ["plan", "mirror a", "mirror b", "canonical"])
        self.assert_archives()
        self.assertEqual({entry.name: entry.read_text() for entry in self.cache.iterdir()},
                         {f"{digest(data)}.deb": data for data in FILES.values()})

    def test_mirror_inode_is_not_reused_for_verified_archives(self):
        mirror_inode = self.root / "mirror-inode"
        mirror_inode.write_text("BBBB")
        result = self.download(mirror_mode="hardlink", mirror_inode=str(mirror_inode))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(mirror_inode.read_text(), "XXXX")
        self.assert_archives()

    def test_provider_direct_package_receipt_rejects_substituted_arguments(self):
        receipt = self.root / "apt-direct-packages.txt"
        trusted = subprocess.check_output(
            ["bash", "-euc", 'source "$1"; furami_apt_packages', "bash", str(HELPER)],
        )
        check = ["bash", "-euc", 'source "$1"; furami_apt_check_package_receipt "$2"',
                 "bash", str(HELPER), str(receipt)]
        receipt.write_bytes(trusted)
        self.assertEqual(subprocess.run(check, capture_output=True).returncode, 0)
        first, rest = trusted.split(b"\n", 1)
        for substituted in (b"-oAPT::Update::Pre-Invoke::=false\n", b"unrelated-package\n"):
            with self.subTest(substituted=substituted):
                receipt.write_bytes(substituted + rest)
                result = subprocess.run(check, capture_output=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(b"receipt differs", result.stderr)
        receipt.write_bytes(first + b"\n" + rest.rstrip(b"\n"))
        self.assertNotEqual(subprocess.run(check, capture_output=True).returncode, 0)

    def test_bad_snapshot_fill_does_not_publish_verified_subset(self):
        result = self.download(mirror_mode="missing", expect_mirror_b="yes", canonical_a="XXXX")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("receipt", result.stderr)
        self.assert_empty()

    def test_warm_cache_is_verified_and_avoids_download(self):
        for data in FILES.values():
            (self.cache / f"{digest(data)}.deb").write_text(data)
        result = self.download()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.log.read_text(), "plan\n")
        self.assert_archives()

    def test_corrupt_mirror_is_not_retried_through_snapshot(self):
        for mode in ("wrong", "short", "failed_full"):
            with self.subTest(mode=mode):
                result = self.download(mirror_mode=mode)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("mirror", result.stderr)
                self.assertNotIn("canonical", self.log.read_text())
                self.assert_empty()

    def test_untrusted_cache_rejects_symlinks_and_wrong_bytes(self):
        entry = self.cache / f"{digest('AAAA')}.deb"
        external = self.root / "external"
        external.write_text("AAAA")
        entry.symlink_to(external)
        try:
            result = self.download()
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("cache", result.stderr)
            self.assertEqual(self.log.read_text(), "plan\n")
            self.assertEqual(external.read_text(), "AAAA")
        finally:
            entry.unlink()
        self.assert_empty()
        entry.write_text("XXXX")
        try:
            result = self.download()
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("cache", result.stderr)
            self.assertEqual(self.log.read_text(), "plan\n")
        finally:
            entry.unlink()
        self.assert_empty()

    def test_plan_must_be_safe_unique_and_match_pin_before_downloading(self):
        a, b = self.lines
        for lines in (
            (a, b.replace("a_2_amd64.deb", "../a_2_amd64.deb")),
            (a, b.replace("a_2_amd64.deb", "%2ea_2_amd64.deb")),
            (a, b.replace("a_1%3a2_amd64.deb", "/tmp/a.deb")),
            (a, b.replace(SNAPSHOT_ROOT, SNAPSHOT_ROOT + "evil")),
            (a, b.replace("SHA256:", "MD5Sum:")),
            (a, b + " $(touch PWNED)"),
            (a, b.replace("SHA256:", "SHA\x00256:")),
            (a,),
        ):
            with self.subTest(lines=lines):
                self.write_plan(*lines)
                result = self.download()
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(self.log.read_text(), "plan\n")
                self.assert_empty()
                self.assertFalse((self.root / "PWNED").exists())

    def test_duplicate_archive_plan_is_rejected_even_with_matching_receipt(self):
        a, b = self.lines
        self.write_plan(a, a, b)
        repeated = sorted(FILES.items()) + [("b_2+3~4_all.deb", "BBBB")]
        self.receipt = digest("".join(
            f"{digest(data)}  {ARCHIVES}/{name}\n" for name, data in repeated
        ))
        result = self.download()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.log.read_text(), "plan\n")
        self.assert_empty()

    def test_without_cache_uses_native_transport_and_verifies_receipt(self):
        self.cache.rmdir()
        result = self.download(canonical_a="XXXX")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.log.read_text(), "canonical\n")
        self.assertEqual(list(self.archives.iterdir()), [])
        result = self.download()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.log.read_text(), "canonical\n")
        self.assert_archives()


if __name__ == "__main__":
    unittest.main()
