# Profiling

See `ARCHITECTURE.md` for the loc system architecture and `BUILD.md`
for build instructions.

## Runtime profiling

The workspace is instrumented with [`tracing`](https://docs.rs/tracing); the
subscriber and its helpers live in the `cwtools_profiling` crate. It is off by
default and turns on when either of these is set, so normal runs stay quiet:

- `RUST_LOG`: standard env-filter (e.g. `RUST_LOG=cwtools_validation=info`).
  Output goes to **stderr** so it never corrupts the LSP's stdout JSON-RPC
  channel.
- `CWTOOLS_PROFILE`: turn on the profiling report (span timings at `info` plus
  RSS samples at phase boundaries) without spelling out a filter. Truthy values:
  `1`, `true`, `yes`, `on`. The LSP owns stdout for JSON-RPC and the VS Code
  client never drains the server's stderr, so in the LSP the output is routed to
  a bounded in-memory ring buffer (4 MB, oldest bytes dropped) and a span summary
  instead of stderr; the client fetches both with the export-profiling-log
  command (see below). The CLI writes it
  to stderr, next to its `[profile]` RSS report. With both variables set,
  `RUST_LOG` picks the filter and each binary keeps its own destination. Each
  `rss sample` event in the LSP log has a `phase`, the current `rss` and
  `process_peak_rss`, both in MiB. A value the platform does not report reads
  `unavailable`, never `0.0 MiB`; only Linux
  reports them today. `process_peak_rss` is the process-lifetime high-water mark
  (`VmHWM`), not a peak for the phase. The kernel updates it lazily, so a later
  sample can read a few MiB below an earlier one; read it as approximate. A rise between two
  consecutive samples places a new peak in the step between them. A workspace
  scan that runs to the end, quiet or not, logs `workspace_scan_start`,
  `parse_collect_start`, `parse_collect_done`, `index_merge_done`,
  `vanilla_done`, `localisation_done`, `validation_done`, `publication_done`,
  `parsed_files_dropped`, `workspace_scan_done` and `after_trim` in that order.
  Each `*_done` sample also starts the next step, and `publication_done` and
  `parsed_files_dropped` bracket the release of the parsed trees. A quiet scan
  skipped on an unchanged fingerprint logs only `workspace_scan_start`.

### The exported log

In the LSP the export has two parts, each with a header line. First comes a span
summary. It lists, for each span name, how many times the span closed, the total
time it was open and the longest single close. Below that are the ten slowest
single closes, each with the span's fields (cut to 160 bytes) and the seconds
since profiling started when it closed. Then comes the raw log tail, the newest
4 MB, with a count of the older bytes it dropped.

The summary does not roll over, so a slow startup or edit is still reported hours
later, after its raw lines are gone. It has one row per span name in the code and
never keys on a file, URI or request, so it stays small however long the session
runs. Times are open time: span creation to close, busy plus idle, so a span that
waits at an `.await` counts that wait. The raw lines still give the busy and idle
split. A span that has not closed by the time of the export is not counted. The
summary is only kept in the LSP under `CWTOOLS_PROFILE`; the CLI writes straight
to stderr. Each close costs one lock and a map update, and the fields text is
copied only for a close among the ten slowest.

## Startup with managed rules

From `engine/`, run `cargo bench -p cwtools_lsp --bench startup` with the same
checkouts as `scan_memory`. It starts the real server with English localization
and no configured base game. Each cold run starts with empty rules and parse
caches. The bench moves a staged copy of the rules into place after initialization,
then requests a reload after the old first scan or immediately with deferral.
Each warm run restarts on the preceding run's caches. The bench prints phase
times, scan counts and time from `initialize` to the last workspace diagnostics
notification, and compares the final diagnostics by URI. It excludes the network,
the extension host and VS Code rendering. Cold refers to CWTools caches, not the OS.

The extension requests deferral only for an empty managed checkout. A failed or
slow download gets a limited scan after five seconds. A later successful checkout
needs a second scan because rules can change both file discovery and validation.
A cached pin starts immediately and rescans only if the pin changes. A manual
rules folder has no background fetch. Live rule edits still trigger a reload.

## Scan memory by phase

From `engine/`, with the corpus and rules checkouts found the way the other
benches find them:

```sh
cargo bench -p cwtools_lsp --bench scan_memory
```

It starts the real server with `CWTOOLS_PROFILE=1` on a fresh cache and scratch
home, so the scan is cold. After the scan it fetches the profiling log and prints
the scan wall time, the corpus and rules git revisions, and one line per
`rss sample` in order. Compare runs only when the revisions, the cache state and
the language lane match.

By default the server loads English localisation only, which is what the
extension sends unless `cwtools.localisation.languages` is changed. Set
`CWTOOLS_SCAN_LANGUAGES=all` to load every language the corpus ships; the
`langs:` line in the header says which lane ran. On Millennium Dawn the
all-languages lane adds about 2 s and 500 MiB of peak RSS, nearly all of it in
the localisation step.

The `loc_display_start` and `loc_display_done` samples surround the primary
localisation display collection before parent and vanilla fallback merges. The
bench labels the display evidence present only when it sees one timing event
and one numeric current-RSS sample at each boundary. This is distinct from the
normal scan-phase evidence status. RSS is process-wide, not allocation ownership;
process peak is a lifetime high-water mark, not a transient peak or retained
allocation count. The timing event records elapsed milliseconds.

It also sets `RUST_LOG=cwtools::profile=info`. Without it, the `info` default
buffers a span line for every file, which overflowed the 4 MB log on a cold
Millennium Dawn scan and dropped everything before `validation_done`. The bench
stops with an error when the log does not open with `workspace_scan_start`.

### Require evidence for benchmark comparisons

For either real-MD benchmark, set `CWTOOLS_BENCH_STRICT=1` when collecting
evidence:

```sh
CWTOOLS_BENCH_STRICT=1 cargo bench -p cwtools_lsp --bench scan_memory
CWTOOLS_BENCH_STRICT=1 cargo bench -p cwtools_lsp --bench completion_md
```

A selected run emits `benchmark_evidence name=<target> status=<missing|invalid|complete> samples=N`.
Unconfigured roots are `missing`. Invalid roots, incomplete observations, or
missing measurements are `invalid`. Strict mode fails the invocation unless
the status is `complete`; a successful non-strict exit alone is not evidence.
For `scan_memory`, samples count numeric current and peak RSS pairs and a
complete run must reach the scan-completion phase. For `completion_md`, the count
is the number of matched successful requests and timings; all four positions
must run cold and warm for complete evidence. Use the guard-pinned MD corpus;
a changed or moved sample line is rejected rather than timed as another context.
These checks do not compare
machine, corpus, rules, toolchain, or cache state for you.

## Scheduled runtime measurements

`.github/workflows/runtime-bench.yml` runs one bounded synthetic workload on a
weekly schedule and on demand, never on the PR path, and keeps the result as a
build artifact for 90 days. `build-bench.yml` answers what a clean compile costs
and how large the binaries are. This workflow measures no compilation, restores
no target directory, and sets no threshold: the artifact is the record, not a
gate.

The workload is the `completion_synthetic` Criterion group in
`engine/crates/lsp/benches/completion.rs`, which builds its ruleset, type index
and scope registry in the bench source. The job therefore needs no corpus
checkout, no rules checkout and no game install. `scripts/build/runtime_bench.py`
runs it with `--locked`, 30 samples, a 1 s warm-up and a 3 s measurement per
benchmark, plotting off, and points `CRITERION_HOME` at a directory the run
creates, so no earlier file or restored cache can be recorded as its output. It
refuses an output directory that already exists rather than reusing one. It also
drops every `CWTOOLS_*` variable before the bench starts: inheriting
`CWTOOLS_CORPUS` or `CWTOOLS_RULES` would mean measuring something else, and
`CWTOOLS_PROFILE` would add spans to the loop.

The artifact holds Criterion's own `estimates.json`, `sample.json` and
`benchmark.json` trees under `criterion/`, the bench's console output, and a
small `runtime-bench.json` manifest saying what they belong to:

- the source revision, and whether the tree was modified
- `rustc -Vv` and `cargo -V` verbatim: release, commit hash, host and LLVM
  version, plus the bench profile
- the runner label, architecture, CPU count and CPU model
- the workload: package, bench target, group, filter, the SHA-256 of
  `engine/crates/lsp/benches/completion.rs`, and `external_inputs: []`
- the configuration: sample size, warm-up and measurement time, the exact
  command, `CARGO_TARGET_DIR`, the build-cache policy, and which environment
  overrides were dropped. The policy is `disabled` under GitHub Actions, where
  the workflow restores no target directory, and `unknown` anywhere else: no
  run claims a cache state it did not observe
- the benchmarks Criterion recorded and their sample counts

The run fails when Criterion recorded nothing, when a benchmark falls outside
the configured group, when a benchmark has no estimates, when its `sample.json`
is missing or unreadable, when iterations and timings do not pair up, or when it
took fewer than the configured samples. An empty or half-written record is never
reported as complete. Compare two runs only when the source revision, toolchain,
runner and configuration match. The measurement is a component timing over
synthetic fixtures, not editor latency.

Reproduce a run locally from the repository root, with the arguments the
workflow passes and a directory that does not exist yet:

```sh
python3 scripts/build/runtime_bench.py --output "$HOME/runtime-bench-run-1" \
  --runner-label local
```

A local run on a modified tree records `dirty: true`, which is what keeps it
from being read as a scheduled one later.


## Run a profiled validate

```plaintext
CWTOOLS_PROFILE=1 cargo run --release -p cwtools_cli -- \
  validate --game hoi4 --directory <mod> --rules <config>
```

With `CWTOOLS_PROFILE=1` or `RUST_LOG=info` the subscriber prints a span-close
line to stderr for every instrumented hot path, with its busy/idle time. The
instrumented paths today:

- `parse_string` (parser) — one span per file parsed
- `collect_type_instances` (index) — one span per file indexed
- `TypeIndex::merge` (index) — one span per file merged into the type index
- `load` (index, `vanilla_cache`) — the vanilla cache read at startup
- `post_process` (rules) — the single ruleset post-processing pass
- `validate_ast_with_loc` / `validate_prepared` (validation) — one span per file validated. `validate_prepared` also covers the cancellable and use-tracking runs, with a `tracked` flag and an `outcome` of `complete` or `cancelled`
- `count_and_validate_children` / `validate_leaf` / `validate_alias_usage` (validation, TRACE) — one span per block, leaf, or alias usage. Off under `RUST_LOG=info`. Set `RUST_LOG=cwtools_validation=trace` to attribute time to a phase inside the file.
- `merged_rules_for_type` (validation) — one span per typed definition's subtype merge
- `parse_and_validate` (lsp): one span per validation of an edit, open, save, close or watched file, whichever entry point runs it. It carries the `trigger` and an `outcome` of `complete`, `cancelled` or `superseded` (a newer version, or an open buffer, took over). A cancelled or superseded run still closes its span, so read `outcome` before counting it as work done. A span with no `outcome` was dropped before it returned
- `index_parsed_file` (lsp): one span per file index replacement, from a scan or an edit. Under an edit it nests inside `parse_and_validate`
- `semantic_tokens_full_impl` / `semantic_tokens_full_delta_impl` / `semantic_tokens_range_impl` (lsp) — one span per semantic-tokens request
- the other request and scan entry points (lsp) — `did_open`/`did_change`/`did_close`, `completion_impl` and the completion builders under it, `debounced_validate`, `validate_entire_workspace_inner`, `rebuild_and_publish_loc`, `did_change_watched_files_impl`

Filter to a single crate to cut noise:

```plaintext
RUST_LOG=cwtools_validation=info cargo run --release -p cwtools_cli -- validate ...
RUST_LOG=cwtools_index=info,cwtools_rules=info cargo run --release -p cwtools_cli -- validate ...
```

(Diagnostics go to stdout; the trace output goes to stderr, so redirect with
`2> trace.log` to capture timings separately.)

## CLI per-phase timings

Independent of the tracing subscriber, `cwtools validate` prints coarse
per-phase timings on stderr when `CWTOOLS_TIMINGS` is set (any value). Each line
contains `[t] <phase> <elapsed>` for the three top-level stages: `load` (the whole
`Session::load`: rules, discovery, indexing, loc, registry), `validate-config`
(the file validation pass), and `validate-loc` (loc-project diagnostics). Use it
for a quick where-did-the-time-go read without pulling in the full span output:

```plaintext
CWTOOLS_TIMINGS=1 cargo run --release -p cwtools_cli -- validate --game hoi4 ...
```

## Manual parser and corpus probes

The `cwtools_cli` `md_bench` example walks six script directories from a
Millennium Dawn checkout and prints the file and AST leaf counts for each, then
one total discover-and-parse time. It keeps the parsed batches alive and waits
ten seconds at the end so a developer can inspect resident memory. From
`engine/`, run it with an explicit checkout:

```plaintext
CWTOOLS_CORPUS=/path/to/Millennium-Dawn \
  cargo run --release -p cwtools_cli --example md_bench
```

If `CWTOOLS_CORPUS` is unset, the example looks for `Millennium-Dawn` under
`CWTOOLS_PROJECTS`, or beside the repository when that is unset too.

The parser crate's `probe` example prints the AST and parser errors for a few
small hard-coded inputs. Edit those inputs in
`engine/crates/parser/examples/probe.rs` to isolate a parser behavior, then run
it from `engine/`:

```plaintext
cargo run -p cwtools_parser --example probe
```

These examples are quick inspection tools, not repeatable performance
benchmarks. For before/after claims, use a Criterion bench with frozen inputs
and interleaved runs.

## Add a new hot path

Put `#[tracing::instrument(skip_all)]` on the function (use `skip_all` so large
args aren't formatted), and make sure the crate has `tracing` in its
`Cargo.toml` (`tracing = { workspace = true }`). It shows up under
`RUST_LOG=<crate>=info` automatically. Per-call inner loops (one span per
leaf or block) should be `level = "trace"` so an `info` profile stays a
per-file picture.

## Request queue wait

A request that arrives behind a document edit waits for that edit before it
runs. The LSP transport times that wait apart from the handler, so a queued
request no longer looks like a slow one. These are `info` spans in
`cwtools_lsp`, so they show up under `CWTOOLS_PROFILE`. They record the method
name and an outcome, never params, URIs or document text.

- `lsp_request{method}` opens when the transport receives a request and closes
  when its response is ready. `time.busy` plus `time.idle` is the time from
  dispatch to completion. `outcome` is `ok`, `error`, `cancelled` or
  `panicked`. A request the client cancels, or whose future is dropped at
  shutdown, is `cancelled`.
- `notification_wait` is a child of `lsp_request`. It covers the wait for the
  notifications that came before the request, and its `time.idle` is that wait.
  `outcome` is `released`, or `cancelled` when the request was cancelled while
  it was still waiting.
- The handler's own time is the request total minus `notification_wait`. The
  request's `time.busy` is only the time spent polling it, so it is not the
  handler time when the request waited. The handler's other spans, such as
  `completion_impl`, nest under `lsp_request` and are timed on their own.
- `lsp_notification{method}` opens when the transport receives a document
  notification and closes after its body finishes. It has two children.
  `notification_queued` runs from handing the job to the queue until the worker
  starts it, which includes the wait behind earlier notifications.
  `notification_body` is the time spent running it.

A hover that sat behind a slow `didChange` looks like this. The wait is nearly
all of the total, and the request itself did little:

```plaintext
lsp_request{method=textDocument/hover}:notification_wait{outcome="released"}: close time.busy=11.6µs time.idle=121ms
lsp_request{method=textDocument/hover outcome="ok"}: close time.busy=144µs time.idle=121ms
```

Each ordered notification adds three close lines to the 4 MB profile buffer,
and each request adds one or two.

## What to look for (runtime)

- A `parse_string` or `validate_ast_with_loc` span that dominates total time points at a
  pathological file (huge or deeply nested).
- `post_process` time scales with ruleset size; it runs once, so a large number
  there is a one-off cost, not per-file.
- `collect_type_instances` adds up across files; if indexing is slow, that's the
  span to drill into.

## Per-workspace ignore globs

The LSP workspace walk consults three lists, layered in this order:

1. **Engine baseline (always on)**: toolchain junk (`.git`, `.claude`, `target`, `.vs`,
   `node_modules`, `bin`, `obj`, `out`, `dist`, `.idea`, `.vscode`, plus `resources`
   at the workspace root only, since a nested `common/resources/` is game content),
   free-form text files (`Changelog.txt`, `README.txt`, `LICENSE.txt`,
   `README.md`, `LICENSE.md`, `*.md`) and HOI4's coordinate lists
   (`map/buildings.txt`, `map/unitstacks.txt`). These are hard-coded and cannot be
   disabled per-workspace — they exist because matching them otherwise
   wastes validator time on files that almost never contain script.
2. **User file globs**: forwarded by the extension from `cwtools.ignore_patterns`
   and `cwtools.errors.ignorefiles` (in `settings.json`) into
   `initializationOptions.ignoreFilePatterns`. Re-read on every
   `workspace/didChangeConfiguration`.
3. **User directory globs**: same key handling, `initializationOptions.ignoreDirectories`.
   The VS Code extension has no setting feeding it today; another client can send it.

Both user lists default to empty and extend (not replace) the engine
baseline.

A pattern with no separator names a file or directory, and matches it at any
depth: `*.md`, `Changelog.txt`, `temp*`. A pattern with one addresses a place in
the tree, and is matched against the path relative to the mod or workspace root:
`common/**/*.txt`, `**/skip.txt`, `gfx/interface/`. There, `*` and `?` stay
inside a single name while `**` spans any run of directories (including none), a
leading `/` is the root the path is already relative to, and a trailing one
covers everything below. Windows separators are accepted in a pattern and read
the same way.

The CLI exposes the same two lists as repeatable flags:
`--ignore-file GLOB` and `--ignore-dir GLOB`, on `validate`, `fix`, `format` and
`loc`.

A script over 64 MB is not read. The CLI names it in a warning and exits with 3, the
server names it in its log.

## Workspace parse cache (status)

Two pieces:

**3a (in-memory pass-through) — shipped.** The LSP full-workspace scan runs
two passes over every file. Pass 1 parses to populate the type index, then hands
its `Vec<Option<ParsedFile>>` to validation in pass 2. The ASTs are dropped before
the profile/RSS-summary block. Net effect: ~4-6s shaved off the scan,
steady-state RSS unchanged.

**3b (on-disk persisted) — shipped.** The LSP and CLI share the parse cache
under `<cache_dir>/parse-cache/<root-fingerprint>/`, one namespace per
mod/workspace or base-game install. Each entry contains a self-contained `.cwb`
AST and a sidecar (`.cwe`) with the recovered parse errors, the source's content
hash and its `# cwtools-ignore` codes. Loading interns its strings into the
current process's `StringTable`.

`<cache_dir>` is the LSP's `cacheDir` initializationOption when the client sends
one. Otherwise, and always for the CLI, it is `XDG_CACHE_HOME/cwtools`, else
`%LOCALAPPDATA%\cwtools`, else `~/.cache/cwtools` (`~/Library/Caches/cwtools` on
macOS), else a temp dir. The base-game index (`.cwv`) lives under the same root.
The fingerprint covers the game, the workspace root and the cache format
version. The ruleset is not in it: a `.cwb` entry is a parsed AST and `.cwt`
rules cannot change how a script file parses, so editing the rules keeps the
cache warm.

On Unix, disk-file entries use the path, mtime, size, device, inode, and ctime, so a
warm hit parses nothing and reads no source, in the CLI load or the LSP scan.
The CLI still reads a file to print the source lines of its diagnostics. The LSP takes the
content hash it uses to match fixable edits to a buffer, and the inline-ignore
codes, from the sidecar. It still stats each file and charges that size against
the scan byte budget. A miss, or a file whose key cannot be read, reads the
source, parses it and rewrites the entry. Inline scripts under
`common/inline_scripts/` are reloaded from the cache the same way each scan.

Windows has no path key, so both binaries read every file and look the cache up
by content hash. Stable `std` offers no file id (`file_index` and
`volume_serial_number` are behind `windows_by_handle`) and no ChangeTime
(`windows_change_time`). Creation time is not an identity, because NTFS tunneling
can give a recreated file its old one, and a write time can be set back. A
same-size edit with a restored mtime would then serve a stale AST, which the Unix
key catches through ctime.

The CLI caches both indexing and validation, but still drops the first
AST set before localisation indexing to keep the large-workspace memory bound.
A stale `.cwv` rebuild reuses the base-game install's entries, parsing only its
new or changed source files.

## Benches for indexing and edits

Run these from `engine/`, with the corpus and rules under `CWTOOLS_PROJECTS`. They time one
component each, so a gain here is not the same gain in the editor.

| What it times | Command |
| --- | --- |
| Localisation index build | `cargo bench -p cwtools_driver --bench workspace_load -- loc_index` |
| Replacing one file's index entries, as an edit does | `cargo bench -p cwtools_lsp --bench validate -- index_parsed_file` |
| Collecting type references for one file | `cargo bench -p cwtools_lsp --bench validate -- collect_clear_file_index_file` |
| Reference sites of open documents | `cargo bench -p cwtools_lsp --bench validate -- open_references` |

Localisation file records have storage tests instead of a bench:
`cargo test -p cwtools_lsp loc_locations` and `cargo test -p cwtools_lsp churn -- --nocapture`.

Build each revision in its own target directory. Reusing one across worktrees can bench a
stale binary. [What was measured and decided](DECISIONS.md) lists the ideas that did not pay off.
