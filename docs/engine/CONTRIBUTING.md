# Contributing

The active codebase is the Rust workspace in `engine/`.

## Public scope API compatibility

For [#1374](https://github.com/MillenniumDawn/cwtools-vscode/issues/1374),
retain these two public API shapes; neither needs a deprecation warning:

- `ScopeResult::VarNotFound(String)`: the localization consumer treats it like
  `NotFound`, but removing it breaks callers that construct or match this variant.
- `ScopeLink::ignore_keys` and `ScopeResult::NewScope { ignore_keys, .. }`: the
  in-tree registry creates empty lists, but callers can supply a nonempty list.
  Link resolution copies it into the result. Removing the fields changes both
  struct construction and observable output.

The [public exports](../../engine/crates/game/src/scope_engine/mod.rs),
[link resolution](../../engine/crates/game/src/scope_engine/engine.rs),
[registry defaults](../../engine/crates/game/src/scope_registry.rs), and
[localization consumer](../../engine/crates/localization/src/scope_validation.rs)
show why in-tree usage alone is insufficient. A known external
[lockfile](https://github.com/czxieddan/RHoiScribe/blob/f81682aba26d07d6bae608580803ed15f372863a/Cargo.lock)
references the **predecessor** repository, not proven use of these APIs in this
repository. Private and unindexed downstreams cannot be ruled out. Revisit
removal only with a compatibility decision and a migration path; this note
does not establish a general stability guarantee for all engine crates.

## Local checks

`.pre-commit-config.yaml` at the repo root installs format, lint, and test
hooks for every toolchain. The fixers rewrite the files you stage and the
commit picks up the result; the gates still fail the commit on anything they
can't fix. Commands mirror CI so local failures match it.

- Rust (`engine/`): `cargo fmt` formats the workspace in place (so committed
  code is always rustfmt-clean) and `cargo clippy -D warnings` gates every
  commit; `cargo test --workspace` gates every push (see
  `.github/workflows/ci.yml`).
- TypeScript (`extension/`): `eslint --fix` applies autofixes on
  commit (the same rules as `npm run lint`, `eslint .`).
- Python (`scripts/`, `tests/scripts/`): `ruff check --fix` and `black` reformat/fix on commit;
  `pylint` and `mypy` gate every commit; `pytest` gates every push. All five
  read `pyproject.toml`.

One-time setup:

```sh
pipx install pre-commit          # or: pip install --user pre-commit
pre-commit install --hook-type pre-commit --hook-type pre-push
# The Python checks must be on PATH, in one environment so mypy can see
# pytest's types (the Rust and TypeScript ones come from the repo's own
# toolchains):
uv sync --locked --python 3.12
source .venv/bin/activate  # Windows PowerShell: .venv\Scripts\Activate.ps1
npm install                      # provides eslint via node_modules/.bin
```

The hooks fire only on the files they cover, so a docs-only change runs nothing.
Because the fixers edit your staged files, a commit that triggers one will need
to be run again so the fixed version is the one committed. You can still run the
same commands by hand (`cargo fmt --all` from `engine/`, `npx --no-install
eslint`, `ruff check --fix scripts`, ...) when you want a faster loop. Bypass
the hooks in a pinch with `git commit --no-verify` (use sparingly).

## Running checks by hand

From `engine/`:

When parser output changes, bump `CACHE_VERSION` in
`crates/cache/src/workspace.rs` so unchanged files are reparsed. The parse cache
stores diagnostics in `.cwe` sidecars as well as ASTs in `.cwb` files; version 11
invalidates the speculative unclosed leaf-value quote errors stored by version 10.
Version 14 invalidates files stored without the extra closing brace error.
Changes to the serialized AST also require bumping `FORMAT_VERSION` in
`crates/cache/src/io.rs`. Version 8 stores each distinct key and string value
once per file and refers to it by index; version 7 `.cwb` files are rejected and
rebuilt from source. Version 6 stores comment text as byte ranges into one
pooled buffer per file and keeps the explicit `rgb`, `hsv` and `hsv360` clause
prefixes from version 5; version 5 `.cwb` files are rejected and rebuilt from
source.
Changes to the `.cwe` sidecar bump `ERRORS_FORMAT_VERSION` in the same file.
Version 3 adds the source's content hash and inline-ignore codes; version 2
sidecars are rejected and rebuilt from source. Because the sidecar stores what
`extract_inline_ignored_codes` returns, a change to that output bumps
`CACHE_VERSION` too.

```sh
cargo fmt --all
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo doc --workspace --no-deps --document-private-items
cargo test --workspace
```

Most library crates set `doctest = false` under `[lib]`, so `cargo test` skips
their doc-test pass. Only `error_codes` and `i18n` have Rust doc examples. A
crate that gains a doc example has to drop that line, or the example never runs.
`scripts/workspace_manifest.py` fails CI when one is left behind.

Coverage is optional while we build history, with an 85% line target. It needs
`cargo install cargo-llvm-cov` (CI pins 0.8.7); the script says so and stops if
it isn't there:

```sh
COVERAGE_THRESHOLD=85 python3 ../scripts/coverage.py
```

The command writes `target/coverage/lcov.info`, which is the source for CI and
local review diffs.

The completion builders have focused unit tests in
`lsp/src/completion/builders.rs`. Run them with
`cargo test -p cwtools_lsp completion::builders`; they compare labels, item
kinds and inserted text for value fields and rule keys. For a coverage change,
check the relevant builder arms in the generated LCOV report as well as the
workspace percentage, so an unrelated test cannot hide an unvisited field.

The stdio tests in `lsp/tests/lsp/` (one module per feature, all driven through
`TestServer` in `common/`) assert response contents as well as
request completion. The ignored-file save test consumes the initial open
diagnostics before saving, then checks the fresh empty publication and its
document version. The file-type command test uses empty files to distinguish
rule path matching from indexed instances, and checks the complete fallback
lists for events, scripts, scripted effects and scripted triggers.

## Test fixtures

A fixture one crate uses lives in that crate's `tests/fixtures/`. `testfiles/`
holds only `performancetest2`, the Stellaris mod slice that the parser, cache
and driver tests and a `cwtools_lsp` bench share. It is there for real-world
syntax, not volume, so keep it small. Anything corpus-sized belongs in a bench
that reads the sibling checkouts under `CWTOOLS_PROJECTS`.

No real game rules are committed. A test that needs them calls
`cwtools_test_support::stellaris_config()`, `hoi4_config()`, or `eu4_config()`, which return the
upstream config repo at the commit `rules-pins-v2.json` pins. The first call
fetches that commit with git into `cwtools/test-rules/` under the user cache
dir (`XDG_CACHE_HOME`, `LOCALAPPDATA`, else `~/.cache` on every OS), and later
runs read the cached copy, so the suite needs git and network access once per
pin. A miss that cannot be fetched fails the test and names the commit. Rules a
test's assertions spell out stay inline or in that crate's `tests/fixtures/`.
The engine tests use the HOI4 pin, while the extension follows `master` of the same
repo. The guard and benches read the sibling `cwtools-hoi4-config` checkout.

A helper that tests in more than one crate need belongs in `cwtools_test_support`
(`engine/crates/test_support`), added as a dev-dependency where it is used:
`abs` and `abs_path` for Windows-safe absolute paths, `testfiles()`, the bench
checkout lookup, and the scratch home for spawned binaries.

## Diagnostics guard

The test suite says the code still compiles and behaves. The diagnostics guard
says the *diagnostics* didn't move. Anything that touches the parser, the rule
engine or a validator should run it, because a refactor that was supposed to
change nothing is easy to believe and hard to prove.

It validates the pinned Millennium Dawn mod and diffs the report against a
committed baseline (`scripts/md-baseline.csv`). Why it stays plain CSV is
recorded in
[`DECISIONS.md`](DECISIONS.md).
Run it from the repo root:

```sh
python3 scripts/guard.py md
```

Exit 0 means the report matched. Exit 1 prints what moved: row counts, a
per-code gone/new tally, and the first 40 lines of the diff, with the full diff
written to a temp dir. Re-blessing an existing baseline shows the row counts
and the first 40 diff lines before overwriting it, retaining the full diff in
the same temp dir when rows move. Exit 2 means the run never happened (missing
corpus, missing binary, validator crashed).

Two inputs, both git checkouts, looked for side by side next to this repo
(point `CWTOOLS_PROJECTS` at wherever you keep them):

- corpus: [Millennium-Dawn](https://github.com/MillenniumDawn/Millennium-Dawn)
- rules: [cwtools-hoi4-config](https://github.com/MillenniumDawn/cwtools-hoi4-config), the `Config` directory

Override either on its own with `--corpus` / `--rules` or `CWTOOLS_CORPUS` /
`CWTOOLS_RULES`; `--help` lists the rest. The revisions the baseline was taken
against are recorded in its `#` header, and the script prints the revisions it
actually ran on, so an input that has moved on is visible before you go hunting
through the diff.

### Exact-input comparisons

A normal guard run compares diagnostic rows, even if Git pins differ. For a
strict before/after comparison, use this version of the guard for both runs.
Build the reference and candidate CLI binaries first, then record SHA-256 input
evidence in a temporary baseline that is outside the input roots:

```sh
python3 scripts/guard.py md --bin /tmp/cwtools-reference --no-build \
  --baseline /tmp/cwtools-before.csv --exact-inputs --bless
python3 scripts/guard.py md --bin /tmp/cwtools-candidate --no-build \
  --baseline /tmp/cwtools-before.csv --exact-inputs
```

For a one-shot `--exact-inputs --compare REV` comparison, the guard builds the
reference revision in a temporary worktree and runs both CLIs on the same
inputs; no CSV baseline is needed.

Strict mode fingerprints relative file names, directory structure, and bytes
in the corpus, rules and optional base-game directories, plus the game ID.
Different enclosing Git commits can still compare exactly if these inputs have
not changed. It reports input comparability separately from row parity, and
returns 2 when the inputs differ, change during validation, or the baseline lacks
a fingerprint. The legacy committed baselines and ordinary checks still work
without the flag. Strict comparisons use an empty CLI config and a scratch home
to exclude local config and launcher-discovered parent mods; use them for
self-contained corpora and a CLI that supports `--config`. They read the input
trees twice, excluding top-level Git metadata, and reject symlinks and junctions
instead of assuming where their contents come from. Avoid moving or editing inputs during
the run.

### Stellaris tier

The Stellaris guard runs the rule loader and rule engine over a real mod's
scripted prescripted countries and localization. Its rows are mostly rule-config
and generic field diagnostics, not scope or trigger checks. CI runs it against
the revisions pinned in the committed baseline. Run it locally too when changing
shared rule-engine code, Stellaris dispatch or validation behavior:

```sh
python3 scripts/guard.py stellaris
```

By default it reads `ui-prescripted-countries/` from the sibling
`stellaris-ui-prescripted-countries` checkout and the `config/` directory from
the sibling `cwtools-stellaris-config` checkout. The corpus is pinned to
`hmlendea/stellaris-ui-prescripted-countries` commit
`d28c9fd781c1fc297cd07950aa0cfa4e501105aa`; its repository declares GPL-3.0
and its `LICENSE` is included in the checkout. The rules revision is the
Stellaris commit in `rules-pins-v2.json` (`355458b9ca29f2eeacbee1b0dd5684d66178658a`).
The guard reads only the mod's own tracked subtree, so it does not need a game
installation or the three companion mods named by its README. It does not use
the repository README image or the mod thumbnail. Both checkouts can be placed
elsewhere with `CWTOOLS_PROJECTS`, or individually overridden with
`--corpus` / `--rules` or `CWTOOLS_CORPUS` / `CWTOOLS_RULES`.

Set up the pinned sibling checkouts with:

```sh
git clone https://github.com/hmlendea/stellaris-ui-prescripted-countries.git
git -C stellaris-ui-prescripted-countries checkout --detach d28c9fd781c1fc297cd07950aa0cfa4e501105aa
git clone https://github.com/MillenniumDawn/cwtools-stellaris-config.git
git -C cwtools-stellaris-config checkout --detach 355458b9ca29f2eeacbee1b0dd5684d66178658a
```

`scripts/stellaris-baseline.csv` records the expected diagnostics for those
input revisions. To deliberately update it after reviewing a change, run
`python3 scripts/guard.py stellaris --bless` and explain the changed diagnostics
in the commit message. This pinned report has 56 mod diagnostics across all 26
prescripted-country scripts and 19 rule-config warnings (CW603, CW606 and CW607);
baseline rows keep diagnostic paths and messages, not source text. References provided by the
companion mods can remain unresolved because those mods are not part of this
corpus.

### Vanilla tier

CW113, CW222, CW227, CW229, CW250 and CW500 compare script against the union of
the mod's definitions and the base game's, so without a base game they report
nothing at all and the md baseline never covers them. `cwtools validate` says so
on stderr, and in the `github` and `sarif` reports, but a silent check is still
a check nothing guards.

The second tier fills that in:

```sh
python3 scripts/guard.py vanilla
```

Same script underneath, same flags, same exit codes, against a synthetic base
game, mod and ruleset committed under `scripts/vanilla-fixture/` and a baseline
of its own (`scripts/vanilla-baseline.csv`, 5 diagnostics). No game install, so
it runs anywhere. The fixture is deliberately small: one reference per family
that resolves and one that doesn't, so a change that stops a check reporting and
a change that makes it report everything both move the baseline. Re-bless it the
same way, `python3 scripts/guard.py vanilla --bless`, and say why in the commit
message.

Adding a family to the fixture is the way to keep it honest as more checks go
behind the base-game gate. Run it alongside the md guard for anything that
touches those six codes.

Each baseline records its own corpus and rules revisions and is re-blessed on
its own. CI runs the md and vanilla tiers and reads each one's revisions out of
the header of the baseline it checks against.

When a change is *meant* to move diagnostics, re-bless the baselines it moved
in the same commit and say in the message which codes moved and why:

```sh
python3 scripts/guard.py md --bless
python3 scripts/guard.py vanilla --bless
git add scripts/md-baseline.csv scripts/vanilla-baseline.csv
```

A re-bless that isn't explained in the commit message is indistinguishable from
a regression someone papered over.

The report's `hash` column is dropped on the way into the baseline. That digest
is FNV over `file|code|message|source-line`, and `file` is the absolute path the
validator was handed, so the same diagnostic hashes differently out of two
checkouts. The columns it summarizes are all still in the baseline.

## Fuzzing

Both parsers eat files off the Steam Workshop, which means the input is whatever
someone else's tooling produced. Six targets live in `fuzz/`:

- `parse_string` over `cwtools_parser`, the script parser.
- `parse_loc_text` over `cwtools_localization`. This one reaches further than
  it looks: `parse_loc_text` calls `parse_entry`, which calls
  `parse_loc_elements` on every value, so the `$ref$` and `[...]` Jomini
  command parser is covered too.
- `decode_capped` over the bounded zstd decoder shared by cache readers.
- `with_archived_file` over the `.cwb` reader. An archive that passes the reader
  is also rebuilt into an arena, but the zstd frame carries a checksum, so a
  mutated byte in a seed's compressed body stops at the reader. Only the
  `archive-*.cwb` seeds reach the rebuild checks, and only when they are
  replayed as they are: a clean archive, and one for each kind of damage the
  rebuild refuses. Fuzzing does not derive new damaged archives from them.
  They come from `cargo test -p cwtools_cache --test fuzz_seeds`, which fails
  when a format change leaves them stale; rewrite them with
  `CWTOOLS_UPDATE_FUZZ_SEEDS=1` on that command.
- `read_errors_from_file` over the `.cwe` reader.
- `vanilla_cache_load` over the `.cwv` reader.

`cargo-fuzz` needs nightly. One-time setup:

```sh
rustup toolchain install nightly
cargo +nightly install cargo-fuzz --locked
```

Then, from `engine/`:

```sh
mkdir -p fuzz/corpus/parse_string fuzz/corpus/parse_loc_text \
  fuzz/corpus/parse_rules fuzz/corpus/decode_capped fuzz/corpus/with_archived_file \
  fuzz/corpus/read_errors_from_file fuzz/corpus/vanilla_cache_load
cargo +nightly fuzz run parse_string          fuzz/corpus/parse_string          fuzz/seeds/parse_string
rules_corpus=$(mktemp -d)
cargo +nightly run --locked -p cwtools_test_support --example pinned_fuzz_corpus -- "$rules_corpus"
cargo +nightly fuzz run parse_rules           fuzz/corpus/parse_rules           "$rules_corpus"
cargo +nightly fuzz run parse_loc_text        fuzz/corpus/parse_loc_text        fuzz/seeds/parse_loc_text
cargo +nightly fuzz run decode_capped         fuzz/corpus/decode_capped         fuzz/seeds/decode_capped
cargo +nightly fuzz run with_archived_file    fuzz/corpus/with_archived_file    fuzz/seeds/with_archived_file
cargo +nightly fuzz run read_errors_from_file fuzz/corpus/read_errors_from_file fuzz/seeds/read_errors_from_file
cargo +nightly fuzz run vanilla_cache_load    fuzz/corpus/vanilla_cache_load    fuzz/seeds/vanilla_cache_load
```

The `mkdir` is once per clone. `fuzz/corpus/` is gitignored, so it isn't there
after a fresh checkout, and libFuzzer refuses to start on a corpus directory
that doesn't exist rather than creating one.

The first directory is the working corpus libFuzzer grows, the second is the
committed seeds. For `parse_rules`, the second corpus is the temporary set of
pinned upstream rules generated above. Order matters: new inputs are only
written to the first one, which keeps them out of `seeds/`. Ctrl-C when you're
bored, or bound it with `-- -max_total_time=300`.

A crash writes the input to `fuzz/artifacts/<target>/` and prints the path.
Replay it with `cargo +nightly fuzz run <target> <that-file>`.

`fuzz/Cargo.lock` is committed, and CI checks it with `--locked`. After a
dependency change that reaches the fuzz crate, refresh it from `engine/` with
`cargo +nightly update --workspace --manifest-path fuzz/Cargo.toml` and commit
the result.

### Seeds

`fuzz/seeds/` is committed and holds real `.txt`, `.cwt` and `.yml` files
pulled from `testfiles/`, malformed cache inputs for the reader targets, plus
two regression seeds for crashes that already happened:

- `parse_string/regression_deep_nesting_300.txt`: clause nesting 300 deep,
  past the 256 `MAX_CLAUSE_DEPTH` cap. Unbounded recursion here used to blow
  the stack, which aborts the process rather than returning an error.
- `parse_loc_text/regression_jomini_lone_quote.yml`: `[GetName(')]`. A single
  unpaired `'` in a Jomini param produced a reversed slice range and panicked.

Both are fixed. The seeds are there so they stay fixed. Add a seed whenever a
fuzz run finds something, in the same commit as the fix.

`parse_rules` uses a temporary corpus generated from every `.cwt` file in the
Stellaris and HOI4 checkouts returned by `cwtools_test_support`, so its inputs
come from the exact commits in `rules-pins-v2.json` and are never committed as
copied config files. The staging destination must be empty (`mktemp -d` above
provides one).

### In CI

The `Rust tests, coverage & fuzz seeds` job replays the seed corpus on every PR
that touches the engine, with `-runs=0`, which executes each seed once and exits. It takes seconds and is deterministic.

It is not a fuzzing campaign, deliberately. A long run finds new inputs, which
means it fails on PRs that had nothing to do with the bug, and the failure isn't
reproducible from the PR alone. Run the campaigns by hand, or on a schedule off
the PR path, and commit what they find as seeds.
