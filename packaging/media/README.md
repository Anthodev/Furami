# Frozen media source build

`stack.lock.json` freezes Ubuntu 24.04 x86_64 by OCI digest and a signed APT snapshot. `build-apt-closure.json` retains the same 408 installed packages and 317 downloaded `.deb` SHA256 hashes. The producer locks the CA bootstrap package, mpv 0.41.0 (client API 2.5.0), libplacebo 7.360.1, its Vulkan-Headers gitlink, and FFmpeg 9.1 with its ordered source patches: the [V4L2 patch](patches/ffmpeg-v4l2-latest.md) and the RIFE frame-generation bridge (`patches/ffmpeg-furami-framegen.patch`). The gitlink supplies Vulkan 1.4 headers absent from Noble. There is no media system-package fallback, nonfree FFmpeg configuration, host-root installation, or submodule network fetch. The producer does not fetch, install or attest a Qt kit or CXX-Qt source.


Use a cache with the current `ffmpeg.tar.xz`; a cache holding an older release under that name is rejected. The catalogue's captured FUR-016 option fixtures and provenance remain build-G records, not evidence from this provider.

`sources.mpv.build_flags` freezes `-Djpeg=disabled`. This drops mpv's optional libjpeg image writer, not FFmpeg's `libavcodec` MJPEG decoder needed for capture. The container records `readelf --dynamic` for `mpv` and `libmpv.so` and fails if either directly needs `libjpeg.so`; the normal decoder, VO, context and filter checks remain mandatory. An earlier compiled candidate had a direct `libjpeg.so.8` dependency and is not the post-freeze deliverable.

On a clean checkout with Python 3, working rootless Podman, network access and enough disk/RAM for the media builds:

```sh
python3 packaging/media/build.py "$HOME/furami-media-run-1"
python3 packaging/media/build-twice.py "$HOME/furami-media-repro"
python3 -m unittest discover -s packaging/media -p build_tests.py
```

Use new output directories. `build.py` verifies each source archive's SHA256 before making it available on a read-only mount. It records `OUTPUT/prefix/`, media build flags, FFmpeg/Meson configuration, exact APT package versions and downloaded `.deb` SHA256, diagnostics, the applied source-patch receipt and a manifest with every delivered file/symlink hash. `build-twice.py` performs two clean container builds with a shared verified download cache, compares prefix files/symlinks and build provenance, and only then writes `reproducibility.json`. A failed build retains `build.log` and partial output but no success manifest.

`OUTPUT/prefix/bin/mpv`, `bin/ffmpeg`, `lib/libmpv.so`, `lib/libplacebo.so`, `lib/libav*.so` and their pkg-config metadata come from that private prefix. The recipe checks exact private FFmpeg/libplacebo versions and prefixes, the mpv client ABI, `gpu-next`/`x11vk` listings, FFmpeg decoder/filter listings, X11 pkg-config prerequisites and dynamic loader paths for libmpv/mpv. The device-listing check accepts input-capable `D`/`DE` rows and exact comma-separated aliases such as `video4linux2,v4l2`, not output-only devices. CLI listings alone do **not** prove live Vulkan rendering, hardware input, mpv-native `format`, lavfi bridge behavior, or legal redistribution. Hardware probe evidence remains local; final AppImage inventory is the separate FUR-005 publication gate.

Production packaging requires fresh provenance for the media-only lock. Preserve historical build-G receipts and the original Qt-capable prefix for the comparison build; they attest a different lock and cannot be reused as media-only receipts. Compare libmpv, FFmpeg and libplacebo file hashes against the pinned reference built with matching inputs, including matching FFmpeg patch bytes. Investigate discrepancies before claiming unchanged media. A single run is not evidence that two cold builds reproduce each other.

The named Ubuntu packages describe the build environment, **not** redistributed AppImage components. The [core license audit](LICENSE-AUDIT.md) separately covers static glslang/SPIRV-Tools archives linked by libplacebo.

## Building the application against this prefix with the pinned toolchain

The application is built separately (see the [AppImage documentation](../appimage/README.md)). Use the toolchain pinned in [`rust-toolchain.toml`](../../rust-toolchain.toml) and the GNU BFD linker for native builds:

```sh
FURAMI_MEDIA_PREFIX=/absolute/path/to/media/prefix \
RUSTC="$(rustup which rustc)" \
RUSTDOC="$(rustup which rustdoc)" \
CARGO_ENCODED_RUSTFLAGS=$'-Clinker-features=-lld\x1f-Clink-arg=-fuse-ld=bfd' \
rustup run "$(rustup show active-toolchain | cut -d' ' -f1)" cargo build --locked
```

Run from the repository root with the pinned toolchain active. Using `rustup` ensures `cargo`, `RUSTC` and `RUSTDOC` come from that toolchain even if the system Rust binaries precede the rustup proxies on `PATH`. `\x1f` separates the two encoded flags. Build both binaries together: `cargo run` alone does not build the sibling `furami-pw-native`. The helper requires a C compiler and the PipeWire 1.x development headers (`libpipewire-0.3-dev` on Ubuntu). The GPUI build needs development files for X11/XCB, fontconfig, FreeType and xkbcommon (including xkbcommon-x11).

## Local RIFE checks

CI runs the Rust RIFE installer tests (`rife_install`) but leaves frame-generation tests and GPU render verification manual. To run the Rust tests locally with the build environment above, use `cargo test --locked --features gpui-tests frame_generation` and `cargo test --locked --features gpui-tests rife_install`. The Python packaging tests use `FURAMI_RUN_RIFE_TESTS=1` for the helper build and publication cases; run `python3 packaging/appimage/manual_rife_asset_test.py` separately for the source archive checks.

For GPU cadence, use [test-frame-generation.py](test-frame-generation.py) with the patched provider, the [standalone helper](../rife/README.md), the pinned RIFE 4.6 weights and the selected Vulkan device UUID. Its synthetic fixtures check timestamps, original pixels and native fallback; they do not measure capture latency or qualify the ShadowCast.

`--geometry-admission` runs a separate high-resolution check (2560×1440 and 3840×2160 static 60 Hz inputs). It proves only that the real filter and resident helper admit those geometries: the frames are static and read slowly, so no synthesis deadline is exercised and no throughput claim follows. The transport still admits even geometries inside the 256 MiB envelope (26,843,545 pixels), never 4:2:2 slots exceeding it.

With `FURAMI_RIFE_LIVE_TRACE=1` in the environment, the filter writes one cumulative counter line per graph to stderr: `furami_rife_live_trace v=1 graph=<start monotonic us> event=periodic|final elapsed_us=<us> ready=<0|1> eligible=<pairs> submitted=<jobs> generated=<outputs> late=<deadline failures> other_failure=<non-deadline faults> cadence_gaps=<missed input intervals>`. It is a diagnostic, not part of the `v1` frame metadata contract and never translated into a product failure.

## Host audio helpers (runtime requirement, audio enabled only)

Native audio uses the version-matched `furami-pw-native` beside `furami`. Only this helper links to the host's `libpipewire-0.3.so.0` (PipeWire 1.x). Both backends require an existing local PipeWire graph with PulseAudio compatibility and session management. Furami does not start a daemon.

**Settings → Audio → Legacy audio (pw-loopback)** selects the previous transport after quitting and relaunching Furami. Only Legacy needs `/usr/bin/pw-loopback` and `/usr/bin/pw-metadata`. There is no automatic fallback.

- Legacy helper environment: the qualified target is PipeWire 1.6.9 with WirePlumber 0.5.18; other combinations are unsupported. A missing or unusable helper is a typed runtime failure reported to the user, never a silent fallback to another audio path and never an automatic install.
- Legacy qualification is a host dependency contract plus the recorded mechanical-gate result (the same helper child and capture route were exercised across EasyEffects/default/quality-mode sink loss and recreation, control, and cleanup). It is not a certification of which library paths the helper resolves at runtime; host installations may differ.
- Without audio enabled, none of these helpers are required or launched.

The AppImage qualification (FUR-005) does not bundle these helpers and does not certify audio, A/V, or release clearance.

Sources: [mpv tag](https://github.com/mpv-player/mpv/tree/v0.41.0), [libplacebo tag](https://github.com/haasn/libplacebo/tree/v7.360.1), [FFmpeg release](https://ffmpeg.org/releases/), [Ubuntu snapshot service](https://ubuntu.com/server/docs/how-to/software/snapshot-service/).
