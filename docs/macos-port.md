# FolderFox on Apple Silicon

**Engineering preview for v0.10.0 on `dev/0.10.0`.** Package versions are bumped during
release preparation. This audit started at `40bd02e` on `dev/0.9.2` and targets native
`aarch64-apple-darwin`; the follow-up v0.10.0 state is folded in below.
Line numbers refer to the prepared worktree unless marked as the baseline.
The release decision still requires a native build, M-series desktop testing and Apple distribution signing.

## What has been verified

The scan covered the root manifest, build script and lockfile, all ten `crates/` projects
(including the separate preview workspace), both plugins, `src/` and all four workflows.
It included 311 Rust sources plus manifests, lockfiles, extension JS/JSON and workflow YAML.
Searches covered OS/architecture selection, build scripts, system calls, process launches,
desktop buses and tools, filesystem assumptions, dynamic libraries and downloadable assets.
Each candidate was checked in context. For example, `src/history.rs:71` mentions
`copy_file_range` in documentation, while `src/ops_queue.rs:3798` actually calls it.

* **Proven compile failure, fixed.** Checking the baseline for Darwin produced E0425 at
  `src/index.rs:663` and `src/index.rs:724`. The non-Windows walk at baseline
  `src/index.rs:654` referenced `NO_LIVE_WATCH`, guarded by Linux at baseline `src/index.rs:291`.
  The Mac now registers one recursive watch per eligible root with `notify`'s FSEvents
  backend (`src/index.rs:490`, `src/index.rs:621`, `src/index.rs:656`). Linux retains
  its inode tracking and inotify budget. The Mac default is the user's home, never `/`,
  with `.Trash` and `Library/Caches` pruned (`src/index.rs:941`, `src/index.rs:957`).
* **Rust target checks.** On Linux, both workspaces passed locked Darwin checks for
  all debug and release targets. Windows MSVC debug all-target checks also passed.
  These were type checks using target Rust standard libraries and cross C headers.
  They do not prove native linking, SDK availability, successful tests on those systems,
  GPU startup, or code signing. The host Darwin check used `DOCS_RS=1` solely to
  satisfy the upstream host-only GPUI shader build on Linux. The worker did not need it.
  **Unset this variable, even if it is set to an empty string, before any real build.**
  GPUI's D3D11 build requires Windows FXC or matching precompiled shaders in release.
  The Linux-hosted Windows release type check used debug assertions only for that
  dependency to obtain its check-only placeholders. Keep native Windows CI as the
  release gate. The standalone worker passed the standard release check.
* **Linux baseline.** Keep both `cargo check --offline --locked --workspace` and
  `cargo check --offline --locked --manifest-path crates/folderfox-preview-worker/Cargo.toml`.
  Build the worker before host tests and point `FOLDERFOX_PREBUILT_WORKER` at the result.
  Run both test suites with `--locked`. The native commands below show the same ordering.
* **v0.10.0 follow-ups.** Optional tools are usable soon after the first native launch:
  `deps::LIST` downloads fzf directly from the `darwin_arm64` release archive with a
  pinned SHA-256, while missing ffmpeg/mpv/git tools show a Homebrew `brew install`
  command with an `Установить` button in Settings → Programs (launching Terminal, or
  opening brew.sh when Homebrew is absent). Previews fall back to `qlmanage -t` for a
  video frame and to `mdls`/`afinfo` for media metadata when ffmpeg/ffprobe are missing.
  Mounted volumes can be unmounted with `diskutil`. The workspace title bar preserves
  `TitleBar`'s built-in macOS traffic-light padding, `cmd-*` (Command) defaults are
  wired for shortcuts, and `Info.plist` declares `NSAppleEventsUsageDescription`.

## P0 — build and launch gates

| Location | Finding and disposition |
| --- | --- |
| `Cargo.toml:3`, `Cargo.toml:17`, `crates/folderfox-preview-worker/Cargo.toml:1` | The worker has a separate workspace and lockfile due to incompatible ICU constraints in deckcraft and GPUI. Check and build both explicitly. Keep the two package versions in sync. |
| `Cargo.toml:127`, `Cargo.toml:131`, `Cargo.toml:137`, `Cargo.toml:148`, `Cargo.lock:2875`, `Cargo.lock:2888` | Keep libc for Unix. D-Bus, X11 clipboard and Wayland stay Linux-only. Windows bindings stay Windows-only. Added direct Mac-only objc2, Foundation, AppKit and Security.framework dependencies using already locked versions. No package upgrades. |
| `build.rs:11`, `crates/folderfox-preview-worker/build.rs:9`, `crates/folderfox-win/src/lib.rs:7`, `crates/folderfox-dialog/src/lib.rs:16`, `crates/folderfox-setup/src/main.rs:20` | Windows resources and Windows API modules already have guards. The setup project has a non-Windows demo backend. Its executable has no place in the Mac bundle. |
| `Cargo.toml:63`, `Cargo.toml:125`, `src/main.rs:87` | The locked Darwin dependency graph selects `gpui-fast-apple`, `gpui-fast-macos` and Metal. The GPUI `x11` feature does not pull the Linux back end, GTK, GIO or zbus into this target. Preserve existing Linux flags. The Finder and Keychain modules are wired here. |
| `src/preview_client.rs:201`, `src/preview_client.rs:1718`, `src/bin/folderfox_look.rs:22` | Runtime helper discovery is relative to the main executable. Put all three Mach-O files together under `Contents/MacOS`. The environment override is for tests only. Missing workers must fail cleanly without decoding untrusted input in-process. |
| `src/download_list.rs:297`, `src/workspace.rs:2831` | Match the screenshot helper to its debug-only caller to avoid a release-only dead-code warning. |
| `src/util.rs:22`, `src/settings_file.rs:310`, `src/settings_file.rs:331`, `src/settings_file.rs:367` | A writable signed .app must stay sealed. Ignore portable markers inside the bundle and skip the write probe and config migration there. Respect the explicit config override. A Mac restart uses the executable itself. |
| `src/updater.rs:438`, `src/updater.rs:698`, `src/updater.rs:725`, `src/updater.rs:1154`, `src/updater.rs:1521` | The old non-Windows branch could select a Linux tarball, including staged updates at startup. macOS has no in-place install target. Checks may offer a release page. Keep self-update disabled until whole-bundle signature validation, replacement and rollback are designed. |

### GPUI and Metal

Inspect the pinned sources for `gpui-fast-apple 0.1.24`. In that package,
`build.rs:12` writes empty documentation placeholders, `build.rs:44` and `build.rs:141`
generate stitched Metal source in the normal `runtime_shaders` configuration,
and `src/metal_renderer.rs:47` and `src/metal_renderer.rs:268` embed and compile the
source on the GPU path. Only the alternate precompiled mode invokes the Metal tools
(`build.rs:158`, `build.rs:173`, `build.rs:235`). If features change, check `xcrun -f metal`
and `xcrun -f metallib` and update the artifact guard with them.

```bash
cargo tree --locked -p folderfox --target aarch64-apple-darwin \
  -e normal,build,features -i gpui-fast-apple --depth 2
cargo tree --locked --workspace --target aarch64-apple-darwin -e normal,build
```

A nonempty shader file is a build check. On physical hardware, launch from Finder,
create and resize windows, switch Retina scale and external displays, exercise previews,
and inspect the console for AppKit thread violations or Metal library errors.
Verify startup on the proposed minimum OS before advertising it. The initial
`MACOSX_DEPLOYMENT_TARGET=12.0` is a trial setting shared by the compiler and plist.

## P1 — file safety and desktop integration

### Filesystems, mounts and worker

| Location | Implementation and outstanding tests |
| --- | --- |
| `crates/folderfox-core/src/fsmove.rs:128`, `src/ops_queue.rs:1936`, `src/ops_queue.rs:2033`, `src/ops_queue.rs:2380`, `src/ops_queue.rs:3850` | Use Darwin `renamex_np(RENAME_EXCL)` and directory-relative `renameatx_np` with `RENAME_EXCL` or `RENAME_SWAP`. Linux retains `renameat2` and `RENAME_EXCHANGE`. Recheck the displaced file and roll back a conflicting swap. Quick Compare fails closed when exchange is unsupported. The general replacement path can use an exclusive backup and restore, preserving a conflicting arrival. Verify these [Darwin rename semantics](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/man/man2/rename.2) on APFS and non-APFS media. |
| `src/ops_queue.rs:578`, `src/ops_queue.rs:2191`, `src/ops_queue.rs:2219`, `src/ops_queue.rs:2294`, `src/ops_queue.rs:2318`, `src/ops_queue.rs:3749`, `src/ops_queue.rs:3798` | Linux device numbers, `O_TMPFILE`, `/proc/self/fd` publication, `FICLONE` and `copy_file_range` stay gated. Darwin uses exclusive named parts, directory descriptors and buffered copies. Verify cancellation, space exhaustion and no-clobber publication including the hard-link fallback. Shared race tests start at `src/ops_queue.rs:5247`. |
| `src/ops_mv.rs:459`, `src/ops_mv.rs:515`, `src/ops_mv.rs:797`, `src/ops_queue.rs:2985`, `src/ops.rs:1223` | The Linux move fast path and reflink ioctl are platform specific. Other Unix systems decline the fast path via `Moved::NotDone` so the regular queue handles the operation. Check cross-volume moves with interruptions and metadata preservation. |
| `crates/folderfox-archive/src/lib.rs:53`, `crates/folderfox-archive/src/zip_arc.rs:46`, `crates/folderfox-preview-protocol/src/lib.rs:50`, `crates/folderfox-cloud/src/known_hosts.rs:193` | Unix statvfs, raw-path IPC and private file modes are portable. ZIP already deduplicates macOS targets ignoring case. Exercise composed/decomposed Unicode, case-only renames, APFS case-sensitive images, symlink parents and conflicting archives. |
| `src/fs.rs:86`, `src/fs.rs:546`, `src/fs.rs:558`, `src/fs.rs:578`, `src/fs.rs:1190`, `src/fs.rs:1212`, `src/fs.rs:1244`, `src/fs.rs:1251` | Darwin [getfsstat](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/man/man2/getfsstat.2) with `MNT_NOWAIT` replaces `/proc/mounts` and lsblk. List `/` and visible direct mounts in `/Volumes`. Hidden mounts still participate in network detection. Skip capacity probes for known network shares. Finder owns mounting; ejecting/unmounting uses `diskutil` (`unmount`/`unmountDisk`) and reports failures. Check USB, DMG, SMB reconnects, NFS, network privacy prompts and disappearing mounts. |
| `src/ops.rs:730`, `src/ops.rs:745`, `src/disk_cleanup.rs:65`, `src/disk_cleanup.rs:304`, `src/disk_cleanup.rs:361`, `src/disk_cleanup.rs:677`, `src/disk_usage.rs:1342` | Block permanent removal of system and volume roots. The cleanup scanner and plan validation skip app bundles, system paths and Trash. Suppress the XDG leftover category because `.desktop` files cannot identify installed Mac apps. Test with disposable folders, including `/private/var/folders` paths used by native tests. |
| `crates/folderfox-core/src/organize.rs:90`, `crates/folderfox-core/src/organize.rs:115`, `src/organizer.rs:105`, `src/organizer.rs:217` | Share the Mac tree exclusions between disk cleanup and automatic organization. Test that a new rule cannot place files in a signed bundle and that per-user temporary paths work under both `/var/folders` and `/private/var/folders`. |
| `crates/folderfox-preview-worker/Cargo.toml:56`, `crates/folderfox-preview-worker/src/main.rs:50`, `crates/folderfox-preview-worker/src/main.rs:56`, `crates/folderfox-preview-worker/src/main.rs:78`, `src/preview_client.rs:234` | Linux retains `PR_SET_NO_NEW_PRIVS`, `PR_SET_PDEATHSIG` and the 3 GiB `RLIMIT_AS` cap. The Mac closes inherited descriptors 3–1023, exits on IPC EOF and polls `getppid` once per second, including during blocked decoding. The host watchdog kills stalled jobs. This provides lifetime management only. |

**Worker release gate.** Exercise parent crash before the handshake and during a slow
decode, malformed frames, oversized documents, decoder crashes and cancellation. Measure
physical memory under pressure. The Mac has no equivalent enforced memory cap here.
Plan a signed, sandboxed XPC service or a separately entitled helper with narrow input
access and no unnecessary network access. Prefer passing open input handles over arbitrary
paths. Define a native memory budget and termination policy, then test it against a corpus
before claiming isolation parity. Preserve frame limits and fail-closed protocol negotiation.

### Finder, clipboard and credentials

| Location | Mac behavior and remaining checks |
| --- | --- |
| `src/macos.rs:18`, `src/macos.rs:46`, `src/macos.rs:54`, `src/apps.rs:347`, `src/apps.rs:559`, `src/apps.rs:726`, `src/menu.rs:739`, `src/ops.rs:2604` | Resolve document handlers with NSWorkspace and Launch Services. Use `/usr/bin/open` with individual arguments, `-a` and an absolute app path for Open With, and `-R` for Reveal in Finder. Check spaces, leading dashes, Unicode, duplicate application names, missing handlers and delayed command failures. A full application catalogue and custom associations are future work. |
| `src/devtools.rs:131`, `src/devtools.rs:223`, `src/devtools.rs:390`, `src/ops.rs:950`, `src/ops.rs:1017` | Launch TextEdit and Terminal via `open -b com.apple.TextEdit` and `open -b com.apple.Terminal`. Test the requested working directory, custom editor and terminal commands, and a Finder launch with its shorter PATH. |
| `src/macos.rs:68`, `src/ops.rs:2598`, `src/ops.rs:2765`, `src/ops.rs:2856` | Move items to Trash with [NSFileManager](https://developer.apple.com/documentation/foundation/filemanager/trashitem%28at%3Aresultingitemurl%3A%29). Let Foundation select the home Trash (usually `~/.Trash`) or a volume-specific destination and handle name collisions. Keep the symlink leaf intact. Propagate errors, with no permanent-delete fallback. Check same-name files, links, removable media, read-only media and cancellation. |
| `src/trash.rs:217`, `src/trash.rs:405`, `src/trash.rs:442`, `src/ops_queue.rs:911`, `src/pane_dialogs.rs:270`, `src/disk_usage.rs:1279` | Finder handles listing, restore, permanent removal from Trash and emptying it. Return an explicit error for unsupported management operations and avoid offering unsupported Undo. A trustworthy in-app restore needs recorded resulting URLs, identity and origin, collision handling, volume checks and a privacy review. Avoid scraping Finder metadata or requesting broad disk access for a sidebar badge. |
| `src/macos.rs:94`, `src/macos.rs:127`, `src/macos.rs:149`, `src/macos.rs:170`, `src/macos.rs:201` | [NSPasteboard](https://developer.apple.com/documentation/appkit/nspasteboard) exchanges local file URLs with Finder. Treat other owners as copy. Only a matching [change count](https://developer.apple.com/documentation/appkit/nspasteboard/changecount) and ordered path list from this process allow a cut. The test uses a private board. Check copy in both directions, cut followed by another owner, clipboard privacy denial, and PNG/UTF-8 paste to unique files (128 MiB limit). `pbcopy` would be suitable only for plain text. |
| `src/macos_vault.rs:9`, `src/macos_vault.rs:23`, `src/macos_vault.rs:31`, `src/macos_vault.rs:44`, `src/cloud_ui.rs:58`, `src/cloud_ui.rs:267`, `src/cloud_ui.rs:336`, `src/cloud_ui.rs:704` | [Keychain Services](https://developer.apple.com/documentation/security/keychain-services) generic passwords use service `io.github.kitsuneorg.FolderFox.cloud` and the profile ID. Store only `folderfox-keychain:<id>` on disk. Reject mismatched references and never transmit a reference as a password. Use the existing session-only path on write failure. Remove the entry only after the profile file is updated. Keep secrets out of `security` CLI arguments and logs. Test Keychain lock, denial, relaunch, profile removal, concurrent edits and an identity change between builds. |
| `src/linux_vault.rs:65`, `src/linux_vault.rs:107`, `src/portable_props.rs:39`, `src/portable_props.rs:144` | Linux Secret Service uses `secret-tool` only on Linux. Freedesktop `.trashinfo` parsing and Linux cloud-root discovery are kept out of Mac production builds. Preserve the shared property readers. |
| `i18n/en.tsv:2311`, `i18n/de.tsv:2312`, `i18n/zh.tsv:2312` | Added matching translations for Finder actions, failures and Keychain prompts. Verify the four UI languages in a native window. |

### Desktop services and optional software

| Location | Current boundary |
| --- | --- |
| `src/main.rs:21`, `src/main.rs:81`, `src/main.rs:104`, `src/portal.rs:292`, `src/linux_ext.rs:8` | The clipboard helper, procfs integration and D-Bus portal are Linux-only. The portal's `prctl` never enters Darwin. `src/perf.rs:185`, `src/report.rs:298`, `src/props.rs:777` and `src/sshfs.rs:165` already guard procfs reads. |
| `src/gvfs.rs:76`, `src/gvfs.rs:108`, `src/gvfs.rs:195`, `src/gvfs.rs:376`, `src/defaultfm.rs:310`, `src/defaultfm.rs:315`, `src/defaultfm.rs:323` | Keep shared URI parsing. Mac requests for GVfs mounts, GIO listings and Finder replacement are unsupported. Avoid probing or running Linux-only helpers for these requests. Browse mounted shares through `/Volumes`. Consider native mount APIs with explicit user interaction later. |
| `src/main.rs:244`, `src/main.rs:482`, `src/main.rs:498`, `src/workspace.rs:6687`, `src/settings.rs:5200` | No tray implementation for macOS. Prevent an invisible startup from `--no-window`, and hide tray and default-manager preferences. Verify Dock activation and reopening after closing the last window with active jobs. |
| `src/plugin_updates.rs:79`, `src/plugin_updates.rs:94`, `src/plugin_updates.rs:144`, `src/plugin_updates.rs:171`, `src/plugin_updates.rs:199`, `src/plugins.rs:285`, `src/plugins.rs:351` | Only published x64 Linux and Windows plugin targets use automatic installation or updates. Never accept a Linux legacy signature for a Mac package. Introduce a dedicated `macos-arm64` build, native code signature, target-bound package signature and release index entry before enabling distribution. |
| `plugins/downloader/src/tools.rs:162`, `plugins/downloader/src/browser.rs:151`, `plugins/downloader/src/browser.rs:158` | Use installed executables from absolute PATH entries only. Resolve [Chrome and Chromium](https://developer.chrome.com/docs/extensions/develop/concepts/native-messaging) manifests below their own `~/Library/Application Support` folders and [Firefox](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/Native_manifests) below `Mozilla/NativeMessagingHosts`. Verify registration and removal with disposable browser profiles. |
| `plugins/semantic/src/models.rs:66`, `plugins/semantic/src/models.rs:126`, `plugins/semantic/src/models.rs:242` | Refuse an unavailable ONNX runtime before fetching assets. A future native build needs a pinned Apple Silicon runtime, verified provenance, dylib signing and CPU tests before enabling any acceleration. |
| `src/deps.rs:73`, `src/deps.rs:85`, `src/deps.rs:474`, `src/programs_ui.rs:199`, `src/about.rs:48`, `src/player.rs:106` | macOS downloads fzf 0.75.0 directly from the `darwin_arm64` release archive with a pinned SHA-256. Other missing programs (ffmpeg, mpv/libmpv, git, fzf) use a `brew install …` command shown in Settings → Programs with an `Установить` button that runs it in Terminal, or opens brew.sh when Homebrew is missing. Do not offer the Linux fzf archive, distro installers or Linux libmpv names. Check plain file opening without optional media dependencies. Review licensing, relocation and signing before bundling a native dylib. |
| `src/viewers/ffmpeg.rs:79`, `src/preview.rs:2660`, `src/preview.rs:2669` | Without ffmpeg, video frames fall back to `/usr/bin/qlmanage -t`; media metadata falls back to `/usr/bin/mdls`, then `/usr/bin/afinfo`, instead of ffprobe. Parser tests cover mdls/afinfo output. Check real thumbnails, media info and privacy prompts on a native Mac. |
| `crates/folderfox-localsend/src/lib.rs:22`, `packaging/macos/Info.plist.in:31` | Announce macOS to LocalSend peers. Test discovery and transfer on a real LAN with privacy access accepted and denied. Confirm local, network and removable-volume prompts with the final bundle identity. |

## P2 — desktop polish after the first native build

* macOS shortcut defaults use `cmd-*` (Command); check conflicts, menu roles, Quit versus
  Close, file opening from Finder, Open Recent, window restoration, accessibility and
  permission-denied messaging. The workspace header keeps `TitleBar`'s built-in 80 px
  traffic-light padding (`src/workspace.rs:6024`) across tab styles. `src/dragout.rs:423`
  has no native drag-out implementation. Plan NSDraggingSession, file promises where
  necessary and a Finder round-trip test.
* The default at `src/icon_theme.rs:35` uses built-in icons. Explicit Freedesktop themes
  can still use the GTK/KDE readers at `src/icon_fd.rs:391`. Investigate NSWorkspace
  icons and NSColor accent changes. `src/sysaccent.rs:76` currently falls back to the
  app palette, with Linux parsers gated at `src/sysaccent.rs:142`. `src/motion.rs:75`
  already reads the Mac accessibility preference. Wallpaper support at `src/wallpaper.rs:42`
  is optional.
* Validate FSEvents changes, rename coalescing, exclusion rules, missed-event recovery,
  removable mounts and TCC denial in Desktop, Documents and Downloads. Prefer user-selected
  roots when privacy prompts would otherwise appear unexpectedly.
* Benchmark large copies only after the safety tests pass. Evaluate APFS `clonefile`,
  xattrs, resource forks, ACL preservation and Disk Arbitration for ejectable drives.

## First native build on GitHub Actions

`.github/workflows/macos-check.yml:3` accepts **workflow_dispatch only**, requests
read access to contents, requires no signing secrets and publishes no releases.
The [manual workflow rules](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manually-run-a-workflow)
require the workflow file on the default branch. The ref selected for the run must
also contain the workflow, code and packaging files. A local worktree alone cannot
be dispatched. After the reviewed changes are published, choose **Actions → macOS Apple
Silicon → Run workflow**, select that ref and run it. The CLI equivalent is below.

```bash
# Set REF to the published branch containing this change.
gh workflow run macos-check.yml --ref "$REF"
gh run list --workflow macos-check.yml --branch "$REF"
# Set RUN_ID to the matching run shown above.
gh run watch "$RUN_ID"
gh run download "$RUN_ID" --dir macos-artifacts
```

The [GitHub-hosted runner table](https://docs.github.com/en/actions/reference/runners/github-hosted-runners)
lists the native ARM runner. Use `macos-26` (macOS 26 Tahoe SDK) and log the
image and Xcode version.
The workflow verifies `uname -m`, the Rust host triple and the SDK before building.
If the image changes, keep the same checks when trying `macos-latest`.

1. `.github/workflows/macos-check.yml:12` and `.github/workflows/macos-check.yml:36`
   run two independent jobs with fail-fast disabled and two Cargo jobs each.
2. `.github/workflows/macos-check.yml:47` checks all targets, then builds and tests
   the worker before running the root suite against that binary. Keep the tests in a
   disposable user environment with no personal Keychain data.
3. `.github/workflows/macos-check.yml:66` builds the release executables and checks
   for nonempty generated Metal source. `.github/workflows/macos-check.yml:75` runs
   packaging. `.github/workflows/macos-check.yml:79` uploads
   `FolderFox-macos-arm64-adhoc-<commit>` for 14 days. The bundle can still be inspected
   if the test job fails. Require **both** jobs and a desktop smoke test for sign-off.

### Reproduce on a native Mac

Use a clean checkout, stable native Rust with the Apple Silicon target, full Xcode
with an active macOS SDK, and an isolated test account. Run from the repository root.

```bash
set -euo pipefail
export TARGET=aarch64-apple-darwin MACOSX_DEPLOYMENT_TARGET=12.0
export CARGO_TARGET_DIR="$PWD/target" CARGO_BUILD_JOBS=2 CARGO_INCREMENTAL=0
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 RUST_TEST_THREADS=2
export WORKER=crates/folderfox-preview-worker/Cargo.toml
unset DOCS_RS
test "$(uname -m)" = arm64
rustc -vV | grep -Fx "host: $TARGET"
xcodebuild -version
xcrun --sdk macosx --show-sdk-path
cargo check --locked --workspace --all-targets --target "$TARGET"
cargo check --locked --manifest-path "$WORKER" --all-targets --target "$TARGET"
cargo build --locked --manifest-path "$WORKER" --target "$TARGET"
cargo test --locked --manifest-path "$WORKER" --target "$TARGET" --no-fail-fast
export FOLDERFOX_PREBUILT_WORKER="$CARGO_TARGET_DIR/$TARGET/debug/folderfox-preview-worker"
export FOLDERFOX_CONFIG_DIR="$(mktemp -d "$TMPDIR/FolderFox-tests.XXXXXXXX")"
cargo test --locked --workspace --target "$TARGET" --no-fail-fast
cargo build --locked --release --target "$TARGET" --package folderfox --bins
cargo build --locked --release --target "$TARGET" --manifest-path "$WORKER"
test -n "$(find "$CARGO_TARGET_DIR/$TARGET/release" -name stitched_shaders.metal -size +0c -print)"
packaging/macos/bundle.sh "$CARGO_TARGET_DIR/$TARGET/release" "$CARGO_TARGET_DIR/macos"
```

### Bundle contract and evidence to collect

* `packaging/macos/Info.plist.in:9`, `packaging/macos/Info.plist.in:13` and
  `packaging/macos/Info.plist.in:27` declare the executable, proposed identifier
  `io.github.kitsuneorg.FolderFox`, minimum system and high-resolution support.
  At `packaging/macos/Info.plist.in:37` the usage descriptions explain access to
  [Desktop](https://developer.apple.com/documentation/bundleresources/information-property-list/nsdesktopfolderusagedescription),
  [Documents](https://developer.apple.com/documentation/bundleresources/information-property-list/nsdocumentsfolderusagedescription)
  and [Downloads](https://developer.apple.com/documentation/bundleresources/information-property-list/nsdownloadsfolderusagedescription).
  The plist also declares `NSAppleEventsUsageDescription` for the Terminal/osascript
  automation used by the Homebrew install button. They grant no permissions. Test each
  denial and confirm the identifier before distribution.
* `packaging/macos/bundle.sh:16` reads both versions. `packaging/macos/bundle.sh:34`
  checks executable bits, thin arm64 Mach-O, platform, deployment version and dynamic
  dependencies. Only system frameworks and system libraries are expected. If a third-party
  dependency appears, audit and bundle it explicitly before relaxing that check.
* `packaging/macos/bundle.sh:51` stages fresh copies and a license. It builds
  `Contents/Resources/FolderFox.icns` from ten `sips` renditions of
  `docs/brand/folderfox-512.png` with `iconutil`. Replace the upscaled 1024 px rendition
  with native-resolution artwork before shipping.
* `packaging/macos/bundle.sh:68` signs both helpers first and the outer app last with
  ad-hoc signatures. It verifies the bundle and smoke-tests `--verify-update`
  (`src/updater.rs:431`) and worker EOF. These tests exercise loading without a window.
  The Linux packaging checks used simulated Apple tools. Verify real Apple tool output
  and confirm the signatures again after first launch and a settings change.
* `packaging/macos/bundle.sh:77` creates a ZIP preserving the app and a verified
  compressed DMG with an Applications link. The script prints the fresh staging
  and artifact paths. The current outputs are `FolderFox-<version>-macos-arm64-adhoc.zip`,
  `FolderFox-<version>-macos-arm64-adhoc.dmg` and `SHA256SUMS`. Run
  `shasum -a 256 -c SHA256SUMS` in the downloaded artifact directory. Inspect the
  mounted DMG, copy to Applications and test the ZIP separately. Gatekeeper can reject
  downloaded ad-hoc code. Use a locally built copy for development and retain Gatekeeper
  for release acceptance.

## v0.10.0 distribution plan

The existing triggers and release jobs remain unchanged. `.github/workflows/test.yml:26`
currently tests Ubuntu and Windows. `.github/workflows/build.yml:14`,
`.github/workflows/build.yml:162`, `.github/workflows/build.yml:288` and
`.github/workflows/build.yml:354` build their x64 and ARM64 artifacts before
`.github/workflows/build.yml:420` publishes them. Plugins have a separate release flow
at `.github/workflows/plugins.yml:53`, `.github/workflows/plugins.yml:80` and
`.github/workflows/plugins.yml:103`.

1. Finish the P0 and P1 checks on a physical M-series Mac. Attach the workflow SHA, OS,
   SDK, rustc, test output and a short acceptance matrix for permissions, APFS, SMB, GPU,
   IPC and Finder. Confirm the lowest supported OS with a real launch. Bump versions
   only in release preparation.
2. In a separate reviewed release change, add an arm64 Mac job to the existing release
   dependency graph and require native tests. Limit signing to a protected release
   environment and trusted tagged source. Keep the manual diagnostic job secret-free.
3. Follow Apple's [distribution signing](https://developer.apple.com/documentation/xcode/creating-distribution-signed-code-for-the-mac)
   and [packaging guidance](https://developer.apple.com/documentation/xcode/packaging-mac-software-for-distribution).
   Use a Developer ID Application identity, hardened runtime and secure timestamp.
   Sign every nested helper and bundled library first and the app last with
   `codesign --force --options runtime --timestamp --sign "$IDENTITY"`. Use the minimum
   reviewed entitlements. Verify with `codesign --verify --deep --strict --verbose=2`.
   Produce a new distribution build in a clean staging directory, separate from the
   ad-hoc artifacts.
4. Follow [Apple notarization](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution).
   ZIP the signed .app with `ditto`, submit using
   `xcrun notarytool submit "$ZIP" --keychain-profile "$PROFILE" --wait`, require
   Accepted status and inspect the log. Staple and validate the app via
   `xcrun stapler staple "$APP"` and `xcrun stapler validate "$APP"`. Rebuild the ZIP
   from the stapled app. Create and sign the final DMG, submit it separately and staple
   and validate the DMG. Generate checksums and any project signatures only after all
   bytes are final.
5. Verify the quarantined download on a clean machine, including
   `spctl --assess --type execute --verbose=4 "$APP"`, online and offline launches,
   helper startup and the prior settings directory. Publish the final signed ZIP, DMG
   and checksums as Mac-specific release assets. Keep manual updates until a complete
   signed-bundle updater and tested rollback exist. A failed gate holds the Mac artifacts
   back without changing existing Linux or Windows downloads.
