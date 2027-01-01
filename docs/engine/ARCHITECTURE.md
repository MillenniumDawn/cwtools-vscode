# Architecture

The engine is a Rust workspace under `engine/`, with crates for a parser, a
rule engine, per-game validators, a localisation subsystem, and two front ends
(the `cwtools` CLI and the `cwtools-server` LSP). This doc maps the crates, the
load pipeline, and the lockstep sites for adding a game or an error code. For the
diagnostic catalog see [`ERROR_CODES.md`](ERROR_CODES.md).

## Crate map

Layer 0 (leaves, no cwtools dependencies):

- `profiling`: tracing subscriber + RSS sampling for the CLI/LSP binaries (see `PROFILING.md`).
- `i18n`: locale selection and translated engine messages.
- `string_table`: the string interner. `StringTable::new()` builds a fresh sharded
  table; `Clone` shares that instance only. AST keys are `u32` ids into it.
  `with_overlay()` returns a handle whose *new* strings go into a private,
  reclaimable region instead of the permanent table — the LSP parses mid-edit
  buffers through one so half-typed identifiers do not accumulate for the process
  lifetime. Base ids resolve through any handle and overlay ids resolve through
  any handle to the same table while the region lives; a `ParsedFile` holds the
  region's `OverlayGuard`, so its ids stay valid exactly as long as it does.
- `game`: the `Game` enum plus the scope engine (`ScopeId`/`ScopeContext`/transitions)
  and the config-driven `ScopeRegistry`.

Then, roughly bottom-up:

- `error_codes`: the shared `CW###` catalog (on `i18n`).
- `parser`: Paradox script text to an arena AST (on `string_table`).
- `file_manager`: file discovery + parse orchestration (which dirs/files to walk,
  the exclude globs, the files of a game's DLC packs; on `parser`, `string_table`).
- `cache`: rkyv+zstd on-disk AST cache (`.cwb`), plus the per-file workspace parse
  cache both front ends share (`workspace.rs`) (on `parser`, `string_table`).
- `rules`: `.cwt` rule loading, giving a `RuleSet` of types/aliases/enums and
  scope/link inputs (on `game`, `parser`, `string_table`, `error_codes`, `file_manager`).
- `localization`: `.yml` loc parsing, `LocService`/`LocIndex`, loc reference and
  scope validation (on `error_codes`, `game`, `file_manager`, `parser`).
- `index`: `TypeIndex`/`VarIndex`/`FileIndex` + value-set/complex-enum collection
  plus the vanilla cache payload (on `parser`, `file_manager`, `string_table`, `rules`, `cache`).
- `validation`: the rule engine and per-game validators; emits `ValidationError`s
  (on `error_codes`, `parser`, `rules`, `string_table`, `game`, `index`, `localization`).
- `info`: the incremental per-file index (`InfoService`) backing LSP hover, goto,
  and find-references (on `parser`, `string_table`, `rules`, `index`, `validation`).
  Alias reference fields use validation's position resolver to distinguish
  shared keys such as `id` from definitions and unrelated scalar fields.
- `driver`: the shared load-and-validate pipeline both front ends call
  (on `validation`, `index`, `localization`, and the layers below).
- `lsp`: the tower-lsp server, `cwtools-server` (on `driver`, `validation`, `info`,
  `cache`, `profiling`, and below).
- `cli`: the `cwtools` binary (on `driver`, `validation`, `info`, `profiling`, and below).
- `test_support`: a dev-dependency only. Fetches and caches the pinned upstream
  Stellaris and HOI4 rules the tests read, and holds the helpers more than one
  crate's tests share: the Windows-safe `abs`, the `testfiles` root, the bench
  checkout lookup, the scratch home for spawned binaries, and the CW239 and
  alias branch-limit workspaces (on no engine crate).

The dependency graph is acyclic. `i18n`, `string_table`, and `game` are the
shared leaves; `error_codes` adds only `i18n`.

## Vanilla publication ownership

| Owner | What it protects |
| --- | --- |
| `VanillaState` | The staged payload and its merge-attempt and publication revisions. A retried or superseded walk must not consume another attempt’s payload. |
| `info_service` | The live indexes that readers query. Publish only after rechecking the staged payload and revisions. |
| `config` | The current roots and ignore settings. Under the publication locks, compare them and the settings generation with the snapshot used for I/O. |

`scan/vanilla.rs` resolves paths before taking the publication locks, then acquires
`vanilla_state`, `info_service`, and `config` in that order. A stale snapshot retries
before taking the staged index. `PendingExportSweep` instead tracks pending name
updates; it does not own vanilla publication.

## The batch pipeline

The full load pipeline lives in `crates/driver/src/lib.rs`. Parent-layer
ownership sits in two modules beside it: `parent_mods` resolves which parent
roots a workspace has, and `parent_discovery` decides which of a parent's files
the primary still sees and how a file cap the primary walk already spent carries
into it (`ContinuedScan`). Both front ends reach the second through the
crate-root reexports, so scripts and localisation keep one layering rule.
The steps:

1. Load the `.cwt` rules into a `RuleSet`.
2. Discover and parse the mod files (sharing one `StringTable`, so interned ids match).
3. Build the `TypeIndex` (plus the variable index and, when a vanilla install or
   cache is given, the vanilla index).
4. Expand the modifier keys valid in `alias_name[modifier]` slots.
5. Build the loc index (`LocIndex`) over the mod + vanilla loc keys.
6. Build the per-run `ScopeRegistry` from the config's scopes and links.
7. Validate every file against that prebuilt state.
8. Report the definitions nothing referenced (CW239/CW231).

Steps 3 through 7 are the reusable primitives (`index_base_game`,
`build_scope_registry_arc`, `Prepared`/`validate_prepared`). Both front ends call
them directly, so the order can't drift the way it did before.

Step 8 is the one check a single file can't answer. Whether a
`should_be_used` type's instance (or a Stellaris technology) is ever referenced
depends on every other file, so step 7 records each `<type>` reference the rule
engine resolves (`validate_prepared_tracking_uses`), the driver merges those into
one set, and `references::check_unused_instances` then flags each file's own
definitions that the set doesn't cover. The whole thing is skipped for a config
that marks no type `should_be_used`, which is every non-Stellaris config today.
The LSP runs the same shape against a store it keeps current: the workspace
scan records every file's uses and checks each file against the merged set,
and a per-file revalidation replaces its own file's entry, re-checks that
file, and sweeps the open files that define an instance whose used-status
changed. Same staleness contract as CW100: open files update on edit, closed
files catch up on the next scan.

### DLC packs

The game mounts every `dlc/<pack>/<name>.zip` of its install at the root, so `interface/a.gfx`
in an archive is `interface/a.gfx` to every script. The same goes for the packs in
`integrated_dlc` and in Europa Universalis IV's `builtin_dlc`. Hearts of Iron IV has most packs as
a folder without an archive; their `.dlc` file says `path = dlc/<pack>`.
`file_manager::discover_packed_paths` lists those files under that name, and the base game load
adds them after the other files. From there on they are base game files like any other: type
paths, `replace_path` and file checks see the mounted name.

The path of a file in an archive is the archive's path with the name behind it,
`<install>/dlc/dlc001/dlc001.zip/interface/a.gfx`. `read_text_capped` reads such a path from the
archive. No editor can open it, so the LSP gives out a `cwtools-dlc:` URI for it, and the client
asks for the text with the `getPackedText` command.

An archive that cannot be read is named on stderr and left out; the rest of the base game still
loads. The base game cache is built again when a pack is added or removed, or an archive changes
size.

### CLI vs LSP

`Session` (in `driver`) bundles the primitives into the CLI's batch model: load
everything from disk once into immutable-after-load state, then validate the whole
set (`validate_all`). One `Session` per CLI run. `validate --watch` loads a fresh
`Session` per pass and diffs the diagnostics against the last pass, rather than
updating one. Each pass re-resolves the parents inferred from the workspace
descriptor (explicit roots are resolved once), so watched roots can gain or lose
a parent between passes; launcher `.mod` files outside the watched roots do not wake the watch by themselves.

`validate --file`/`--since` scope the report, not the load: the directory is still
indexed whole, because the cross-file checks need it. `validate_selected` then
skips validating the files outside the scope, but only while the CW239/CW231 use
pass is off — that pass judges each definition against the references from every
file, so a partial run there would invent unused-definition errors. The report
filter in the CLI is what makes a scoped run correct either way.

The LSP does NOT use `Session`. Its index is mutable and incremental (single files
are re-indexed on each edit behind an `RwLock`, with no whole-workspace re-parse),
which doesn't fit `Session`'s load-once ownership. Instead the LSP holds its own
workspace state and builds a `Prepared` from the same shared primitives per
validation. Same sequence, different ownership.

The LSP finds the uses of a name through `UseIndex` in `cwtools_info`. Each file
keeps one packed list of its uses, and the index holds only which files have a
name. A value or a key that the rules read as a `<type>` is stored under that type,
and so is a name behind a prefix such as `sp:my_project` or
`party_popularity@communism`, whatever the rules take in its place. A key that no
rule names, such as the call of a scripted effect or `communism_drift`, can be an
instance of several types or of none, and that changes as definitions come and go.
It is stored as it stands and compared with the type index when someone asks for the
uses, so neither an edit nor a scan has anything to classify again. The uses in open
buffers are read from their text when someone asks, because the index can be behind
it. CodeLens asks too often for that: open buffers keep settled references for it.
`TypeIndex` records the instance names that come and go, and those references are
renewed when some key has one of these names.

A mod's file replaces the base-game file with the same path, and what only the
replaced file defines is gone. So the base-game cache keeps its names file by
file (`index::BaseGameFiles`). `driver::base_game_shadow` says which files are
hidden, from the `replace_path`s and from the files that discovery found in the
mod and its parents, and `BaseGameFiles::visible` puts the names of the others
together. The editor keeps the shadow of its last scan. When a file comes or goes
that the base game or a parent mod has too, it runs a quiet full scan.

Both front ends read the same base-game cache, and both have to consume all of
it. The LSP routes the visible part in one place
(`Backend::stage_vanilla_payload_transaction`) which destructures it
exhaustively. A field added to it is then a compile error on the side that ignores it, rather
than a check that quietly answers differently in the editor: CW113 was dead in
the LSP for as long as it was because the load dropped `file_paths` (#283), and
`var_names` is still deliberately unrouted there (#306). The file index CW113
resolves against is built on both sides by
`driver::build_file_index_with_vanilla_shadow`, over the workspace root and the
base game together. Without base-game data the editor fills it with the mod's
files alone, which is enough to complete a path. CW113 stays off then, since half
an index would flag every reference into vanilla content.

Both front ends validate an `inline_script` call site against the mod's
`common/inline_scripts` bodies (CW274 and the body's own diagnostics). `Session`
loads the bodies once, with the rest of the workspace. The LSP keeps its own
registry of them. Every full scan rebuilds it, reading an open script from its
buffer and a closed one from the parse cache. Between scans it updates in place:
an edit, a watched-file change, or a close that restores the disk text
re-registers the body, and a delete removes it. Each change queues the script's
name for the dependent sweep, so open callers revalidate on the same pass.

### Rename snapshots

Rename captures open-document versions, content hashes and the edit generation
before reading its source and collecting cross-file edits. Every rename path
uses those captured versions in `documentChanges`. Before returning either
versioned or unversioned edits, it checks that the edit generation and each
target's open state, version and content hash still match. A change, open or
close during the operation returns `ContentModified` (-32801) without edits;
the client can retry against the new document state.

The localisation scan keeps its existing streaming text lifetime. Rename
retains only small request metadata alongside the collected edits, rather
than retaining every scanned file's text.

### Rename replacement names

Rename validates the replacement for its target before collecting edits.
Script constants keep their `@` prefix and accept a non-empty identifier;
localisation keys accept ASCII letters, digits, underscores, dots and hyphens,
using the same character predicate as localisation validation.
Type names must parse as one definition key and one reference value. After
unquoting, they cannot begin with `@` or `[`, or contain `$`, because those forms
have constant, scripted-localisation or macro-parameter meaning. Complete
quoted type names are supported, and edits replace the whole quoted token at
quoted targets. Names that script sets, such as variables and flags, accept
letters, digits and underscores, and a flag also dots. Invalid replacement names
return `RequestFailed` (-32803) without a workspace edit.

### Rename of definitions

The index says which files use a name. Rename parses each of them as it is now and
collects its uses again, so every edit comes from the current text. It changes a
place only where the rules take the type of the name, which is where Go to
Definition leads to it. One definition can have several names: the sprite
`GFX_idea_gold` is the idea picture `gold` too, and a rename of one changes both.
Rename answers `RequestFailed` when names would be left without a definition: the
name comes from a `duplicate_archetypes` entry, copies that such an entry makes out
of it are in use, or the new name loses a prefix that its other name needs.

### Rename of names that script sets

A flag, variable, array or event target has no definition with a type, so its
uses are found word by word: every place where Go to Definition would look for
the same name. Rename answers `RequestFailed` when it could miss a use: the game
sets the name too, the game or the script completes it (`my_flag_@ROOT`,
`my_[TYPE]_flag`), or it stands in a place that no rule describes.

### Graph requests

The `getGraphData` executeCommand takes an entity type, a depth and the start of
the graph: a root instance, or `null` and a file URI. A root is followed to its
users. The definitions of a file are followed both ways, to their users and to
the names they use, and a file that defines nothing gives an empty list. Without a
start, the graph begins at the first instances of the type in the workspace.

The command requires a completed initial scan, loaded rules, and an index
containing entities. After initialization, a refusal for any of these
prerequisites returns LSP `RequestFailed` (-32803) with a message naming the
missing prerequisite. `ServerNotInitialized` (-32002) remains the transport's
rejection for requests received before `initialize` completes.
Invalid graph arguments and unknown entity types return `InvalidParams`
(-32602).

### Files changed on disk

`process_watched_batch` in `scan/watched.rs` collects what the editor reports within half a
second. More than 200 files start a full scan. Fewer are all indexed first and checked after
that, because the files of a `git pull` use names of each other. A file with an unused
definition (CW239, CW231) is checked last. Open files that use a changed name are checked
again. A closed file that did not change itself waits for the next scan.

### Background reindex

A long-running session drifts: files deleted while the server had no watcher event,
a settings change that only lands on the next scan. To catch that, the LSP runs a
periodic quiet rescan (`background_reindex_loop` in `scan/reindex.rs`, spawned once
from `initialized`). It re-runs the same `validate_entire_workspace` the startup scan
does, but `quiet`: no loading bar, though diagnostics still publish, so an error
fixed outside the editor clears.

The loop is idle-gated. Each cycle re-reads the effective interval, sleeps it out,
then waits for the user to go idle before running (`should_run_background_pass`:
the initial index is ready, no scan already running, and at least
`backgroundReindexIdleSeconds` (default 15s) since the last activity).
`mark_activity` resets that idle clock on edits, completion, hover,
and navigation, so a background pass never competes with a request the user is
waiting on. The re-entrancy guard (`scan_in_progress`) means a background pass and a
foreground scan can't overlap; the loser skips.

The cadence is the `backgroundReindexIntervalMinutes` initializationOption (default
`0`, which disables the loop entirely: a client that never sends the option gets no
background passes). It is also live-updatable through `workspace/didChangeConfiguration`
(`config.rs`), so toggling the setting takes effect without a restart. The
`reindexWorkspace` executeCommand forces an immediate foreground rescan on demand;
it reports "already in progress" when it loses the guard instead of silently
no-oping. `CWTOOLS_REINDEX_INTERVAL_SECS` / `CWTOOLS_REINDEX_IDLE_SECS` override the
interval and idle window for tests.

## Per-game validators

Generic rule validation runs first (the `.cwt` engine in `validation/src/rule_core`).
Then `run_game_validators` (`validation/src/per_game/mod.rs`) adds:

- `common` checks (duplicate `unique` type keys, CW261),
- cross-game `structural` hints (empty `if`/`limit`, `NOT` misuse, redundant booleans), then
- a dispatch on `Game`: `stellaris` (full validators), `hoi4` (cleanup hints),
  and `_ =>` common-only for EU4 and `custom`.

The `_ =>` fallback is intentional: a game with no per-game module still gets the
common + structural checks. Scope and link behavior is config-driven, not hardcoded
per game. `scopes.cwt` and `links.cwt` load through `ScopeRegistry`
(`game/src/scope_registry.rs`), so the scope checks (CW104/105/106, CW243-245,
CW247, CW248, CW260) work for any game that ships those files.

`RuleSet::reindex` builds an immutable candidate index beside each stable
`RuleBody` allocation. The RuleSet owns the Arc body with its index, so the
pointer key stays valid across RuleSet clones and cannot be reused while cached.
Case-insensitive specific keys use hash buckets and fallback rules stay in
source order. Validation retains the index beside mutable cardinality state;
semantic, color, document-link and cursor walks reuse it across each body
traversal. Transient merged subtype/alias bodies get a traversal-local index.
Narrow bodies use a single ordered scan to avoid paying to build a map. Alias
patterns are bucketed by their first prefix byte; duplicate rules and overload
precedence are preserved.

## Adding a new game

A new `Game` variant touches these sites, in lockstep:

1. `game/src/constants.rs`: add the variant, its `Display` arm and a `from_str`
   arm. There are no per-game scope tables; scopes and links come only from the
   game's config (step 7).
2. `game/src/scope_registry.rs`: no new arm. The registry is generic and built
   from `scopes.cwt`/`links.cwt` via `from_config`.
3. `validation/src/per_game/mod.rs`: add a dispatch arm only if the game gets a
   dedicated validator module. Otherwise the `_ =>` default handles it.
4. `validation/src/per_game/structural.rs`: add a CW223 message arm only if the
   game's boolean operators differ from the default (HOI4 already overrides it).
5. `localization/src/commands.rs`: usually nothing. The `Lang` set is one global
   list shared by every game, not a per-game one. Add a variant (and its arms in
   `key_to_language`, `Lang::from_name`, `Display`) only if the new game ships a
   language cwtools doesn't already recognize.
6. `lsp/src/paths.rs`: add the Steam install-folder name to `discover_vanilla_dir`.
7. Ship `scopes.cwt` and `links.cwt` in the game's `.cwt` config (a separate repo).
   Loc scope checks also resolve through that registry; without it they are
   lenient.

The compiler catches some of these for you. The `Game` match in `constants.rs`
(`Display`) has no `_ =>`, so a new variant won't compile until you handle it.
That is the safety net. Do not add a catch-all to silence it. The remaining
sites (`from_str`, `discover_vanilla_dir`, the per-game dispatch, the CW223
message) have deliberate fallbacks, so a new variant compiles and behaves as
the generic default until you add its arm.

## Adding an error code

There is no central registry to update. Three edits:

1. Add one `pub const CW###_NAME: ErrorCode = ...` in `error_codes/src/lib.rs`.
2. Reference it at the emit site (in `validation` or `localization`), usually via
   `ValidationError::from_code`.
3. Add a row to `docs/engine/ERROR_CODES.md`.

## Module layouts (the split god-files)

The largest areas are directory modules, each a thin `mod`/`lib` over focused files:

- `validation/src/rule_core/`: the `.cwt` rule engine (`matching`, `children`,
  `leaf`, `alias`, `subtype_merge`, `suggest`, `mod`). The biggest of the set.
- `game/src/scope_engine/`: `engine` (`ScopeId`/`ScopeContext`/transitions)
  over `mod`.
- `lsp/src/completion/`: `request` (the `textDocument/completion` handler),
  `gui_entries` (the entries of a HOI4 scripted GUI),
  `builders` (item construction), `filter` (ranking and subsequence prefilter),
  `snippets`, `scopes` (scopes in a script), `scope_names` (scopes in a
  localisation text), `cwt` (completion inside the rules files themselves),
  `loc_keys` (the prefix-searchable view of the loc-key union), `resolve` (lazy
  `completionItem/resolve`), over `mod`.
- `lsp/src/code_action/`: `payload` (Diagnostic.data codec + document quickfix),
  `create_loc_key` (CW100), `fix_all` (`fixAllWorkspace`), `ignore_code` (the
  "Ignore CWxxx in this workspace" action), over `mod`.
- `lsp/src/workspace_edit.rs`: hands the edits of a workspace command to the
  editor, 50 files at a time (shared by `fixAllWorkspace` and `formatWorkspace`).
- `lsp/src/scan/`: `workspace` (the full scan), `reindex` (the quiet background
  pass), `loc` (loc rebuild + display collection), `vanilla` (base-game indexing
  and its loc memo), `watched` (`didChangeWatchedFiles` coalescing), over a `mod`
  that keeps the shared guards, constants and stat-signature helpers.
- `lsp/src/navigation/`: `goto`, `set_names` (goto, references and rename for
  variables, flags and other names that script sets), `references`, `rename`,
  `symbols`, `structure`
  (folding/selection), `use_sites` (the uses in open files) and `helpers` (the shared
  range/symbol utilities), over a thin `mod`.
- `lsp/src/state.rs`: `Backend`, `DocumentState` and the document store — the
  server-wide state `main` used to carry inline.
- `lsp/src/meta_names.rs`: the `[NAME]`s in the text of a `meta_effect` or
  `meta_trigger` (shared by hover, completion and navigation).
- `lsp/src/cursor.rs`: cursor resolution types and rule→hint mapping (shared by
  hover, goto, rename).
- `lsp/src/gui_elements.rs`: the buttons, icons and texts in the window of a HOI4 scripted
  GUI (shared by completion and goto).
- `info/src/`: `position` (element-at-cursor), `references` (reverse type-ref
  index), `lib` (InfoService + FileInfo).
- `driver/src/`: `lib` (`Session`, discovery and the parse cache), `base_game` (the base
  game's part of a session), `parent_discovery` and `parent_mods` (parent mods),
  `province_map`, `diagnostic_hash`.
- `index/src/`: `type_index`, `path_match`, `collect`, `variables`, `dynamic_values`,
  `base_game` (what the base game defines, file by file) and `vanilla_cache` (its file on
  disk), behind a thin `lib.rs` that re-exports the public surface.
  `file_symbols` is what one file adds to the index: the driver, the base-game index and
  `InfoService` all collect and merge through it.

## Localisation subsystem

The loc system resolves `$KEY$` references in game script files to their translated
text (shown in hover tooltips) and validates that referenced keys actually exist
(CW100/CW122), plus the loc-file checks (CW225/234/259/268/275).

### Data flow

```
.yml files on disk
       |
       v
  LocService (parses .yml -> Vec<LocFile>)
       |
       |--> LocIndex (lowercased keys, each with its languages)
       |         - exists_any(key): does this key exist in any language?
       |         - missing_synced_languages(key): which languages lack it?
       |         - commands(key): the [commands] in its text
       |
       |--> loc_text map (key -> translations with their language and file)
                 - used by hover to show translations
                 - rebuilt on the workspace scan, then patched per loc edit
```

### Current implementation

All loc data lives in memory:

- **`LocService`**: owns every parsed `LocFile` (the full AST of every `.yml`
  file). Built from disk during the workspace scan. Dropped after the index is
  built to free memory (2.5M entries on Millennium Dawn with all languages).
  A file's text is kept once. The key and the value of a `LocEntry` are
  `TextSlice`s, 16 bytes that point into it, and only the entries whose value
  holds `$KEY$` references or commands carry a `LocElements`.
- **`LocIndex`**: one map from each lowercased key to the languages that define
  it, one bit each, plus the `LocElements` of the texts with commands, shared
  with the entries. Built from `LocService`, then the service is dropped. Answers
  existence queries for config validation.
- **`loc_text`**: the `LocText` map for hover display. Built from `LocService`
  before it's dropped. Rebuilt on the full workspace scan, then patched on every
  loc edit: the edited file's translations go and come back at the file's old
  place, so another file's text for the same key is kept. The texts are
  `TextSlice`s as well, so a file's text stays in memory as long as the map holds
  one of its translations.
- **`loc_live_overlay`**: per-open-file key sets for incremental `$ref$`
  checks. Updated on every loc file edit so newly-added keys resolve
  immediately without a full rescan.
- **`loc_watched_overlay`**: the same key sets for loc files changed on disk
  that are not open. Unioned with `loc_live_overlay` at the `$ref$` sites.
  Survives a scan on purpose (the scan's disk reads can predate the watched
  change).

A SQLite-backed hover-text store was considered (to skip re-parsing unchanged files
and stream results) but is not planned. The in-memory maps are cheap enough to rebuild.

## Build and profiling

See `BUILD.md` for build instructions and `PROFILING.md` for runtime profiling.
