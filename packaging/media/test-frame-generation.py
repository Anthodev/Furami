#!/usr/bin/env python3
"""Private-provider frame-generation checks and standalone Y4M fixtures.

Actual-provider checks, using the resident RIFE 4.6 helper on a real Vulkan GPU:
  python3 packaging/media/test-frame-generation.py --provider OUT/media \\
      --device <canonical-uuid> --helper /path/to/furami-rife-helper \\
      --model /path/to/rife-v4.6 --output OUT/evidence

Standalone Y4M fixtures for the live qualification route (no GPU or FFmpeg):
  python3 packaging/media/test-frame-generation.py --fixture-dir OUT/fixtures

The provider run checks exact PTS, original bytes, generated slots and
per-frame counters for both modes, including duplicate transport and NTSC.
Missing, unsealed, invalid, and terminated helpers must leave a native stream and report a fault.
This is a small, rate-paced filter contract check, not qualification of 2x/4x
on live capture or at production resolutions. Deadline failure is not a pass.

Optional --pan-occlusion runs diagnostic 2x cases instead, reporting luma
and chroma error against an independently rendered midpoint. --pan-size is
640x360 by default; 1920x1080 is a more expensive 4:2:2 stress input. Neither
the pan diagnostics nor the alias-stress texture are quality qualification.

Optional --geometry-admission checks that the real filter and helper accept
2560x1440 and 3840x2160. It uses static 60 Hz PTS, paced slowly enough to
observe helper readiness, and deliberately does not test synthesis throughput.
"""
from __future__ import annotations

import argparse
from contextlib import ExitStack, suppress
import ctypes
import errno
import fcntl
import hashlib
import json
import math
import os
import re
import selectors
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path

PROOF = 12
CELL = 8
FILTER = "furami_framegen"
STATUSES = {"configured", "waiting", "generating", "unsupported", "overload", "failed"}
TERMINAL = {"unsupported", "overload", "failed"}
METADATA = re.compile(r"furami\.framegen=v1:([a-z]+):([0-9]+):([0-9]+)\s*$")

TEXTURE_ANALYTIC = "analytic"
TEXTURE_ALIAS_STRESS = "alias-stress"
TEXTURES = (TEXTURE_ANALYTIC, TEXTURE_ALIAS_STRESS)
TEXTURE_NOTES = {
    TEXTURE_ANALYTIC:
        "controlled non-repeating analytic moving-object texture",
    TEXTURE_ALIAS_STRESS:
        "diagnostic 8x8 cell texture with a known diagonal alias",
}

CLI_WIDTH, CLI_HEIGHT = 320, 180
CLI_REPEATED_WIDTH = 512
CLI_OBJECT = (64, 48)
CLI_START = (16, 66)
LIVE_WIDTH, LIVE_HEIGHT = 1280, 720
LIVE_OBJECT = (256, 160)
LIVE_START = (96, 280)

NATIVE30_FRAMES = 30
# Give asynchronous device/model initialization time before checking synthesis.
REPEATED60_FRAMES = 108

# Opt-in two-layer pan/occlusion scene. Integer shifts keep the true midpoint
# exactly half a step from each endpoint; the railing is baked into the
# background layer and occluded by the foreground rectangle where they meet.
PAN_SIZES = {"640x360": (640, 360), "1920x1080": (1920, 1080)}
PAN_FRAMES = 20
PAN_BACKGROUND_SHIFT = 8
PAN_FOREGROUND_SHIFT = 16
PAN_FOREGROUND_SIZE = (160, 120)
PAN_FOREGROUND_START_X = 8
PAN_RAILING_WIDTH = 4
PAN_RAILING_START_X = 180
PAN_RAILING_LUMA = (12, 246, 246, 12)
# A saturated railing distinct from both the neutral background and the
# warm foreground, including when a displaced railing leaks into the object.
PAN_RAILING_UV = (184, 92)
PAN_FOREGROUND_UV = (88, 176)
PAN_WORLD_MARGIN = 240
PAN_BACKGROUND_BOX_X = (520, 624)
PAN_INTERIOR_INSET = (24, 12)
PAN_CONTOUR_MARGIN = 4
PAN_EDGE_INSET = 16

# name, rate, chroma, pattern, frames, multiplier, fault
CLI_CASES = (
    ("native30-420", (30, 1), "420", "native30", NATIVE30_FRAMES, 2, None),
    ("ntsc30-422", (30000, 1001), "422", "native30", NATIVE30_FRAMES, 2, None),
    ("unique60-420", (60, 1), "420", "unique60", NATIVE30_FRAMES, 2, None),
    ("repeated60-420", (60, 1), "420", "repeated60", REPEATED60_FRAMES, 2, None),
    ("repeated60-ntsc-422", (60000, 1001), "422", "repeated60", REPEATED60_FRAMES, 2, None),
    ("native30-420-x4", (30, 1), "420", "native30", NATIVE30_FRAMES, 4, None),
    ("ntsc30-422-x4", (30000, 1001), "422", "native30", NATIVE30_FRAMES, 4, None),
    ("unique60-ntsc-420-x4", (60000, 1001), "420", "unique60", NATIVE30_FRAMES, 4, None),
    ("repeated60-420-x4", (60, 1), "420", "repeated60", REPEATED60_FRAMES, 4, None),
    ("repeated60-ntsc-422-x4", (60000, 1001), "422", "repeated60", REPEATED60_FRAMES, 4, None),
    ("helper-missing", (30, 1), "420", "native30", NATIVE30_FRAMES, 2, "missing"),
    ("helper-unsealed", (30, 1), "420", "native30", NATIVE30_FRAMES, 2, "unsealed"),
    ("helper-invalid-elf", (30, 1), "420", "native30", NATIVE30_FRAMES, 2, "invalid-elf"),
    ("helper-terminated", (60, 1), "420", "repeated60", REPEATED60_FRAMES, 2, "terminated"),
)

# file name, rate, pattern, frames
LIVE_FIXTURES = (
    ("native30.y4m", (30, 1), "native30", 60),
    ("native30-ntsc.y4m", (30000, 1001), "native30", 60),
    ("repeated60.y4m", (60, 1), "repeated60", 64),
    ("repeated60-ntsc.y4m", (60000, 1001), "repeated60", 64),
    ("unique60.y4m", (60, 1), "unique60", 60),
    ("unique60-ntsc.y4m", (60000, 1001), "unique60", 60),
)

GPU_TYPES = {1: "integrated", 2: "discrete"}
VK_STRUCTURE_TYPE_APPLICATION_INFO = 0
VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO = 1
VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2 = 1000059001
VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES = 1000071004
VK_API_VERSION_1_1 = (1 << 22) | (1 << 12)


class CheckFailure(Exception):
    """A provider or fixture check failed; the message is the whole verdict."""


# ---------------------------------------------------------------------------
# Y4M writing and parsing
# ---------------------------------------------------------------------------

def plane_shapes(width, height, chroma):
    if chroma == "420":
        return [(width, height), (width // 2, height // 2), (width // 2, height // 2)]
    if chroma == "422":
        return [(width, height), (width // 2, height), (width // 2, height)]
    raise CheckFailure(f"unsupported chroma family {chroma!r}")


def chroma_token(chroma):
    return {"420": "C420jpeg", "422": "C422"}[chroma]


def y4m_header(width, height, rate, chroma):
    return (f"YUV4MPEG2 W{width} H{height} F{rate[0]}:{rate[1]} Ip A1:1 "
            f"{chroma_token(chroma)}\n").encode("ascii")


def y4m_bytes(width, height, rate, chroma, frames):
    chunks = [y4m_header(width, height, rate, chroma)]
    for planes in frames:
        chunks.append(b"FRAME\n")
        chunks.extend(planes)
    return b"".join(chunks)


def parse_y4m(data, expected_shapes):
    newline = data.find(b"\n")
    if newline < 0:
        raise CheckFailure("output is not YUV4MPEG2: missing header")
    try:
        header = data[:newline].decode("ascii")
    except UnicodeDecodeError:
        raise CheckFailure("output YUV4MPEG2 header is not ASCII") from None
    tokens = header.split(" ")
    if tokens[0] != "YUV4MPEG2":
        raise CheckFailure(f"output is not YUV4MPEG2: {header[:40]!r}")
    fields = {}
    for token in tokens[1:]:
        if token and token[0] not in fields:
            fields[token[0]] = token[1:]
    try:
        width = int(fields["W"])
        height = int(fields["H"])
        rate = tuple(int(part) for part in fields["F"].split(":"))
        chroma = fields.get("C", "420jpeg")
    except (KeyError, ValueError):
        raise CheckFailure(f"output YUV4MPEG2 header is incomplete: {header!r}") from None
    if len(rate) != 2 or rate[0] <= 0 or rate[1] <= 0:
        raise CheckFailure(f"output YUV4MPEG2 rate is invalid: {fields.get('F')!r}")
    shapes = plane_shapes(width, height, "422" if chroma.startswith("422") else "420")
    if shapes != expected_shapes:
        raise CheckFailure(
            f"output geometry {width}x{height} {chroma} does not match the input")
    frames = []
    position = newline + 1
    while position < len(data):
        end = data.find(b"\n", position)
        if end < 0:
            raise CheckFailure("truncated output YUV4MPEG2 frame marker")
        marker = data[position:end]
        if not marker.startswith(b"FRAME"):
            raise CheckFailure(f"unexpected output YUV4MPEG2 marker {marker[:16]!r}")
        position = end + 1
        planes = []
        for plane_width, plane_height in shapes:
            size = plane_width * plane_height
            if position + size > len(data):
                raise CheckFailure("truncated output YUV4MPEG2 frame payload")
            planes.append(data[position:position + size])
            position += size
        frames.append(planes)
    return {
        "width": width,
        "height": height,
        "rate": rate,
        "chroma": chroma,
        "shapes": shapes,
        "frames": frames,
    }


# ---------------------------------------------------------------------------
# Deterministic mire with one translating object
# ---------------------------------------------------------------------------

def _object_luma(object_width, object_height, texture):
    """Luminance of the translating patch (local coordinates, rigid).

    ``analytic`` is a non-repeating field. ``alias-stress`` preserves the
    original 8x8 cell patch as a deliberately ambiguous diagnostic input.
    """
    if texture == TEXTURE_ANALYTIC:
        return bytes(
            max(0, min(255, round(
                128 + 34 * math.sin(0.127 * x + 0.082 * y)
                + 27 * math.sin(0.184 * x - 0.053 * y + 0.4)
                + 25 * math.cos(0.067 * x + 0.171 * y)
                + 20 * math.cos(0.203 * x - 0.164 * y))))
            for y in range(object_height) for x in range(object_width))
    if texture != TEXTURE_ALIAS_STRESS:
        raise CheckFailure(f"unknown texture {texture!r}")
    plane = bytearray(object_width * object_height)
    for cell_y in range(object_height // CELL):
        for cell_x in range(object_width // CELL):
            value = 24 + ((cell_x * 73 + cell_y * 151 + 37) % 200)
            for row in range(cell_y * CELL, (cell_y + 1) * CELL):
                offset = row * object_width + cell_x * CELL
                plane[offset:offset + CELL] = bytes([value]) * CELL
    return bytes(plane)


class Mire:
    def __init__(self, width, height, chroma, object_width, object_height,
                 texture=TEXTURE_ANALYTIC):
        self.width = width
        self.height = height
        self.chroma = chroma
        self.object_width = object_width
        self.object_height = object_height
        background = bytearray(width * height)
        for row in range(height):
            base = row * width
            for column in range(width):
                background[base + column] = 40 + ((column * 5 + row * 3) % 56)
        self.background_luma = bytes(background)
        chroma_width = width // 2
        chroma_height = height // 2 if chroma == "420" else height
        self.background_u = bytes([128]) * (chroma_width * chroma_height)
        self.background_v = bytes([128]) * (chroma_width * chroma_height)
        self.object_luma = _object_luma(object_width, object_height, texture)
        object_chroma_width = object_width // 2
        object_chroma_height = object_height // 2 if chroma == "420" else object_height
        self.object_u = bytes([88]) * (object_chroma_width * object_chroma_height)
        self.object_v = bytes([176]) * (object_chroma_width * object_chroma_height)

    def compose(self, x, y):
        """Return the three planes for an object whose top-left is (x, y)."""
        width, height = self.width, self.height
        object_width, object_height = self.object_width, self.object_height
        if x < 0 or y < 0 or x + object_width > width or y + object_height > height:
            raise CheckFailure(f"mire object at ({x}, {y}) leaves the frame")
        if x % 2 or y % 2:
            raise CheckFailure(f"mire object at ({x}, {y}) is not chroma aligned")
        luma = bytearray(self.background_luma)
        for row in range(object_height):
            source = row * object_width
            target = (y + row) * width + x
            luma[target:target + object_width] = \
                self.object_luma[source:source + object_width]
        chroma_width = width // 2
        object_chroma_width = object_width // 2
        u = bytearray(self.background_u)
        v = bytearray(self.background_v)
        chroma_rows = object_height // 2 if self.chroma == "420" else object_height
        chroma_y = y // 2 if self.chroma == "420" else y
        for row in range(chroma_rows):
            source = row * object_chroma_width
            target = (chroma_y + row) * chroma_width + x // 2
            u[target:target + object_chroma_width] = \
                self.object_u[source:source + object_chroma_width]
            v[target:target + object_chroma_width] = \
                self.object_v[source:source + object_chroma_width]
        return [bytes(luma), bytes(u), bytes(v)]


def motion_positions(pattern, frames, width, height, object_size, start):
    object_width, object_height = object_size
    positions = []
    for index in range(frames):
        if pattern == "repeated60":
            if frames % 2:
                raise CheckFailure("repeated60 fixture needs an even frame count")
            moving = index // 2
        else:
            moving = index
        x = start[0] + 8 * moving
        y = start[1]
        if x + object_width > width or y + object_height > height:
            raise CheckFailure(
                f"fixture motion leaves {width}x{height} at frame {index}")
        positions.append((x, y))
    return positions


def render_mire(name, width, height, rate, chroma, pattern, frames, object_size, start,
                texture=TEXTURE_ANALYTIC):
    mire = Mire(width, height, chroma, *object_size, texture=texture)
    positions = motion_positions(pattern, frames, width, height, object_size, start)
    rendered = [mire.compose(x, y) for x, y in positions]
    if pattern == "repeated60":
        for index in range(0, frames, 2):
            if rendered[index] != rendered[index + 1]:
                raise CheckFailure(f"{name}: duplicate pair {index // 2} differs")
            if index + 2 < frames and rendered[index] == rendered[index + 2]:
                raise CheckFailure(f"{name}: distinct originals {index // 2} repeat")
    else:
        for index in range(frames - 1):
            if rendered[index] == rendered[index + 1]:
                raise CheckFailure(f"{name}: consecutive originals {index} repeat")
    return positions, rendered


# ---------------------------------------------------------------------------
# Opt-in two-layer pan/occlusion scene with an independently rendered truth
# midpoint. Both layers translate by integer pixel steps, so the midpoint is
# composed from the continuous scene model rather than from the endpoints.
# ---------------------------------------------------------------------------

def _pan_background_luma(u, v):
    return max(0, min(255, round(
        118 + 30 * math.sin(0.083 * u + 0.029 * v)
        + 24 * math.sin(0.061 * v - 0.051 * u + 0.9)
        + 20 * math.cos(0.097 * u + 0.043 * v + 1.7)
        + 16 * math.sin(0.113 * u - 0.067 * v + 2.4))))


def _pan_foreground_luma(x, y):
    return max(0, min(255, round(
        128 + 40 * math.sin(0.11 * x + 0.07 * y)
        + 30 * math.sin(0.053 * x - 0.13 * y + 1.1)
        + 24 * math.cos(0.17 * x + 0.04 * y + 0.6)
        + 18 * math.sin(0.09 * x + 0.19 * y + 2.0))))


class PanScene:
    """Two panning layers, one occluding the other, plus a thin railing.

    The world-space background plane is built once (with the railing baked in)
    and each frame is a horizontal slice plus a foreground blit, so even the
    1920x1080 case stays cheap per frame.
    """

    def __init__(self, width, height, chroma, frames):
        if chroma not in ("420", "422"):
            raise CheckFailure(f"pan-occlusion refuses chroma {chroma!r}")
        if width % 2 or height % 2:
            raise CheckFailure("pan-occlusion needs even frame dimensions")
        if frames < PROOF + 2:
            raise CheckFailure(
                f"pan-occlusion needs at least {PROOF + 2} originals, got {frames}")
        self.width = width
        self.height = height
        self.chroma = chroma
        self.frames = frames
        self.window_left = -PAN_WORLD_MARGIN
        self.window_width = width + PAN_WORLD_MARGIN
        self.foreground_width, self.foreground_height = PAN_FOREGROUND_SIZE
        self.foreground_y = (height // 4) & ~1
        if self.foreground_y + self.foreground_height > height:
            raise CheckFailure("pan-occlusion foreground leaves the frame")

        luma = bytearray(self.window_width * height)
        for row in range(height):
            base = row * self.window_width
            for column in range(self.window_width):
                luma[base + column] = _pan_background_luma(
                    self.window_left + column, row)
        railing_base = PAN_RAILING_START_X - self.window_left
        for row in range(height):
            base = row * self.window_width + railing_base
            luma[base:base + PAN_RAILING_WIDTH] = bytes(PAN_RAILING_LUMA)
        self.background_luma = bytes(luma)

        self.chroma_width = width // 2
        self.chroma_y_scale = 2 if chroma == "420" else 1
        self.chroma_height = height // self.chroma_y_scale

        foreground_width, foreground_height = PAN_FOREGROUND_SIZE
        self.foreground_luma = bytes(
            _pan_foreground_luma(x, y)
            for y in range(foreground_height) for x in range(foreground_width))
        self.object_chroma_width = foreground_width // 2
        self.object_chroma_height = foreground_height // self.chroma_y_scale

        last_input_x = PAN_FOREGROUND_START_X + PAN_FOREGROUND_SHIFT * (frames - 1)
        last_railing_x = PAN_RAILING_START_X + PAN_BACKGROUND_SHIFT * (frames - 2) \
            + PAN_RAILING_WIDTH + PAN_CONTOUR_MARGIN
        if last_input_x + foreground_width >= PAN_BACKGROUND_BOX_X[0]:
            raise CheckFailure("pan-occlusion foreground reaches the background box")
        if last_railing_x >= PAN_BACKGROUND_BOX_X[0]:
            raise CheckFailure("pan-occlusion railing reaches the background box")
        if self.foreground_y - PAN_EDGE_INSET <= PAN_EDGE_INSET:
            raise CheckFailure("pan-occlusion background box is empty")

    def input_foreground_x(self, index):
        return PAN_FOREGROUND_START_X + PAN_FOREGROUND_SHIFT * index

    def midpoint_foreground_x(self, index):
        return self.input_foreground_x(index) + PAN_FOREGROUND_SHIFT // 2

    def compose(self, background_offset, foreground_x):
        if background_offset % 2 or foreground_x % 2:
            raise CheckFailure(
                f"pan-occlusion offset {background_offset}/{foreground_x} is not "
                f"even or chroma aligned")
        if foreground_x < 0 or foreground_x + self.foreground_width > self.width:
            raise CheckFailure(
                f"pan-occlusion foreground at {foreground_x} leaves the frame")
        start = -background_offset - self.window_left
        luma = bytearray(self.width * self.height)
        for row in range(self.height):
            source = row * self.window_width + start
            target = row * self.width
            luma[target:target + self.width] = \
                self.background_luma[source:source + self.width]
        for row in range(self.foreground_height):
            source = row * self.foreground_width
            target = (self.foreground_y + row) * self.width + foreground_x
            luma[target:target + self.foreground_width] = \
                self.foreground_luma[source:source + self.foreground_width]

        railing_x = (PAN_RAILING_START_X + background_offset) // 2
        railing_width = PAN_RAILING_WIDTH // 2
        object_x = foreground_x // 2
        object_y = self.foreground_y // self.chroma_y_scale
        planes = [bytes(luma)]
        for railing, foreground in zip(PAN_RAILING_UV, PAN_FOREGROUND_UV):
            row = bytearray([128]) * self.chroma_width
            row[railing_x:railing_x + railing_width] = bytes([railing]) * railing_width
            plane = row * self.chroma_height
            fill = bytes([foreground]) * self.object_chroma_width
            for y in range(object_y, object_y + self.object_chroma_height):
                offset = y * self.chroma_width + object_x
                plane[offset:offset + self.object_chroma_width] = fill
            planes.append(bytes(plane))
        return planes

    def render_inputs(self):
        rendered = [self.compose(PAN_BACKGROUND_SHIFT * index,
                                 self.input_foreground_x(index))
                    for index in range(self.frames)]
        for index in range(self.frames - 1):
            if rendered[index] == rendered[index + 1]:
                raise CheckFailure(
                    f"pan-occlusion originals {index} and {index + 1} repeat")
        return rendered

    def truth(self, index):
        """Independently rendered midpoint between originals index and index+1."""
        if index < 0 or index + 1 >= self.frames:
            raise CheckFailure(f"pan-occlusion pair {index} has no midpoint")
        return self.compose(
            PAN_BACKGROUND_SHIFT * index + PAN_BACKGROUND_SHIFT // 2,
            self.midpoint_foreground_x(index))

    def railing_x(self, index):
        return (PAN_RAILING_START_X + PAN_BACKGROUND_SHIFT * index
                + PAN_BACKGROUND_SHIFT // 2)

    def midpoint_regions(self, index):
        """Measured (x0, x1, [(y0, y1), ...]) boxes for one generated midpoint.

        The foreground interior stays clear of the strips that exist in only
        one endpoint, the background box stays clear of both the railing and
        the foreground path, and the contour band surrounds the railing at its
        midpoint position while excluding the occluded rows.
        """
        foreground_x = self.midpoint_foreground_x(index)
        inset_x, inset_y = PAN_INTERIOR_INSET
        foreground_box = (
            foreground_x + inset_x,
            foreground_x + self.foreground_width - inset_x,
            ((self.foreground_y + inset_y,
              self.foreground_y + self.foreground_height - inset_y),))
        background_box = (
            PAN_BACKGROUND_BOX_X[0], PAN_BACKGROUND_BOX_X[1],
            ((PAN_EDGE_INSET, self.foreground_y - PAN_EDGE_INSET),))
        railing = self.railing_x(index)
        top_gap = self.foreground_y - PAN_EDGE_INSET + PAN_CONTOUR_MARGIN
        bottom_gap = self.foreground_y + self.foreground_height \
            + PAN_EDGE_INSET - PAN_CONTOUR_MARGIN
        contour_box = (
            railing - PAN_CONTOUR_MARGIN,
            railing + PAN_RAILING_WIDTH + PAN_CONTOUR_MARGIN,
            ((PAN_EDGE_INSET, top_gap),
             (bottom_gap, self.height - PAN_EDGE_INSET)))
        top = self.foreground_y
        bottom = top + self.foreground_height
        half_shift = PAN_FOREGROUND_SHIFT // 2

        def edge(x):
            return (x - half_shift, x + half_shift, ((top, bottom),))

        boxes = {
            "background": background_box,
            "foreground": foreground_box,
            "contour": contour_box,
            "trailing_edge": edge(foreground_x),
            "leading_edge": edge(foreground_x + self.foreground_width),
            "railing_junction": (
                contour_box[0], contour_box[1],
                ((top - PAN_CONTOUR_MARGIN, top + PAN_CONTOUR_MARGIN),
                 (bottom - PAN_CONTOUR_MARGIN, bottom + PAN_CONTOUR_MARGIN))),
        }
        for name, (x0, x1, bands) in boxes.items():
            if not 0 <= x0 < x1 <= self.width:
                raise CheckFailure(
                    f"pan-occlusion {name} box {x0}-{x1} leaves the frame")
            for y0, y1 in bands:
                if not 0 < y0 < y1 <= self.height:
                    raise CheckFailure(
                        f"pan-occlusion {name} rows {y0}-{y1} leave the frame")
        return boxes


# ---------------------------------------------------------------------------
# Standalone fixtures
# ---------------------------------------------------------------------------

def sha256_file(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def generate_fixtures(directory, texture=TEXTURE_ANALYTIC):
    if directory.exists() and any(directory.iterdir()):
        raise CheckFailure(f"fixture directory must be empty: {directory}")
    directory.mkdir(parents=True, exist_ok=True)
    manifest = {"kind": "standalone-y4m-fixtures", "object_shift_per_original": 8,
                "chroma": "420", "texture": texture,
                "texture_note": TEXTURE_NOTES[texture], "fixtures": []}
    for name, rate, pattern, frames in LIVE_FIXTURES:
        positions, rendered = render_mire(
            name, LIVE_WIDTH, LIVE_HEIGHT, rate, "420", pattern, frames,
            LIVE_OBJECT, LIVE_START, texture)
        data = y4m_bytes(LIVE_WIDTH, LIVE_HEIGHT, rate, "420", rendered)
        path = directory / name
        path.write_bytes(data)
        parsed = parse_y4m(data, plane_shapes(LIVE_WIDTH, LIVE_HEIGHT, "420"))
        if parsed["rate"] != rate or len(parsed["frames"]) != frames:
            raise CheckFailure(f"{name}: writer produced an inconsistent fixture")
        manifest["fixtures"].append({
            "name": name,
            "rate": f"{rate[0]}:{rate[1]}",
            "chroma": "C420jpeg",
            "width": LIVE_WIDTH,
            "height": LIVE_HEIGHT,
            "frames": frames,
            "pattern": pattern,
            "object": {"width": LIVE_OBJECT[0], "height": LIVE_OBJECT[1],
                       "start": list(positions[0]), "end": list(positions[-1])},
            "bytes": len(data),
            "sha256": hashlib.sha256(data).hexdigest(),
        })
    manifest["verdict"] = "PASS"
    (directory / "fixtures.json").write_text(json.dumps(manifest, indent=2) + "\n")
    for entry in manifest["fixtures"]:
        print(f"{entry['name']}: {entry['rate']} {entry['frames']} frames "
              f"{entry['bytes']} bytes {entry['sha256']}")
    print(f"PASS {len(manifest['fixtures'])} standalone Y4M fixtures "
          f"(texture={texture}); receipt: {directory / 'fixtures.json'}")


# ---------------------------------------------------------------------------
# Vulkan adapter proof: the exact UUID must be a non-software GPU before
# FFmpeg is allowed to run.
# ---------------------------------------------------------------------------

class VkApplicationInfo(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_int32),
        ("pNext", ctypes.c_void_p),
        ("pApplicationName", ctypes.c_char_p),
        ("applicationVersion", ctypes.c_uint32),
        ("pEngineName", ctypes.c_char_p),
        ("engineVersion", ctypes.c_uint32),
        ("apiVersion", ctypes.c_uint32),
    ]


class VkInstanceCreateInfo(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_int32),
        ("pNext", ctypes.c_void_p),
        ("flags", ctypes.c_uint32),
        ("pApplicationInfo", ctypes.POINTER(VkApplicationInfo)),
        ("enabledLayerCount", ctypes.c_uint32),
        ("ppEnabledLayerNames", ctypes.c_void_p),
        ("enabledExtensionCount", ctypes.c_uint32),
        ("ppEnabledExtensionNames", ctypes.c_void_p),
    ]


class VkPhysicalDeviceIDProperties(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_int32),
        ("pNext", ctypes.c_void_p),
        ("deviceUUID", ctypes.c_uint8 * 16),
        ("driverUUID", ctypes.c_uint8 * 16),
        ("deviceLUID", ctypes.c_uint8 * 8),
        ("deviceNodeMask", ctypes.c_uint32),
        ("deviceLUIDValid", ctypes.c_uint32),
    ]


class VkPhysicalDeviceProperties(ctypes.Structure):
    # Only the prefix is read. The padding keeps the C structure's real size
    # (824 bytes on 64-bit) inside this allocation.
    _fields_ = [
        ("apiVersion", ctypes.c_uint32),
        ("driverVersion", ctypes.c_uint32),
        ("vendorID", ctypes.c_uint32),
        ("deviceID", ctypes.c_uint32),
        ("deviceType", ctypes.c_uint32),
        ("deviceName", ctypes.c_char * 256),
        ("pipelineCacheUUID", ctypes.c_uint8 * 16),
        ("padding", ctypes.c_uint8 * 1024),
    ]


class VkPhysicalDeviceProperties2(ctypes.Structure):
    _fields_ = [
        ("sType", ctypes.c_int32),
        ("pNext", ctypes.c_void_p),
        ("properties", VkPhysicalDeviceProperties),
    ]


def probe_vulkan_device(canonical_uuid):
    expected = uuid.UUID(canonical_uuid).bytes
    loader = None
    for candidate in ("libvulkan.so.1", "libvulkan.so"):
        try:
            loader = ctypes.CDLL(candidate)
            break
        except OSError:
            continue
    if loader is None:
        raise CheckFailure("no Vulkan loader (libvulkan.so.1) is available")
    try:
        create = loader.vkCreateInstance
        enumerate_devices = loader.vkEnumeratePhysicalDevices
        properties2 = loader.vkGetPhysicalDeviceProperties2
        destroy = loader.vkDestroyInstance
    except AttributeError:
        raise CheckFailure("Vulkan loader lacks create/enumerate entry points") from None
    create.argtypes = [ctypes.POINTER(VkInstanceCreateInfo), ctypes.c_void_p,
                       ctypes.POINTER(ctypes.c_void_p)]
    create.restype = ctypes.c_int32
    enumerate_devices.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_uint32),
                                  ctypes.POINTER(ctypes.c_void_p)]
    enumerate_devices.restype = ctypes.c_int32
    properties2.argtypes = [ctypes.c_void_p, ctypes.POINTER(VkPhysicalDeviceProperties2)]
    properties2.restype = None
    destroy.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
    destroy.restype = None

    application = VkApplicationInfo(
        sType=VK_STRUCTURE_TYPE_APPLICATION_INFO, pNext=None,
        pApplicationName=b"furami-frame-generation-test", applicationVersion=1,
        pEngineName=b"furami", engineVersion=1, apiVersion=VK_API_VERSION_1_1)
    create_info = VkInstanceCreateInfo(
        sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, pNext=None, flags=0,
        pApplicationInfo=ctypes.pointer(application), enabledLayerCount=0,
        ppEnabledLayerNames=None, enabledExtensionCount=0,
        ppEnabledExtensionNames=None)
    instance = ctypes.c_void_p()
    result = create(ctypes.byref(create_info), None, ctypes.byref(instance))
    if result != 0:
        raise CheckFailure(f"vkCreateInstance failed with VkResult {result}")
    try:
        count = ctypes.c_uint32(0)
        result = enumerate_devices(instance, ctypes.byref(count), None)
        if result != 0:
            raise CheckFailure(
                f"vkEnumeratePhysicalDevices failed with VkResult {result}")
        if count.value == 0:
            raise CheckFailure("Vulkan reports no physical device")
        devices = (ctypes.c_void_p * count.value)()
        result = enumerate_devices(instance, ctypes.byref(count), devices)
        if result != 0:
            raise CheckFailure(
                f"vkEnumeratePhysicalDevices failed with VkResult {result}")
        seen = []
        for device in devices[:count.value]:
            identifier = VkPhysicalDeviceIDProperties(
                sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES, pNext=None)
            properties = VkPhysicalDeviceProperties2(
                sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
                pNext=ctypes.cast(ctypes.pointer(identifier), ctypes.c_void_p))
            properties2(device, ctypes.byref(properties))
            info = properties.properties
            device_uuid = bytes(identifier.deviceUUID)
            name = info.deviceName.decode("utf-8", "replace").rstrip("\x00")
            seen.append({
                "uuid": str(uuid.UUID(bytes=device_uuid)),
                "vendor_id": info.vendorID,
                "device_id": info.deviceID,
                "device_type": info.deviceType,
                "name": name,
            })
            if device_uuid != expected:
                continue
            if info.deviceType == 4:
                raise CheckFailure(
                    f"device {canonical_uuid} is a CPU/software adapter ({name})")
            if info.deviceType not in GPU_TYPES:
                raise CheckFailure(
                    f"device {canonical_uuid} is not an integrated or discrete GPU "
                    f"({name}, type {info.deviceType})")
            return {
                "uuid": canonical_uuid,
                "vendor_id": info.vendorID,
                "device_id": info.deviceID,
                "device_type": info.deviceType,
                "device_type_name": GPU_TYPES[info.deviceType],
                "name": name,
            }
        raise CheckFailure(
            f"Vulkan device UUID {canonical_uuid} is not present; enumerated "
            f"{json.dumps(seen)}")
    finally:
        destroy(instance, None)


# ---------------------------------------------------------------------------
# Actual private-provider CLI run
# ---------------------------------------------------------------------------

def provider_prefix(provider):
    for candidate in (provider, provider / "prefix"):
        binary = candidate / "bin/ffmpeg"
        if binary.is_file():
            return candidate, binary
    raise CheckFailure(
        f"provider {provider} lacks bin/ffmpeg (expected {provider}/bin/ffmpeg "
        f"or {provider}/prefix/bin/ffmpeg)")


def run_command(command, environment, timeout, pass_fds=()):
    try:
        result, _ = run_provider_command(command, environment, timeout, pass_fds)
        return result
    except FileNotFoundError:
        raise CheckFailure(f"cannot execute {command[0]}") from None
    except subprocess.TimeoutExpired:
        raise CheckFailure(f"command timed out after {timeout}s: {command[0]}")


def check_provider_filter(ffmpeg, environment):
    result = run_command([str(ffmpeg), "-hide_banner", "-filters"], environment, 10)
    if result.returncode:
        raise CheckFailure(
            f"{ffmpeg} -filters failed: {(result.stderr or result.stdout)[-800:]}")
    if not re.search(rf"^\s*[.A-Z|]+\s+{FILTER}\s", result.stdout, re.MULTILINE):
        raise CheckFailure(f"provider lacks the private {FILTER} filter")


def expected_slots(case, clock):
    """Build the nominal PTS ledger without consulting filter telemetry."""
    num, den = case["rate"]
    frames, multiplier, pattern = case["frames"], case["multiplier"], case["pattern"]
    period = clock * den // num
    native = {i * period: i for i in range(frames)}
    generated = {}
    if pattern != "unique60":
        stride = 2 if pattern == "repeated60" else 1
        for anchor in range(0, frames - stride, stride):
            # Proof can complete on the second endpoint of the first job.
            if anchor + stride < PROOF:
                continue
            for part in range(1, multiplier):
                pts = anchor * period + part * stride * period // multiplier
                generated[pts] = (anchor, stride, part)
    return native, generated


def mean_abs_diff(frame, reference, width, x_frame, x_reference, y, object_width,
                  object_height, margin):
    total = 0
    count = 0
    span = object_width - 2 * margin
    for row in range(margin, object_height - margin):
        frame_row = (y + row) * width + x_frame + margin
        reference_row = (y + row) * width + x_reference + margin
        total += sum(abs(a - b) for a, b in
                     zip(frame[frame_row:frame_row + span],
                         reference[reference_row:reference_row + span]))
        count += span
    return total / count


def motion_metrics(case, output_planes, positions, anchor, originals, part):
    """Report where the translating texture reappears; not a model MAE gate."""
    reference = originals[anchor][0]
    x, y = positions[anchor]
    scores = [mean_abs_diff(output_planes[0], reference, case["width"], x + shift,
                            x, y, *CLI_OBJECT, 4)
              for shift in range(9)]
    expected = 8 * part // case["multiplier"]
    return {"expected_shift": expected, "best_shift": min(range(9), key=scores.__getitem__),
            "mean_error_at_expected": round(scores[expected], 2)}


PAN_METRIC_REGIONS = ("contour", "background", "foreground", "trailing_edge",
                      "leading_edge", "railing_junction")
PAN_CHROMA_REGIONS = ("contour", "trailing_edge", "leading_edge", "railing_junction")


def _region_mean_abs_diff(plane, reference, width, x0, x1, bands):
    span = x1 - x0
    total = 0
    count = 0
    for y0, y1 in bands:
        for row in range(y0, y1):
            base = row * width + x0
            total += sum(abs(a - b) for a, b in
                         zip(plane[base:base + span], reference[base:base + span]))
            count += span
    if count == 0:
        raise CheckFailure("empty pan-occlusion measurement region")
    return total / count


def pan_midpoint_metrics(case, scene, planes, originals, index):
    truth = scene.truth(index)
    if truth == originals[index] or truth == originals[index + 1]:
        raise CheckFailure(
            f"{case['name']}: independently rendered midpoint {index} equals an "
            f"endpoint original")
    references = {"truth": truth[0],
                  "a": originals[index][0],
                  "b": originals[index + 1][0]}
    metrics = {}
    chroma = {}
    for name, (x0, x1, bands) in scene.midpoint_regions(index).items():
        metrics[name] = {
            key: _region_mean_abs_diff(
                planes[0], reference, scene.width, x0, x1, bands)
            for key, reference in references.items()}
        if name in PAN_CHROMA_REGIONS:
            # The contour band includes both endpoint railing positions.
            # Foreground edges and junctions also count color on the wrong side
            # of the midpoint silhouette. Measure on the native chroma grid.
            chroma_bands = tuple((y0 // scene.chroma_y_scale,
                                  y1 // scene.chroma_y_scale) for y0, y1 in bands)
            chroma[name] = {
                channel: _region_mean_abs_diff(
                    planes[p], truth[p], scene.chroma_width,
                    x0 // 2, x1 // 2, chroma_bands)
                for p, channel in enumerate(("u", "v"), start=1)}
    return metrics, chroma


def summarize_pan_metrics(samples):
    luma, chroma = zip(*samples)
    regions = {}
    for name in PAN_METRIC_REGIONS:
        truth = [sample[name]["truth"] for sample in luma]
        regions[name] = {
            "mean_error": round(sum(truth) / len(truth), 2),
            "worst_error": round(max(truth), 2),
            "mean_error_vs_a": round(
                sum(sample[name]["a"] for sample in luma) / len(luma), 2),
            "mean_error_vs_b": round(
                sum(sample[name]["b"] for sample in luma) / len(luma), 2),
        }
    chroma_regions = {}
    for name in PAN_CHROMA_REGIONS:
        chroma_regions[name] = {}
        for channel in ("u", "v"):
            errors = [sample[name][channel] for sample in chroma]
            chroma_regions[name][channel] = {
                "mean_error": round(sum(errors) / len(errors), 2),
                "worst_error": round(max(errors), 2),
            }
    return {"midpoints": len(samples), "regions": regions, "chroma_regions": chroma_regions}


def parse_output_metadata(case, log, frame_count):
    samples = []
    for line in log.splitlines():
        if "furami.framegen=" not in line:
            continue
        found = METADATA.search(line)
        if not found or found[1] not in STATUSES:
            raise CheckFailure(f"{case['name']}: unknown metadata: {line!r}")
        samples.append((found[1], int(found[2]), int(found[3])))
    if len(samples) != frame_count:
        raise CheckFailure(
            f"{case['name']}: {len(samples)} metadata samples for {frame_count} outputs")
    return samples


def parse_showinfo(case, log, frame_count):
    clock = 60000 * (case["multiplier"] // 2)
    time_bases = set(re.findall(r"config in time_base:\s*(\d+/\d+)", log))
    if time_bases != {f"1/{clock}"}:
        raise CheckFailure(f"{case['name']}: expected time base 1/{clock}, "
                           f"got {sorted(time_bases)}")
    pattern = re.compile(r"n:\s*(\d+)\s+pts:\s*(-?\d+|NOPTS)\s+pts_time:")
    timestamps = []
    for found in pattern.finditer(log):
        if int(found[1]) != len(timestamps) or found[2] == "NOPTS":
            raise CheckFailure(f"{case['name']}: invalid showinfo frame: {found[0]}")
        timestamps.append(int(found[2]))
    if len(timestamps) != frame_count:
        raise CheckFailure(
            f"{case['name']}: {len(timestamps)} showinfo timestamps for {frame_count} outputs")
    if any(a >= b for a, b in zip(timestamps, timestamps[1:])):
        raise CheckFailure(f"{case['name']}: output PTS are not strictly increasing")
    return clock, timestamps


def terminate_helper(ffmpeg_pid, helper_stat):
    # The filter may spawn from a worker thread. Signal only its verified
    # child, and use a pidfd so an exited child cannot race PID reuse.
    children = set()
    for task in Path(f"/proc/{ffmpeg_pid}/task").iterdir():
        try:
            children.update(map(int, (task / "children").read_text().split()))
        except FileNotFoundError:
            continue
    for pid in children:
        try:
            fd = os.pidfd_open(pid)
        except ProcessLookupError:
            continue
        try:
            if os.path.samestat(Path(f"/proc/{pid}/exe").stat(), helper_stat):
                signal.pidfd_send_signal(fd, signal.SIGTERM)
                return pid
        except (FileNotFoundError, ProcessLookupError):
            continue
        finally:
            os.close(fd)
    raise CheckFailure("could not find the resident helper child to terminate")


def kill_command_group(pid):
    with suppress(ProcessLookupError):
        os.killpg(pid, signal.SIGKILL)


def run_provider_command(command, environment, timeout, pass_fds, *, terminate_fd=None):
    helper_stat = os.fstat(terminate_fd) if terminate_fd is not None else None
    deadline = time.monotonic() + timeout
    chunks = {"stdout": [], "stderr": []}
    pending = b""
    terminated_pid = None
    with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          env=environment, pass_fds=pass_fds, start_new_session=True) as process:
        try:
            with ExitStack() as stack:
                selector = stack.enter_context(selectors.DefaultSelector())
                pidfd = os.pidfd_open(process.pid)
                stack.callback(os.close, pidfd)
                selector.register(pidfd, selectors.EVENT_READ)
                selector.register(process.stdout, selectors.EVENT_READ, "stdout")
                selector.register(process.stderr, selectors.EVENT_READ, "stderr")
                while selector.get_map():
                    left = deadline - time.monotonic()
                    if left <= 0 or not (events := selector.select(left)):
                        raise subprocess.TimeoutExpired(command[0], timeout)
                    for key, _ in events:
                        if key.fd == pidfd:
                            # Keep the group leader unreaped until after cleanup; its
                            # PID cannot be reused while we might still signal the group.
                            status = os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOWAIT)
                            if status.si_code != os.CLD_EXITED or status.si_status:
                                kill_command_group(process.pid)
                            selector.unregister(key.fileobj)
                            continue
                        chunk = os.read(key.fd, 65536)
                        if not chunk:
                            selector.unregister(key.fileobj)
                            continue
                        chunks[key.data].append(chunk)
                        if key.data == "stderr" and helper_stat is not None and terminated_pid is None:
                            *lines, pending = (pending + chunk).split(b"\n")
                            for line in lines:
                                found = METADATA.search(line.decode("utf-8", "replace"))
                                if found and found[1] == "generating" and int(found[3]) > 0:
                                    terminated_pid = terminate_helper(process.pid, helper_stat)
                                    break
                if helper_stat is not None and terminated_pid is None:
                    kill_command_group(process.pid)
        except BaseException:
            kill_command_group(process.pid)
            raise
    return subprocess.CompletedProcess(
        command, process.returncode,
        b"".join(chunks["stdout"]).decode("utf-8", "replace"),
        b"".join(chunks["stderr"]).decode("utf-8", "replace")), terminated_pid


def verify_outputs(case, frames, clock, timestamps, metadata, originals, positions, pan_scene):
    native, eligible = expected_slots(case, clock)
    native_pts, generated_pts, groups = [], [], {}
    terminal = None
    terminal_frames = 0
    pan_samples, motion_samples = [], []
    fault = case["fault"]
    expected_terminal = None if not fault else ("unsupported" if fault == "unsealed" else "failed")
    previous_synthesized = False
    for pts, planes, (status, counted_native, counted_generated) in zip(
            timestamps, frames, metadata):
        if status in TERMINAL:
            if status != expected_terminal:
                raise CheckFailure(
                    f"{case['name']}: filter reported {status} at PTS {pts}; "
                    "this mode did not complete the cadence check")
            if terminal is None:
                terminal = (status, pts)
            terminal_frames += 1
        elif terminal is not None:
            raise CheckFailure(f"{case['name']}: terminal status cleared at PTS {pts}")

        index = native.get(pts)
        is_original = index is not None and planes == originals[index]
        if is_original:
            native_pts.append(pts)
        else:
            slot = eligible.get(pts)
            if slot is None or terminal is not None or (fault and fault != "terminated"):
                raise CheckFailure(f"{case['name']}: unexpected non-native output at PTS {pts}")
            anchor, stride, part = slot
            if planes == originals[anchor] or planes == originals[anchor + stride]:
                raise CheckFailure(f"{case['name']}: generated PTS {pts} carries an endpoint")
            group = groups.setdefault(anchor, {})
            if any(planes == previous for previous in group.values()):
                raise CheckFailure(f"{case['name']}: repeated synthesized image at PTS {pts}")
            group[part] = planes
            generated_pts.append(pts)
            if pan_scene is not None:
                pan_samples.append(pan_midpoint_metrics(case, pan_scene, planes, originals, anchor))
            else:
                motion_samples.append(motion_metrics(case, planes, positions, anchor, originals, part))

        expected_counts = (len(native_pts), len(generated_pts))
        # The right endpoint can be emitted in the same generation step as
        # its synthesized predecessors, without an intervening input push.
        expected_generation = not is_original or (previous_synthesized and status == "generating")
        if ((counted_native, counted_generated) != expected_counts
                or (status == "generating") != expected_generation):
            raise CheckFailure(
                f"{case['name']}: untruthful metadata at PTS {pts}: "
                f"{(status, counted_native, counted_generated)}, expected counts {expected_counts}")
        previous_synthesized = not is_original

    # Repeated transport permits replacement only at the midpoint's original
    # PTS; in 4x the other two slots must accompany that replacement.
    for anchor, group in groups.items():
        if set(group) != set(range(1, case["multiplier"])):
            raise CheckFailure(f"{case['name']}: incomplete synthesized group after input {anchor}")
    slots_seen = set(timestamps)
    missing = native.keys() - slots_seen
    if missing:
        raise CheckFailure(f"{case['name']}: missing original PTS {sorted(missing)}")
    if fault:
        if terminal is None or terminal_frames < 4:
            raise CheckFailure(f"{case['name']}: expected a terminal state and continued native output")
        if fault == "terminated" and not groups:
            raise CheckFailure(f"{case['name']}: no synthesis before terminating the live helper")
    elif case["pattern"] != "unique60":
        stride = 2 if case["pattern"] == "repeated60" else 1
        if len(groups) < 2:
            raise CheckFailure(f"{case['name']}: fewer than two complete synthesized groups")
        if list(groups) != list(range(min(groups), max(groups) + 1, stride)):
            raise CheckFailure(f"{case['name']}: a moving pair in the synthesis window was skipped")
        # Warm-up is asynchronous. Once synthesis begins, only the bounded
        # active span at EOF may be drained without synthesis.
        if case["frames"] - stride - 1 - max(groups) > 2 * case["multiplier"]:
            raise CheckFailure(f"{case['name']}: synthesis stopped before the EOF drain")

    outcome = {"originals": len(native_pts), "generated": len(generated_pts),
               "time_base": f"1/{clock}", "original_pts": native_pts,
               "generated_pts": generated_pts, "synthesized_groups": len(groups),
               "status_samples": sorted({status for status, _, _ in metadata})}
    if terminal is not None:
        outcome["terminal"] = {"status": terminal[0], "first_pts": terminal[1],
                               "native_outputs": terminal_frames}
    if pan_samples:
        outcome["pan"] = summarize_pan_metrics(pan_samples)
    if motion_samples:
        outcome["motion_by_subslot"] = {
            str(part): [sample for sample in motion_samples
                        if sample["expected_shift"] == 8 * part // case["multiplier"]]
            for part in range(1, case["multiplier"])}
    return outcome


def copy_asset(stack, path, *, executable=False, sealed=True):
    flags = os.MFD_CLOEXEC | os.MFD_ALLOW_SEALING
    # Match the product's explicit exec/noexec choice on Linux 6.3+.
    policy = 0x0010 if executable else 0x0008  # MFD_EXEC / MFD_NOEXEC_SEAL
    try:
        fd = os.memfd_create(path.name, flags | policy)
    except OSError as error:
        if error.errno != errno.EINVAL:
            raise
        fd = os.memfd_create(path.name, flags)
    with os.fdopen(fd, "wb") as target, path.open("rb") as source:
        shutil.copyfileobj(source, target)
        target.flush()
        os.fchmod(fd, 0o500 if executable else 0o400)
        if sealed:
            fcntl.fcntl(fd, fcntl.F_ADD_SEALS,
                        fcntl.F_SEAL_WRITE | fcntl.F_SEAL_GROW |
                        fcntl.F_SEAL_SHRINK | fcntl.F_SEAL_SEAL)
        # Drop the writable open description before executable handoff.
        readonly = os.open(f"/proc/self/fd/{fd}", os.O_RDONLY | os.O_CLOEXEC)
        stack.callback(os.close, readonly)
        return readonly


def run_case(case, ffmpeg, environment, canonical_uuid, helper, model, output):
    width, height = case["width"], case["height"]
    rate = case["rate"]
    positions, pan_scene = None, None
    geometry = case.get("scene") == "geometry-admission"
    if case.get("scene") == "pan-occlusion":
        pan_scene = PanScene(width, height, case["chroma"], case["frames"])
        originals = pan_scene.render_inputs()
    elif not geometry:
        positions, originals = render_mire(
            case["name"], width, height, rate, case["chroma"], case["pattern"],
            case["frames"], CLI_OBJECT, CLI_START, case["texture"])
    terminated_pid = None
    with tempfile.TemporaryDirectory(prefix="furami-framegen-") as private, ExitStack() as assets:
        input_path = Path(private) / "input.y4m"
        output_path = Path(private) / "output.y4m"
        try:
            if case["fault"] == "invalid-elf":
                helper = Path(private) / "invalid-helper"
                helper.write_bytes(b"\x7fELF")
            helper_fd = -1 if case["fault"] == "missing" else copy_asset(
                assets, helper, executable=True, sealed=case["fault"] != "unsealed")
            param_fd = copy_asset(assets, model / "flownet.param")
            model_fd = copy_asset(assets, model / "flownet.bin")
        except OSError as error:
            raise CheckFailure(f"{case['name']}: preparing descriptor assets failed: {error}") from None
        pass_fds = tuple(fd for fd in (helper_fd, param_fd, model_fd) if fd >= 0)
        graph = (
            f"setparams=range=full:colorspace=bt709,{FILTER}=multiplier={case['multiplier']}:"
            f"device={canonical_uuid}:rate_num={rate[0]}:rate_den={rate[1]}:"
            f"helper_fd={helper_fd}:param_fd={param_fd}:model_fd={model_fd},"
            "showinfo,metadata=mode=print")
        if geometry:
            # Sparse static frames keep the high-resolution fixture off the heap.
            shapes = plane_shapes(width, height, case["chroma"])
            extent = sum(w * h for w, h in shapes)
            with input_path.open("wb") as stream:
                stream.write(y4m_header(width, height, rate, case["chroma"]))
                for _ in range(case["frames"]):
                    stream.write(b"FRAME\n")
                    stream.seek(extent, os.SEEK_CUR)
                stream.truncate()
            environment = {**environment, "FURAMI_RIFE_LIVE_TRACE": "1"}
        else:
            input_path.write_bytes(y4m_bytes(width, height, rate, case["chroma"], originals))
        readrate = "1"
        command = [str(ffmpeg), "-hide_banner", "-nostdin", "-nostats", "-loglevel", "info",
                   "-readrate", readrate, "-readrate_initial_burst", "0", "-readrate_catchup", readrate,
                   "-f", "yuv4mpegpipe", "-i", str(input_path), "-vf", graph,
                   "-fps_mode", "passthrough", "-enc_time_base", "filter",
                   "-f", "yuv4mpegpipe", "-y", os.devnull if geometry else str(output_path)]
        if case["fault"] == "terminated":
            try:
                result, terminated_pid = run_provider_command(
                    command, environment, 20, pass_fds, terminate_fd=helper_fd)
            except (OSError, subprocess.TimeoutExpired) as error:
                raise CheckFailure(f"{case['name']}: helper termination check failed: {error}") from None
        else:
            result = run_command(command, environment, 90 if geometry else 20, pass_fds)
        status, log = result.returncode, result.stderr
        if output is not None:
            (output / f"{case['name']}.log").write_text(log)
        if status:
            raise CheckFailure(f"{case['name']}: ffmpeg exited {status}: {log[-1200:]}")
        if geometry:
            finals = [dict(field.split("=", 1) for field in line.split()[1:])
                      for line in log.splitlines()
                      if line.startswith("furami_rife_live_trace ") and " event=final " in line]
            final = finals[-1] if finals else {}
            parse_showinfo(case, log, case["frames"])
            shapes_seen = set(re.findall(r"\bs:(\d+x\d+)\b", log))
            if shapes_seen != {f"{width}x{height}"}:
                raise CheckFailure(
                    f"{case['name']}: expected output shape {width}x{height}, got {sorted(shapes_seen)}")
            samples = parse_output_metadata(case, log, case["frames"])
            if (final.get("ready") != "1" or final.get("submitted") != "0"
                    or final.get("other_failure") != "0" or final.get("late") != "0"
                    or samples != [("waiting", i, 0) for i in range(1, case["frames"] + 1)]):
                raise CheckFailure(f"{case['name']}: no clean static helper admission: {final}")
            return {"originals": case["frames"], "generated": 0, "helper_ready": True,
                    "shape": [width, height],
                    "scope": "static geometry admission only"}
        if case["fault"] == "terminated" and terminated_pid is None:
            raise CheckFailure(f"{case['name']}: no generating sample to trigger helper termination")
        if case["fault"] == "invalid-elf" and "Exec format error" not in log:
            raise CheckFailure(f"{case['name']}: did not report the expected executable-format error")
        if not output_path.is_file():
            raise CheckFailure(f"{case['name']}: provider produced no output stream")
        frames = parse_y4m(output_path.read_bytes(),
                           plane_shapes(width, height, case["chroma"]))["frames"]
    metadata = parse_output_metadata(case, log, len(frames))
    clock, timestamps = parse_showinfo(case, log, len(frames))
    outcome = verify_outputs(case, frames, clock, timestamps, metadata, originals, positions, pan_scene)
    if terminated_pid is not None:
        outcome["terminated_helper_pid"] = terminated_pid
    return outcome


def run_provider(args):
    provider = args.provider.resolve()
    prefix, ffmpeg = provider_prefix(provider)
    helper, model = args.helper.resolve(), args.model.resolve()
    if not helper.is_file() or not os.access(helper, os.X_OK):
        raise CheckFailure(f"--helper is not an executable file: {helper}")
    weights = [model / name for name in ("flownet.param", "flownet.bin")]
    for weight in weights:
        if not weight.is_file():
            raise CheckFailure(f"RIFE 4.6 model file missing: {weight}")
    try:
        parsed_uuid = uuid.UUID(args.device)
    except ValueError:
        raise CheckFailure(f"--device is not a UUID: {args.device!r}") from None
    if parsed_uuid.int == 0:
        raise CheckFailure("--device refuses the nil UUID")
    canonical_uuid = str(parsed_uuid)
    device = probe_vulkan_device(canonical_uuid)

    libraries = [directory for directory in
                 (prefix / "lib", prefix / "lib/x86_64-linux-gnu", prefix / "lib64")
                 if directory.is_dir()]
    environment = os.environ.copy()
    environment.pop("LD_PRELOAD", None)
    environment["LC_ALL"] = "C"
    environment["LD_LIBRARY_PATH"] = ":".join(map(str, libraries))
    check_provider_filter(ffmpeg, environment)
    version = run_command([str(ffmpeg), "-hide_banner", "-version"], environment, 10)
    if version.returncode or not version.stdout:
        raise CheckFailure(f"could not identify provider FFmpeg: {version.stderr[-800:]}")

    output = args.output.resolve() if args.output is not None else None
    if output is not None:
        output.mkdir(parents=True, exist_ok=True)
        if any(output.iterdir()):
            raise CheckFailure(f"--output must be empty: {output}")
    width, height = CLI_WIDTH, CLI_HEIGHT
    definitions = CLI_CASES
    if args.pan_occlusion:
        width, height = PAN_SIZES[args.pan_size or "640x360"]
        definitions = [(f"pan-occlusion-{chroma}", (30, 1), chroma, "native30",
                        PAN_FRAMES, 2, None) for chroma in ("420", "422")]
    if args.geometry_admission:
        width, height = (2560, 1440)
        definitions = [
            ("geometry-1440p-420", (60, 1), "420", "static60", 120, 2, None),
            # 3840x2160 at 4:2:2 (the widest YUYV-like slot) still fits the 256 MiB envelope.
            ("geometry-2160p-422-x4", (60, 1), "422", "static60", 120, 4, None),
        ]
    names = {definition[0] for definition in definitions}
    if args.case and (unknown := set(args.case) - names):
        raise CheckFailure(f"unknown provider cases: {', '.join(sorted(unknown))}")

    receipt = {
        "kind": "actual-private-provider/frame-generation",
        "scope": "rate-paced fixture checks; not live capture or GPU performance qualification",
        "provider": {"prefix": str(prefix), "ffmpeg": str(ffmpeg),
                     "sha256": sha256_file(ffmpeg), "version": version.stdout.splitlines()[0],
                     "private_filters": [FILTER]},
        "engine": "RIFE 4.6",
        "helper": {"path": str(helper), "sha256": sha256_file(helper)},
        "model": {"path": str(model), "sha256": {p.name: sha256_file(p) for p in weights}},
        "device": device,
        "cases": [],
    }
    if args.pan_occlusion:
        receipt["scene"] = "pan-occlusion"
    elif args.geometry_admission:
        receipt["scene"] = "geometry-admission"
    else:
        receipt["texture"] = args.texture
        receipt["texture_note"] = TEXTURE_NOTES[args.texture]
    failed = []
    for name, rate, chroma, pattern, frames, multiplier, fault in definitions:
        if args.case and name not in args.case:
            continue
        case_width = CLI_REPEATED_WIDTH if pattern == "repeated60" else width
        case = {"name": name, "rate": rate, "chroma": chroma, "pattern": pattern,
                "frames": frames, "width": case_width, "height": height,
                "texture": args.texture, "multiplier": multiplier, "fault": fault}
        if args.pan_occlusion:
            case["scene"] = "pan-occlusion"
        case_height = height
        if args.geometry_admission:
            if multiplier == 4:
                case_width, case_height = (3840, 2160)
            case.update(scene="geometry-admission", width=case_width, height=case_height)
        entry = {"name": name, "rate": f"{rate[0]}:{rate[1]}", "chroma": chroma,
                 "input_frames": frames, "dimensions": [case_width, case_height],
                 "multiplier": multiplier, "fault": fault}
        print(f"[{name}] {case_width}x{case_height} {entry['rate']} {chroma} {frames} frames "
              f"at {multiplier}x", flush=True)
        try:
            outcome = run_case(case, ffmpeg, environment, canonical_uuid, helper, model, output)
        except CheckFailure as error:
            failed.append(str(error))
            entry.update(verdict="FAIL", error=str(error))
            print(f"[{name}] FAIL: {error}", file=sys.stderr, flush=True)
        else:
            entry.update(verdict="PASS", **outcome)
            print(f"[{name}] PASS originals={outcome['originals']} generated={outcome['generated']}"
                  + (" helper admitted" if outcome.get("helper_ready") else ""),
                  flush=True)
            if args.pan_occlusion:
                regions = outcome["pan"]["regions"]
                print("  mean luma error vs. true midpoint: " + ", ".join(
                    f"{region}={regions[region]['mean_error']:.2f}"
                    for region in PAN_METRIC_REGIONS), flush=True)
        receipt["cases"].append(entry)
    receipt["verdict"] = "FAIL" if failed else "PASS"
    if output is not None:
        (output / "receipt.json").write_text(json.dumps(receipt, indent=2) + "\n")
    if failed:
        raise CheckFailure(f"{len(failed)} provider cases failed; first: {failed[0]}")
    print(f"PASS {len(receipt['cases'])} provider fixture cases; "
          f"{device['name']} ({canonical_uuid}); not live qualification")


# ---------------------------------------------------------------------------
# Entry point
# ---------------------------------------------------------------------------

def parse_arguments(argv):
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--fixture-dir", type=Path,
                        help="write the standalone Y4M fixtures here (no GPU)")
    parser.add_argument("--provider", type=Path,
                        help="media build output ($OUT/media) or its prefix")
    parser.add_argument("--device", help="canonical Vulkan device UUID")
    parser.add_argument("--helper", type=Path, help="resident RIFE 4.6 helper executable")
    parser.add_argument("--model", type=Path, help="RIFE 4.6 model directory")
    parser.add_argument("--output", type=Path,
                        help="empty evidence directory for the provider receipt")
    parser.add_argument("--case", action="append",
                        help="run only the named provider case (repeatable)")
    parser.add_argument("--texture", choices=TEXTURES, default=TEXTURE_ANALYTIC,
                        help="controlled analytic texture or diagnostic alias-stress texture")
    cases = parser.add_mutually_exclusive_group()
    cases.add_argument("--pan-occlusion", action="store_true",
                       help="run the diagnostic 2x pan cases instead of the default mire")
    cases.add_argument("--geometry-admission", action="store_true",
                       help="check 1440p and 2160p helper startup, without a synthesis deadline gate")
    parser.add_argument("--pan-size", choices=sorted(PAN_SIZES),
                        help="pan frame size (default 640x360)")
    args = parser.parse_args(argv)
    if (args.fixture_dir is None) == (args.provider is None):
        parser.error("choose exactly one of --fixture-dir or --provider")
    if args.fixture_dir is not None:
        if (args.device or args.helper or args.model or args.output or args.case
                or args.pan_occlusion or args.pan_size or args.geometry_admission):
            parser.error("--fixture-dir cannot be combined with provider options")
    else:
        if not (args.device and args.helper and args.model):
            parser.error("--provider requires --device, --helper and --model")
        if args.pan_size is not None and not args.pan_occlusion:
            parser.error("--pan-size requires --pan-occlusion")
        if (args.pan_occlusion or args.geometry_admission) and args.texture != TEXTURE_ANALYTIC:
            parser.error("--texture applies to the mire only")
    return args


def main(argv=None):
    args = parse_arguments(argv)
    try:
        if args.fixture_dir is not None:
            generate_fixtures(args.fixture_dir.resolve(), args.texture)
        else:
            run_provider(args)
    except CheckFailure as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
