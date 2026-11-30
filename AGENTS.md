# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository. `AGENTS.md` and `CLAUDE.md` are the same document; change one and copy it to the other.

## Project Overview

CWTools MD Edition is the Millennium Dawn fork of the CWTools VS Code extension. It provides language services for Paradox Interactive game modding, supporting games like Stellaris, Hearts of Iron IV, Europa Universalis IV, Crusader Kings II/III, Victoria 2/3, and Imperator: Rome. The extension offers syntax validation, autocomplete, tooltips, localization checking, and visual graph analysis for game scripts.

## Architecture

Both halves live here: a VS Code extension with a TypeScript client, and the Rust language server it drives.

### Server

- `engine/` is the Rust workspace and the whole engine. It builds `cwtools-server`, the standalone LSP binary the extension launches over stdio, and `cwtools`, the batch CLI.
- The workspace shape: `parser` builds the AST, `rules` loads the `.cwt` config, `index` builds the cross-file lookups, `validation` is the rule engine plus the per-game validators, and `driver` is the shared load-and-validate pipeline both binaries call. The CLI is batch (one `Session` per run); the LSP keeps its own incremental state and does not use `Session`.
- Start with [ARCHITECTURE.md](docs/engine/ARCHITECTURE.md) for the crate map and the CLI-vs-LSP split, and [ERROR_CODES.md](docs/engine/ERROR_CODES.md) for what a CWxxx code means.
- Run the CLI from source with `cargo run -p cwtools_cli -- validate --game hoi4 --directory <mod> --rules <rules>/Config`.

### Frontend (TypeScript)

- **Extension host** (`extension/src/host/`): VS Code extension host and commands
- **Webview** (`extension/src/webview/`): Graph visualization using Cytoscape.js
- **Test suite** (`extension/test/`): Node and extension-host tests plus sample workspaces
- **Package inputs** (`extension/package/`): VS Code manifest, localization, grammars, themes, and snippets

### Guards and corpora

- `python3 scripts/guard.py md` and `scripts/md-baseline.csv` are the diagnostics regression gate against a pinned real mod (Millennium Dawn). `python3 scripts/guard.py vanilla` and `scripts/vanilla-baseline.csv` are the tier over a committed synthetic base game, for the checks that need one (CW113, CW222, CW227, CW229, CW250, CW500).
- Two sibling checkouts matter, expected next to this repo (override the location with `CWTOOLS_PROJECTS`): `cwtools-hoi4-config` holds the `.cwt` rules, which are not bundled, so a behavior change is as likely to belong there as here; `Millennium-Dawn` is the pinned corpus the guard validates.
- No real game rules are committed. The engine tests that read them call `cwtools_test_support::stellaris_config()`, `hoi4_config()`, or `vic3_config()`, which fetch the upstream config at its `rules-pins.json` commit into the user cache dir (`cwtools/test-rules` under `XDG_CACHE_HOME`, `LOCALAPPDATA` or `~/.cache`) on first use, so `cargo test` needs git and network access once per pin. That HOI4 pin is the upstream repo installed extensions fetch, not the sibling `cwtools-hoi4-config` checkout the guard and benches read.

### Build System

- **Build orchestrator** (`scripts/build/build.py`): builds and deploys the Rust server, compiles the client, packages and publishes the vsix. No .NET toolchain is involved.
- **TypeScript compilation**: `tsc` type-checks and emits the per-file client output (which the tests run against); `esbuild` (`scripts/build/esbuild.py`) bundles the two shipped artifacts: the extension host (`extension.js`) and the webview graph (`graph.js`).
- **Release packaging**: Assembles `dist/extension/` from checked-in package inputs and generated binaries, then creates `.vsix` files under `artifacts/vsix/`. The client is bundled, so `node_modules` is excluded by `extension/package/.vscodeignore`.

## Development Commands

### Building

```bash
# Windows
./build.cmd quick

# Unix/Linux
./build.sh quick
```

### TypeScript Client

```bash
npm install
npm run compile    # tsc + esbuild (bundle extension + webview)
npm run check      # host-test inventory, typecheck + lint
npm test           # Node unit tests (same as npm run test:node)
```

The Rust server builds from the in-repo `engine` workspace. Set `CWTOOLS_RUST_WORKSPACE` to build from another checkout.

### Available Build Commands

Run as `npm run build -- <command>` or `./build.sh <command>`:

- `quick`: Build the server + client for local development
- `package`: Package a vsix without publishing
- `package-prebuilt`: Package server binaries already staged by CI, no publish
- `publish-prebuilt`: Publish the vsixes `package-prebuilt` produced
- `release`: Push a `v*` tag; `publish.yml` picks it up through its tag trigger and builds, smoke-tests, and publishes
- `release-prebuilt`: `package-prebuilt` followed by `publish-prebuilt`
- `clean`: remove the Rust target directories and stale VS Code test downloads (`-- --dry-run` to size them first). Host test runs prune their own downloads

### Testing

Two test layers. `npm run test:node` (also `npm test`) runs the fast node-only unit tests under `extension/test/unit/`: pure logic and package invariants on the shared `vscode` stub. The rest run in a real extension host against the real server and are picked by label from `.vscode-test.mjs`: `npm run test:smoke` covers activation and the graph panel, and `npm run test:host` adds diagnostics, hover and completion. A module that takes more than a few lines of faked VS Code to test belongs in the host layer, not behind a mock in the node layer. Linux CI runs Node coverage before building the server and client in the same job. It then runs `vscode-floor`, `rules-sync`, `watched`, `parent-language`, `gate-descriptor` and `gate-disabled`. Host coverage runs `host` (including smoke, hover and completion), `live`, `restart`, and `multi-root` under coverage.

Every host label and host-coverage run goes through `scripts/build/hosttest.py`. Labels use separate VS Code profiles and `--new-window` to prevent restored windows from running tests in another workspace. Automated host tests currently require Linux and fail closed when no headless backend is available. The default is `xvfb-run -a`; the launcher removes inherited desktop variables and pins Electron to X11. `CWTOOLS_TEST_DISPLAY=ozone` opts into Electron's headless Ozone backend on Linux. macOS and Windows automated host runs are unsupported and fail closed. `npm run test:native` is an explicit local-only visible-window runner for debugging and is rejected in CI. Direct `vscode-test` CLI launches also fail closed unless run through the wrapper.

Single test: `npx --no-install vitest run extension/test/unit/engine.test.ts -t 'name'` for the node layer; for the host layer, `npm run compile` then `node scripts/build/python.mjs scripts/build/hosttest.py --label smoke --grep 'name'` (unrecognized arguments pass through to `vscode-test`). Watch mode: `npm run test:node:watch`.

Coverage: `npm run test:coverage` (the `host`, `live`, `restart`, and `multi-root` labels together, needs a built server binary; V8 coverage into `coverage/`) and `npm run test:node:coverage` (into `coverage-node/`). CI calls `scripts/build/host_coverage.py --skip-compile` after its development build so coverage reuses the compiled client, then `scripts/build/coverage_summary.py` renders Rust, host, Node and Python into the PR comment. The host and node runs cover disjoint modules (engine.ts and executable.ts are vitest-owned, and `HOST_COVERAGE_DROPS` in `scripts/build/coverage_metrics.py` keeps them out of the host report).

Host suites must not import extension modules directly: the host runs the esbuild bundle, so a direct import is a second copy of the module. Reach the extension's own modules through its activation API (`graphPanelModule()` in `extension/test/support/utils.ts`).

### The Python helpers

`scripts/` and `tests/scripts/` are their own toolchain: ruff, black, pylint, mypy, pytest and coverage.py, configured in `pyproject.toml` and locked completely in `uv.lock`. Use uv 0.13.7 or later and `uv sync --locked --python 3.12`, then activate `.venv` (see [the contributor guide](docs/CONTRIBUTING.md#the-python-helpers)). Run `ruff check scripts tests/scripts`, `black --check scripts tests/scripts`, `pylint scripts tests/scripts`, `mypy scripts tests/scripts`, and `pytest` before calling a change to them done. mypy is strict and pylint has to stay at 10.00. The `Python lint & tests` CI job runs that same list, with pytest under `python scripts/build/python_coverage.py` to enforce the line and branch coverage floors. Intentional dependency changes update `pyproject.toml` and `uv.lock` together; CI never refreshes a stale lock.

Tests are pytest-native: plain functions, `pytest.raises`, `tmp_path`, `monkeypatch`, and `@pytest.mark.parametrize` rather than `unittest.TestCase`. `scripts/build/*.py` import each other by bare name, so they are importable directly (`pythonpath` in `pyproject.toml`, `source-roots` for pylint). The standalone entry points in `scripts/` load by path from fixtures in `tests/scripts/conftest.py`, which is what keeps `scripts/coverage.py` from shadowing the `coverage` package.

## Before you call an engine change done

From `engine/`:

```plaintext
cargo fmt --all
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
```

While iterating, scope tests down: `cargo test -p cwtools_validation`, or `cargo test -p cwtools_parser <substring>` for one test. Packages are named `cwtools_*`; the short directory names under `engine/crates/` won't resolve.

Then, from the repo root, the guards. Run both for anything that touches the parser, the rule engine, a validator, or the ruleset types:

```plaintext
python3 scripts/guard.py md
python3 scripts/guard.py vanilla
```

The test suite proves the code compiles and behaves. The guards prove the *diagnostics* did not move, which is the thing a "this changes nothing" refactor is easy to believe and hard to demonstrate. Details are in [the engine contributor guide](docs/engine/CONTRIBUTING.md).

Three things to know about them:

- Each committed baseline is pinned to specific corpus and rules revisions, recorded in its `#` header and printed on every run. When either checkout has moved on you get a diff that has nothing to do with your change. Capture your own before-baseline against the current inputs (`CWTOOLS_BASELINE=/tmp/before.csv python3 scripts/guard.py md --bless` on a clean tree) and compare against that instead.
- Re-blessing a committed baseline is for changes that are *meant* to move diagnostics, and the commit message has to say which codes moved and why. A re-bless with no explanation reads as a regression someone papered over.
- The vanilla tier covers base-game-dependent codes (CW113, CW222, CW227, CW229, CW250, CW500) that never fire in the md tier. A change that moves one baseline and not the other is usually telling you something.

## Key Files

- `package.json`: Node.js dependencies and scripts for the TypeScript client
- `extension/package/package.json`: VS Code extension manifest and configuration
- `scripts/build/build.py`: build/package/release orchestrator
- `scripts/build/esbuild.py`: esbuild bundler driver for the client (extension + webview)
- `.vscode-test.mjs`: host test runner config (labeled: unit/smoke/host)
- `scripts/build/hosttest.py`: display-backend picker in front of `vscode-test`
- `vitest.config.mts`: node-only unit test config
- `pyproject.toml`: ruff/black/pylint/mypy/pytest config for `scripts/` and `tests/scripts/`
- `uv.lock`: the complete Python toolchain lock
- `engine/Cargo.toml`: the Rust workspace manifest; all crates inherit its version
- `scripts/guard.py`: the diagnostics regression gate
- Build scripts: `build.cmd` (Windows) / `build.sh` (Unix)

## Development Workflow

1. Run `./build.sh quick` for initial setup and server compilation
2. Use `npm run compile` for TypeScript changes during development
3. Debug by launching "Quick update, Build and Launch Extension" in VS Code
4. Test with sample Paradox game mod files in `extension/test/workspaces/stellaris/`
5. Run tests with `npm test` before committing changes
6. For issue-driven work, `/fix-issue <n>` runs the whole loop: fetch the issue, gather context, plan, pause for approval, implement, verify, open the PR (`.claude/skills/fix-issue/SKILL.md`)

## Conventions

Every substantive PR or push updates `CHANGELOG.md` as part of the change, engine work included. New version headings (`### x.y.z`) are numbered from the latest git tag, not the previous heading; unreleased work goes under `### Unreleased`. `scripts/build/build.py` copies the changelog into `dist/extension/` and reads the top version heading for the release version.

## Releasing

Publishing is automatic, and none of it is run from a developer's machine. The last CI job on a push to `main` dispatches `.github/workflows/publish.yml` with the CI run ID. Publish resolves the tested SHA before checkout and requires successful CI before building.

Its `check` job picks the channel once. A commit whose `extension/package/package.json` version matches the top changelog heading with no tag for it yet is a **release**; everything else is a **pre-release**, versioned on the odd minor above stable with the CI run number as the patch — with stable at `3.4.0`, pre-releases are `3.5.<run>` (`prerelease_identity_from` in `scripts/build/build.py`). A release commit publishes the release *instead of* a pre-release, so the same code is never built twice.

Whichever channel it picked, the same three jobs publish it in parallel: `Publish: VS Code Marketplace`, `Publish: Open VSX`, and `Publish: GitHub`. They are independent — one registry timing out no longer cancels the others, and re-running a single failed job re-publishes one target (an existing GitHub release is skipped, not recreated). Only those three jobs serialize, each on a concurrency group keyed on the channel, so a release run is never the pending run a later pre-release push cancels. The Git tag is created by the GitHub job, so a tag means published rather than attempted, and a release that failed is retried by the next push to `main` — that retry builds the retrying commit, not the release commit. When a release-channel job fails, `release-failed` opens a draft `fix/release-v<x.y.z>` pull request naming what broke; if only a registry failed after the tag exists, dispatch `publish.yml` against the tag.

A **release** is cut by merging the release PR. `.github/workflows/release-pr.yml` regenerates `release/version-bump` on every push to `main`, where `scripts/build/release_pr.py` promotes `### Unreleased` to a version heading and moves `extension/package/package.json` to match — so that branch is force-pushed and edits on it are discarded; fix release notes in `main`'s `### Unreleased`. A run whose `main` moved since checkout yields to the newer run, and the run with nothing to release closes any PR left open on the branch, so the merge of one release cannot leave a duplicate release PR behind. Releases stay on even minors, so a minor bump goes `3.4.0` → `3.6.0`.

`npm run build -- release` remains the manual fallback: it checks the CHANGELOG, refuses a dirty tree or an existing tag, then pushes the tag, which `publish.yml` also triggers on. The engine's own tag-and-archive release process no longer applies now that it has no repo of its own.

## Performance work

Claim an improvement only with before and after numbers taken the same way. A rebuild evicts the page cache, so a run straight after `cargo build` is not comparable to one before it; interleave the two binaries instead of measuring them in blocks.

Benches live in `engine/crates/*/benches` and run under criterion. `cargo bench -p cwtools_driver --bench rules_hot` covers the editor hot paths and needs a rules checkout. `cargo bench -p cwtools_driver --bench validate_hot` covers the batch validation inner loop. `cargo bench -p cwtools_lsp --bench document_symbol` covers the LSP's per-request position conversions and takes an optional corpus checkout. `cargo bench -p cwtools_lsp --bench completion` times completion list building on synthetic fixtures. `cargo bench -p cwtools_lsp --bench validate` covers the per-edit validation and indexing helpers, with an indexing group that needs the corpus and rules. `cargo bench -p cwtools_lsp --bench completion_md` runs the real server against the corpus and prints the completion summary table, so it needs the corpus and rules and takes a few minutes. `cargo bench -p cwtools_cache` includes a parse-cache case over the corpus. The benches that need checkouts find them under `CWTOOLS_PROJECTS`, and `CWTOOLS_CORPUS` and `CWTOOLS_RULES` name one directly. A manual perf check is a bench, not an `#[ignore]`d test. [PROFILING.md](docs/engine/PROFILING.md) covers the `CWTOOLS_PROFILE` instrumentation.

## Don't

- Don't silence a lint, a type error or a failing check to get to green. Fix the cause, even when it predates your change.
- Don't add a dependency without checking it passes `cargo deny` and is actually used (`cargo machete`). Both run in CI.
- Don't widen a public API for one caller. Most crates here are internal to the workspace.
- Don't hardcode a Unix-style absolute path (`Path::new("/ws")`, a bare `"/foo/bar"`) in a test that reaches `Url::from_file_path` or `Path::is_absolute`. A leading `/` with no drive letter isn't absolute on Windows, so CI fails there even though Linux/macOS are fine. Build the fixture with `cwtools_test_support::abs` (a `String`) or `abs_path` (a `PathBuf`), from the dev-only support crate in `engine/crates/test_support`; add it as a dev-dependency rather than writing a local copy.
- Don't assert an exact result from `Url::to_file_path` or `std::fs::canonicalize` without checking it holds on Windows. `to_file_path` yields a path only when the first segment is a drive letter (`http://localhost/etc/passwd` converts on Unix, not Windows; `http://localhost/C:/Windows` converts on both), and `canonicalize` collapses a `dir/..` pair even when `dir` doesn't exist, so a climbing `..` reports `OutsideWorkspace` there where Linux reports `Unresolvable`. Pick a fixture that converts on both platforms, assert the shared guarantee (`is_err()`, containment) rather than a platform-specific variant, or gate the assert `#[cfg(unix)]` with a comment saying why (see `engine/crates/lsp/src/access.rs`). CI runs the full test suite on `windows-latest`, so a Unix-only assumption here turns every PR red.
- Don't change a type that gets serialized into a cache without bumping the format version next to it (`FORMAT_VERSION` in `engine/crates/cache/src/io.rs` for `.cwb` and `ERRORS_FORMAT_VERSION` for its `.cwe` sidecar, `CACHE_VERSION` in `engine/crates/index/src/vanilla_cache.rs` for `.cwv`, `CACHE_VERSION` in `engine/crates/cache/src/workspace.rs` for the parse cache's fingerprint). The bump is what turns an old cache into a clean miss instead of a load error.
