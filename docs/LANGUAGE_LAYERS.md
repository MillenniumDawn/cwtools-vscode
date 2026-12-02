# Changing a game profile, UI locale, or game localisation

These are three separate layers. Changing one does not change the other two.

| I want to change… | Owner | What to verify |
| --- | --- | --- |
| The game CWTools recognises, its directories, or the rules it applies | The editor's [document language selection](../extension/src/host/documentLanguage.ts), the Rust [game profiles](../engine/crates/game/), and the external `.cwt` rules. The CLI selects the profile with `--game`; the editor can resolve it from the workspace and its parent mod. | File detection and associations, rules installation/selection, path and overlay behavior in both the CLI and language server. A profile entry alone does not provide a ruleset. |
| The language of the extension's controls or an engine message | VS Code manifest strings in [the package inputs](../extension/package/); engine messages in [`cwtools_i18n`](../engine/crates/i18n/) and diagnostics in [`cwtools_error_codes`](../engine/crates/error_codes/). An extension string and an engine message can have different keys and fallback behavior. | English source and placeholder parity, a translated message and its fallback; include the extension's checked-in pseudo-locale when updating manifest strings. The repository's catalogs describe available translations, not a promise of a published language pack. |
| Text and keys inside a mod | The game's own `localisation/` content, Rust [`cwtools_localization`](../engine/crates/localization/), and the applicable rules. `cwtools.localisation.languages` and `cwtools.localisation.hoverShowAllLanguages` affect mod text shown in the editor, not the VS Code UI language. | One small fixture in the game's actual format: key lookup, missing-key diagnostics or translated hover, plus order/layering if the behavior touches overlays. Use the active game's format; not all supported games use the same localisation files. |

## Run the checks without opening VS Code windows

Run the Rust checks from the repository root. Add or update a fixture in the layer that owns the behavior first:

```bash
cargo test --manifest-path engine/Cargo.toml --locked -p cwtools_game
cargo test --manifest-path engine/Cargo.toml --locked -p cwtools_i18n -p cwtools_error_codes --test locale
cargo test --manifest-path engine/Cargo.toml --locked -p cwtools_cli --test cli loc::
cargo test --manifest-path engine/Cargo.toml --locked -p cwtools_lsp --test lsp localisation::
```

On Linux with `xvfb` and `xauth`, use the checked-in [host-test launcher](../scripts/build/hosttest.py); it uses a separate profile and prevents visible-window launches. Install the Node version declared in [`package.json`](../package.json) and the Rust toolchain from the [build guide](engine/BUILD.md). Then run:

```bash
npm ci
npm run test:node
./build.sh quick
node scripts/build/python.mjs scripts/build/hosttest.py --label parent-language --label gate-descriptor
node scripts/build/python.mjs scripts/build/hosttest.py --label live --grep 'updates localisation language'
```

The `parent-language` and `gate-descriptor` labels exercise game selection and workspace activation; `live` exercises an English-to-French change of **mod text** without restarting the server. Match the host label to the behavior changed; Node tests alone do not exercise the extension host or the real server.

## Base-game data is optional for this recipe

To exercise vanilla-dependent behavior without a commercial install, use the committed synthetic mod, rules and vanilla data:

```bash
python3 scripts/guard.py vanilla
```

For a real Millennium Dawn comparison, use the pinned mod and rules described in [the engine contributor guide](engine/CONTRIBUTING.md) and run `python3 scripts/guard.py md`. Leave `CWTOOLS_VANILLA` unset for the no-base-game lane. If investigating a vanilla-specific report with a local install, run separately with `--vanilla <path>` and use a separate comparable baseline; do not overwrite the committed no-vanilla baseline. Never commit commercial game data to make a fixture pass.
