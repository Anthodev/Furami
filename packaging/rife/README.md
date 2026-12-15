# Furami RIFE helper provider

A production RIFE 4.6 helper built from pinned sources without any bundled
model weights. The result is a single `furami-rife-helper` executable: a
resident inference backend speaking the Furami RIFE wire v1 over inherited
file descriptors. The exact packet layout is defined by `helper.cpp` in this
directory and consumed by the FFmpeg filter in
`packaging/media/patches/ffmpeg-furami-framegen.patch`
(`libavfilter/furami_framegen_rife.c`).

## Build

```sh
bash packaging/rife/build.sh /abs/new-output /abs/source-cache [jobs]
```

The output directory must not exist yet; nothing user-visible is overwritten.
The source cache is shared and never modified except to add exactly one
immutable SHA256-named file per unique `sources.lock` entry, so a seeded cache
builds fully offline. Each build compiles pinned individual RIFE source files
(RIFE 4.6, no TTA paths), the `ncnn` b4ba207c18d3103d6df890c0e3a97b469b196b26
and `glslang` 86ff4bca1ddc7e2262f119c16e7228d0efb67610 archives, and emits a
single ELF with ncnn and glslang compiled in (the GNU runtime stays
dynamically linked). Beyond the pinned Furami media/AppImage build closure
(host curl on a cache miss) the build uses only GNU `patch`.

The helper needs the host `libvulkan.so.1` loader, glibc, `libstdc++.so.6`
and `libgcc_s.so.1` at runtime. Furami supplies sealed descriptors for the
exact `flownet.param` and `flownet.bin` files and selects the Vulkan device
by its exact `VkPhysicalDeviceIDProperties.deviceUUID`.

The capture dimensions do not set the resolution of the model inputs.
Inference fits within 1280×720; synthetic frames are scaled back to the
capture size and originals stay at their native size. The transport admits
even dimensions within a 256 MiB budget for five worst-case 4:2:2 frame slots.
This is a memory bound, not a promise of real-time performance for every size.

Before signalling `Ready`, the helper runs one synthetic inference at the
negotiated geometry and multiplier. This uses the startup deadline, not
the live synthesis budget, and no warm-up frames reach the preview.

From the checkout, test this handshake on a Vulkan device using installed
RIFE 4.6 weights:

```sh
python3 packaging/rife/test-warmup.py /abs/furami-rife-helper /abs/model VULKAN_UUID
```

## Model installation and licensing

`sources.lock` is the integrity receipt for the compiled toolchain. Model
files are never part of this recipe and are always user-installed after
explicit opt-in. Each executable install carries license notices from
`sources.lock` (`licenses/`), covering the upstream RIFE, ncnn, glslang, and
Furami components compiled into the helper. Model redistribution rights are a
separate upstream question.
