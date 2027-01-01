# cwtools

A library for parsing, editing, and validating Paradox Interactive script files.

> **Fork notice:** This is a fork of [cwtools/cwtools](https://github.com/cwtools/cwtools). The original F# library (NuGet packages, .NET Standard) lives at the upstream repo. Please give them their love as well for inspiring this wonderful project.

> **Game support:** Right now we predominantly support **Hearts of Iron IV**. The validator is built in Rust and HOI4 is where it's complete and tested. **Stellaris** also ships native validators (CW108/109/110/120/227/229/231/250 plus the if/else and set_name checks CW236/237/253). **Europa Universalis IV** is supported too, but its validation is still partial. Other games are not supported. Full multi-game parity is tracked in the [issues](https://github.com/MillenniumDawn/cwtools-vscode/issues).

## What it does

The engine parses Paradox script and localisation, indexes the mod (and
optionally the base game install), and validates it against a `.cwt` ruleset.
Both binaries drive the same pipeline.

`cwtools-server`, the language server:

- Diagnostics as you type, a full workspace scan at startup, and an idle-gated background rescan.
- Completion, hover, goto definition, find references, document highlight, rename.
- Document and workspace symbols, folding and selection ranges, document links.
- Quick fixes, fix-all within a document, and `fixAllWorkspace` across every file.
- Semantic tokens (full, delta and range), inlay hints, and color swatches.
- Commands to reload the rules, rebuild or clear the caches, re-index, and generate missing localisation stubs.
- Graph data behind the extension's focus, tech and event tree view.
- Long commands report progress and can be cancelled mid-run.

`cwtools`, the CLI:

- `validate` checks a mod against a ruleset. A workspace of mods is detected and layered by load order.
- `loc` checks localisation `.yml` on its own, with `--ignore-file`, `--ignore-dir` and `--loc-language` to narrow the scan. The file-level checks need nothing else; add `--game` and `--rules` and it loads the ruleset's scopes and links too, so a `[command]` chain that names nothing or leaves a scope its next link doesn't accept is reported (CW226/CW260/CW266). It reads the ruleset, never the game files, so those chains start from an unknown scope: `validate` is what checks them where each key is used.
- `fix` previews fixes by default. `--apply` writes them and `--suggestions` includes the "Did you mean" suggestions. Even with both flags, it skips deletions that would remove a comment.
- `cache-vanilla` pre-indexes a base game install so later runs skip re-parsing it.
- `parse`, `discover`, `rules`, `serialize` and `deserialize` inspect one file, a tree, or a `.cwb` cache.
- `explain CWxxx` prints what one code means, `list-codes` prints the whole catalog, and `completions <shell>` writes a completion script.
- Reports as text, CSV, JSON, GitHub Actions annotations or SARIF, with severity and code filters, hash baselines, and settings from a `cwtools.toml`.
- `validate --file` and `--since <git-ref>` scope the report to the files you touched, for a pre-commit hook or a PR job. A `--file` that the run doesn't check, such as `README.md`, gets a warning.
- `validate --output-hashes` writes a baseline of the reported diagnostics' digests for `--ignore-hashes` to suppress later. With a baseline loaded the export is the delta: only what the baseline did not cover. `--refresh-hashes` (requires `--output-hashes`) rewrites the baseline instead, with every current digest that survives the code, scope, inline and severity filters, keeping still-present known digests and dropping stale entries.
- `validate --inventory <FILE>` writes a JSON inventory of the workspace the run loaded. `files` lists every script file it read, by logical path, with its layer (`mod` or `parent`) and source path. `scripted_triggers` and `scripted_effects` list every definition, with name, layer (`mod`, `parent` or `base_game`), logical path and line. Every list is sorted, and a name defined in more than one layer gets one entry per definition, highest-priority layer first. It uses the same rules, ignores, parents and `replace_path` handling as the validation, with no second scan. Base-game files are not listed one by one.
- `validate --watch` prints the report once, then re-validates on each change to the rules or the mod and prints only the diagnostics that appeared or went away, or `no change`. It reports as text, so it cannot combine with `--report-type`, `--output-file`, `--output-hashes`, `--refresh-hashes`, `--since` or `--inventory`. Every reload re-resolves the parents discovered from the workspace `descriptor.mod`'s dependencies, so a dependency edit takes effect without restarting; explicit `--parent`/config parents keep precedence and are resolved once. A launcher `.mod` file that is not under a watched root is read again on each reload instead of waking the watch by itself.

Both reuse the on-disk caches: parsed ASTs (`.cwb`) and the base game index,
each kept until its inputs change.

## Install

`cwtools-server` is the language server behind the editor integration. The VS
Code extension in this repo bundles its own copy, so you only need the
standalone binary to wire cwtools into a different editor.

For `cwtools`, download the archive for your platform and `SHA256SUMS` from
[GitHub Releases](https://github.com/MillenniumDawn/cwtools-vscode/releases).
Linux and macOS have x64 and arm64 tarballs. Windows has an x64 zip. The
release tag identifies the build. `cwtools --version` prints the Rust workspace
version, which can differ from the release tag. For example, on Linux x64:

```sh
sha256sum --check --ignore-missing SHA256SUMS
tar -xzf cwtools-linux-x64.tar.gz
./cwtools validate --help
```

Checksums only show that a download is intact. To check that this repository's
publish workflow made it, use the [GitHub CLI](https://cli.github.com/). The same
command works for the `.vsix` files on the release page:

```sh
gh attestation verify cwtools-linux-x64.tar.gz \
  --repo MillenniumDawn/cwtools-vscode \
  --signer-workflow MillenniumDawn/cwtools-vscode/.github/workflows/publish.yml
```

The commit in the attestation is the one the workflow ran from, which can be newer
than the source it built. The release tag names the source commit. Releases up to
4.0.19 have no attestation.

Build the standalone CLI and server from source with `cargo build --release`
from `engine/`. [The build guide](BUILD.md) covers the details. For a complete
standalone HOI4 LSP initialize/edit/shutdown example, real-server smoke test,
CLI comparison, and read-only simplification-audit workflow, see
[Standalone HOI4 LSP](STANDALONE.md).

`cwtools` is the command-line validator:

```plaintext
cwtools validate --game hoi4 --directory path/to/mod --rules path/to/cwtools-hoi4-config/Config
```

`cwtools --help` lists the other subcommands (`fix`, `loc`, `cache-vanilla`, ...).

For submods, pass each parent in load order with repeatable `--parent` flags:

```plaintext
cwtools validate --game hoi4 --directory path/to/submod --rules path/to/Config \
  --parent path/to/base-mod --parent path/to/next-parent
```

`fix` accepts the same parent flags and configuration, including the same
parent-aware vanilla cache, while fixing only the primary mod's files.

The primary mod has highest priority, followed by parent directories in the
order given, then vanilla. When parents conflict, a later-listed parent wins.
A file replaces the one with the same path in every lower layer, so a name that
only the replaced file defines counts as missing.
Parent scripts and localisation contribute to reference resolution, while only
files under `--directory` are validated.
CLI `--parent` paths are relative to the current working directory. A
`cwtools.toml` can set the same ordered list with `parents = ["../base-mod"]`;
those paths are relative to the config file. If no `--parent` flag is present,
the config list is used. Supplying one or more flags replaces that list.

The `.cwt` rules are a separate repo, not bundled. HOI4 uses
[cwtools-hoi4-config](https://github.com/MillenniumDawn/cwtools-hoi4-config); point
`--rules` at its `Config` directory.

## Manual Millennium Dawn check

In this repository, select **Actions > Validate Millennium Dawn > Run workflow**.
Choose the engine branch and a Millennium Dawn branch, tag or commit (default
`main`). The job builds and unpacks the Linux CLI, checks the mod against the
engine revision's pinned HOI4 rules and ignores any mod `cwtools.toml`. It
runs without a base game, so CW113, CW222 and CW500 do not run.

Leave `fail_on` at `none` to report findings without failing, or choose `error`
or `warning` to fail this run at that severity or higher. Setup and scan errors
always fail the run. The summary lists the three revisions and severity counts.
Download `cwtools-md-report` for the detailed JSON, even if the severity gate
failed. Reports are kept for 14 days. This workflow never runs on a PR.

## Quote-required values in CWT rules

Write `description = "scalar"` to require a quoted script value (for example,
`description = "Ready"`). Use `description = scalar` to permit either spelling.
This also works on list values: `names = { "scalar" }` requires a quoted name.
A matching overload with no quote requirement can still accept an unquoted value.
The rule applies to **values**, not field keys or text in comment directives.

## Script inside a text

HOI4's `create_unit` takes its `division` as a text with script in it. The rules
describe this script in `single_alias[create_unit_division] = { ... }`. A release
after 4.2.2 checks the text against it. An older engine ignores the block.

## Rule options this engine adds

The [upstream `.cwt` guidance](https://github.com/cwtools/cwtools/wiki/.cwt-config-file-guidance)
covers the rules format. This engine reads three more options. They need 4.2.1
or later. `required_any_instance`, `localisation` and an option on a value in a
list need a release after 4.2.2.

`## required_instances = { <type> = <prefix>$<suffix> }` goes above a field, a
value in a list or a `subtype[...]`. It names instances the game looks up by a
name it builds. `$` is the value, or the definition's own key on a subtype. A
name that nothing defines is reported as CW500 on the value, at the rule's
`## severity` if it has one. The check needs the base game, because a missing
name could be defined there. An older engine ignores the option.

```
## required_instances = { spriteType = GFX_unit_$_icon_medium_white spriteType = GFX_unit_$_icon_medium_black }
sprite = scalar
```

With `sprite = stealth_destroyer`, both
`GFX_unit_stealth_destroyer_icon_medium_white` and `..._black` must exist.

`## required_any_instance = { ... }` is written the same way and needs only one
of the names:

```
## required_any_instance = { spriteType = GFX_EMI_$ spriteType = GFX_SMI_$ }
```

In both, `localisation` in place of a type asks for a localisation key. Here a
filter needs an icon or a text:

```
search_filters = {
	## required_any_instance = { spriteType = GFX_$ localisation = $ }
	value_set[focus_filter]
}
```

`name_prefix = <prefix>` goes inside a `type[...]` definition, for values the
game completes with a prefix. Only names that begin with the prefix are
instances, and they are named without it:

```
type[idea_picture] = {
	path = "game/interface"
	skip_root_key = spriteTypes
	path_extension = .gfx
	name_field = "name"
	name_prefix = GFX_idea_
}
```

`picture = <idea_picture>` then offers and accepts `egy_corrupt_army_idea` for
the sprite `GFX_idea_egy_corrupt_army_idea`, and a rename of one changes both. An
older engine ignores the option and then finds no instance under the short
name, so rules that use it report every value as unknown there.

A field inside a `subtype[...]` block is required only when it has its own
`## cardinality`, such as `1..1`. Without one it is optional there, although the
same field outside the block would be required. It also stays optional when the
type defines that subtype more than once, because one of the definitions may do
without the field. 4.2.2 and older never require such a field at the top level of
a rule, and apply the `subtype[...]` blocks inside of its blocks all at once.

```
subtype[!has_include] = {
	## cardinality = 1..1
	initial_trait = { ... }
}
```

## CLI JSON reports

`--report-type json` keeps the original flat array. For source positions and
baseline counts, use `--report-type json-detailed` with `validate`, `loc` or
`rules`. For example, a clean report looks like this:

```json
{
  "schemaVersion": 1,
  "root": "/work/checkout",
  "reported": 0,
  "baselineSuppressed": 0,
  "diagnostics": []
}
```

- `root` is `GITHUB_WORKSPACE` when nonempty, otherwise the working directory,
  not necessarily the mod directory. Resolve relative `file` paths against
  `root`. Files outside it use absolute paths. Both use forward slashes.
- `reported` counts all rows in `diagnostics`, regardless of `--fail-on`.
  `baselineSuppressed` counts findings removed by `--ignore-hashes` **after**
  path, code, inline and severity filters. Two findings matching one digest
  count twice. `--refresh-hashes` changes the baseline export, not these counts.
  Without a baseline, including for `rules`, `baselineSuppressed` is zero.
- Each row contains `file`, `severity`, `code`, `message` and `hash`. When
  available, `startLine` and `startColumn` are inclusive and `endLine` and
  `endColumn` mark the exclusive end. Lines and columns start at 1. Columns
  count Unicode code points, not bytes or UTF-16 code units. A point has no
  end fields; a whole-file finding has no positions.

## Where the code lives

The `engine/` directory is the whole engine, a Rust workspace of 16 crates under
`crates/`. `parser` turns script text into an arena AST over the `string_table`
interner, `rules` loads the `.cwt` config into a `RuleSet`, `index` builds the
cross-file lookups, `localization` covers the `.yml` side, and `validation` is
the rule engine plus the per-game validators that emit the CWxxx diagnostics.
`driver` assembles those into the load-and-validate pipeline both front ends
call. `lsp` is the `cwtools-server` binary, with `info` holding the incremental
per-file index behind its hover, goto and find-references, and `cli` is the
`cwtools` binary. The rest are small and sit underneath: `game` (the `Game`
enum, scopes and links), `error_codes` (the shared code catalog), `cache` (the
on-disk AST cache), `file_manager` (file discovery), and `profiling`.

The diagnostics regression guards live in the repository's [`scripts/`](../../scripts/)
directory.

## Documentation

- [Architecture](ARCHITECTURE.md) — the crate map, the batch pipeline, the CLI-vs-LSP split, and LSP features like the idle-gated background reindex.
- [CWXXX error/warning code reference](ERROR_CODES.md) — full catalog of diagnostic codes emitted by the Rust validator.
- [Math expressions](MATH_EXPRESSIONS.md) — the HOI4 math-block operators and what the validator enforces inside one.
- [Profiling guide](PROFILING.md) — how to measure validation performance.

## Projects that use CW Tools

#### [Stellaris tech tree](http://www.draconas.co.uk/stellaristech): <https://github.com/draconas1/stellaris-tech-tree>

An interactive tech tree visualiser that uses CW Tools to parse the vanilla tech files, and extract localisation.

#### [SC Mod Manager](https://github.com/WojciechKrysiak/SCModManager): <https://github.com/WojciechKrysiak/SCModManager/tree/feature/PortToAvalonia/PDXModLib/Utility>

A mod manager that uses CW Tools for parsing and manipulating mod files.
