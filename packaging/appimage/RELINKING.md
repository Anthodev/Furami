# Replacing libraries and rebuilding Furami

Furami-authored source is MIT. The distributed combined executable uses GPL-compatible terms with the selected application, media and runtime terms recorded in `components.json` and original notices in `NOTICE.txt`. `release-ready.json` is the source/license completeness gate, evaluated on the complete internal candidate. A non-ready local smoke artifact is not a cleared release or a complete Corresponding Source offer.

## Releases and local verification

Furami is distributed through tag-driven GitHub releases. A stable tag `vX.Y.Z` becomes a GitHub release marked **Latest**, while a candidate tag `vX.Y.Z-rc.N` (`N >= 1`, no leading zero) becomes a pre-release that is never Latest. Either tag must equal `v` followed by the `Cargo.toml` version of its own commit; the Cargo version has no leading `v`, and the image is named `Furami-v<version>-Linux-x64.AppImage`. Publishing a stable tag requires that commit to carry the stable version in `Cargo.toml` and `Cargo.lock` plus the matching `## [<version>] - <date>` changelog section, and every image — stable or pre-release — still requires `release-ready.json.ready == true`. A release tag compiles the image once from the frozen recipes; the two-build reproducibility comparison runs only on explicit manual dispatch, which never publishes, so a released candidate normally carries no `reproducibility.json` and no measurement is claimed for it.

A release with RIFE uploads five files: `Furami-v<version>-Linux-x64.AppImage`, `Furami-v<version>-Linux-x64-rife-helper`, `Furami-v<version>-Linux-x64-materials.tar`, `manifest.json` and `SHA256SUMS`. To verify the entire release, download them into one directory and check them before use. The public checksum file covers the other four files but not itself. Normal playback does not require the helper, and no model weights are distributed in these assets.

```sh
sha256sum -c SHA256SUMS
```

This check confirms the downloaded bytes match the supplied checksum file: it establishes integrity relative to those sums, not independent authentication of the release.

The materials archive is an uncompressed tar of flat, normalized members: the candidate's internal `SHA256SUMS`, `sources-index.json`, `release-ready.json`, `audit.json`, `components.json`, `NOTICE.txt` and this document, plus `reproducibility.json` when present. A release with RIFE also includes `rife-helper-sources.tar` at the archive root. Extract the archive only into a **new empty directory** so its internal `SHA256SUMS` does not replace the downloaded public checksum file. The internal checksums and source index describe the complete candidate, including `source-materials-*.tar` archives that are not public release assets. GitHub's automatic `Source code` archives snapshot the tagged repository only and do not contain fetched dependency sources.

Verify a **complete internal candidate** offline — no network, token or real remote tag — before distributing or modifying anything. This check needs the flat directory that also holds the indexed `source-materials-*.tar` archives, not the public downloads alone:

```sh
python3 scripts/publish_candidate.py --check-only \
  --event-name push --tag v1.0.0 --candidate /absolute/candidate/release
```

`--check-only` re-verifies the files and lists the verified assets without writing anything. Add `--require-rife-helper` to require the external helper and its source tar, and `--require-reproducibility` to require the comparison receipt. A receipt that is present must pass validation even if it is not required. Publication is a separate, explicit run of the same script without `--check-only`, performed only by the protected tag job.

The candidate can be exercised without a capture card through the dedicated qualification video; see the [AppImage recipe](README.md#qualification-video) for the fixture generator and the `--qualification-video` entry.

## Source materials when separately available

For the optional RIFE helper, extract `rife-helper-sources.tar` into a separate directory. It contains the exact helper recipe under `furami/packaging/rife/`, frozen RIFE/ncnn/glslang sources under `upstream/`, and original notices under `licenses/`. Follow the included helper recipe to rebuild the ELF. The helper binary and model weights are not part of this source tar.

The application, media and runtime dependency sources described below are in the complete candidate's internal `source-materials-*.tar` archives. These instructions apply when you have matching archives from the same candidate commit; the acquisition recipes remain authoritative.

Each `source-materials-###.tar` is independently extractable into the same empty directory, and `sources-index.json` lists every supplied file and its SHA256, plus actual missing required inputs and separately optional unavailable sources:

```sh
mkdir recipient-inputs
for archive in source-materials-*.tar; do
  tar -xf "$archive" -C recipient-inputs
done
```

The material set is complete only when the release gate says it is. Missing files are never represented by empty archives or future source-offer promises.

The two media loader-resolution reports are derived build-environment evidence, not raw `ldd` transcripts or a promise about recipient runtime resolution. Original address-bearing transcripts and raw-to-derived hash linkage stay in local build evidence. When the candidate carries a `reproducibility.json` whose `evidence_origin.mode` is `source-reassembly`, the evidence consists of retained original cold binaries plus independent new source assemblies, not execution of two updated full cold recipes. Original controlling recipes are supplied separately under `original-cold-recipes/`, alongside current assembly recipes under `furami/packaging/`.

The extracted tree contains:

- `furami/`, the exact authored Rust, C++ and headers, Cargo files, build script, toolchain pin, license, supplied application artwork (`assets/logo.svg`, `assets/logo.png`, `assets/logo.ico`) distributed under the user-confirmed Furami MIT terms, verified Cargo vendor source, pinned supplemental notices and packaging recipes/templates.
- `app-inputs/`, checked Rust distribution and Cargo crate inputs.
- `media-inputs/`, available frozen mpv/FFmpeg/libplacebo/Vulkan-Headers inputs.
- `ubuntu-inputs/` and `ubuntu-evidence/`, applicable exact source descriptors/original source/Ubuntu patches, signed-source-index evidence and original component copyright notices.
- `runtime-inputs/` and `runtime-evidence/`, available type-2 runtime/FUSE/squashfuse sources and patch, the linked Alpine source closure (each pinned `APKBUILD` with its upstream and patch inputs), original static contributor notices and linkage receipts. The recipe lock and runtime manifest record the exact Alpine inputs and how they are authenticated. Neither the binary bootstrap packages nor the base-image material is included; upstream repository indexes are not needed.

Plain checked HTTPS acquisition remains in the recipes, but local developer cache paths are not recipient instructions. A required unavailable historical source/build input blocks publication.

That material set carries corresponding sources, not the Alpine binary bootstrap. The candidate records this policy as data in its sources index (`material_policy`: `alpine_bootstrap: "private"`, `public_offline_bootstrap_complete: false`). Those pinned binary packages are retained in a private authenticated cache, are not publicly distributed and are not declared license-cleared; because they are absent, even the full material set is **not** a complete offline bootstrap of the runtime and cannot rebuild it unaided.

## Replace shared libraries without rebuilding the app

libmpv, libplacebo, FFmpeg and bundled application dependencies are ordinary separate ELF shared libraries under `usr/lib/`. Extract the image without FUSE:

```sh
/absolute/path/to/Furami.AppImage --appimage-extract
```

Replace the appropriate shared object with an ABI-compatible modified build. Preserve its SONAME and relative symlink chain.

Launch `./squashfs-root/AppRun`. It sets `FURAMI_MEDIA_PREFIX` to the extracted `usr/` and uses `usr/lib/` as its library search path. There is no signature/hash enforcement preventing compatible replacement libraries at application startup. The original release checksums no longer describe modified bytes; do not present them as the original release.

## Rebuild the application

When matching source materials are separately available, the source tree includes the full controlling scripts. The canonical build recipe uses frozen container/APT/source pins, not the recipient's installed mpv or FFmpeg. Set absolute input-cache paths from the extracted material set, copy the already checked `app-inputs/ca-certificates.deb` into `media-inputs/` if needed, and run:

```sh
python3 recipient-inputs/furami/packaging/appimage/build.py \
  --output /absolute/new-recipient-build \
  --source-cache /absolute/recipient-inputs/app-inputs \
  --media-source-cache /absolute/recipient-inputs/media-inputs \
  --runtime-source-cache /absolute/recipient-inputs/runtime-inputs \
  --jobs 2
```

The original sources can build the original application. This run also rebuilds the runtime from source caches; because the pinned Alpine bootstrap binaries are not in the material set, supply your own authenticated copies of those exact pinned inputs or reuse a runtime root you already built (`--runtime-build`) instead of relaxing a hash check. For modified source, adjust the relevant hash/pin deliberately in your own copy rather than disabling verification of unrelated inputs. Full application source and verified vendor crates permit relinking static CXX/Rust support code too. The recipe does not contact a publication service.

## Replace statically linked runtime libfuse

The outer type-2 runtime statically links LGPL-2.1 libfuse. Replacing an AppDir shared library does not replace this code. This route needs the supplied unpatched FUSE source from matching source materials: modify it, preserve interface compatibility, create a source tarball and invoke the runtime recipe:

```sh
python3 recipient-inputs/furami/packaging/appimage-runtime/build.py \
  /absolute/new-modified-runtime \
  --source-cache /absolute/recipient-inputs/runtime-inputs \
  --modified-libfuse /absolute/modified-fuse.tar.xz
```

The recipe applies the exact frozen mount patch and relinks the complete runtime. Modified-libfuse mode records the new source hash and keeps unrelated APK/source pins checked. Source copies for unchanged compiler/static inputs are not needed for this mode; supply the exact pinned Alpine binaries yourself, since they are not part of the source material set. The same package signature, metadata and offline installed-closure checks apply, without upstream repository indexes. The modified runtime is not the original canonical provider.

To repack a modified extracted tree, use the pinned appimagetool 1.9.1 asset and a compatible source-built runtime explicitly with `--runtime-file`. Its official asset URL/hash are recorded in the build receipt and `stage.py`; no implicit latest runtime is used:

```sh
/path/to/pinned-appimagetool --appimage-extract
ARCH=x86_64 ./squashfs-root/AppRun --no-appstream \
  --runtime-file /absolute/new-modified-runtime/runtime-x86_64 \
  /absolute/modified-AppDir /absolute/Furami-vmodified-Linux-x64.AppImage
```

Extract appimagetool in a separate directory so its `squashfs-root` does not overwrite Furami's extracted tree. The modified artifact needs its own audit/checksums and honest provenance before redistribution. These instructions describe the replacement route; they do not claim a modified-library/runtime rebuild was exercised on your machine.
