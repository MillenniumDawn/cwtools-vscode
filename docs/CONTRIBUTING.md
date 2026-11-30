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

Other commands: `package` packages a vsix without publishing, `package-prebuilt` packages the binaries already staged by CI (one vsix per platform plus a universal fallback), `publish-prebuilt` publishes what `package-prebuilt` produced, `publish-marketplace` and `publish-github` are its two halves (CI runs each as its own job so one registry cannot cancel the other; the Marketplace half uploads one vsix per `vsce publish` call with `--skip-duplicate` and retries, because a batched upload of every platform times out on the gallery often enough to matter), and `release-prebuilt` does package plus publish.

### Reclaiming disk space

Two things here grow without a bound. Cargo keeps every hash variant of every artifact it has ever built, and `@vscode/test-electron` downloads one VS Code build per version without ever removing an old one.

```bash
npm run clean -- --dry-run   # sizes only, deletes nothing
npm run clean                # engine/target, engine/fuzz/target, stale VS Code downloads
```

Host test runs prune their own downloads: `scripts/build/hosttest.py` removes any VS Code build unused for 30 days before it launches, and keeps the newest whatever its age. That is where the cache grows, so nothing depends on remembering the command. Rust target directories are only reclaimed by an explicit run, because deleting them mid-session costs a full rebuild. `--keep-days` moves the download cutoff.

### The two channels

Publishing is automatic on both channels; neither needs anything run from your machine. It is one workflow, `.github/workflows/publish.yml`, dispatched by the last CI job on a push to `main` (or triggered by a `v*` tag). Publish resolves the commit from that repository's main push CI run before checkout. It requires successful CI for that exact commit before building. If the dispatch itself fails, rerun the failed CI job. Its `check` job decides the channel once, `verify` fails the run before the 45-minute matrix if a release is missing a publish token, and then three jobs publish whatever `check` picked, in parallel: `Publish: VS Code Marketplace`, `Publish: Open VSX`, `Publish: GitHub`.

That fan-out is the point. They used to be sequential steps in one job, so a Marketplace timeout aborted the job before Open VSX was reached and the extension never appeared there at all. Now one registry failing leaves the others alone, every target publishes the same smoke-tested bytes from a single `package` job, and re-running one red job re-publishes one target (`--skip-duplicate` on both registries, and a GitHub release that already exists is skipped rather than recreated, so a re-run never destroys the first attempt's release).

Only those three jobs serialize, each on a concurrency group keyed on the channel (`publish-marketplace-release`, `publish-marketplace-pre-release`, and so on). The build and package jobs of two runs may overlap; they only produce artifacts. It used to be one workflow-level group, and GitHub keeps one running plus one *pending* run per group and cancels the older pending one — so with pushes to `main` landing minutes apart, a release run queued behind a pre-release build was cancelled by the next push, silently, since `release-failed` ignores cancels on purpose. Per-channel groups mean a release never shares a queue with a pre-release; pre-release publishes still supersede one another, which is what you want from them.

**Pre-release**, on every push to `main` that is not a release commit. Versions follow VS Code's convention: stable takes the even minors, pre-release the odd minor directly above. With stable at `3.4.0`, pre-releases are `3.5.<CI run number>` — the extension version stays numeric because VS Code rejects SemVer prerelease suffixes, and only the Git tag carries the `-pre.<attempt>` suffix so reruns stay unique. `prerelease_identity_from` in [`scripts/build/build.py`](../scripts/build/build.py) is where that lives; it refuses to run when the stable minor is odd.

**Release**, by merging the release PR. `.github/workflows/release-pr.yml` keeps a `release/version-bump` branch and PR up to date on every push to `main`: [`scripts/build/release_pr.py`](../scripts/build/release_pr.py) promotes the changelog's `### Unreleased` section to a version heading and moves `extension/package/package.json` to match. The bump defaults to `patch`; dispatch the workflow with `release_type: minor|major` for anything else. A minor bump skips the odd line (`3.4.0` → `3.6.0`) so releases stay on even minors.

That branch is regenerated from `origin/main` and force-pushed on every push, so edits made on it are discarded — correct the release notes in `main`'s `### Unreleased` section instead.

Two runs of it can race the merge button. The run for the push *before* a release merge checks out a `main` that still has the Unreleased bullets; by the time it looks for an open PR, the release PR has merged, so it used to open a second "Release x.y.z" for a release that was already out. Two guards close that: the push step re-fetches `origin/main` and yields when it moved since checkout (the newer run is queued behind it on the same concurrency group and takes over), and the "nothing to release" path — the one the release merge itself lands on — closes whatever PR is still open on `release/version-bump` and deletes the branch.

The PR is opened by `cwtools-release-bot`, an org-owned GitHub App, so no individual is its author and it still gets real checks on the merge commit — an App installation token triggers workflows where `GITHUB_TOKEN` does not. It needs `Contents` and `Pull requests` write on this repo, plus the `RELEASE_PR_APP_ID` and `RELEASE_PR_APP_PRIVATE_KEY` secrets; without them the job fails at the token step rather than falling back to anything. `publish.yml` uses the same App to open a fix PR when a release fails.

Merging the release PR is what cuts the release: `check` sees the manifest version matching the top changelog heading with no tag for it yet, and the run publishes the release instead of a pre-release. The tag is created by `Publish: GitHub`, not before it — so a tag means *published*, and a release that failed to publish is simply retried by the next push to `main`.

Be clear about what that retry is: it builds the commit that *retried*, not the release commit. Any PRs merged between the failed release and the retry ship under the release's version and notes. That is the trade for never needing a hand-run step, and it only comes up after a genuine publish failure — when it does, the fix PR's "bump the version if the fix changes shipped code" rule is the way out.

When a release-channel job fails, `release-failed` opens a draft `fix/release-v<x.y.z>` pull request off the release commit, listing which jobs went red with links to their logs. Merging it re-runs the release. Two things it will tell you, and both are worth knowing in advance:

* If `Publish: GitHub` succeeded and only a registry failed, a later commit will not retry it. A rerun of the tagged commit retains the release channel. Re-run that one job, or dispatch `publish.yml` against the tag (`gh workflow run publish.yml --ref v<x.y.z>`): it rebuilds from the tag and every target publishes with skip-duplicate, so the ones that already went out are left alone.
* If the fix changes shipped code, bump the version rather than reusing it. Publishes are idempotent, so a registry that already accepted the version silently keeps the broken upload.

A `check` job that itself errors skips everything downstream, `release-failed` included: the run is red on the Actions tab and no pull request appears.

`npm run build -- release` still works as the manual fallback: it checks the CHANGELOG has a section for the top version, refuses a dirty tree or an existing tag, then pushes `v<x.y.z>`, which `publish.yml` picks up through its tag trigger.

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
fallback commit (`repoRef`). `rules-pins.json` is the reviewed runtime manifest:
it carries the revision and the exact commit for every supported game. Nothing
tracks a branch. A fresh cache is a `git init` plus a shallow fetch of that one
commit, and a cache already holding the selected pin is left alone.

On activation, the extension checks the reviewed manifest in the background
and uses the newest valid result. The manifest can change only a known game's
full commit SHA, never a repo URL or a branch. A failed or invalid refresh
keeps the cached manifest (or the bundled fallback), so an upstream push cannot
reach users on its own and an offline activation cannot move a cache backwards.

Refresh the pins with:

```bash
python3 scripts/build/rules_pins.py
```

It reads each repo's default branch head, rewrites both pin sets, and increments
the manifest revision. [`rules-pins.yml`](../.github/workflows/rules-pins.yml)
runs the same script weekly and opens a PR with a compare link for everything
that moved. Read those diffs before merging: the commits in `rules-pins.json`
are what installed extensions fetch on their next activation. Nothing
auto-merges here.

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

The `Python lint & tests` CI job runs that list, with pytest under the
coverage script, and the `Non-UI tests` jobs run pytest on Windows and macOS
from the same lock. mypy is in strict mode and pylint has to stay at 10.00.
Activate this environment before running the pre-commit hooks in
[`.pre-commit-config.yaml`](../.pre-commit-config.yaml).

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
the real server. The engine suite, cargo-deny and diagnostics guards run
alongside these client checks. After the first green run, require the GitHub Actions status check `PR checks` on `main`. This aggregate rejects missing, failed and cancelled PR jobs. Bot PRs must run CI too: approve the check run if prompted, or push an update with a maintainer or App token before merging. See [`.github/workflows/ci.yml`](../.github/workflows/ci.yml).

The structural package gate, `python3 scripts/smoke_test_vsix.py artifacts/vsix`,
requires the exact nonempty executable the host resolves in each platform
directory: `cwtools-server.exe` for `win-x64`, and `cwtools-server` for Linux
and macOS. A lone flat-layout package may contain either name; if both are
present, both must be nonempty. Any other file under `bin/server` fails the
gate. Targeted packages must contain only their
platform directory, and the universal fallback must cover every targeted
platform. Optional platform arguments require those platforms to be packaged.
These checks establish file presence and size, not executable architecture or
successful native execution.

`test:coverage` uses c8 (V8 coverage) to write an HTML report to `coverage/`. Open `coverage/index.html` for line-by-line browsing, or point the [Coverage Gutters](https://marketplace.visualstudio.com/items?itemName=ryanluker.vscode-coverage-gutters) extension at `coverage/lcov.info` to see it inline. The command removes the previous host report first, runs the `host`, `live`, `restart`, and `multi-root` labels together to preserve their separate workspaces (and needs a built `cwtools-server` binary and network access), and fails if the run produces no host/common source coverage or a zero statement, branch, function, or line total. Its rendered summary names the measured labels and counts only `extension/src/host` and `extension/src/common`; bundled dependencies and modules measured only by Vitest are filtered out. After mocha finishes, the instrumented host exits so V8 can flush; a leftover process tree is killed if Electron hangs. CI runs `scripts/build/host_coverage.py --skip-compile` after its development build to reuse the compiled client, then renders rust, host, and node coverage as one compact overview in the job summary and sticky PR comment, with per-file tables in collapsed sections. The raw reports are the `rust-coverage`, `coverage-html`, and `coverage-node` artifacts. It's all local/OSS, no external service. The host coverage floors in `scripts/build/coverage_metrics.py` remain enforced; CI runs validation without continue-on-error, so a failure fails the build.
