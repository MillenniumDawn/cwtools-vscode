# What was measured and decided

Read this before you retry an optimization or a cleanup. Each entry says what was
tried, what the measurement showed and what would change the answer. The full reports,
with setup and raw numbers, are in git history: open
[`docs/engine` at `6b26f5e3`](https://github.com/MillenniumDawn/cwtools-vscode/tree/6b26f5e3/docs/engine)
and look for the file named at the end of the entry.

Add an entry here when a measurement ends in "no". A change that was kept is explained
by its code and its pull request, so it needs no entry.

## Tried and not kept

**One walk for typed references and alias keys** (#481, PR #1090). Collecting both in one
pass over the file stayed within the baseline's own variation (about 570 to 600 µs per
generated file). The extra traversal code bought nothing. Bench:
`cargo bench -p cwtools_info --bench residual_walks`. Report: `ISSUE_481_INFO_SERVICE_WALK_BENCHMARK.md`.

**Sizing the cache decode buffer up front** (#1094, PR #1103). No measurable difference
(-0.21%, less than the noise), and today's `.cwb` files do not record their decoded size
anyway. A file that declares one could reserve up to 128 MiB at once. The same goes for the
`.cwv` decoder. Report: `ISSUE_1094_CACHE_PREALLOC_MEASUREMENT_2026-10-21.md`.

**Releasing the index lock before validating** (#868, PR #1091). Validating against a
snapshot cuts the wait of a hover queued behind a writer from about 374 ms to under 1 ms.
It also means the next index write copies the whole index while the snapshot is held. On a
base game plus Millennium Dawn that first write costs 33 ms and about 40 MiB more RSS in one
run. Still open: the wait and the memory in a real editor session on a full mod. Benches:
`cargo bench -p cwtools_driver --bench snapshot_clone`. Reports: `ISSUE_868_*.md`.

**A smaller diagnostics baseline.** Gzip shrinks the checkout by 96% but Git's own
storage by only 11%, and a changed row can no longer be reviewed in the diff. Counts or
hashes per code hide which row moved. `scripts/md-baseline.csv` stays plain CSV, and
`guard.py --bless` prints what changes before it writes. Report: `DIAGNOSTIC_BASELINE_STORAGE.md`.

**Merging look-alike helpers** (#914). `pos_in_range` and `valueclause_bodies` have two
small copies each, and sharing them would add public API to a lower crate. The two
`with_leaf_value_str` are not the same: they treat a block value differently, and the
`index` one runs its callback under the string table's read lock. The two
`localisation_paths` differ in how they log. Report: `ISSUE_914_HELPER_OWNERSHIP.md`.

**Another format for the parse cache** (December 2026). A warm check of Millennium Dawn reads
its 7,806 cache files twice. Unpacking them (78 MB to 389 MB) takes about 0.5 s of CPU time
per pass, out of 13.4 s for the whole check. LZ4 takes 40% of that time but doubles the files
to 157 MB. Faster zstd levels grow them by 60% or more for less gain. Unpacking in one call
with a reused decoder cut CPU time by 3% and left the 4.7 s wall time unchanged within the
noise. Reordering the fields of `CachedLeaf` drops 16 bytes of padding from each (64 to 48)
and saved about 5% of a pass. The larger cost is the second read. It is there because the
parsed scripts are dropped between indexing and validation to save memory.

**Loading localisation while the scripts are indexed** (December 2026). Both phases already use
every core, so running them side by side on Millennium Dawn saved about 3% of a 4.6 s check
on four cores, close to the noise. Peak memory went from 1,460 MB to 1,840 MB, because the
parsed scripts and the localisation are then in memory together.

## Open questions

**More threads for the LSP tests** (#1025). Locally 16 test threads take 7.5 s instead of
21.4 s and use about 425 MiB instead of 130 MiB. Line coverage then varies by a few lines
between runs, and nobody has tried it on Windows or macOS. CI keeps the default until
someone does. For a local run:
`cargo test -p cwtools_lsp --test lsp -- --test-threads=16`. Reports:
`TEST_PERFORMANCE_2026-10-18.md`, `ISSUE_1025_CROSS_PLATFORM_VALIDATION.md`.

**Folder moves on Windows** (#1097). On Linux, moving a populated folder into the workspace
sends one event for the folder and none for its files, so the server walks a created folder
itself, up to 10,000 entries. What VS Code sends on Windows was not measured. Report:
`ISSUE_1097_FOLDER_EVENTS.md`.
