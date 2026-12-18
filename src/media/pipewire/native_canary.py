"""Build and run the test-only native PCM transport on an isolated PipeWire graph.

Pass --helper PATH to probe a Cargo build, or omit it to compile the same
probe locally. --owner-test PATH additionally runs the ignored silent and
fixed-pair audible tests from the executable printed by cargo test --lib
--no-run. Both use the real subscribed LoopbackOwner, only in this sandbox.
--dev-owner TEST_BINARY HELPER exercises the production sibling for every
audible scenario, without setting the child protocol flag on the owner.
Requires Linux, bubblewrap/user namespaces,
D-Bus, PipeWire 1.x tools and development files, pipewire-pulse, pactl,
WirePlumber 0.5 with the policy profile, cc, ar and rustc.
Only fixtures use pw-link. The separate audio driver's admission mirrors
run_child with fresh Pulse snapshots, not the production subscription.
pw-cat supplies and records synthetic fixtures only. Bridge audio travels
directly through the two native pw_stream callbacks and the Rust ring.
"""

import array
import json
import math
import os
import re
import shlex
import shutil
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path
from typing import NoReturn

HERE = Path(__file__).resolve().parent
MEDIA = ("furami-canary.capture", "furami-canary.playback")
FIXTURES = ("SIM-source", "SIM-sink", "SIM-feeder", "SIM-player", "SIM-witness")
BASE_LINKS = {
    ("SIM-feeder", "SIM-source"),
    ("SIM-source", "SIM-capture-witness"),
    ("SIM-player", "SIM-sink"),
    ("SIM-sink", "SIM-witness"),
}
INVALID_INDEX = 2**32 - 1

SANDBOX = Path("/canary")
RUNTIME = SANDBOX / "runtime"
REMOTE = "furami-native-canary"
ISOLATED_ENV = {
    "PULSE_SERVER": f"unix:{RUNTIME}/pulse/native",
    "PATH": "/usr/bin",
    "LANG": "C",
    "LC_ALL": "C",
    "HOME": "/canary/home",
    "TMPDIR": "/canary",
    "PIPEWIRE_CONFIG_DIR": "/canary/conf",
    "PIPEWIRE_REMOTE": REMOTE,
    "PIPEWIRE_RUNTIME_DIR": str(RUNTIME),
    "XDG_RUNTIME_DIR": str(RUNTIME),
    "XDG_CONFIG_HOME": "/canary/config",
    "XDG_CONFIG_DIRS": "/canary/conf",
    "XDG_DATA_HOME": "/canary/data",
    "XDG_CACHE_HOME": "/canary/cache",
    "XDG_STATE_HOME": "/canary/state",
    "DBUS_SYSTEM_BUS_ADDRESS": f"unix:path={RUNTIME}/no-system-bus",
}


def require_private_sandbox():
    def refuse(reason) -> NoReturn:
        raise SystemExit(f"private canary sandbox required: {reason}")

    # The internal entry point is not a launcher. Never infer isolation from
    # environment variables alone or make this check dependent on assert.
    if (
        Path.cwd() != SANDBOX
        or Path(__file__).resolve() != SANDBOX / "run.py"
        or not (os.statvfs("/").f_flag & os.ST_RDONLY)
    ):
        refuse("not in the read-only bubblewrap root with /canary as cwd")
    for path in ("/dev/snd", "/run", "/sys", "/home", "/etc"):
        if os.path.lexists(path):
            refuse(f"unexpected path {path}")
    for key, value in ISOLATED_ENV.items():
        if os.environ.get(key) != value:
            refuse(f"unexpected {key}")
    if os.environ.keys() - (ISOLATED_ENV.keys() | {"PWD", "DBUS_SESSION_BUS_ADDRESS"}):
        refuse("unexpected inherited environment")

    address = os.environ.get("DBUS_SESSION_BUS_ADDRESS", "")
    match = re.fullmatch(
        rf"unix:path=({RUNTIME}/dbus-[A-Za-z0-9]+)(?:,guid=[0-9a-fA-F]{{32}})?",
        address,
    )
    if not match:
        refuse("not a single private D-Bus session address")
    session_socket = Path(match.group(1))
    if (
        RUNTIME.resolve() != RUNTIME
        or not RUNTIME.is_dir()
        or RUNTIME.stat().st_uid != os.geteuid()
        or RUNTIME.stat().st_mode & 0o077
        or session_socket.is_symlink()
        or not session_socket.is_socket()
        or set(RUNTIME.iterdir()) != {session_socket}
    ):
        refuse("runtime is not fresh and private")
    if sys.flags.optimize:
        refuse("the fixture's assertions must be enabled")


def evidence(path, rate, begin, end, pair_peak_min):
    raw = array.array("h")
    try:
        with open(path, "rb") as handle:
            handle.seek(4 * begin)
            raw.fromfile(handle, 2 * (end - begin))
    except (OSError, EOFError) as error:
        raise AssertionError(
            f"missing recorded frames in {path} {begin}:{end}"
        ) from error

    def tone_bounds(channel, frequency, window_ms, hop_ms, limits):
        window, hop = (rate * ms // 1000 for ms in (window_ms, hop_ms))
        sine = [math.sin(math.tau * frequency * i / rate) for i in range(window)]
        cosine = [math.cos(math.tau * frequency * i / rate) for i in range(window)]
        amplitudes = []
        for offset in range(0, end - begin - window + 1, hop):
            samples = raw[2 * offset + channel : 2 * (offset + window) : 2]
            real = sum(x * y for x, y in zip(samples, sine, strict=True))
            imaginary = sum(x * y for x, y in zip(samples, cosine, strict=True))
            amplitudes.append(round(2 * math.hypot(real, imaginary) / window))
        bounds = min(amplitudes), max(amplitudes)
        last_end = begin + (len(amplitudes) - 1) * hop + window
        print(
            f"  {path} {rate} Hz lane={channel} tone={frequency} Hz "
            f"frames [{begin},{last_end}) of [{begin},{end}); peak {bounds}, "
            f"{len(amplitudes)} x {window_ms} ms, hop {hop_ms} ms, limits={limits}",
            flush=True,
        )
        return bounds

    assert end - begin >= 8 * (rate // 10), (path, begin, end)
    for channel, frequency, low, high in pair_peak_min:
        bounds = tone_bounds(channel, frequency, 100, 100, (low, high))
        assert low <= bounds[0] <= bounds[1] <= high, (path, frequency, bounds)
        if low == 0:
            # Also check the transition itself, including short stale fragments.
            assert tone_bounds(channel, frequency, 20, 10, (0, high))[1] <= high
        if low > 0:
            # At 10 ms spacing a 40 ms dropout contains a full 20 ms window,
            # even if it straddles the old 100 ms boundaries. The lower floor
            # allows leakage between the two known tones in the mixed witness.
            # This detects short tone loss, not sample-perfect continuity.
            floor = low // 2
            bounds = tone_bounds(channel, frequency, 20, 10, (floor, None))
            assert bounds[0] >= floor, (
                path,
                frequency,
                "20 ms tone floor",
                floor,
                bounds,
            )


def check_probe(helper):
    # Wait before reading: a full pipe stalls a noisy helper until the deadline,
    # rather than buffering arbitrary output. Never probe a server.
    with sp.Popen(
        [helper, "--probe"], stdin=sp.DEVNULL, stdout=sp.PIPE, stderr=sp.DEVNULL
    ) as process:
        try:
            status = process.wait(timeout=2)
        except sp.TimeoutExpired:
            process.kill()
            raise
        assert process.stdout is not None
        os.set_blocking(process.stdout.fileno(), False)
        reply = process.stdout.read(96)
    if (
        status
        or not reply
        or len(reply) >= 96
        or not re.fullmatch(
            rb"furami-pw-native 1 pipewire-0\.3 1\.[0-9]+\.[0-9]+ (?:probe-only|dev-fixed-v1=[0-9]+\.[0-9]+\.[0-9]+)\n", reply
        )
    ):
        raise RuntimeError("missing or incompatible native PipeWire probe")
    return reply


def check_dev_protocol(helper, reply):
    assert not Path("audible-helper").exists()
    assert b" dev-fixed-v1=" in reply
    version = reply.decode().strip().split("=")[1]
    check = f"--check-fixed-v1={version}"
    launch = f"--run-fixed-v1={version}"
    opted = {**os.environ, "FURAMI_DEV_NATIVE_PW": "1"}
    for args, env, status in (
        ([check], opted, 42),
        ([check], os.environ, 1),
        ([check], dict(opted, PIPEWIRE_REMOTE="wrong"), 1),
        ([check], dict(opted, PULSE_SERVER="wrong"), 1),
        (["--check-fixed-v1=wrong"], opted, 1),
        ([launch, "1", "2", "48000", "furami.test"], opted, 1),  # EOF before open
        ([launch, "1", "2", "48000", "furami.test", "extra"], opted, 1),
    ):
        result = sp.run([helper, *args], env=env, stdin=sp.DEVNULL, timeout=2)
        assert result.returncode == status, (args, result.returncode)


def run_inside():
    require_private_sandbox()
    helper = SANDBOX / "furami-pw-native"
    reply = check_probe(helper)
    dev = Path("dev-owner").exists()
    if dev:
        check_dev_protocol(helper, reply)
    runtime, remote = RUNTIME, REMOTE
    processes = {}
    bridge: tuple[str, ...] = ()

    def start(name, *args, **kwargs):
        try:
            with open(name + ".log", "wb") as log:
                process = sp.Popen(
                    args,
                    stdin=kwargs.pop("stdin", sp.DEVNULL),
                    stdout=log,
                    stderr=log,
                    **kwargs,
                )
        except OSError as error:
            raise RuntimeError(f"cannot start private fixture {name}") from error
        processes[name] = process
        return process

    def stop(name):
        process = processes.pop(name)
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=3)
            except sp.TimeoutExpired:
                process.kill()
        process.wait(timeout=3)

    def cli(tool, *args):
        return sp.check_output((tool, "-r", remote, *map(str, args)), timeout=5)

    def dump():
        try:
            with open("pw-dump.log", "ab") as log:
                return json.loads(
                    sp.check_output(("pw-dump", "-r", remote), stderr=log, timeout=5)
                )
        except ValueError as error:
            raise RuntimeError("private pw-dump returned invalid JSON") from error

    def nodes(graph):
        return {
            n["info"]["props"]["node.name"]: n
            for n in graph
            if n["type"] == "PipeWire:Interface:Node"
        }

    def until(get, name):
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline:
            value = get()
            if value:
                return value
            time.sleep(0.03)
        raise AssertionError(f"timed out waiting for {name}")

    def link(out, inp):
        for channel in ("FL", "FR"):
            cli("pw-link", f"{out}_{channel}", f"{inp}_{channel}")

    def links(graph):
        names = {node["id"]: name for name, node in nodes(graph).items()}
        channels = {
            p["id"]: p["info"]["props"].get("audio.channel")
            for p in graph
            if p["type"] == "PipeWire:Interface:Port"
        }
        result = set()
        for obj in graph:
            if obj["type"] != "PipeWire:Interface:Link":
                continue
            info = obj["info"]
            left = channels[info["output-port-id"]]
            right = channels[info["input-port-id"]]
            assert left == right, (left, right)
            result.add(
                (
                    names[info["output-node-id"]],
                    names[info["input-node-id"]],
                    left,
                    info["state"],
                )
            )
        return result

    def active(edges):
        return {(out, inp, ch, "active") for out, inp in edges for ch in ("FL", "FR")}

    def tones(path, rate, pair, peak):
        assert sys.byteorder == "little"
        period = array.array(
            "h",
            (
                round(peak * math.sin(math.tau * tone * n / rate))
                for n in range(rate)
                for tone in pair
            ),
        )
        Path(path).write_bytes(period.tobytes() * 90)

    def fixture(name, mode, rate, path):
        return start(
            name,
            "pw-cat",
            "-R",
            remote,
            mode,
            "-a",
            "--rate",
            str(rate),
            "--channels",
            "2",
            "--channel-map",
            "stereo",
            "--format",
            "s16",
            "--latency",
            "256",
            "--target",
            "0",
            "-P",
            f"{{ node.name = {name} node.autoconnect = false }}",
            path,
        )

    def frames(path):
        return Path(path).stat().st_size // 4

    def observe(phase, expected, identity):
        graph = until(
            lambda: g if links(g := dump()) == active(expected) else None,
            f"{phase} graph links",
        )
        Path(f"{phase}.json").write_text(json.dumps(graph))
        by_name = nodes(graph)
        assert set(by_name) == set(identity) | (
            set(bridge) if phase == "during" else set()
        )
        assert all(
            (by_name[n]["id"], by_name[n]["info"]["props"]["object.serial"]) == i
            for n, i in identity.items()
        ), phase
        settings = next(
            n["metadata"]
            for n in graph
            if n["type"] == "PipeWire:Interface:Metadata"
            and n["props"]["metadata.name"] == "settings"
        )
        values = {row["key"]: row["value"] for row in settings}
        assert values["clock.force-rate"] == 0 and values["clock.force-quantum"] == 0, (
            values
        )
        source, sink = (by_name[n]["info"]["props"] for n in ("SIM-source", "SIM-sink"))
        assert source["node.driver"] is True and sink["node.driver"] is True
        assert source["clock.name"] != sink["clock.name"]
        assert (source["priority.driver"], sink["priority.driver"]) == (2109, 1109)
        # The graph drivers' actual running rates, not just stream PCM formats.
        top = cli("pw-top", "-b", "-n", "3").decode()
        Path(f"{phase}.top").write_text(top)
        for name, rate in (
            ("SIM-source", 48000),
            ("SIM-sink", 44100),
            ("SIM-player", 44100),
        ):
            rows = [
                line.split() for line in top.splitlines() if line.endswith(" " + name)
            ]
            running = [row for row in rows if row[0] == "R" and int(row[3]) > 0]
            assert running and {int(row[3]) for row in running} == {rate}, (name, top)
            if name in ("SIM-source", "SIM-sink"):
                assert all(row[-2] != "=" for row in running), (name, top)
        formats_to_check = [
            ("SIM-feeder", "SIM-source", 48000),
            ("SIM-capture-witness", "SIM-source", 48000),
            ("SIM-player", "SIM-sink", 44100),
            ("SIM-witness", "SIM-sink", 44100),
        ]
        if phase == "during":
            formats_to_check += [
                (bridge[0], "SIM-source", 48000),
                (bridge[1], "SIM-sink", 48000),
            ]
        for name, driver, rate in formats_to_check:
            info = by_name[name]["info"]
            formats = info["params"]["Format"]
            assert len(formats) == 1, (name, formats)
            expected_format = "F32LE" if name in bridge else "S16LE"
            fmt = formats[0]
            assert (fmt["format"], fmt["rate"], fmt["channels"], fmt["position"]) == (
                expected_format,
                rate,
                2,
                ["FL", "FR"],
            ), (name, fmt)
            assert info["props"]["node.driver-id"] == by_name[driver]["id"], (
                name,
                driver,
            )
        print(
            f"{phase}: source=48000 sink=44100 same player=44100; "
            f"{len(expected) * 2} active links; force-rate=force-quantum=0",
            flush=True,
        )

    try:
        start("server", "pipewire", "-c", "server.conf")
        until(lambda: (runtime / remote).is_socket(), "private PipeWire socket")
        start("wp", "wireplumber", "-p", "policy")
        start("pulse", "pipewire-pulse")
        until(lambda: (runtime / "pulse/native").is_socket(), "private Pulse")
        until(
            lambda: any(
                n.get("props", {}).get("metadata.name") == "default" for n in dump()
            ),
            "WirePlumber policy",
        )
        tones("player.raw", 44100, (431, 503), 3200)
        tones("source.raw", 48000, (997, 1103), 5200)
        for name, mode, rate, raw, out, inp in (
            (
                "SIM-player",
                "-p",
                44100,
                "player.raw",
                "SIM-player:output",
                "SIM-sink:playback",
            ),
            (
                "SIM-feeder",
                "-p",
                48000,
                "source.raw",
                "SIM-feeder:output",
                "SIM-source:input",
            ),
            (
                "SIM-witness",
                "-r",
                44100,
                "sink-witness.raw",
                "SIM-sink:monitor",
                "SIM-witness:input",
            ),
            (
                "SIM-capture-witness",
                "-r",
                48000,
                "source-witness.raw",
                "SIM-source:capture",
                "SIM-capture-witness:input",
            ),
        ):
            fixture(name, mode, rate, raw)
            until(lambda name=name: nodes(dump()).get(name), name)
            link(out, inp)
        identity = {
            name: (n["id"], n["info"]["props"]["object.serial"])
            for name, n in nodes(dump()).items()
        }
        assert set(identity) == {
            *FIXTURES,
            "SIM-capture-witness",
            "SIM-default-source",
            "SIM-default-sink",
            "SIM-withdrawn",
            "SIM-B",
        }, identity
        player_pid = processes["SIM-player"].pid
        source_serial = identity["SIM-source"][1]

        # Exercise rejection of a conflicting override, then partial startup
        # cleanup when the explicit remote cannot be reached.
        command = [
            "./native_canary",
            "absent-private-remote",
            str(source_serial),
            "512",
        ]
        for name, env in (
            ("remote-conflict", os.environ),
            (
                "remote-absent",
                {k: v for k, v in os.environ.items() if k != "PIPEWIRE_REMOTE"},
            ),
        ):
            absent = start(name, *command, env=env, stdin=sp.PIPE)
            # Leave stdin open: an accidental fallback would stay connected,
            # time out here, and fail rather than reporting a normal stop.
            assert absent.wait(timeout=3) == 1, Path(name + ".log").read_text()
            assert absent.stdin is not None
            absent.stdin.close()
            stop(name)
        assert set(nodes(dump())) == set(identity)

        positions = {}

        def measure(phase, expected):
            observe(phase, expected, identity)
            time.sleep(0.4)  # discard link and recorder startup, not measured audio
            begin = frames("sink-witness.raw"), frames("source-witness.raw")
            time.sleep(1.25)
            end = frames("sink-witness.raw"), frames("source-witness.raw")
            positions[phase] = begin, end
            assert processes["SIM-player"].pid == player_pid
            assert all(p.poll() is None for p in processes.values()), phase
            evidence(
                "source-witness.raw",
                48000,
                begin[1],
                end[1],
                ((0, 997, 4700, 5700), (1, 1103, 4700, 5700)),
            )
            floor, ceiling = (2900, 6100) if phase == "during" else (0, 160)
            evidence(
                "sink-witness.raw",
                44100,
                begin[0],
                end[0],
                (
                    (0, 431, 2700, 3700),
                    (1, 503, 2700, 3700),
                    (0, 997, floor, ceiling),
                    (1, 1103, floor, ceiling),
                ),
            )

        measure("before", BASE_LINKS)

        def pulse(*args):
            return (
                sp.check_output(["pactl", *map(str, args)], timeout=3).decode().strip()
            )

        def rows(kind):
            return json.loads(pulse("-f", "json", "list", kind))

        def launch(label, serial, quantum=512):
            return start(
                label,
                "./native_canary",
                remote,
                str(serial),
                str(quantum),
                stdin=sp.PIPE,
            )

        def names(child):
            return tuple(
                f"{d}.furami-loopback-{child.pid}" for d in ("input", "output")
            )

        def check_defaults():
            assert pulse("get-default-source") == "SIM-default-source"
            assert pulse("get-default-sink") == "SIM-default-sink"

        class Refused(Exception):
            pass

        def device(kind, name):
            matches = [r for r in rows(kind) if r["name"] == name]
            if len(matches) != 1:
                raise Refused(f"missing or ambiguous {name}")
            row = matches[0]
            props = row["properties"]
            assert props["node.name"] == name
            assert (int(props["object.id"]), int(props["object.serial"])) == identity[
                name
            ]
            if kind == "sources":
                assert props["device.serial"] == "SIM-ShadowCast-001"
                assert props["device.vendor.id"] == "0x32ed"
                assert props["device.product.id"] == "0x3701"
            return row

        # Pulse indices and PipeWire object IDs/serials are distinct namespaces.
        # Pin both before opening, then re-read them at every control boundary.
        source = device("sources", "SIM-source")
        sink = device("sinks", "SIM-sink")

        def observe_pair(
            child, phase, target=INVALID_INDEX, expected=None, mute=None, gain=None
        ):
            current = device("sources", "SIM-source")
            assert child.poll() is None
            assert current["index"] == source["index"]
            assert device("sinks", "SIM-sink")["index"] == sink["index"]
            graph = dump()
            streams = []
            receipt = []
            client = None
            clients = rows("clients")
            for kind, name, media in zip(
                ("source-outputs", "sink-inputs"), names(child), MEDIA, strict=True
            ):
                candidates = []
                for row in rows(kind):
                    p = row["properties"]
                    if (
                        p.get("application.name") == "Furami native canary"
                        or p.get("media.name") == media
                        or p.get("node.name") == name
                    ):
                        candidates.append(row)
                [row] = candidates
                props = row["properties"]
                assert props["application.name"] == "Furami native canary"
                assert props["media.name"] == media and props["node.name"] == name
                assert int(props.get("application.process.id", child.pid)) == child.pid
                [client] = [c for c in clients if c["index"] == int(row["client"])]
                cp = client["properties"]
                assert (
                    int(cp["pipewire.sec.pid"])
                    == int(cp["application.process.id"])
                    == child.pid
                )
                assert int(cp["object.id"]) == int(props["client.id"])
                node = nodes(graph)[name]
                pw = node["info"]["props"]
                assert pw["client.id"] == int(props["client.id"])
                assert pw["object.serial"] == int(props["object.serial"])
                assert node["id"] == int(props["object.id"])
                assert row["index"] != INVALID_INDEX
                assert pw["node.autoconnect"] and pw["node.dont-fallback"]
                assert not pw["state.restore-target"]
                assert (
                    not {
                        "node.group",
                        "node.link-group",
                        "node.sync-group",
                        "node.force-rate",
                        "node.force-quantum",
                    }
                    & pw.keys()
                )
                receipt.append(
                    (
                        row["index"],
                        node["id"],
                        pw["object.serial"],
                        name,
                        client["index"],
                    )
                )
                streams.append(row)
            capture, play = streams
            assert capture["client"] == play["client"]
            Path(f"{phase}.json").write_text(
                json.dumps(
                    {
                        "pid": child.pid,
                        "client": client,
                        "source": current,
                        "capture": capture,
                        "playback": play,
                        "receipt": receipt,
                        "links": sorted(links(graph)),
                    },
                    indent=2,
                )
            )
            if expected is not None:
                assert receipt == expected, "stream revision changed"
            if capture["source"] != source["index"]:
                raise Refused("wrong capture")
            cap_props = capture["properties"]
            assert int(cap_props["target.object"]) == source_serial
            assert (
                cap_props["node.dont-move"]
                == cap_props["node.dont-reconnect"]
                == "true"
            )
            if play["sink"] != target:
                raise Refused("unexpected playback route")
            capture_name, playback_name = names(child)
            edges = BASE_LINKS | {("SIM-source", capture_name)}
            if target == INVALID_INDEX:
                assert play["properties"]["target.object"] == "furami-canary.parked"
            else:
                assert target == sink["index"]
                edges.add((playback_name, "SIM-sink"))
            assert links(graph) == active(edges)
            if mute is not None:
                assert play["mute"] is mute
            if gain is not None:
                assert [v["value"] for v in play["volume"].values()] == [gain, gain]
            assert child.poll() is None
            return receipt

        def parked(label):
            child = launch(label, source_serial)
            capture, _ = names(child)
            until(
                lambda: links(dump()) == active(BASE_LINKS | {("SIM-source", capture)}),
                "WirePlumber capture only",
            )
            receipt = observe_pair(child, label + "-parked")
            index = receipt[1][0]
            pulse("set-sink-input-mute", index, 1)
            observe_pair(child, label + "-muted", expected=receipt, mute=True)
            pulse("set-sink-input-volume", index, 60000)
            observe_pair(
                child, label + "-ready", expected=receipt, mute=True, gain=60000
            )
            return child, receipt

        def route(child, receipt, label):
            capture, playback = names(child)
            edges = BASE_LINKS | {("SIM-source", capture), (playback, "SIM-sink")}
            index = receipt[1][0]
            pulse("move-sink-input", index, sink["index"])
            until(lambda: links(dump()) == active(edges), "WirePlumber playback")
            observe_pair(child, label + "-routed", sink["index"], receipt, True, 60000)
            pulse("set-sink-input-mute", index, 0)
            observe_pair(
                child, label + "-unmuted", sink["index"], receipt, False, 60000
            )
            return edges

        def assert_removed(child):
            until(
                lambda: not set(names(child)) & nodes(dump()).keys(),
                "owned streams removed",
            )
            for kind in ("source-outputs", "sink-inputs"):
                assert not any(
                    r["properties"].get("node.name") in names(child) for r in rows(kind)
                )
            assert not any(
                c["properties"].get("pipewire.sec.pid") == str(child.pid)
                for c in rows("clients")
            )

        def cancel(label, remaining=BASE_LINKS):
            child = processes[label]
            assert child.stdin is not None
            child.stdin.close()
            assert child.wait(timeout=5) == 1
            log = Path(label + ".log").read_text()
            assert "frames_played=0 " in log, log
            del processes[label]
            assert_removed(child)
            graph = dump()
            assert links(graph) == active(remaining)
            for name, revision in identity.items():
                if name == "SIM-source" and remaining != BASE_LINKS:
                    continue
                node = nodes(graph)[name]
                assert (node["id"], node["info"]["props"]["object.serial"]) == revision
            Path(label + "-removed.json").write_text(json.dumps(graph))
            check_defaults()
            print(f"{label}: refused/cancelled, {log.splitlines()[0]}", flush=True)

        def expect_refusal(child, label, reason):
            try:
                observe_pair(child, label)
            except Refused as error:
                assert str(error) == reason, error
            else:
                raise AssertionError(f"{label}: unexpectedly admitted")

        pulse("set-default-source", "SIM-default-source")
        pulse("set-default-sink", "SIM-default-sink")
        check_defaults()
        begin = frames("sink-witness.raw")
        if Path("owner-test").exists():
            owner = start(
                "owner",
                "/canary/owner-test",
                "--ignored",
                "--exact",
                "media::loopback::native_canary::silent_owner",
                "--nocapture",
            )

            def wait_log(message):
                def ready():
                    log = Path("owner.log").read_text()
                    assert owner.poll() is None, log
                    return log if message in log else None

                return until(ready, message)

            log = wait_log("checkpoint initial")
            match = re.search(r"silent owner pid=(\d+)", log)
            assert match
            pid = int(match[1])
            capture = f"input.furami-loopback-{pid}"
            playback = f"output.furami-loopback-{pid}"
            revisions = {}

            def verify(phase, destination, percent, muted):
                edges = BASE_LINKS | {("SIM-source", capture)}
                if destination:
                    edges.add((playback, destination))
                graph = until(
                    lambda: g if links(g := dump()) == active(edges) else None, phase
                )
                Path(f"owner-{phase}.json").write_text(json.dumps(graph))
                for kind, name in (
                    ("source-outputs", capture),
                    ("sink-inputs", playback),
                ):
                    [row] = [
                        r
                        for r in rows(kind)
                        if r["properties"].get("node.name") == name
                    ]
                    props = row["properties"]
                    revision = (
                        row["index"],
                        props["object.serial"],
                        props["object.id"],
                    )
                    assert revisions.setdefault(name, revision) == revision
                    assert int(props.get("application.process.id", pid)) == pid
                    if name == capture:
                        assert row["source"] == source["index"]
                        assert int(props["target.object"]) == source_serial
                    else:
                        index = (
                            device("sinks", destination)["index"]
                            if destination
                            else INVALID_INDEX
                        )
                        assert row["sink"] == index and row["mute"] is muted
                        volumes = [v["value"] for v in row["volume"].values()]
                        assert len(volumes) == 2 and all(
                            abs(v - round(percent * 65536 / 100)) <= 1 for v in volumes
                        )
                check_defaults()
                Path(f"{phase}.ack").touch()

            verify("initial", "SIM-sink", 60, False)
            wait_log("checkpoint volume")
            verify("volume", "SIM-sink", 35, True)
            wait_log("confirmed SIM-withdrawn")
            verify("switched", "SIM-withdrawn", 35, True)
            cli("pw-cli", "destroy", identity.pop("SIM-withdrawn")[0])
            wait_log("checkpoint withdrawn")
            verify("withdrawn", None, 35, True)
            status = owner.wait(timeout=10)
            del processes["owner"]
            log = Path("owner.log").read_text()
            print(log, flush=True)
            assert status == 0 and not Path(f"/proc/{pid}").exists()
            until(lambda: set(nodes(dump())) == set(identity), "owner pair removed")
            assert links(dump()) == active(BASE_LINKS)
            check_defaults()
        wrong = launch("wrong", identity["SIM-default-source"][1])
        wrong_edges = BASE_LINKS | {("SIM-default-source", names(wrong)[0])}
        until(lambda: links(dump()) == active(wrong_edges), "wrong capture fixture")
        expect_refusal(wrong, "wrong", "wrong capture")
        cancel("wrong")

        # Even an externally routed AND unmuted stream cannot emit PCM until
        # the supervisor explicitly grants permission on the private pipe.
        early, receipt = parked("early")
        route(early, receipt, "early")
        expect_refusal(early, "early", "unexpected playback route")
        time.sleep(1)
        cancel("early")
        assert "playback_max=0 " not in Path("early.log").read_text()
        parked("cancel")
        cancel("cancel")
        native, receipt = parked("transport")
        bridge = names(native)
        routed = route(native, receipt, "transport")
        check_defaults()
        evidence(
            "sink-witness.raw",
            44100,
            begin,
            frames("sink-witness.raw"),
            (
                (0, 431, 2700, 3700),
                (1, 503, 2700, 3700),
                (0, 997, 0, 160),
                (1, 1103, 0, 160),
            ),
        )
        observe_pair(native, "authorized", sink["index"], receipt, False, 60000)
        assert native.stdin is not None
        native.stdin.write(b"A")
        native.stdin.flush()
        measure("during", routed)

        native.stdin.close()  # owner stop, not SIGTERM
        assert native.wait(timeout=5) == 0, Path("transport.log").read_text()
        print(Path("transport.log").read_text(), end="")
        del processes["transport"]
        assert_removed(native)
        until(lambda: set(nodes(dump())) == set(identity), "both streams removed")
        measure("after", BASE_LINKS)
        # Verify the original player through both transitions, not only windows
        # selected away from them.
        evidence(
            "sink-witness.raw",
            44100,
            positions["before"][0][0],
            positions["after"][1][0],
            ((0, 431, 2650, 3750), (1, 503, 2650, 3750)),
        )

        # A cap below the actual process block must retire the session, while
        # leaving the fixture and its existing links alone.
        small = launch("oversized", source_serial, 32)

        assert small.wait(timeout=5) != 0
        assert small.stdin is not None
        small.stdin.close()
        oversized = Path("oversized.log").read_text()
        assert "callback exceeds admitted quantum" in oversized
        print(oversized, end="")
        del processes["oversized"]
        assert_removed(small)
        until(lambda: set(nodes(dump())) == set(identity), "failed streams removed")
        observe("retired", BASE_LINKS, identity)

        def remove_source(lost):
            cli("pw-cli", "destroy", identity["SIM-source"][0])
            until(lambda: "SIM-source" not in nodes(dump()), "source removal")
            remaining = {pair for pair in BASE_LINKS if "SIM-source" not in pair}
            expect_refusal(lost, "lost", "missing or ambiguous SIM-source")
            cancel("lost", remaining)

            # The old selector is absent, with another default still available.
            stale = launch("stale", source_serial)
            assert stale.wait(timeout=5) == 1
            cancel("stale", remaining)

        if Path("owner-test").exists():
            monitors = {
                "SIM-B": "b-witness.raw",
                "SIM-default-sink": "fallback.raw",
            }
            edges = BASE_LINKS.copy()
            for name, path in monitors.items():
                witness = name + "-monitor"
                fixture(witness, "-r", 44100, path)
                until(lambda w=witness: nodes(dump()).get(w), witness)
                link(name + ":monitor", witness + ":input")
                edges.add((name, witness))
            until(lambda: links(dump()) == active(edges), "fixed witnesses")
            paths = ["sink-witness.raw", *monitors.values()]
            player_start = frames(paths[0])
            first_b = 0
            fallback_start = frames(paths[2])
            a_marker = (997, 1103)
            # Keep B far from A and an integer number of 20 ms bins
            # from the player. Rate correction shifts the instantaneous pitch.
            b_marker = (181, 203)

            def marker(pair, low=0, high=160):
                return [(i, f, low, high) for i, f in enumerate(pair)]

            def gate(phase):
                def ready():
                    log = Path(label + ".log").read_text()
                    assert fixed.poll() is None, log
                    return log if f"checkpoint {phase}" in log else None

                return until(ready, phase)

            def sample(phase, destination, bounds=(0, 160)):
                log = gate(phase)
                pid = int(re.findall(r"spawn revision=\d+ pid=(\d+)", log)[-1])
                if dev:
                    assert Path(f"/proc/{pid}/exe").samefile(helper)
                capture = f"input.furami-loopback-{pid}"
                playback = f"output.furami-loopback-{pid}"
                expected = edges | {("SIM-source", capture), (playback, destination)}
                graph = until(
                    lambda: g if links(g := dump()) == active(expected) else None, phase
                )
                Path(f"{label}-{phase}.json").write_text(json.dumps(graph))
                for node, peer in [(capture, "SIM-source"), (playback, destination)]:
                    obj = nodes(graph)[node]
                    props = obj["info"]["props"]
                    assert int(props["target.object"]) == identity[peer][1]
                    for prop in (
                        "node.dont-fallback",
                        "node.dont-move",
                        "node.dont-reconnect",
                    ):
                        assert str(props[prop]).lower() == "true", props
                    assert str(props["node.linger"]).lower() == "false"
                    serial = props["object.serial"]
                    ports = {
                        p["info"]["props"]["object.serial"]
                        for p in graph
                        if p["type"] == "PipeWire:Interface:Port"
                        and int(p["info"]["props"]["node.id"]) == obj["id"]
                        and p["info"]["props"]["port.direction"]
                        == ("in" if node == capture else "out")
                    }
                    assert len(ports) == 2
                    assert instances.setdefault(node, (serial, ports)) == (
                        serial,
                        ports,
                    )
                if phase.startswith("before"):
                    assert f"admitted pid={pid}" not in log
                else:
                    assert f"admitted pid={pid}" in log
                if phase == "playing-a":
                    # A different default plus a metadata move must not
                    # override either immutable serial under this WP policy.
                    pulse("set-default-sink", "SIM-B")
                    assert pulse("get-default-sink") == "SIM-B"
                    cli(
                        "pw-metadata",
                        "-n",
                        "default",
                        nodes(graph)[playback]["id"],
                        "target.object",
                        identity["SIM-default-sink"][1],
                        "Spa:Id",
                    )
                    pulse("set-default-sink", "SIM-default-sink")
                if phase == "before-2":
                    assert log.index("reaped pid=") < log.index("spawn revision=2")
                    # Change the source signature *while B is gated*. Even a
                    # pre-admission write into B's ring would carry marker A.
                    stop("SIM-feeder")
                    until(lambda: "SIM-feeder" not in nodes(dump()), "old feeder")
                    tones("second.raw", 48000, b_marker, 5200)
                    fixture("SIM-feeder", "-p", 48000, "second.raw")
                    feeder = until(
                        lambda: nodes(dump()).get("SIM-feeder"), "new feeder"
                    )
                    identity["SIM-feeder"] = (
                        feeder["id"],
                        feeder["info"]["props"]["object.serial"],
                    )
                    link("SIM-feeder:output", "SIM-source:input")
                time.sleep(0.35)
                begin = [frames(p) for p in paths]
                time.sleep(1.05)
                end = [frames(p) for p in paths]
                print(f"{label} {phase} pid={pid} {destination} {bounds}", flush=True)
                evidence(
                    paths[0],
                    44100,
                    begin[0],
                    end[0],
                    marker(a_marker, *bounds)
                    if destination == "SIM-sink"
                    else marker(a_marker) + marker(b_marker),
                )
                evidence(
                    paths[1],
                    44100,
                    begin[1],
                    end[1],
                    marker(b_marker, *bounds)
                    if destination == "SIM-B"
                    else marker(b_marker),
                )
                if phase == "before-2":
                    # B was a null sink until the permit; inspect every
                    # recorded sample, not just projections of the two tones.
                    with open(paths[1], "rb") as raw:
                        raw.seek(4 * first_b)
                        assert not any(raw.read())
                if phase in ("playing-a", "playing-b"):
                    top = cli("pw-top", "-b", "-n", "5").decode()
                    Path(phase + ".top").write_text(top)
                    for n, rate in [
                        ("SIM-source", 48000),
                        ("SIM-sink", 44100),
                        ("SIM-player", 44100),
                        (destination, 44100),
                    ]:
                        assert {
                            int(r.split()[3])
                            for r in top.splitlines()
                            if r.endswith(" " + n)
                            and r.split()[0] == "R"
                            and int(r.split()[3])
                        } == {rate}, top
                check_defaults()
                if label != "fanout_before":
                    Path(f"{phase}.ack").touch()
                return pid

            def start_owner(label, test=None):
                Path("before-1.ack").unlink(missing_ok=True)
                return start(
                    label,
                    "/canary/owner-test",
                    "--ignored",
                    "--exact",
                    f"media::loopback::native_canary::{test or label}",
                    "--nocapture",
                )

            if dev:
                saved = helper.with_suffix(".saved")
                helper.rename(saved)
                try:
                    for case in ("missing", "incompatible"):
                        if case == "incompatible":
                            shutil.copyfile("/usr/bin/true", helper)
                            helper.chmod(0o700)
                        name = f"dev-{case}"
                        refused = start_owner(name, "dev_refused")
                        assert refused.wait(timeout=7) == 0
                        del processes[name]
                        log = Path(name + ".log").read_text()
                        assert "DEV refused without fallback:" in log, log
                        print(log, flush=True)
                finally:
                    saved.replace(helper)

            instances = {}
            attacks = ("fanout_before", "fanout", "unlink", "hide")
            for label in (
                *attacks,
                "audible_cancel",
                "audible_withdraw",
                "audible_owner",
            ):
                Path("external.ack").unlink(missing_ok=True)
                fixed = start_owner(
                    label, "audible_external" if label in attacks else None
                )
                a = sample("before-1", "SIM-sink")
                if label in attacks:
                    playback = f"output.furami-loopback-{a}"
                    if label != "fanout_before":
                        gate("external")
                        time.sleep(0.35)
                        start_a = frames(paths[0])
                        time.sleep(1)
                        evidence(
                            paths[0], 44100, start_a, frames(paths[0]),
                            marker(a_marker, 620, 1350),
                        )
                    graph = nodes(dump())
                    client = graph[playback]["info"]["props"]["client.id"]
                    begin = frames(paths[1])
                    before = time.monotonic()
                    if label == "unlink":
                        cli(
                            "pw-link", "-d", "SIM-source:capture_FL",
                            f"input.furami-loopback-{a}:input_FL",
                        )
                    elif label == "hide":
                        # Withdraw visibility of an unrelated node from this
                        # helper only. The Pulse pair remains unchanged.
                        cli("pw-cli", "permissions", client, identity["SIM-B"][0], "-")
                    else:
                        cli("pw-link", playback + ":output_FL", "SIM-B:playback_FL")
                    if label == "fanout_before":
                        Path("before-1.ack").touch()
                    while time.monotonic() - before < 1.1 and Path(f"/proc/{a}").exists():
                        time.sleep(0.002)
                    elapsed = time.monotonic() - before
                    assert not Path(f"/proc/{a}").exists(), (label, elapsed)
                    Path(label + ".json").write_text(json.dumps(dump()))
                    # Include queued PCM in the residual, then require a full
                    # silent tail on B and no remaining A marker on the mix.
                    time.sleep(0.25)
                    tail = frames(paths[1])
                    start_a = frames(paths[0])
                    time.sleep(1)
                    raw = array.array("h")
                    with open(paths[1], "rb") as handle:
                        handle.seek(4 * begin)
                        raw.fromfile(handle, 2 * (frames(paths[1]) - begin))
                    residual = sum(x != 0 for x in raw)
                    print(
                        f"{label}: reaped within {elapsed:.3f}s, B nonzero samples={residual}",
                        flush=True,
                    )
                    assert elapsed < 0.6
                    assert len(raw) >= 2 * (tail - begin + 35280)
                    assert not any(raw[2 * (tail - begin):])
                    if label != "fanout":
                        assert not residual
                    evidence(paths[0], 44100, start_a, frames(paths[0]), marker(a_marker))
                    Path("external.ack").touch()
                elif label == "audible_withdraw":
                    assert sample("withdraw-a", "SIM-sink", (620, 1350)) == a
                    b = sample("before-3", "SIM-B")
                    assert b != a and not Path(f"/proc/{a}").exists()
                    log = Path(label + ".log").read_text()
                    assert log.index(f"reaped pid={a}") < log.index("spawn revision=3")
                elif label == "audible_cancel":
                    assert sample("cancel-a", "SIM-sink", (620, 1350)) == a
                else:
                    assert sample("playing-a", "SIM-sink", (620, 1350)) == a
                    assert sample("muted-a", "SIM-sink") == a
                    assert sample("quiet-a", "SIM-sink", (350, 840)) == a
                    b = sample("before-2", "SIM-B")
                    assert b != a and not Path(f"/proc/{a}").exists()
                    assert sample("playing-b", "SIM-B", (350, 840)) == b
                    evidence(
                        paths[1], 44100, first_b, frames(paths[1]), marker(a_marker)
                    )
                    old_b = identity.pop("SIM-B")
                    cli("pw-cli", "destroy", old_b[0])
                    gate("lost-b")
                    assert not Path(f"/proc/{b}").exists()
                    edges.remove(("SIM-B", "SIM-B-monitor"))
                    cli(
                        "pw-cli",
                        "create-node",
                        "adapter",
                        "{ factory.name=support.null-audio-sink node.name=SIM-B "
                        "media.class=Audio/Sink object.linger=true priority.session=90 "
                        "audio.position=[ FL FR ] }",
                    )
                    replacement = until(
                        lambda: nodes(dump()).get("SIM-B"), "replacement"
                    )
                    identity["SIM-B"] = (
                        replacement["id"],
                        replacement["info"]["props"]["object.serial"],
                    )
                    assert identity["SIM-B"][1] != old_b[1]
                    Path("lost-b.ack").touch()
                status = fixed.wait(timeout=6)
                del processes[label]
                log = Path(label + ".log").read_text()
                print(log, flush=True)
                assert status == 0 and not Path(f"/proc/{a}").exists()
                until(lambda: links(dump()) == active(edges), "fixed teardown")
                if label in attacks:
                    assert log.count("spawn revision=") == 1
                    assert f"reaped pid={a}" in log and "external outcome: Err(" in log
                    time.sleep(0.35)
                    first_b = frames(paths[1])
            assert len(instances) == 2 * (len(attacks) + 5)
            assert len({s for s, _ in instances.values()}) == len(instances)
            all_ports = set.union(*(ports for _, ports in instances.values()))
            assert len(all_ports) == 2 * len(instances)
            time.sleep(1)
            assert processes["SIM-player"].pid == player_pid
            assert processes["SIM-player"].poll() is None
            evidence(
                paths[0],
                44100,
                player_start,
                frames(paths[0]),
                marker((431, 503), 2650, 3750),
            )
            evidence(
                paths[2],
                44100,
                fallback_start,
                frames(paths[2]),
                marker(a_marker) + marker(b_marker),
            )
            assert frames(paths[2]) - fallback_start >= 0.95 * (
                frames(paths[0]) - player_start
            )
            with open(paths[2], "rb") as raw:
                raw.seek(4 * fallback_start)
                assert not any(raw.read()), "non-silent default"
            for name in monitors:
                stop(name + "-monitor")
            until(lambda: links(dump()) == active(BASE_LINKS), "fixture restored")

            # Same source removal with one admitted and one parked pair.
            lost, _ = parked("lost")
            label = "audible_source_loss"
            fixed = start_owner(label)
            log = gate("before-1")
            pid = int(re.findall(r"spawn revision=1 pid=(\d+)", log)[-1])
            Path("before-1.ack").touch()
            gate("source-loss")
            time.sleep(0.35)
            begin = frames(paths[0])
            time.sleep(1.05)
            evidence(
                paths[0], 44100, begin, frames(paths[0]), marker(b_marker, 620, 1350)
            )
            Path("source-loss.ack").touch()
            remove_source(lost)
            gate("source-retired")
            assert not Path(f"/proc/{pid}").exists()

            # Same device identity, new PipeWire serial and fresh audio epoch.
            cli(
                "pw-cli", "create-node", "adapter",
                "{ factory.name=support.null-audio-sink node.name=SIM-source "
                "media.class=Audio/Source/Virtual object.linger=true "
                "device.serial=SIM-ShadowCast-001 device.vendor.id=0x32ed "
                "device.product.id=0x3701 node.driver=true priority.driver=2109 "
                "node.rate=1/48000 audio.rate=48000 audio.position=[ FL FR ] "
                "clock.name=fixture.source adapter.auto-port-config={ mode=dsp "
                "monitor=true position=preserve } }",
            )
            replacement = until(lambda: nodes(dump()).get("SIM-source"), "new source")
            serial = replacement["info"]["props"]["object.serial"]
            assert serial != source_serial
            identity["SIM-source"] = (replacement["id"], serial)
            until(lambda: any(r["name"] == "SIM-source" for r in rows("sources")), "Pulse source")
            device("sources", "SIM-source")
            link("SIM-feeder:output", "SIM-source:input")
            link("SIM-source:capture", "SIM-capture-witness:input")
            Path("source-retired.ack").touch()
            gate("source-returned")
            time.sleep(0.35)
            begin = frames(paths[0])
            time.sleep(1.05)
            evidence(
                paths[0], 44100, begin, frames(paths[0]), marker(b_marker, 620, 1350)
            )
            Path("source-returned.ack").touch()
            assert fixed.wait(timeout=6) == 0, Path(label + ".log").read_text()
            del processes[label]
            until(lambda: links(dump()) == active(BASE_LINKS), "recovered teardown")
        else:
            lost, _ = parked("lost")
            remove_source(lost)
        print(
            "PASS: private WirePlumber routing, Pulse controls, silent refusal and exact teardown"
        )
    finally:
        for name in reversed(tuple(processes)):
            stop(name)


def build_and_run(helper=None, owner_test=None):
    # Keep artifacts, including audio and logs, in a fresh private directory.
    root = Path(tempfile.mkdtemp(prefix="furami-native-canary.")).resolve()
    print(f"Artifacts: {root}", flush=True)
    for name in ("runtime", "home", "conf", "state", "cache", "data", "config"):
        (root / name).mkdir(mode=0o700)
    for name in ("pipewire-pulse.conf", "server.conf", "client.conf", "dbus.conf"):
        (root / "conf" / name).write_bytes((HERE / "native_canary" / name).read_bytes())
    # The owned helper drops PIPEWIRE_CONFIG_DIR like the host backend.
    (root / "config" / "pipewire").mkdir()
    shutil.copyfile(root / "conf/client.conf", root / "config/pipewire/client.conf")
    (root / "run.py").write_bytes(Path(__file__).read_bytes())

    def pkg(flag):
        return shlex.split(
            sp.check_output(("pkg-config", flag, "libpipewire-0.3 >= 1.0"), text=True)
        )

    libs = pkg("--libs-only-L")
    cc = ["cc", "-std=gnu11", "-Wall", "-Wextra", "-Werror", *pkg("--cflags")]
    sp.run(
        [
            *cc,
            str(HERE / "native_canary" / "test_stream.c"),
            *libs,
            "-lpipewire-0.3",
            "-o",
            str(root / "test_stream"),
        ],
        check=True,
    )
    sp.run([root / "test_stream"], check=True, timeout=5)
    sp.run(
        [
            *cc,
            "-fPIC",
            "-ffunction-sections",
            "-fdata-sections",
            "-c",
            str(HERE / "native_stream.c"),
            "-o",
            str(root / "native_stream.o"),
        ],
        check=True,
    )

    sp.run(
        ["ar", "rcs", str(root / "libfurami_native.a"), str(root / "native_stream.o")],
        check=True,
    )

    def rustc(name, *flags, source=HERE / "native_canary" / "main.rs"):
        sp.run(
            [
                "rustc",
                "--edition=2024",
                "-Dwarnings",
                *flags,
                *libs,
                "-L",
                str(root),
                "-l",
                "static=furami_native",
                "-l",
                "pipewire-0.3",
                str(source),
                "-o",
                str(root / name),
            ],
            check=True,
        )

    if helper is None:
        rustc(
            "furami-pw-native", source=HERE.parents[1] / "bin" / "furami-pw-native.rs"
        )
    else:
        probe = root / "furami-pw-native"
        shutil.copyfile(helper, probe)
        probe.chmod(0o700)

    rustc("unit", "--test")
    sp.run([root / "unit"], check=True, timeout=30)
    rustc("native_canary")
    if owner_test is not None:
        rustc(
            "silent-helper",
            "--cfg",
            "silent_owner",
            source=HERE / "native_canary" / "silent.rs",
        )
        if helper is not None:
            (root / "dev-owner").touch()
        else:
            rustc(
                "audible-helper",
                "--cfg",
                "audible_owner",
                source=HERE / "native_canary" / "audible.rs",
            )
        shutil.copyfile(owner_test, root / "owner-test")
        (root / "owner-test").chmod(0o700)
    # No host XDG directories, D-Bus addresses, /run, /sys, hardware devices
    # or inherited environment. Fail closed if namespaces are unavailable.
    env = [arg for pair in ISOLATED_ENV.items() for arg in ("--setenv", *pair)]
    sp.run(
        [
            "bwrap",
            "--unshare-all",
            "--die-with-parent",
            "--new-session",
            "--clearenv",
            *env,
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--symlink",
            "usr/bin",
            "/bin",
            "--proc",
            "/proc",
            "--remount-ro",
            "/proc",
            "--dir",
            "/dev",
            "--dev-bind",
            "/dev/null",
            "/dev/null",
            "--dev-bind",
            "/dev/urandom",
            "/dev/urandom",
            "--bind",
            root,
            "/canary",
            "--remount-ro",
            "/",
            "--chdir",
            "/canary",
            "dbus-run-session",
            "--config-file=/canary/conf/dbus.conf",
            "--",
            "/usr/bin/python3",
            "-I",
            "/canary/run.py",
            "--inside",
        ],
        check=True,
        timeout=100,
    )


if __name__ == "__main__":
    if sys.argv[1:] == ["--inside"]:
        run_inside()
    elif len(sys.argv) == 3 and sys.argv[1] == "--helper":
        build_and_run(Path(sys.argv[2]))
    elif len(sys.argv) == 3 and sys.argv[1] == "--owner-test":
        build_and_run(owner_test=Path(sys.argv[2]))
    elif len(sys.argv) == 4 and sys.argv[1] == "--dev-owner":
        build_and_run(helper=Path(sys.argv[3]), owner_test=Path(sys.argv[2]))
    elif len(sys.argv) == 1:
        build_and_run()
    else:
        raise SystemExit(
            f"Usage: {sys.argv[0]} [--helper PATH | --owner-test TEST_BINARY | --dev-owner TEST_BINARY HELPER]"
        )
