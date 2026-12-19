#!/usr/bin/env python3
"""Check that the resident helper completes a GPU inference before Ready."""
import argparse
import fcntl
import mmap
import os
import signal
import socket
import struct
from contextlib import ExitStack, suppress
from pathlib import Path
from uuid import UUID

PACKET = struct.Struct("<16I")
MAGIC = 0x31465246


def packet(kind, *fields):
    words = (MAGIC, kind, *fields)
    return PACKET.pack(*words, *(0,) * (16 - len(words)))


def memfd(stack, name, size=0, contents=None):
    fd = os.memfd_create(name, os.MFD_CLOEXEC | os.MFD_ALLOW_SEALING)
    stack.callback(os.close, fd)
    if contents is None:
        os.ftruncate(fd, size)
    else:
        with os.fdopen(os.dup(fd), "wb") as file:
            file.write(contents)
        fcntl.fcntl(fd, fcntl.F_ADD_SEALS,
                    fcntl.F_SEAL_WRITE | fcntl.F_SEAL_GROW |
                    fcntl.F_SEAL_SHRINK | fcntl.F_SEAL_SEAL)
    return fd


def check(helper, model, uuid, multiplier, *, profile=0, reserved=0, expect_bad_request=False):
    width, height = 2560, 1440
    pixels = width * height
    slot = pixels * 3 // 2  # planar 4:2:0
    extent = (1 + multiplier) * slot
    with ExitStack() as stack:
        parent, child = socket.socketpair(type=socket.SOCK_SEQPACKET)
        stack.enter_context(parent)
        stack.enter_context(child)
        parent.settimeout(1.5)
        frames = memfd(stack, "frames", size=extent)
        mapping = stack.enter_context(mmap.mmap(frames, extent))
        param = memfd(stack, "param", contents=(model / "flownet.param").read_bytes())
        weights = memfd(stack, "model", contents=(model / "flownet.bin").read_bytes())
        outputs = slice(2 * slot, extent)
        untouched = b"\xff" * slot
        mapping[outputs] = untouched * (multiplier - 1)
        actions = []
        for target, fd in enumerate((child.fileno(), frames, param, weights), 3):
            source = fcntl.fcntl(fd, fcntl.F_DUPFD_CLOEXEC, 8)
            stack.callback(os.close, source)
            actions.append((os.POSIX_SPAWN_DUP2, source, target))
        pid = os.posix_spawn(helper, [helper], os.environ, file_actions=actions)
        child.close()
        try:
            parent.sendall(packet(1, width, height, 1, multiplier,
                                  *struct.unpack("<4I", uuid.bytes), 2, 1, 0, 0, profile, reserved))
            reply = parent.recv(PACKET.size)
            if expect_bad_request:
                if reply != packet(5, 1):
                    raise RuntimeError(f"expected BadRequest for HELLO words 14/15: {profile}/{reserved}")
                return
            if reply != packet(2):
                raise RuntimeError("helper did not send Ready")
            def check_outputs(stage):
                for offset in range(2 * slot, extent, slot):
                    if mapping[offset:offset + slot] == untouched:
                        raise RuntimeError(f"{multiplier}x: output slot untouched at {stage}")

            check_outputs("Ready")
            mapping[:2 * slot] = (bytes([96]) * pixels + bytes([128]) * (slot - pixels)) * 2
            mapping[outputs] = untouched * (multiplier - 1)
            parent.sendall(packet(3, 1, 0))
            if parent.recv(PACKET.size) != packet(4, 1, 0):
                raise RuntimeError("first real job did not publish its result")
            check_outputs("Result")
        except BaseException:
            with suppress(ProcessLookupError):
                os.kill(pid, signal.SIGKILL)
            raise
        finally:
            parent.close()
            _, status = os.waitpid(pid, 0)
        if os.waitstatus_to_exitcode(status) != 0:
            raise RuntimeError("helper failed to shut down cleanly")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("helper", type=Path)
    parser.add_argument("model", type=Path)
    parser.add_argument("uuid", type=UUID)
    args = parser.parse_args()
    helper = str(args.helper.resolve())
    check(helper, args.model, args.uuid, 2, profile=3, expect_bad_request=True)
    check(helper, args.model, args.uuid, 2, reserved=1, expect_bad_request=True)
    for mode in (2, 4):
        check(helper, args.model, args.uuid, mode)
        print(f"{mode}x: GPU warm-up complete at Ready, first Job processed")
