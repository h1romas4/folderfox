# Developing FolderFox

## Architecture: which crate holds what

The program (`src/`, package `folderfox`) is the window: GPUI views, keys, menus,
themes and the settings types. Everything else lives in crates that know nothing
of GPUI, so a fix there builds and tests without the window.

| Crate (`crates/`) | Holds | Look here when |
|---|---|---|
| `folderfox-core` | translations (`i18n`), paths, hashing, log, perf spans, tags, batch rename, the toolbar and UI switches of the settings (`ui_config`) and other pure rules | a text, a name or a rule comes out wrong |
| `folderfox-index` | file name index, the NTFS MFT parser (`ntfs_scan`; its tests make real images with `mkntfs` and `ntfs-3g` when present), folder sizes, live updates, the optional background agent (`--index-agent`) | search by name misses or keeps old files; the index is stale after FolderFox was closed |
| `folderfox-engine` | listings (`fs`), archives, job queue (`ops`), undo (`history`), trash, clouds (`cloud_vfs`), network places | copying, moving, deleting, undo, archives or a cloud folder misbehave |
| `folderfox-git` | `git` calls and repository data | the Git window shows wrong data |
| `folderfox-media` | format readers (`viewers`), client of the preview worker, thumbnails, photo codecs, text search in files | a preview, a thumbnail or a search in contents fails |
| `folderfox-convert` | "Convert to" and `folderfox convert` | a converted file is wrong |
| `folderfox-services` | plugins, downloads, updates (`updater`), optional programs (`deps`, `player`), language and icon catalogs, likes, settings file and import, problem report, single instance, default file manager, portal, Everything, disk usage tree | any of these fails apart from how it is drawn |
| `folderfox-shell` | the system context menu and preview handlers, dragging files out, wallpaper, accent colour, taking ownership | a tie to the desktop fails |
| `folderfox-ui` | the shared look: scaled sizes, fonts and small widgets (`ui`) | something looks off in every window |
| `folderfox-theme` | colour palettes, design tokens and styles, user theme files | a theme looks wrong or does not import |
| `folderfox-panels` | tags, the shelf, collections, place names, custom actions, time machine, organizing, drive speed test, copy progress | one of these windows fails |
| `folderfox-archive`, `folderfox-cloud`, `folderfox-localsend`, `folderfox-plugin`, `folderfox-preview-protocol` | archive formats, cloud protocols, LocalSend, the words exchanged with plugins and with the preview worker | the format or the protocol itself is at fault |
| `folderfox-win`, `folderfox-dialog`, `folderfox-setup` | Windows calls, the file dialog DLL, the installer | Windows only |
| `folderfox-preview-worker` | heavy decoders in a process of their own (a separate workspace) | PDF, Office, PSD, Figma, STEP or code previews are wrong |

Dependencies go one way: `core` < `index` < `engine` < `media` < `convert` <
`services` < the program (`git` needs only `core`). A crate that needs something from above gets it
through its `hooks::init`, called by `src/engine_hooks.rs` first thing in `main`; a
missing hook panics. The version of the program comes that way too: outside
`src/` do not use `env!("CARGO_PKG_VERSION")` for what the user or a server sees.

`src/main.rs` re-exports the modules of the crates, so `crate::ops` or
`crate::deps` in `src/` is the crate's module. Some files in `src/` only add
the GPUI half and re-export the rest: `updater.rs`, `downloads.rs`, `plugins.rs`,
`plugin_updates.rs`, `settings_file.rs`, `likes_store.rs`, `icon_store.rs`, `i18n.rs`.
Still in `src/` although hardly UI: themes and their catalog (`themes.rs`,
`theme_store.rs`: colours are computed with GPUI types), the session and `apps.rs`.
Of the settings model only `UiConfig` is in `folderfox-core`. `General`,
`Appearance` and `PreviewSettings` stay in `src/settings_schema.rs`: they are
GPUI globals (`impl Global` must be in the crate of the type), `Appearance` also
holds types of `folderfox-theme` and `src/glass.rs`, which depend on GPUI, and
`General` holds preference types declared in `src/`.

### Testing one crate alone

```
cargo test -p folderfox-services              # all tests of one crate
cargo test -p folderfox-services updater      # only those with "updater" in the name
cargo clippy -p folderfox-services --all-targets
cargo check -p folderfox --bin folderfox      # does the program still build with it
cargo test -p folderfox --bin folderfox       # tests of the program itself
```

`folderfox-media` and the program test previews with the real worker. They build it
when needed; `FOLDERFOX_PREBUILT_WORKER=<path>` takes a ready one:

```
cargo build --manifest-path crates/folderfox-preview-worker/Cargo.toml --target-dir target
cargo test --manifest-path crates/folderfox-preview-worker/Cargo.toml --target-dir target
```

Tests that need every source file run with the program: translations of all
texts (`src/i18n.rs`). The guard against new path checks outside `location.rs` is in
`folderfox-engine`, the 2000 line limit in `folderfox-core`. After a change in a
crate run at least these: `cargo test -p folderfox --bin folderfox i18n`,
`cargo test -p folderfox-engine location` and `cargo test -p folderfox-core --test file_size`.

## Plugins

FolderFox plugins are out-of-process JSON-lines programs. The wire protocol
crate is `crates/folderfox-plugin`; the host runtime and local Developer Mode
live in `crates/folderfox-services/src/plugins.rs`, and the settings UI in `src/plugins_ui.rs`. See
[PLUGINS.md](PLUGINS.md) for the manifest reference, protocol messages,
preview/columns/VFS bridges, local sideloading, and the community PR checklist.

## Test data (`dev` feature)

```
cargo run --features dev -- --test-data [DIR]
```

Generates a sandbox (default: `<temp dir>/folderfox-testdata`) and opens it. It
holds every previewable type, broken files, awkward names (Cyrillic, emoji,
240 characters, case collisions, trailing dots), a 30-level tree, a folder with
10 000 files, a sparse 5 GB file, a 30 MB log, symlinks (file, folder, broken,
loop), a read-only file and a git repository with ignored files.

Regenerating wipes only a folder that contains the `.folderfox-testdata` marker;
any other non-empty folder is refused. In a `dev` build the action "Создать
тестовые данные" (no default key, see Settings > Keys) does the same in the
running app and opens the folder in the active pane. Without the feature none
of this is compiled. Note: with `--test-data` the saved session is not restored.

## Profiling with Tracy (`profile` feature)

```
cargo run --profile profiling --features profile
```

The `profiling` build profile is release with symbols and line tables kept:
the plain release build is stripped, and Tracy then shows every sampled
function and call stack as "unknown". Zones are placed with
`prof_scope!("name")` (a no-op without the feature) in `fs::list_dir`,
preview loading and pane rendering. Start a Tracy profiler (the version
matching the `tracy-client` crate that `profiling` pulls in, currently 0.18) and
connect to the running app.

Sampling (the "Statistics" view with every function, not just zones) needs
permission to read performance counters: on Linux run as root or set
`sudo sysctl kernel.perf_event_paranoid=-1` for the session; on Windows run
the app as administrator.

## Heap profile (`dhat-heap` feature)

```
cargo run --release --features dhat-heap
```

`dhat` replaces the global allocator. Quit the app normally; `dhat-heap.json`
is written to the working directory. Open it in the DHAT viewer
(`dh_view.html` from the Valgrind distribution or the online viewer).

## Leaks with valgrind (Linux)

```
scripts/valgrind.sh [args]
```

Builds a debug binary and runs it under `valgrind --leak-check=full`; the
report goes to `valgrind.log`. It is very slow. `scripts/valgrind.supp` hides
known noise from GPU drivers, fontconfig and the display libraries; extend it
with `--gen-suppressions=all` when new foreign reports show up.

## Debug log (`FOLDERFOX_DEBUG=1`)

File operations, drags and drops are logged to stderr. A Windows release
build has no console, so the same lines are also appended to
`%TEMP%\folderfox-debug.log`.

## Keeping test runs off the user's data

`FOLDERFOX_CONFIG_DIR` moves the settings and `FOLDERFOX_INDEX_DIR` the file
name index (the settings folder does not move it).
`FOLDERFOX_NEW_INSTANCE=1` starts beside a running copy.

Tests need none of these: a test binary uses a temporary `folderfox-test-<pid>-…`
folder for settings and the index.

## Operation timings (`FOLDERFOX_PERF_LOG=1`)

In every build, off by default. Each operation writes one line to stderr (on
Windows also to `%TEMP%\folderfox-debug.log`):

```
[perf-op] op=listing ms=12.345 items=10000 bytes=0 outcome=ok
[perf-op] op=job.copy event=start job=3
[perf-op] op=job.copy event=end job=3 ms=850.120 items=1 bytes=536870912 outcome=ok
```

`op` is `listing` (a pane loading a folder), `rows` (sort and filter),
`search.walk`, `search.index`, `search.fzf`, `search.content`, `job.*` (copy,
move, delete, recycle, extract, pack and the other jobs of the progress panel;
`ms` includes waiting in the disk queue), `archive.list` (only when not cached),
`archive.extract`, `archive.extract_all`, `archive.create`, `hash.sha256`,
`hash.all`, `preview_load` or `config_save` (every atomic write of settings,
session and caches). `items` and `bytes` are 0 where they are not counted. The
lines hold no names, paths, addresses or error texts and do not go into problem
reports. New operations use `perf::span("name")`.

## Benchmarks

```
scripts/bench.sh [filter]     # Linux
scripts\bench.ps1 [filter]    # Windows
```

Runs the `#[ignore]` tests named `bench_*` (helper: `crates/folderfox-core/src/bench.rs`, cases in
`src/*_bench.rs`, `crates/folderfox-engine/src/*_bench.rs`,
`crates/folderfox-media/src/*_bench.rs`,
`crates/folderfox-services/src/*_bench.rs`, the git, convert and cloud crates and
`crates/folderfox-index/src/fast_tests.rs`, `ntfs_scan_tests.rs` and `folder_sizes/parallel_tests.rs`) in release and
prints one line each:

```
BENCH hash_sha256_100m p50_us=.. p95_us=.. min_us=.. n=.. mb_s=..
```

`mb_s` is the p50 throughput, MB = 10^6 bytes. Data is generated under
`FOLDERFOX_BENCH_DIR` (default: `bench-data` in the target folder; about 3 GB)
and removed afterwards. The page cache is warm, so these are not cold-cache
numbers. With few samples p95 is simply the slowest one. Compare only results
from the same machine, file system and build profile.

`bench_index` compares the compact and the fast file index on a generated tree
of `FOLDERFOX_BENCH_ENTRIES` entries (default: a million). Memory needs fresh
processes: run `bench_index_memory` with `FOLDERFOX_BENCH_INDEX=<folder>` and
`FOLDERFOX_BENCH_WRITE=fast` (or `compact`) to write an index and report the
peak, then without `FOLDERFOX_BENCH_WRITE` to open and search it.

## Frame times (`dev` feature)

`--features dev` shows a badge in the status bar: frames per second, the
whole frame time (render + layout + paint; under 5 ms means 200+ fps),
element tree time, `list_dir` calls per second and memory. With
`FOLDERFOX_PERF_LOG=1` the same numbers go to stderr once a second, plus the
time of each named part of the frame (`perf::part`: workspace, pane, rows,
sidebar, tabs, toolbar, preview). `FOLDERFOX_PERF_SPIN=1` redraws the window
every frame, `FOLDERFOX_PERF_SPIN=pane` makes the active pane redraw (what
hovering rows does), so steady numbers can be read without touching the
mouse. `FOLDERFOX_NO_VIEW_CACHE=1` draws the panes and the preview uncached,
for comparing.
