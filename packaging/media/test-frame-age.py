#!/usr/bin/env python3
"""Check V4L2 clock propagation through the private mpv + FFmpeg stack, CPU-only."""
import argparse
import os
import re
import subprocess
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
FRAMES = 12


def check_run(prefix, root, fmt, clock, trace):
    device = root / "synthetic-video"
    env = {
        "HOME": str(root), "PATH": os.defpath, "LC_ALL": "C",
        "LD_LIBRARY_PATH": str(prefix / "lib"), "LD_PRELOAD": str(root / "fixture.so"),
        "FURAMI_V4L2_FIXTURE_PATH": str(device), "FURAMI_V4L2_SCENARIO": f"clock-{clock}",
    }
    if trace is not None:
        env["FURAMI_RIFE_LIVE_TRACE"] = trace
    # Match the sequential input used by live framegen. No helper is supplied:
    # the filter must still account for every original in passthrough.
    cmd = [str(prefix / "bin/mpv"), "--no-config", "--load-scripts=no", "--vo=null",
           "--hwdec=no", "--audio=no", "--cache=no", "--demuxer-readahead-secs=0",
           "--untimed", "--correct-pts=yes", "--vd-lavc-threads=1", "--framedrop=no",
           f"--frames={FRAMES}", "--demuxer-lavf-format=v4l2",
           f"--demuxer-lavf-o=input_format={fmt},video_size=16x16,framerate=60/1,furami_latest=0",
           "--vf=lavfi=[showinfo,furami_framegen=multiplier=2:rate_num=60:rate_den=1,showinfo]",
           "--no-msg-color", "--msg-level=all=info,ffmpeg=v", f"av://v4l2:{device}"]
    result = subprocess.run(cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                            text=True, timeout=10)
    log = result.stdout
    if result.returncode or "VO: [null] 16x16" not in log:
        raise RuntimeError(log[-1200:])

    # Time bases differ across the filter, so compare media times, not ticks.
    def frames(index):
        return re.findall(rf"Parsed_showinfo_{index}: n:\s*(\d+)\s+pts:\s*-?\d+ pts_time:(\S+)"
                          r".*? checksum:([0-9A-F]+)", log)

    before, after = frames(0), frames(2)
    if len(after) < FRAMES or before[:len(after)] != after:
        raise AssertionError(f"{fmt}: missing original or changed PTS/pixels")
    traces = [line for line in log.splitlines() if "furami_rife_live_trace " in line]
    if trace != "1":
        if traces:
            raise AssertionError("tracing unexpectedly enabled")
    else:
        final, = [dict(re.findall(r"(\w+)=(\S+)", line)) for line in traces if "event=final " in line]
        if int(final["hold_count"]) != len(after) or final["generated"] != "0":
            raise AssertionError(final)
        if clock == "mono":
            # The fixture timestamps the first original three seconds in the past.
            if int(final["capture_count"]) != len(after) or int(final["capture_max_us"]) < 3000000:
                raise AssertionError(final)
        elif final["capture_count"] != "0" or final["capture_p95_ms"] != "-1":
            raise AssertionError(final)
    return after[:FRAMES]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--prefix", type=Path, required=True)
    prefix = parser.parse_args().prefix.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="furami-v4l2-", dir="/tmp") as tmp:
        root = Path(tmp)
        (root / "synthetic-video").touch(mode=0o600)
        subprocess.run(["cc", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror",
                        "-fPIC", "-shared", str(HERE / "v4l2_fixture.c"),
                        "-o", str(root / "fixture.so"), "-ldl", "-pthread"], check=True)
        for fmt in ("nv12", "yuyv422", "mjpeg"):
            reference = check_run(prefix, root, fmt, "mono", None)
            for clock, trace in [("mono", "0"), ("mono", "1"), ("unknown", "1"),
                                 ("copy", "1"), ("future", "1")]:
                if check_run(prefix, root, fmt, clock, trace) != reference:
                    raise AssertionError(f"{fmt} {clock}: tracing changed output")
            print(f"PASS {fmt}: capture clock validation and unchanged native output")


if __name__ == "__main__":
    main()
