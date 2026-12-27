# Contributing

## Layout

This repo holds both halves of CWTools. `extension/` contains the TypeScript host, webview, tests, and checked-in VSIX package inputs. `engine/` contains the Rust workspace that builds the standalone CLI and language server. Product documentation is under `docs/`, and generated extension files go under `dist/`.

## Prerequisites

- Node 26
- Rust (stable) with cargo, for the server
- Python 3.12 or newer, for the helpers under `scripts/`

## Getting the source

```bash
git clone https://github.com/MillenniumDawn/cwtools-vscode
```

## Building

```bash
npm install        # client dependencies
./build.sh quick   # Unix; build.cmd on Windows
```

`quick` builds the Rust server, assembles the client, and leaves a runnable extension in `dist/extension/`.

The client is bundled with esbuild (`scripts/build/esbuild.py`): `tsc` type-checks and emits the per-file output the tests run against, then esbuild produces the two shipped bundles (`extension.js`, `webview/graph.js`). `npm run compile` does both; `npm run check` runs the typecheck and lint.

The Rust server builds from the in-repo `engine` workspace. To build from another checkout, point it there:

```bash
CWTOOLS_RUST_WORKSPACE=../some-other-cwtools/engine ./build.sh quick
```

For a local install, `npm run build -- package` creates a VSIX without publishing it. To ship a release, [merge the release PR](#releasing).

### Reclaiming disk space

Two things here grow without a bound. Cargo keeps every hash variant of every artifact it has ever built, and `@vscode/test-electron` downloads one VS Code build per version without ever removing an old one.

```bash
npm run clean -- --dry-run   # sizes only, deletes nothing
npm run clean                # engine/target, engine/fuzz/target, stale VS Code downloads
```

Host test runs prune their own downloads: `scripts/build/hosttest.py` removes any VS Code build unused for 30 days before it launches, and keeps the newest whatever its age. That is where the cache grows, so nothing depends on remembering the command. Rust target directories are only reclaimed by an explicit run, because deleting them mid-session costs a full rebuild. `--keep-days` moves the download cutoff.

## Releasing

**Merge the release PR.** Review the version and notes on `release/version-bump`. To correct the notes, change `### Unreleased` on `main`; the [release PR workflow](../.github/workflows/release-pr.yml) regenerates the branch. It proposes a patch by default. For a minor or major bump, select `release_type` in that workflow before merging.

You do not need to build, tag, or publish locally. After CI passes on the merged commit, [Publish](../.github/workflows/publish.yml) builds and smoke-tests the packages, then publishes to VS Code Marketplace, Open VSX, and GitHub independently. Other pushes to `main` publish nothing: their Publish run stops at the first job. Publish also runs daily at 04:00 UTC and publishes a pre-release of the newest commit that passed CI. It skips a commit that already has a version tag, so a day with no new commit publishes nothing. To publish a pre-release sooner, dispatch Publish on `main` by hand without `ci_run_id`.

### If publishing fails

- **No macOS runner was free:** wait. GitHub cancels a macOS build after about 15 minutes without a runner, and Publish then re-runs it by itself, up to seven times. Only when the eighth attempt is red too, rerun the failed jobs by hand.
- **One publisher failed:** rerun that job in the original Publish run. Successful publishers do not need a retry. If the GitHub release already exists and the original run is no longer usable, dispatch Publish against its existing tag, not `main`.
- **CI did not start Publish:** rerun the failed dispatch job in the original CI run. Publish still requires successful CI for that exact commit.
- **macOS tests failed:** Publish refuses the commit. macOS tests run in their own workflow on `main`. GitHub cancels them when no macOS runner is free; that does not block a release, and Publish shows a warning instead. Rerun the cancelled jobs when you want the result.
- **The release needs a fix:** check the failed run and its draft `fix/release-v<x.y.z>` PR, if present. Without a tag, the next push to `main` can retry the version with the *new* commit. If the fix changes shipped code, bump the version; registries will not replace an upload they already accepted.

## Syntax highlighting

The TextMate grammars under `extension/package/syntaxes/` are vendored from
[cwtools/paradox-syntax](https://github.com/cwtools/paradox-syntax) and
re-synced with [`scripts/sync_paradox_syntax.py`](../scripts/sync_paradox_syntax.py).
The script expects an upstream checkout as a sibling (`../paradox-syntax`);
override with `PARADOX_SYNTAX_SRC=...` if you keep it elsewhere. After
syncing, eyeball the diff before committing: the grammars are mostly
mechanical, but scope names sometimes change.

Themes under `extension/package/themes/` are owned in this repo. Highlighting runs off a
single merged `paradox.tmLanguage.json` with each game's keywords folded in, so
re-vendoring means merging the upstream per-game grammars into it rather than
copying them across.

## Rules pins

Each game in `extension/src/host/games.ts` names its rules repo and a bundled
fallback commit (`repoRef`). `rules-pins-v2.json` is the reviewed runtime manifest:
it carries the revision and the exact commit for every supported game. A fresh cache is
a `git init` plus a shallow fetch of one commit, and a cache already holding that one is
left alone.

Hearts of Iron IV also has a `repoBranch`. Versions after 4.2.2 look up the newest commit
of `master` in `cwtools-hoi4-config` at each start and use that instead of the pin. When
the lookup fails they keep the rules they have, and only a first download falls back to the
pin. The HOI4 pin is still what 4.2.1, 4.2.2 and the engine tests use.

So a merge into `master` of `cwtools-hoi4-config` is a release:

- It has to work with every version that follows `master`. Merge rules that need a newer
  engine only after its release.
- To change the rules in a way that older versions cannot read, leave `master` as it is.
  Start a new branch, and set `repoBranch` to it in the release that can read it.

`rules-pins.json` is the same thing for versions up to 4.2.0 and stays as it is. They
cannot read the HOI4 rules from `5b29d97` on, and they fetch Stellaris and EU4 from the
old `cwtools` repos, which do not have our commits.

Both files also pin six games that `games.ts` no longer has. Versions that still have
them reject a manifest with any other list of games, so keep all nine pins.

On activation, the extension checks the reviewed manifest in the background
and uses the newest valid result. The manifest can change only a known game's
full commit SHA, never a repo URL or a branch. A failed or invalid refresh
keeps the cached manifest (or the bundled fallback), so an offline activation cannot
move a cache backwards. A push to the Stellaris or EU4 rules cannot reach users on its own.

Refresh the pins with:

```bash
python3 scripts/build/rules_pins.py
```

It reads each repo's default branch head, rewrites `games.ts` and
`rules-pins-v2.json`, and increments the manifest revision.
[`rules-pins.yml`](../.github/workflows/rules-pins.yml) runs the same script weekly
and opens a PR with a compare link for everything that moved. Read those diffs
before merging: the commits in the manifest are what installed extensions fetch
on their next activation. Nothing auto-merges here.

Pass `--game hoi4`, or fill in the workflow's **game** input, to refresh one game. Use
it to ship a merged `cwtools-hoi4-config` change to 4.2.1 and 4.2.2 without waiting for the
Monday run.

Before you merge a change to the HOI4 rules or move their pin, validate a mod and the base
game's own files with the old and the new rules, using the latest released `cwtools` and
`--vanilla`. CI has no base game, so it cannot notice rules that report script the game
itself uses.

The workflow opens no PR when the engine tests reject the new rules, and one game's bad
commit holds back all of them. Fix the rules in that game's repo, or refresh the other
games one at a time until then.

## Running and debugging

Open the repo in VS Code and launch **Quick update, Build and Launch Extension** (or the Debug variant) from the Run panel. That builds and opens an Extension Development Host with the extension loaded. Point it at a mod folder under a game directory to see validation.

## Tests

```bash
npm run test:node      # node-only unit tests for the pure modules (vitest, fast)
npm test               # the same node tests
npm run test:smoke     # smoke, live, multi-root, watched, restart, and gate host labels
npm run test:host      # host label except live; includes hover and completion
npm run test:rules-sync  # network-free rules sync host label
npm run test:coverage  # host, live, restart, and multi-root labels with validated V8 coverage
npm run test:node:coverage  # vitest coverage into coverage-node/
npm run test:native    # smoke label in a visible window, on purpose
npm run bench:node     # client hot-path benchmarks
pytest                 # the Python helpers under scripts/
```

Two layers. `test:node` runs under vitest with no Electron and owns the pure
modules (`engine.ts`, `executable.ts`, `games.ts`, the signature/settings
helpers, the manifest and nls guards). The rest run in a real extension host
against the real server and the sample mod in
`extension/test/workspaces/stellaris/`, picked by label from `.vscode-test.mjs`.
A module that takes more than a few lines of faked VS Code to test belongs in
the host layer, not behind a mock in the node layer. Helper scripts under `scripts/` (including `scripts/build/`)
are tested from `tests/scripts/`.

### The Python helpers

`scripts/` and its tests have their own toolchain: ruff, black, pylint, mypy,
pytest and coverage.py. Direct versions and shared settings live in
[`pyproject.toml`](../pyproject.toml); [`uv.lock`](../uv.lock) records the
complete resolution and package hashes for all platforms. Install uv 0.13.7
or later (CI uses 0.13.7), then create the Python 3.12 environment:

```bash
uv sync --locked --python 3.12
source .venv/bin/activate  # Windows PowerShell: .venv\Scripts\Activate.ps1
ruff check scripts tests/scripts
black --check scripts tests/scripts
pylint scripts tests/scripts
mypy scripts tests/scripts
pytest
python scripts/build/python_coverage.py
```

The weekly Python tooling dependency audit checks the locked dev group with uv 0.13.9 against OSV for Linux x86-64, Windows x86-64, and macOS ARM64 Python 3.12. It prints the check time and each target. This is contributor/release tooling, not the shipped extension runtime. Advisories and lookup errors both fail the audit; inspect the uv output before deciding what needs an upgrade. Other interpreter and architecture combinations are not covered by that scheduled check.

The `Python, workflows & dependencies` CI job runs that list, with pytest under the
coverage script, and the `Non-UI tests` jobs run pytest on Windows (CI) and macOS
(the [macOS workflow](../.github/workflows/macos.yml)) from the same lock. mypy is in strict mode and pylint has to stay at 10.00.
Activation above is only for running the individual tools by hand. Once the
[hooks](../.pre-commit-config.yaml) are installed and `uv` is on PATH,
ordinary commits and pushes use Python 3.12 and the locked dev group without
activating the environment. A stale lock or a failing check still blocks Git.

`uv sync --locked` fails if the manifest and lock disagree, rather than
regenerating the lock in CI. For an intentional tool update, change its
`dependency-groups.dev` requirement and run `uv lock --python 3.12`; for a
transitive-only update use `uv lock --upgrade-package <name> --python 3.12`.
Review both the manifest and lock changes, sync with `--locked`, and run the
checks above. Dependabot uses the uv ecosystem to update this same lock.
There is no separate requirements lock to keep in sync.

Linux CI measures production Python line and branch coverage. The initial
baseline on `ea7c58b8` plus the coverage helper (Python 3.12.13, coverage.py
7.17.2; 513 passed) was **2,299/2,684 lines = 85.6557%** and
**743/948 branch exits = 78.3755%** across all 24 `scripts/**/*.py` files.
The independent regression floors are **85.6% lines** and **78.3% branches**,
rounded down to the nearest tenth from that measured baseline. Coverage.py's
combined line-and-branch percentage is not used as either metric's floor.
The inventory includes unimported helpers and excludes test code.

`python scripts/build/python_coverage.py` clears `coverage-python/`, runs the
full pytest suite under branch tracing, then checks the complete source
inventory and both floors before writing a successful shared summary. A
failed run cannot reuse an older summary. The `coverage-python` CI artifact
contains `coverage.json` (executed/missing lines and branch arcs), an HTML
report under `html/`, and `coverage-summary.json` for the shared Rust, host,
Node and Python PR table. Python function coverage is shown as unavailable.
The collector waits for the Python job and requires its summary when that job
succeeds.

`scripts/build/*.py` import each other by bare name, so pytest puts that
directory on `sys.path` (`pythonpath` in `pyproject.toml`) and pylint resolves
it through `source-roots`. The standalone entry points in `scripts/` have no
sibling imports and load by path from `tests/scripts/conftest.py`, which is
also what keeps `scripts/coverage.py` from shadowing the `coverage` package.

### Build helper language decisions

The JavaScript and shell files in the build and test path stay as they are.
Each is an entry point that Node, npm, ESLint, Vitest or `vscode-test` loads
directly, so a Python version would still need a JavaScript or shell wrapper
in front of it.

| File | Decision | Reason |
| ---- | -------- | ------ |
| `scripts/build/python.mjs` | Stay | It finds the Python command that npm scripts run, so it cannot be Python. It forwards arguments, standard streams and the exit status. |
| `scripts/build/host-test-discovery.mjs` | Stay | It imports the real `.vscode-test.mjs` module and checks its test list from Node; a Python copy would reimplement that config loading. |
| `scripts/build/hosttest_config.mjs` | Stay | `.vscode-test.mjs` imports it for the launch arguments and the check that a run came through `hosttest.py`; a JavaScript config cannot import Python. |
| `.vscode-test.mjs` | Stay | `vscode-test` discovers this JavaScript config by convention; migrating it would mean bypassing that runner entry point. |
| `eslint.config.mjs` | Stay | ESLint's flat config is a JavaScript module that imports the ESLint and TypeScript ESLint config objects. |
| `vitest.config.mts` | Stay | Vitest loads its config as a native module. |
| `build.sh`, `build.cmd` | Stay | They are the bootstrap, so they cannot be Python. Each hands its arguments to `python.mjs`, which keeps the Python lookup in one place. |

### The extension-host window

Every host label and host-coverage run goes through
`scripts/build/hosttest.py`, which selects a display backend before handing
off to `vscode-test`. Each label uses its own VS Code profile and `--new-window`
so restored windows cannot run tests in another workspace. Automated host tests currently run only on Linux and
always fail closed if a headless backend is unavailable. The default backend
is `xvfb-run -a`; the launcher removes inherited desktop display variables,
and Electron is explicitly pinned to X11 so it cannot attach to a Wayland
desktop. Install `xvfb` and `xauth` if the launcher reports they are missing.
The opt-in `ozone` backend uses Electron's headless Ozone mode on Linux.
macOS and Windows automated host runs fail closed because neither backend is
supported there.
These constraints apply to `npm run test:host`, `npm run test:smoke`,
`npm run test:coverage`, and the host coverage runner. On Debian or Ubuntu,
install the Xvfb backend with `sudo apt install xvfb xauth`.

`CWTOOLS_TEST_DISPLAY` overrides the choice:

| value    | effect |
| -------- | ------ |
| `xvfb`   | force `xvfb-run -a` and Electron's X11 backend; fail if unavailable |
| `ozone`  | pass `--ozone-platform=headless` to Electron on Linux |

`npm run test:native` is an explicit local-only escape hatch for debugging a
visible window (`npm run test:native -- --label host`). It is rejected in CI.
Setting `CWTOOLS_TEST_DISPLAY=native` is not an override; it fails so a stale
environment variable cannot silently expose a desktop. Direct `vscode-test`
CLI launches also fail closed; use the wrapper so the backend is configured.
Unrecognized wrapper arguments pass through to `vscode-test`, so `--grep`
works with the host launcher.

CI installs and verifies `xvfb` and `xauth`, selects the Xvfb backend
explicitly, and runs the real host suites under that isolated display. The
host suites do not claim coverage of native Windows or macOS behavior.

The Rust side has its own suite and its own gates:

```bash
cd engine
cargo fmt --all
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo doc --workspace --no-deps --document-private-items
cargo test --workspace
```

Anything that touches the parser, the rule engine, a validator or the ruleset
types also runs the diagnostics guards from the repo root
(`python3 scripts/guard.py md` and `python3 scripts/guard.py vanilla`). They
validate the pinned Millennium Dawn mod (and a synthetic vanilla fixture) and
diff the report against a committed baseline, so a change meant to leave
diagnostics alone has to prove it. See
[the engine contributor guide](engine/CONTRIBUTING.md) for the flags, the
pinned input revisions and when re-blessing a baseline is appropriate.

The Linux client job runs lint, type checks and Node coverage before building the
server and client. It runs `vscode-floor`, then `rules-sync` against the offline
fixture, then `watched`, `parent-language`, `gate-descriptor` and `gate-disabled`. The `live` label runs once,
together with `host`, `restart`, and `multi-root` under coverage; `host` includes the smoke, hover and completion suites against
the real server. After the first green run, require the GitHub Actions status check `PR checks` on `main`. This aggregate rejects missing, failed and cancelled PR jobs, and a skipped job that the change scope did not rule out. Bot PRs must run CI too: approve the check run if prompted, or push an update with a maintainer or App token before merging. See [`.github/workflows/ci.yml`](../.github/workflows/ci.yml).

A pull request runs only the jobs its files can affect. The `Change scope` job
decides, and a push to `main` always runs all of them:

| Job | Runs when the pull request changes |
| --- | --- |
| Python, workflows & dependencies | anything |
| build (client, host tests, VSIX) | anything but docs |
| Non-UI tests (windows-latest) | anything outside `engine/` and docs |
| Rust lint & MSRV | the engine, the guards or a workflow |
| Rust tests, coverage & fuzz seeds (Linux) | the engine, the guards or a workflow |
| Rust tests & vanilla guard (Windows) | the engine, the guards or a workflow |
| Diagnostics guards (vanilla, Stellaris, Millennium Dawn) | the engine, the guards or a workflow |
| PR checks | anything; it fails unless every job above passed or the change scope ruled it out |

The structural package gate, `python3 scripts/smoke_test_vsix.py artifacts/vsix`,
requires the exact nonempty executable the host resolves in each platform
directory: `cwtools-server.exe` for `win-x64`, and `cwtools-server` for Linux
and macOS. A lone flat-layout package may contain either name. The check reads
the platform from each header, since Linux and macOS share a filename. Any other file under `bin/server` fails the
gate. Targeted packages must contain only their
platform directory, and the universal fallback must cover every targeted
platform. Optional platform arguments require those platforms to be packaged.
Archive contents are one guarantee; the binaries are another. Every server binary's
ELF, Mach-O or PE header must match its platform directory (kind and machine type),
so a mislinked or mis-staged cross-build fails. In `publish.yml`, each `build-server` job runs
`smoke_test_vsix.py --binary <file> --platform <platform> --execute --record` on the
binary it just built. That is an LSP `initialize`, `shutdown`, `exit` exchange over
stdio (60 second bound), and on success the binary's sha256 is uploaded as
`tested-<platform>`. `linux-x64`, `linux-arm64`, `win-x64` and `osx-arm64` build
natively and run this. The package job then passes `--tested`, which requires every
VSIX member for those platforms to match its recorded hash and fails when a record is
missing. `--execute` there also repeats the handshake on the extracted `linux-x64`
bytes. The cross-built `osx-x64` binary cannot run on any build runner, so it gets the
header check only and has no record (`CROSS_BUILT` in the script, `execute: false` in
the matrix). A header check is a format check, not a runtime smoke test.

`test:coverage` uses c8 (V8 coverage) to write an HTML report to `coverage/`. Open `coverage/index.html` for line-by-line browsing, or point the [Coverage Gutters](https://marketplace.visualstudio.com/items?itemName=ryanluker.vscode-coverage-gutters) extension at `coverage/lcov.info` to see it inline. The command removes the previous host report first, runs the `host`, `live`, `restart`, and `multi-root` labels together to preserve their separate workspaces (and needs a built `cwtools-server` binary and network access), and fails if the run produces no host/common source coverage or a zero statement, branch, function, or line total. Its rendered summary names the measured labels and counts only `extension/src/host` and `extension/src/common`; bundled dependencies and modules measured only by Vitest are filtered out. After mocha finishes, the instrumented host exits so V8 can flush; a leftover process tree is killed if Electron hangs. CI runs `scripts/build/host_coverage.py --skip-compile` after its development build to reuse the compiled client, then renders rust, host, and node coverage as one compact overview in the job summary and sticky PR comment, with per-file tables in collapsed sections. The raw reports are the `rust-coverage`, `coverage-html`, and `coverage-node` artifacts. It's all local/OSS, no external service. The host coverage floors in `scripts/build/coverage_metrics.py` remain enforced; CI runs validation without continue-on-error, so a failure fails the build.
