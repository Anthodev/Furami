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
                if [[ ${extra_archives:-} ]]; then
                    for i in {0..7}; do printf '%04d' "$i" > "$archive/x${i}_1_all.deb"; done
                fi
            fi
        ''')
        self.mirror = self.command("apt-helper", r'''
            [[ "$1 $2 $3 $4 $5 $6" == "-o Acquire::Retries=0 -o Acquire::https::Timeout=8 -o Acquire::https::AllowRedirect=false" ]] || exit 99
            shift 6
            [[ "$1" == download-file ]] || exit 99
            case "$2" in
                https://mirrors.edge.kernel.org/ubuntu/*) mirror=kernel; mode=${kernel_mode:-} ;;
                https://us.archive.ubuntu.com/ubuntu/*) mirror=us; mode=${us_mode:-} ;;
                *) exit 99 ;;
            esac
            case "${2#*/ubuntu/}" in
                pool/main/a/a/a_2_amd64.deb) pkg=a ;;
                pool/main/b/b/b_2%2b3%7e4_all.deb) pkg=b ;;
                pool/main/x/x/x*_1_all.deb) pkg=${2##*/}; mode=missing ;;
                *) exit 99 ;;
            esac
            printf '%s %s\n' "$mirror" "$pkg" >> "$calls"
            [[ "$pkg" != b || "$mode" == hardlink ]] || mode=
            case "$mode" in
                missing|timed_out|server_error|transport|hardlink)
                    if [[ "$pkg" != b ]]; then
                        case "$mode" in
                            missing|hardlink) detail='404 Not Found' ;;
                            timed_out) detail='Connection timed out' ;;
                            server_error) detail='503 Service Unavailable' ;;
                            transport) detail='Could not resolve' ;;
                        esac
                        printf 'E: Failed to fetch %s  %s [proxy credentials SECRET]\n' "$2" "$detail" >&2
                        printf 'untrusted response line SECRET %.8000d\n' 0
                        printf AA > "$3"
                        exit 100
                    fi
                    ln -- "$mirror_inode" "$3"
                    ;;
                process_timeout) exit 124 ;;
                killed_timeout) exit 137 ;;
                wrong) printf XXXX > "$3" ;;
                short) printf A > "$3" ;;
                failed_full) printf XXXX > "$3"; exit 100 ;;
                unknown_short|unknown_absent)
                    if [[ "$mode" == unknown_short ]]; then printf A > "$3"; fi
                    printf 'E: Failed to fetch %s  Could not write to local file SECRET\n' "$2" >&2
                    exit 100
                    ;;
                failed_hash)
                    printf 'E: Failed to fetch %s  Hash Sum mismatch\n' "$2" >&2
                    printf A > "$3"
                    exit 100
                    ;;
                *) if [[ "$pkg" == a ]]; then printf AAAA > "$3"; else printf BBBB > "$3"; fi ;;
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

    def test_first_mirror_success_bypasses_second_mirror(self):
        result = self.download()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertCountEqual(self.log.read_text().splitlines(), ["plan", "kernel a", "kernel b"])
        self.assertIn("mirrors.edge.kernel.org: 2 verified, 0 unavailable", result.stdout)
        self.assertIn("us.archive.ubuntu.com: 0 verified, 0 unavailable", result.stdout)
        self.assert_archives()

    def test_transport_failure_tries_second_mirror_only_for_missing_packages(self):
        for mode, reason in (("missing", "HTTP 404 (missing)"), ("timed_out", "timed out"),
                             ("process_timeout", "timed out"), ("killed_timeout", "timed out"),
                             ("server_error", "HTTP 5xx"), ("transport", "transport error")):
            with self.subTest(mode=mode):
                result = self.download(kernel_mode=mode)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertCountEqual(self.log.read_text().splitlines(), ["plan", "kernel a", "kernel b", "us a"])
                self.assertEqual(result.stderr, f"APT mirror mirrors.edge.kernel.org: a_1%3a2_amd64.deb: {reason}\n")
                self.assertNotIn("SECRET", result.stdout)
                self.assertIn("us.archive.ubuntu.com: 1 verified, 0 unavailable", result.stdout)
                self.assert_archives()
                for path in (*self.cache.iterdir(), *self.archives.iterdir()):
                    path.unlink()

    def test_both_mirrors_missing_fills_only_missing_archives(self):
        result = self.download(kernel_mode="missing", us_mode="missing", expect_mirror_b="yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertCountEqual(self.log.read_text().splitlines(), ["plan", "kernel a", "kernel b", "us a", "canonical"])
        self.assertIn("mirrors.edge.kernel.org: 1 verified, 1 unavailable", result.stdout)
        self.assertIn("us.archive.ubuntu.com: 0 verified, 1 unavailable", result.stdout)
        self.assertIn("1 mirrored, 1 left for the pinned snapshot", result.stdout)
        self.assert_archives()
        self.assertEqual({entry.name: entry.read_text() for entry in self.cache.iterdir()},
                         {f"{digest(data)}.deb": data for data in FILES.values()})

    def test_missing_batch_does_not_skip_later_packages(self):
        extra = {f"x{i}_1_all.deb": f"{i:04d}" for i in range(8)}
        self.write_plan(
            *(f"'{SNAPSHOT_ROOT}/pool/main/x/x/{name}' {name} 4 SHA256:{digest(data)}"
              for name, data in extra.items()),
            *self.lines,
        )
        expected = FILES | extra
        self.receipt = digest("".join(
            f"{digest(data)}  {ARCHIVES}/{name}\n" for name, data in sorted(expected.items())
        ))
        result = self.download(extra_archives="yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertCountEqual(
            self.log.read_text().splitlines(),
            ["plan", "kernel a", "kernel b", "canonical",
             *(f"{host} {name}" for host in ("kernel", "us") for name in extra)],
        )
        self.assertIn("2 mirrored, 8 left for the pinned snapshot", result.stdout)
        self.assertEqual({entry.name: entry.read_text() for entry in self.archives.iterdir()}, expected)

    def test_mirror_inode_is_not_reused_for_verified_archives(self):
        mirror_inode = self.root / "mirror-inode"
        mirror_inode.write_text("BBBB")
        result = self.download(kernel_mode="hardlink", us_mode="missing", mirror_inode=str(mirror_inode))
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
        result = self.download(kernel_mode="missing", us_mode="missing", expect_mirror_b="yes", canonical_a="XXXX")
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

    def test_corrupt_mirror_is_not_retried(self):
        for mirror in ("kernel", "us"):
            for mode in ("wrong", "short", "failed_full", "failed_hash", "unknown_short", "unknown_absent"):
                with self.subTest(mirror=mirror, mode=mode):
                    settings = {"kernel_mode": "missing", f"{mirror}_mode": mode}
                    result = self.download(**settings)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("download or integrity check failed", result.stderr)
                    self.assertNotIn("SECRET", result.stdout + result.stderr)
                    calls = ["plan", "kernel a", "kernel b"]
                    if mirror == "us":
                        calls.append("us a")
                    self.assertCountEqual(self.log.read_text().splitlines(), calls)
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
