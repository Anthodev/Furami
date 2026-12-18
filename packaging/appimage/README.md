# Furami AppImage recipe

Builds the x86_64 Furami AppImage with the GPUI/X11 frontend against the frozen Ubuntu 24.04 media provider. The host needs Python 3.11+, rootless Podman, binutils `readelf`, HTTPS access and free space for the locked inputs and build outputs. No host Qt, mpv or FFmpeg is used to compile the application.

## Native audio

The offline application build extracts the checksum-pinned Ubuntu PipeWire 1.0.5 SDK from `app.lock.json` into a separate build sysroot. The SDK packages are build inputs, not runtime payloads. Stage and audit require the executable `usr/bin/furami-pw-native` next to `furami`, and allow only this helper to depend on the host's `libpipewire-0.3.so.0` (PipeWire 1.x with matching SPA modules). A missing or incompatible library prevents native audio, not application startup. Select **Settings → Audio → Legacy audio (pw-loopback)** and relaunch to use the [host utilities](../media/README.md#host-audio-helpers-runtime-requirement-audio-enabled-only).

## Source-only reassembly of retained cold builds

```sh
python3 packaging/appimage/build-twice.py --reassemble-from /absolute/original-cold-pair \
  --output /absolute/new-source-assembly --acquire-sources
```

The parent has independent `first/` and `second/` cold outputs. This route invokes no compiler or provider builder: it verifies retained providers and unchanged application inputs, independently assembles sources from each parent's recorded inputs, copies unchanged images, and uses the existing comparator and readiness gate. Output must be fresh and disjoint from the immutable parent. Each side retains original provenance and a separate `source-reassembly.json`; the comparison explicitly records staged evidence. A retained original image is read in place under its historical name and is never renamed or rewritten, while every freshly assembled release is named with the current canonical basename. This proves neither two new cold builds nor execution of the updated full release recipe. A successful offline candidate check alone cannot prove either claim.

Recipient materials contain two explicitly derived `media-evidence/*.loader-resolution.txt` reports instead of the two raw media `ldd` transcripts. Only recognized terminal glibc process addresses are removed; dependency paths, names and ordering remain. Raw transcripts stay in the original local providers. Raw-to-derived hashes and assembler identity are retained in local `source-assets-local-assembly.json`, outside release assets.

Where a selected crate omits its notice text, `sources.lock.json` binds the reviewed supplement to the exact crate checksum and records its provenance. Staging and independent audit verify the same notice bytes, and the public source archive includes the locked supplements. A Debian copyright record is distribution evidence, not a recovered upstream notice.

## Build one image

```sh
python3 packaging/appimage/build.py --output /absolute/new-output --jobs 2
```

`--version` defaults to `Cargo.toml` and, when supplied, must match its package version. Output must be a new absolute directory outside the checkout. Jobs are bounded to 1–4, default 2. The cold path calls the existing media and type-2 runtime builders, compiles the application once, and invokes pinned appimagetool once. It does not publish anything.

For a resource-bounded local run, reuse verified provider roots and checked input caches:

```sh
python3 packaging/appimage/build.py \
  --output /absolute/new-output \
  --media-output /absolute/media-build \
  --runtime-build /absolute/runtime-build \
  --rife-build /absolute/rife-provider \
  --source-cache /absolute/app-input-cache \
  --media-source-cache /absolute/media-input-cache \
  --runtime-source-cache /absolute/runtime-input-cache \
  --rife-source-cache /absolute/rife-input-cache \
  --tool-cache /absolute/appimagetool-cache \
  --jobs 2
```

Media input is a build root containing `manifest.json`, `prefix/` and the locked APT receipts, not just a prefix. Runtime input is a build root containing `manifest.json`, `runtime-x86_64`, notices and relink materials, not just a binary. RIFE input (`--rife-build`, valid only with `--candidate-commit`) is a provider directory containing `manifest.json`, `furami-rife-helper`, `sources.lock` and `licenses/*.txt`; every input and output hash is checked against the current checkout before reuse. Every declared input artifact is checked against its frozen lock/receipt. Modified-libfuse demonstration outputs are rejected as canonical providers.

`--acquire-sources` explicitly requests missing checked source/relink inputs. Omit it for the local smoke image: unavailable large source inputs are recorded, not silently downloaded. Cold CI release builds use it. `--compliance-cache` controls the corresponding-source cache; `--source-cache` controls pinned Rust/Cargo crate inputs. Download cache entries are rechecked before reuse.

Single-build AppImage CI shares an Avrea cache for the locked Ubuntu `.deb` files across the media, RIFE, application and staging containers. APT resolves packages against the signed, pinned Ubuntu snapshot. The build checks that plan against the locked SHA-256 receipt and rechecks every archive before installation. For uncached archives, it tries kernel.org, then `us.archive.ubuntu.com`, then the pinned snapshot. Only unavailable downloads trigger fallback; a wrong digest is fatal. The build log reports mirror failures and archive counts by source. Neither mirror supplies package metadata or versions. The two-build reproducibility job does not restore this cache.

Compilation mounts an allowlist-only copy of the immutable application snapshot at `/workspace` read-only and writes generated artifacts separately under `/build`. The host checkout is not mounted and ignored developer artifacts are never imported.

Each fresh application build writes `app/build-inputs.json` and `app/source-snapshot/` before compilation. They bind source files, recipes, locked Cargo archives and the media receipt, which are rechecked after compilation. `app/first/evidence/container-command.json` records the build invocation. Diagnostic uploads retain allowlisted JSON and a bounded application build log; they exclude provider binaries and private bootstrap caches.

## Output and publication boundary

`OUTPUT/release/` contains:

- `Furami-v<version>-Linux-x64.AppImage` and `SHA256SUMS`.
- `manifest.json`, binding the final image hash, independently extracted file/mode/symlink manifest, owners and outer runtime.
- `audit.json`, recording ELF dependencies, interpreter and GLIBC/GLIBCXX/CXXABI requirements, known `dlopen` roots and static contributor evidence.
- `components.json` and `NOTICE.txt`, retaining original Cargo, Ubuntu and runtime license provenance. Every actual file has a component mapping; unresolved applicable terms are not replaced with guessed licenses.
- `sources-index.json`, available checked source/material files, missing required inputs and optional unavailable sources.
- Independently extractable `source-materials-###.tar` files, containing only real available bytes. These are not described as complete Corresponding Source when the index says otherwise.
- `RELINKING.md` and `release-ready.json`.

This is the complete internal candidate. Publication uploads only the AppImage, `manifest.json`, a `Furami-v<version>-Linux-x64-materials.tar` archive and the public `SHA256SUMS`; the `source-materials-###.tar` files stay local, as described under [Release channels](#release-channels).

`release-ready.json.ready=false` means **not publishable**, even if the image runs and the technical audit passes. Its reasons name missing required source/relink inputs or unresolved actual component terms. A successful local artifact build is not release clearance or multi-distribution GUI qualification. Permissive-only source absence is reported separately; original required notices are retained. The combined distribution uses a GPL-compatible route, while Furami-authored source remains MIT.

The Ubuntu terms lock records license determinations as data, not as guessed licenses:

- Every pinned Ubuntu package of the application closure, permissive ones included, is covered by `ubuntu-terms.lock.json` and requires its corresponding source. The lock pins each binary/source identity, notice SHA-256, retained license expression and exception, and the shipped objects attributed to it; a missing entry, a changed notice hash or an unexplained object is a refusal, never a fallback to a text heuristic.

### Public material scope

The complete candidate's material set carries corresponding sources, not build tooling binaries. It holds the application source and locked Cargo inputs, frozen media sources, runtime/FUSE sources and patch, the linked Alpine source closure (each pinned `APKBUILD` with its upstream and patch inputs), recipes, locks, original notices and provenance receipts.

The public materials archive omits the internal `source-materials-*.tar` archives described above. It includes the notices and receipts listed under [Release channels](#release-channels), and `rife-helper-sources.tar` provides the optional helper's corresponding source, pinned upstream inputs and notices. No model weights are distributed. The internal `SHA256SUMS` and `sources-index.json` name files the downloads do not supply; the receipts describe the complete candidate and do not certify the reduced public distribution. GitHub's automatic `Source code` archives snapshot the tagged repository only; they do not include fetched dependencies.

Alpine **binary** bootstrap packages and base-image material are not publicly distributed or recorded as license-cleared. Any retained copies stay outside the candidate and CI upload roots. The public assets are **not** a complete offline bootstrap: a recipient needs the exact pinned binary inputs to rebuild the runtime. The sources index records this distinction (`alpine_bootstrap: "private"`, `public_offline_bootstrap_complete: false`). Building or relinking requires no Alpine repository index. Missing corresponding sources still block readiness for the **complete internal candidate**; private cache references are not substitutes.

`OUTPUT/provenance.json` locates the exact app, media, runtime and stage receipts. Build logs remain under those outputs. Technical audit failures are fatal and leave the image/receipts available for diagnosis; they do not create a successful release directory. Rerun the independent audit on the existing image without rebuilding it:

```sh
python3 packaging/appimage/audit.py \
  --image /absolute/new-output/release/Furami-v1.0.0-Linux-x64.AppImage \
  --provenance /absolute/new-output/provenance.json \
  --output /absolute/new-audit
```

If the original audit failed before delivery, the image remains under `OUTPUT/stage/` instead of `release/`. Use that path. Auditing extracts image bytes into the new audit output, not into the checkout.

`audit.py` is the supported independent audit command. Its internal `inventory.py` helpers inspect extracted files, ELF search contexts and static link evidence; they do not resolve dependencies against libraries installed on the audit host. For a RIFE-enabled candidate, the audit also launches the extracted executable in headless mode to verify the helper URL, byte count and SHA-256 it uses. This probe needs a compatible Linux x86_64 host and the application's startup libraries, but no display, GPU or network.

## Runtime layout

`AppRun` preserves the working directory and arguments. It sets `FURAMI_MEDIA_PREFIX` to its own `usr/` and replaces `LD_LIBRARY_PATH` with `usr/lib` inside the image. Display, user configuration, audio and Vulkan environment are passed through. This is path isolation, not a security sandbox.

The image bundles GPUI/X11, libmpv and the pinned application libraries, including its X11/XCB/xkbcommon dependencies. It contains no Qt or QML. An exact allowlist keeps glibc/loader and host Vulkan/GL/EGL/DRM/GBM providers outside the image; GPU drivers and ICD manifests are never bundled. See [portability prerequisites](PORTABILITY.md).

The media provider's own `mpv` program is staged at `usr/bin/mpv` from the same frozen prefix manifest as its shared libraries, and enters the same recursive ELF closure/RPATH relocation and audit as every other shipped object. That is the program the renderer qualification runs through `FURAMI_MEDIA_PREFIX`; no other provider program (`bin/ffmpeg`, `bin/ffprobe`) is shipped.

FUSE-free extraction is supported by the type-2 runtime:

```sh
./Furami-v1.0.0-Linux-x64.AppImage --appimage-extract
./squashfs-root/AppRun
```

Extraction does not prove a no-FUSE host qualification. Direct launch and extracted launch both require a reachable X11/XWayland connection and usable host Vulkan stack.

## Release channels

Furami is distributed through tag-driven GitHub releases. A stable tag is `vX.Y.Z` and becomes a GitHub release marked **Latest**; a candidate tag is `vX.Y.Z-rc.N` with `N >= 1` and no leading zero and becomes a pre-release that is never Latest. Either tag must equal `v` followed by the `Cargo.toml` package version of its own commit — a tag never rewrites the version, and the Cargo version itself has no leading `v`. The published asset is named `Furami-v<version>-Linux-x64.AppImage`, so the current version produces `Furami-v1.0.0-Linux-x64.AppImage`. The workflow triggers on `v*` tags while the executable guard derives the channel from the tag itself, so a malformed tag is refused before the build and manual dispatch stays artifact-only.

A stable release therefore needs its version prepared in the tagged commit: set `Cargo.toml` and its single `Furami` `Cargo.lock` entry to the stable version and add the exact `## [<version>] - <date>` section to `CHANGELOG.md`, then commit before tagging. The release notes are extracted from that same tagged commit, never the working tree. Both channels keep the full source/license/checksum gate; a stable tag gets no relaxation. A tag build compiles the image once from the frozen recipes and is published without a reproducibility comparison — the two-build measurement runs only on an explicit manual dispatch, which never publishes, so a tag release carries no reproducibility claim and receives no fabricated receipt. The asset name matches GearLever's `Furami-v*-Linux-x64.AppImage` pattern, but the image carries no embedded update information and ships no `.zsync`, so naming alone does not configure automatic updates — such a tool reads `/releases/latest`, which only a stable release is marked as.

Every published image, stable or pre-release, keeps the `release-ready.json.ready == true` source/license gate. Publication verifies the complete internal candidate before exporting these five files:

```text
Furami-v<version>-Linux-x64.AppImage
Furami-v<version>-Linux-x64-rife-helper
Furami-v<version>-Linux-x64-materials.tar
manifest.json
SHA256SUMS
```

The public `SHA256SUMS` covers the other four downloads but not itself. It establishes integrity relative to the supplied sums, not independent authentication. The materials archive is an uncompressed PAX tar of the candidate's internal `SHA256SUMS`, `sources-index.json`, `release-ready.json`, `audit.json`, `components.json`, `NOTICE.txt`, [RELINKING.md](RELINKING.md), `rife-helper-sources.tar`, and `reproducibility.json` when present. It contains neither executable.

The helper is not bundled in the AppImage. The **Frame generation** settings page downloads it and the exact RIFE 4.6 weights only after an explicit install request. The app verifies the helper and model bytes against pinned hashes. Native playback works without either download.

A **complete local candidate** — the flat directory that also holds the indexed `source-materials-*.tar` archives — is verified offline without network access, a token or a real remote tag:

```sh
python3 scripts/publish_candidate.py --check-only \
  --event-name push --tag v1.0.0 --candidate /absolute/new-output/release
```

`--check-only` validates the version, checksums, readiness and source correspondence, and any supplied comparison receipt. It writes nothing. The public downloads alone cannot satisfy this check because the indexed `source-materials-*.tar` archives are absent. Add `--require-rife-helper` to require both the helper and its corresponding-source tar, as the tag workflow does.

Add `--require-reproducibility` to demand the comparison receipt explicitly. The flag has the same meaning for `--check-only` and for publication: without it, an absent `reproducibility.json` is accepted and no measurement is claimed; with it, the candidate is refused unless the receipt is present. In both modes a receipt that *is* present is always strictly validated — its criteria, image binding, source archives and status — whether or not the flag is passed, so omitting the flag never weakens a supplied receipt. Publication is a separate, explicit run (`publish_candidate.py` without `--check-only`) performed by the tag workflow's protected job; it never happens during verification.

## Qualification video

The candidate chain can exercise the real Furami window without a capture card, using a deterministic local video instead of a UVC source. Generate the bundled fixture and pass it to the application:

```sh
python3 packaging/appimage/qualification_fixture.py /absolute/qualification.y4m
./squashfs-root/AppRun --qualification-video /absolute/qualification.y4m --qualification-stdin
```

`--qualification-video` takes one absolute, regular, readable Y4M file; relative paths, URLs, playlists, FIFOs and combinations with capture options are refused before any capture, audio or saved setting is touched. The generator writes 120 frames of 320x180 at 30/1 with a moving rectangle and a per-frame binary index, so a paused frame is provably identical across captures; it uses only the Python standard library, with no clock, randomness, fonts or encoder. The packaged smoke uses this route inside an isolated Fedora 44 / KWin Wayland container (`qualification-fedora44.Containerfile`, `smoke-fedora44.py`) with a private HOME/XDG tree and no host session, audio or UVC access.

### Normal-mode checks outside the video route

The video route exercises rendering, chrome geometry and focus without a UVC source. It does not qualify volume and mute, capture source and mode selection, or log-folder opening; exercise those in normal mode with real capture/audio devices and the session's folder handler.

The log-folder action opens the folder through `xdg-open`, so it uses whatever the session has registered for `inode/directory`. Furami ships no folder application and sets no association. Choosing Dolphin for every folder is a user-level default, `xdg-mime default org.kde.dolphin.desktop inode/directory`, not a Furami setting.

GPUI uses X11 directly (XWayland in a Wayland session). A single `override_redirect` companion overlays the managed Furami window. Verify on the target compositor that it stays aligned during resize and fullscreen, that no border or shadow surrounds the overlay, and that the visible controls receive pointer input while the cutouts pass input to the underlying window. Exercise native keyboard input in both directions across the playback surface and the controls; a window being mapped or drawn does not prove that it actually receives the keys.

## Release rehearsal and pre-tag CI

After pushing a release-prep commit to `develop`, check CI for that exact SHA before pushing or moving its release tag:

```sh
candidate_sha=$(jj log -r develop --no-graph -T commit_id)
python3 scripts/check_release_ci.py --repository Anthodev/furami --commit "$candidate_sha"
```

The check requires the latest `ci.yml` run for that SHA from a push to `develop` to have completed successfully. A green run on a different commit or a PR run does not count. The tag workflow repeats the check before building.

To rehearse the release without creating a tag, dispatch `appimage.yml` on a ref that points to the candidate:

```sh
gh workflow run appimage.yml --ref develop -f candidate_sha="$candidate_sha"
```

If the ref advances before dispatch, validation refuses the mismatched SHA. The default manual run uses the tag build's runner, helper build, source acquisition and candidate audit. It uploads release notes and an `unpublished-candidate-*` artifact; it has no publication job or write token. It checks the complete internal release directory, not the final public upload, and does not guarantee byte identity with a later build.

## Reproducibility comparison

Tagged releases — stable and pre-release alike — compile the image **once** from the frozen recipes and are published without a comparison. The two-build comparison is an explicit manual dispatch only: its `verify_reproducibility` input defaults to `false` (single build), selecting `true` runs `build-twice.py`, and a manual dispatch never publishes.

```sh
python3 packaging/appimage/build-twice.py \
  --output /absolute/new-comparison --acquire-sources --jobs 2
```

This path performs two complete cold builds in fresh containers and output roots. Only hash-verified downloads are shared. It compares actual image bytes, extracted content/modes/symlinks, source runtime, generated C++/headers and actual source-material archives. Unexplained executable, payload or source differences fail. The external helper is audited in each candidate; the comparison does not separately assert that the two helper binaries are identical.

The comparator reuses the runtime recipe's narrow proof for Clang temporary-object names in raw link-map metadata and the derived manifest checksum. It also records the pinned appimagetool's known 16-byte `.digest_md5` metadata write if that is the only image difference. Original bytes and hashes are retained. Such a result is `documented_metadata_variance`, with `byte_identity=false`, never `identical`. No executable instructions or payload bytes are normalized. Passing comparison exposes the second candidate at `OUTPUT/release/` and adds `reproducibility.json` to its checksum set. That receipt is optional evidence, not a tag-release requirement: a candidate without it makes no reproducibility claim, and one with it is always strictly validated.

AppImage CI is separate from ordinary checks: explicit manual dispatch creates an unpublished artifact only, optionally running the comparison; pushed `v*` tags run a single frozen-recipe build and the mandatory source/license/checksum gate with a separately protected publication job, and the executable guard accepts stable and pre-release tags while refusing malformed ones — stable or not. The publication job serializes through a built-in `queue: max` concurrency group (up to 100 pending jobs) so simultaneous release writers do not race; that is FIFO by waiting time, not SemVer order, and the last stable publication marked Latest is the one GitHub serves. No branch-push or pull-request packaging is configured. Because a tag pushed on a workflow that is not yet on the default `develop` branch runs with a restricted `GITHUB_TOKEN`, merge the workflow into `develop` before pushing a release tag; broadening token permissions or adding a personal access token is not a substitute.
