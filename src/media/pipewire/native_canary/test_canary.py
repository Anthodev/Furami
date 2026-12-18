"""Offline regression tests: never start an audio command from these tests."""

import array
import math
import runpy
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

CANARY = Path(__file__).resolve().parents[1] / "native_canary.py"
evidence = runpy.run_path(str(CANARY))["evidence"]


class MarkerTests(unittest.TestCase):
    def test_short_old_marker_at_switch_is_not_averaged_away(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "switch.raw"
            samples = array.array("h", [0] * 88200)
            # One 5 ms fragment on the right, straddling a 100 ms boundary.
            for n in range(4300, 4520):
                samples[2 * n + 1] = round(1120 * math.sin(math.tau * 1103 * n / 44100))
            path.write_bytes(samples.tobytes())
            with self.assertRaises(AssertionError):
                evidence(path, 44100, 0, 44100, ((1, 1103, 0, 160),))


class ProbeTests(unittest.TestCase):
    def test_only_exact_probe_reply_is_accepted(self):
        probe = runpy.run_path(str(CANARY))["check_probe"]
        with tempfile.TemporaryDirectory() as directory:
            helper = Path(directory) / "helper"
            with self.assertRaises(FileNotFoundError):
                probe(helper)
            reply = "furami-pw-native 1 pipewire-0.3 1.6.12 probe-only"
            for body in (
                "exit 1",
                "exit 0",
                f"echo '{reply}'; exit 1",
                f"echo '{reply}'; echo extra",
                f"echo '{reply.replace('native 1', 'native 2')}'",
                f"echo '{reply.replace('1.6.12', '0.3.75')}'",
            ):
                with self.subTest(body=body):
                    helper.write_text("#!/bin/sh\n" + body)
                    helper.chmod(0o700)
                    with self.assertRaises(RuntimeError):
                        probe(helper)
            helper.write_text("#!/bin/sh\nexec sleep 5")
            with self.assertRaises(subprocess.TimeoutExpired):
                probe(helper)
            helper.write_text(f"""#!/bin/sh
[ "$#" = 1 ] && [ "$1" = --probe ] && echo '{reply}'
""")
            probe(helper)


class IsolationTests(unittest.TestCase):
    def test_inside_rejects_before_subprocess_even_with_optimization(self):
        # The old guard under -O would call Popen. Fail with an unmistakable
        # sentinel instead of ever launching the real command on the host.
        stub = """
import runpy, subprocess, sys
def sentinel(*args, **kwargs):
    raise SystemExit("ERROR: reached subprocess sentinel")
subprocess.Popen = sentinel
sys.argv = [sys.argv[1], "--inside"]
runpy.run_path(sys.argv[0], run_name="__main__")
"""
        # Plausible private environment variables are not proof of isolation.
        env = {
            "PATH": "/usr/bin",
            "PIPEWIRE_RUNTIME_DIR": "/canary/runtime",
            "PIPEWIRE_REMOTE": "furami-native-canary",
            "DBUS_SESSION_BUS_ADDRESS": "unix:path=/canary/runtime/dbus-not-a-socket",
            "DBUS_SYSTEM_BUS_ADDRESS": "unix:path=/canary/runtime/no-system-bus",
        }
        for args, extra in (([], {}), (["-O"], {}), ([], {"PYTHONOPTIMIZE": "1"})):
            with self.subTest(args=args, extra=extra):
                with tempfile.TemporaryDirectory() as cwd:
                    result = subprocess.run(
                        [sys.executable, "-B", *args, "-c", stub, str(CANARY)],
                        check=False,
                        env=env | extra,
                        cwd=cwd,
                        capture_output=True,
                        text=True,
                        timeout=5,
                    )
                self.assertEqual(result.returncode, 1)
                self.assertNotIn("reached subprocess sentinel", result.stderr)
                self.assertIn("private canary sandbox required", result.stderr)


class EvidenceTests(unittest.TestCase):
    def test_40ms_gaps_fail_while_continuous_tone_passes(self):
        rate = 48000
        thresholds = ((0, 997, 2900, 6100), (1, 1103, 2900, 6100))
        length = rate
        block = rate // 10
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "witness.raw"
            signal = array.array(
                "h",
                (
                    round(5200 * math.sin(math.tau * tone * i / rate))
                    for i in range(length)
                    for tone in (997, 1103)
                ),
            )
            path.write_bytes(signal.tobytes())
            evidence(path, rate, 0, length, thresholds)

            # 40 ms of silence in every 100 ms. Repeat with a gap crossing the
            # 100 ms window boundary: none of the old tone peaks fall < 2900.
            for start_ms in (30, 80):
                with self.subTest(start_ms=start_ms):
                    cut = array.array("h", signal)
                    zeros = array.array("h", [0]) * (2 * rate * 40 // 1000)
                    for start in range(start_ms * rate // 1000, length, block):
                        samples = min(len(zeros), 2 * (length - start))
                        cut[2 * start : 2 * start + samples] = zeros[:samples]
                    path.write_bytes(cut.tobytes())
                    with self.assertRaisesRegex(AssertionError, "20 ms tone floor"):
                        evidence(path, rate, 0, length, thresholds)


if __name__ == "__main__":
    unittest.main()
