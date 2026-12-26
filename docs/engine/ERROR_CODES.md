# CWTools Error Codes

Each diagnostic the validator emits carries a `CWxxx` code. The codes mirror the F# cwtools catalog with a few intentional renumberings (see [Reconciliations](#reconciliations) below). They are emitted from `crates/validation` and `crates/localization` (the loc-file and `[command]` checks), plus the CW600 block from `crates/rules`, and surfaced through the LSP server as editor diagnostics or printed to stdout by the CLI.

## Severity levels

| Severity | LSP equivalent | Typical use |
|---|---|---|
| Error | `error` | Definite defect -- game will likely not load or behave correctly |
| Warning | `warning` | Probable problem, or a thing that's usually wrong |
| Information | `information` | Style / performance hint; not a defect |
| Hint | `hint` | Low-priority suggestion |

## How to read an entry

**Status** values used below:

- **Emitted** -- the check runs and produces this code today.
- **Emitted (reconciled from F# CWxxx)** -- emitted today under the F# ID after an intentional renumber; the old Rust-invented ID is retired.
- **Defined, emission pending (subsystem)** -- the const exists but the check is not wired in; see [Pending subsystems](#currently-not-emitted-pending-subsystems).
- **Defined, not wired** -- the const exists but nothing emits it yet. Either it's superseded by a more specific code, or a generic check would need a complete registry to stay false-positive-safe (the project never trades correctness for coverage).
- **Emitted (escape hatch `CWTOOLS_...`)** -- runs by default; the env var disables it.
- **Emitted (needs a base-game index)** -- runs only when `--vanilla` or `--vanilla-cache` gave the run one. Every check with this status answers against the union of the mod's definitions and the base game's; with only the mod indexed it cannot tell a genuinely missing definition from one the base game supplies, so it reports nothing rather than flagging every vanilla reference. `cwtools validate` says so on stderr when it happens ("no base-game data loaded, so CW113, CW222, CW500 report nothing"), and carries the same line as a `::notice::` in the `github` report and a `toolConfigurationNotifications` entry in the `sarif` one. The codes are CW113, CW222, CW292, CW296, CW297, CW298, CW299, CW500, CW503, CW504 and, for Stellaris, CW227, CW229 and CW250.

Every row carries an anchor of its lowercased code, so `#cw113` lands on CW113
and keeps working when the headings around it change. The editor's "open
documentation" link on a diagnostic and the SARIF `helpUri` both point here that
way.

64 of F#'s 71 codes (after the experimental/dead cleanup) have a Rust
definition. Codes with no emission site in either engine were removed from
both; see [Removed](#removed-experimental--dead-deleted-from-both-engines).

The other 7 F# codes were superseded placeholders, dropped rather than kept
as unwired consts: CW002, CW249, CW998, CW999 had no path to emission;
CW102/103 are covered by the rules-engine structural codes CW262/263,
and CW241 by CW262-265.

## Suppressing a diagnostic

Three ways, all case-insensitive about the code:

- Inline, on the line it fires on: `# cwtools-ignore CW100`. The directive
  covers its own line and the lines directly above and below it, so the
  trailing form (`foo = bar # cwtools-ignore CW100`) and the standalone
  comment on either side both work. It names as many codes as you like
  (`# cwtools-ignore CW100 CW246`), and a second `#` ends the list, so a human
  note after it is not read as a code. Read from the raw source rather than the
  AST, so it works in loc files and in a file that failed to parse. Hashes
  inside double-quoted values, including escaped quotes, are literal text and
  cannot start a directive. An unclosed quote ends at the newline for this
  scan, so real comments on later lines still work. Localization entries allow
  embedded unescaped quotes, so their literal extends through the final
  unescaped quote. A quoted note after a localization directive is ambiguous:
  `KEY:0 "value" # cwtools-ignore CW100 # "note"` stays literal and suppresses
  nothing. Put the directive after the final quote or on a separate line. A
  diagnostic with no line cannot be suppressed this way; CW254 counts as on
  line 1. `cwtools fix` leaves a suppressed diagnostic alone.
- Per run: `--ignore-code CWxxx` on the CLI (repeatable), or `ignore-codes` in
  `cwtools.toml`. `--only-code` is the inverse.
- Per workspace: the editor's `cwtools.errors.ignore` setting, which the "Ignore
  CWxxx in this workspace" code action writes for you.

The two escape hatches that turn off a whole family, `CWTOOLS_NO_SCOPE_CHECKS`
and `CWTOOLS_NO_VAR_CHECKS`, are described under
[Wired, runs by default](#wired-runs-by-default-with-an-escape-hatch).

---

## CW001 -- Localisation parse error

| ID | Severity | Message | Meaning | Status |
|---|---|---|---|---|
| <a id="cw001"></a>CW001 | Error | Localisation file parse error: {} | A line in a `.yml` loc file could not be parsed (no `:` separator). The parser recovers and continues; one diagnostic per bad line. Mirrors F# `validateLocalisationSyntax` / `YAMLLocalisationParser` `Failure` path. | Emitted |

---

## CW100-CW123 -- Core: loc, variables, triggers/effects, scope, misc

| ID | Severity | Message | Meaning | Status |
|---|---|---|---|---|
| <a id="cw100"></a>CW100 | Warning | Localisation key {} is not defined for {} | A referenced localisation key has no entry for the named language. Also covers the `## required` keys a type declares, both the name-derived form (`name = "$_desc"`) and the explicit-field form, where the key is the value of a child field (`title = title`). An instance that omits the explicit field is not flagged; the missing field is the rules' cardinality complaint. | Emitted |
| <a id="cw101"></a>CW101 | Error | Constant {} is not defined in this file | HOI4: a script uses an `@name` constant that its file does not define. The game reads a constant only in the file that defines it. Quoted text, such as the flag icon `"@GER"`, is not checked, nor is a file with a syntax error. | Emitted |
| <a id="cw104"></a>CW104 | Error | {} trigger used in incorrect scope. In {} but expected {} | A trigger is used in a scope it doesn't accept. | Emitted (escape hatch `CWTOOLS_NO_SCOPE_CHECKS=1`). Scope tracking handles links/iterators/data-refs/root-scope; a DLC-scope long tail may still surface false positives |
| <a id="cw105"></a>CW105 | Error | {} effect used in incorrect scope. In {} but expected {} | An effect is used in the wrong scope. | Emitted (escape hatch `CWTOOLS_NO_SCOPE_CHECKS=1`) |
| <a id="cw106"></a>CW106 | Error | {} scope command used in incorrect scope. In {} but expected {} | A scope command is used outside its valid scope. | Emitted (escape hatch `CWTOOLS_NO_SCOPE_CHECKS=1`) |
| <a id="cw107"></a>CW107 | Information | Event is missing mean_time_to_happen, is_triggered_only, fire_only_once, or trigger={always=no}. Performance concern: event may fire every tick. | An event has no guard against running every tick. | Emitted (reconciled from F# CW107 / formerly Rust CW300) |
| <a id="cw108"></a>CW108 | Error | This research_leader is missing required "area" | A `research_leader` block omits the required `area` field. | Emitted (Stellaris only; `research_leader` nested in `common/technology/*.txt`) |
| <a id="cw109"></a>CW109 | Information | This research_leader uses area {} but the technology uses area {} | The area in `research_leader` disagrees with the enclosing technology's area. | Emitted (Stellaris only; args leader-then-tech, F# had them swapped) |
| <a id="cw110"></a>CW110 | Error | No category found for this technology | A technology definition has no category. | Emitted (Stellaris only; any `common/technology/*.txt` root block) |
| <a id="cw113"></a>CW113 | Error | File {} not found, this is case sensitive | A file path referenced in script doesn't exist. In HOI4 this includes the picture of a leader that `create_country_leader` or a similar effect creates; a plain file name there must be a file in the folder of a country, `gfx/leaders/<TAG>`. Every indexed file (mod and base game, live or cache-restored) is matched by exact on-disk case, so a case-mismatched reference is flagged for case-sensitive filesystems (Linux/Mac). On by default; set `case-sensitive-files = false` in `cwtools.toml` (or pass `--case-sensitive-files false`) for a Windows-authored mod that must tolerate case mismatches. | Emitted (needs a base-game index; FilepathField refs are checked against the mod+vanilla file index) |
| <a id="cw120"></a>CW120 | Information | Trigger {} can be made a pretrigger (see code action to fix) | A trigger that could be promoted to a pretrigger for performance. | Emitted (Stellaris only; per-scope set, event `trigger` and pop-job `possible` blocks) |
| <a id="cw121"></a>CW121 | Warning | This 'if' trigger contains no effects | An `if` block contains only a `limit` or nothing at all. | Emitted |
| <a id="cw122"></a>CW122 | Information | Localisation key {} should not be quoted when used inline, this can cause unexpected behaviour | A loc key is wrapped in quotes where it is used inline. | Emitted |
| <a id="cw123"></a>CW123 | Warning | {}, and no event in this file uses '{}' | HOI4: an event shows a text of another event, or the same text twice, although it has a text for that place that nothing in the file uses. Copying an event or an option easily leaves this behind, such as `my_event.12.a` in an option of `my_event.13`, or `my_event.12.a` in two options while `my_event.12.b` is unused. A quick fix puts in the unused text. Covers titles, descriptions and options. | Emitted (HOI4 only) |

---

## CW220-CW282 -- Loc references, event targets, bool/syntax hints, rules engine, type system

### CW220-CW222 -- Event targets / event index

| ID | Severity | Message | Meaning | Status |
|---|---|---|---|---|
| <a id="cw220"></a>CW220 | Error | {} or an event it calls require the event target(s) {} but they are not set by this event or by all possible events leading here | A required event target is never set on any path leading to this event. | Defined, emission pending (event-target dataflow + cross-file event index) |
| <a id="cw221"></a>CW221 | Warning | {} or an event it calls require the event target(s) {} but they may not always be set by this event or by all possible events leading here | A required event target is not set on all paths leading to this event. | Defined, emission pending (event-target dataflow + cross-file event index) |
| <a id="cw222"></a>CW222 | Warning | The event id {} is not defined | A reference to an event id (`<event>` or `<event.country_event>`) that has no definition. | Emitted (needs a base-game index; relabeled from CW500 for `<event>` type refs) |

### CW223 -- Boolean/syntax structural hints

| ID | Severity | Message | Meaning | Status |
|---|---|---|---|---|
| <a id="cw223"></a>CW223 | Information | Do not use NOT with multiple children, replace this with either NOR or NAND to avoid ambiguity | `NOT` wraps more than one child, which is ambiguous. | Emitted |

### CW225-CW226 -- Localisation cross-references

| ID | Severity | Message | Meaning | Status |
|---|---|---|---|---|
| <a id="cw225"></a>CW225 | Error | Localisation key "{}" references "{}" which doesn't exist in {} | A loc string's `$KEY$` reference points to a key that has no definition. | Emitted |
| <a id="cw226"></a>CW226 | Error | Localisation key "{}" uses command "{}" which doesn't exist | A loc string's `[Command()]` single-segment Jomini call names a command not found in the scope registry (with a loaded registry). A `?`-marked variable read (`[?ROOT.war_support\|1]`) is checked against the project's variable registry: the config's built-in `value[variable]` reads plus every name the mod sets, so only a name neither knows is reported. A chain without the `?` ends in a command or a scripted-localisation name and stays lenient, as does one reading through a variable (`[?some_var.SomeLoc]`) or through a segment the scope engine can't resolve. A chain with an empty segment is skipped whole, which is what a parenthesised Jomini expression (`[(Character?.GetName:'CAP_SCIENTIST')]`) parses to. Mirrors F# `validateJominiLocalisationCommandsBase` `LocNotFound`. | Emitted (see [where the loc command checks run](#where-the-loc-command-checks-run)) |

### CW227-CW233 -- Section/component/mesh/entity (Stellaris-specific)

| ID | Severity | Message | Meaning | Status |
|---|---|---|---|---|
| <a id="cw227"></a>CW227 | Error | Section template {} can not be found | A ship design references a section template that doesn't exist. | Emitted (needs a base-game index; Stellaris only; walks `ship_design`/`global_ship_design`; `DEFAULT_COLONIZATION_SECTION`/`DEFAULT_CONSTRUCTION_SECTION` exempt) |
| <a id="cw228"></a>CW228 | Error | Section template {} does not have a slot {} | A section template is referenced with a slot name it doesn't define. | Defined, emission pending (vanilla data registries) |
| <a id="cw229"></a>CW229 | Error | Component template {} can not be found | A ship design references a component template that doesn't exist. | Emitted (needs a base-game index; Stellaris only; walks `ship_design`/`global_ship_design`) |
| <a id="cw230"></a>CW230 | Warning | Component and slot do not match, slot {} has size {} and component {} has size {} | The size of a component doesn't fit the slot it's placed in. | Defined, emission pending (vanilla data registries) |
| <a id="cw231"></a>CW231 | Warning | Technology {} is not used | A technology definition is never referenced anywhere. | Emitted (Stellaris only; same reference map as CW239, minus F#'s exemptions: `prereqfor_desc`, `modifier`, `feature_flags`, `weight = 0`, `weight_modifier` factor 0) |
| <a id="cw233"></a>CW233 | Error | Entity {} is not defined | A section or other asset references an entity that isn't defined. | Defined, emission pending (vanilla data registries / asset index) |

### CW234-CW238 -- Loc placeholders, zero-modifier, if/else order

| ID | Severity | Message | Meaning | Status |
|---|---|---|---|---|
| <a id="cw234"></a>CW234 | Information | Localisation key {} is a placeholder for {} | A loc value is `REPLACE_ME` or similar placeholder text. | Emitted |
| <a id="cw235"></a>CW235 | Warning | Modifier {} has value 0. Modifiers are additive so likely doesn't do anything | A known modifier is set to `0`, which is a no-op for additive modifiers. Fires wherever the key is a confirmed modifier: with no matching rule at all, and inside a `modifier = { ... }` block, where the key matches through the `modifier` alias. A key that matches a rule field of the block's own is left alone even when it shares a modifier's name, so a legitimate `factor = 0` is not flagged. | Emitted |
| <a id="cw236"></a>CW236 | Warning | Nested if/else in effects was deprecated with 2.1 and will be removed in a future release | Stellaris: nested `if/else` in effects, deprecated since 2.1. | Emitted |
| <a id="cw237"></a>CW237 | Information | 2.1 changed nested if = { if else } behaviour in effects. Check this still works as expected | Stellaris: ambiguous nested `if = { if else }` after 2.1 behaviour change. | Emitted |
| <a id="cw238"></a>CW238 | Error | An else/else_if is missing a preceding if | An `else` or `else_if` block has no antecedent, either as a preceding sibling (`if = {…} else = {…}`, Stellaris 2.1+) or as the enclosing `if`/`else_if` it nests inside (HOI4 and pre-2.1 Stellaris). | Emitted (cross-game, both chain spellings; CW236/CW237 remain Stellaris-only) |

### CW239 -- Unused type

| ID | Severity | Message | Meaning | Status |
|---|---|---|---|---|
| <a id="cw239"></a>CW239 | Warning | {} of type {} is not used anywhere, but is expected to be | A `should_be_referenced` type instance is never referenced in any other file. | Emitted (reconciled from Rust CW502) |

Both CW239 and CW231 answer a project-wide question, so they run once at the end
of a batch run instead of per file: the rule engine records every `<type>`
reference it resolves, the driver merges those, and each file's own definitions
are then checked against the merged set. Nothing happens unless the config marks
a type `should_be_used` (Stellaris also tracks `technology`, for CW231), so on a
config that marks none the whole pass is skipped.

Two consequences worth knowing. In the editor the answer comes from a store the
workspace scan seeds and every revalidation keeps current, so an open file's
CW239 updates as references are added and removed, but a closed file's only
refreshes on the next scan (the CW100 contract). And only the mod's own
definitions are checked, since a run validates the mod, not the base game it
sits on.

### CW240-CW248 -- Rules-engine dynamic codes

These are the core rules-engine codes. A `## severity` option on the rule overrides the default for CW240 and CW242, and for CW222, CW500 and CW503 on a `<type>` field. When the rule also has `## error_if_only_match`, the option sets the severity of that message (CW272) instead of CW240, CW222, CW500 and CW503. The other codes keep the severity listed here.

| ID | Severity | Message | Meaning | Status |
|---|---|---|---|---|
| <a id="cw240"></a>CW240 | Error | {} | A value didn't match its rule's field type (int/float/enum/bool/date, etc.). An enum accepts only its listed members, whatever its size. An enum with no listed members, or with an `@` constant member, accepts any value, and `complex_enum` values are not checked, except that with a base game loaded HOI4 reports one the game files lack in a bare list (CW264; country tags excluded). The other exception is HOI4's `enum[provinces]`, whose members are the IDs in the `map/definition.csv` in effect (the mod's, else a parent's, else the base game's) instead of the ones collected from strategic regions. A whole number off that map is not accepted where the rules expect a province: CW240 for a value, CW264 in a bare list, and a key is judged by the block's other rules. Variables and scope names pass, and province 0 is always valid. Without a readable map, provinces are not checked. In HOI4 it also reports a block where the field takes a name, a number or a text. A number may be a [math expression](MATH_EXPRESSIONS.md), and a text may be a block with a `localization_key`. | Emitted |
| <a id="cw242"></a>CW242 | Warning | {} | A field appears too few or too many times (cardinality violation). | Emitted |
| <a id="cw243"></a>CW243 | Error | Target "{}" has incorrect scope. Is {} but expect {} | The value is another scope than the field expects: a country tag or a chain that leads to a country where a state goes, or `THIS` in the wrong block. | Emitted (escape hatch `CWTOOLS_NO_SCOPE_CHECKS=1`) |
| <a id="cw244"></a>CW244 | Error | {} is not a target. Expected a target in scope(s) {} | A value is not a valid target in any of the expected scopes. In HOI4 that includes two to four capitals that no country tag has, such as `transfer_state = PERV`, once the base game is loaded. | Emitted (escape hatch `CWTOOLS_NO_SCOPE_CHECKS=1`) |
| <a id="cw245"></a>CW245 | Error | Error in target. Link {} was used in scope {} but expected {} | A scope link inside a target chain was used in the wrong scope. | Emitted (escape hatch `CWTOOLS_NO_SCOPE_CHECKS=1`) |
| <a id="cw246"></a>CW246 | Warning | The variable {} has not been set | A referenced variable hasn't been assigned anywhere the engine can see. HOI4 also checks a name with a scope in front, as in `add = GER.my_var`. A variable named by a key, as in `check_variable = { my_var > 1 }`, and one that stands for a scope, as in `var:my_target = { ... }`, are checked only with a base-game index. | Emitted (escape hatch `CWTOOLS_NO_VAR_CHECKS=1`) |
| <a id="cw247"></a>CW247 | Error | Trigger/Effect/Modifier {} used in wrong scope. In {} but expect {} | A trigger, effect, or modifier rule was used in the wrong scope. | Emitted |
| <a id="cw248"></a>CW248 | Error | Invalid scope command {} | A scope command is not valid here. | Emitted (escape hatch `CWTOOLS_NO_SCOPE_CHECKS=1`) |

### CW250-CW253, CW280-CW304 -- Game-specific and cleanup hints

| ID | Severity | Message | Meaning | Status |
|---|---|---|---|---|
| <a id="cw250"></a>CW250 | Error | {} | A planet-killer component template lacks its support script. | Emitted (needs a base-game index; Stellaris only; needs a matching `on_destroy_planet_with_<key>` on_action and `can_destroy_planet_with_<key>` scripted trigger) |
| <a id="cw251"></a>CW251 | Warning | This {} is unnecessary | A boolean operator (`AND`/`OR`) is nested directly inside an identical operator. | Emitted |
| <a id="cw253"></a>CW253 | Information | Consider using "set_name" instead for consistency | `set_empire_name` or `set_planet_name` should be replaced with `set_name`. | Emitted |
| <a id="cw280"></a>CW280 | Information | {} = { always = ... } matches the default and can be removed | HOI4 cleanup hint: a field whose body is exactly `{ always = <bool> }` matching the field's default (e.g. `allowed_civil_war = { always = no }`) is a no-op and can be deleted. Rust-original (no F# equivalent); field/default table in `per_game::hoi4`. | Emitted |
| <a id="cw281"></a>CW281 | Warning | This 'limit' contains no triggers | A `limit = { }` block with no conditions. An empty limit matches everything, so it is almost always forgotten conditions or dead weight. Rust-original (no F# equivalent); emitted from `per_game::structural`. | Emitted |
| <a id="cw282"></a>CW282 | Information | This is the default value ({}) and can be omitted | A bool field explicitly set to the engine default declared by the rule's `## default_bool` directive, so the line is redundant. Rust-original (no F# equivalent); emitted from `rule_core::children`. | Emitted |
| <a id="cw283"></a>CW283 | Error | Localisation key "{}" calls scripted GUI callback "{}" which does not exist | A HOI4 `[!name]` localisation call names no direct callback key under an indexed scripted GUI's `effects` or `triggers` container. Rust-only (no F# equivalent). | Emitted when the workspace or vanilla callback registry is populated |
| <a id="cw284"></a>CW284 | Warning | Icon "{}" is a raw texture path; use a GFX_ sprite registered in interface/*.gfx. Raw paths crash the air battle window on macOS and Linux. | A value beginning with `gfx/` or ending in `.dds`, `.tga`, or `.png` in an `icon` directly inside `create_equipment_variant`, wherever the effect is called, or a bare entry in `pool.icons` in `.txt` files under `gfx/interface/equipmentdesigner/graphic_db/`. Dynamic `$...$`, `[...]`, `<...>`, and `@...` values are exempt. Unregistered sprite names are a separate reference check. Reported in the editor, CLI, and SARIF; the usual inline, CLI code, and workspace suppression routes apply. | Emitted |
| <a id="cw285"></a>CW285 | Warning | Side '{}' is not defined in this balance of power | A literal `left_side` or `right_side` under `common/bop` must select a `side.id` from that definition, not a neighboring definition. Omitted selectors and dynamic or incomplete side sets are not diagnosed. The existing CWT range check (CW240) marks an invalid numeric `initial_value`. Same-line literals are underlined at the value; split-line assignments retain the key as the inline-ignore anchor. | Emitted |
| <a id="cw286"></a>CW286 | Warning | Focus relative-position cycle: {} | HOI4: a cycle of literal `relative_position_id` values among the focuses that one `focus_tree` defines, or among the `shared_focus` and `joint_focus` blocks of one file. Cycles across files, dynamic definitions and ambiguous IDs are not resolved by this check. Prerequisites, offsets and missing anchors are separate concerns. | Emitted |
| <a id="cw287"></a>CW287 | Warning | num_parents_needed is {} but parent.traits lists only {} | In a HOI4 `trait`, `add_trait` or `override_trait` of a military industrial organization, a literal integer `num_parents_needed` is greater than the number of IDs written in the same `parent.traits` block. Only files directly under `common/military_industrial_organization/organizations` are checked. IDs are counted as written and are not resolved. Omitted or computed counts, a missing `traits` block, repeated keys, `inline_script` or conditional parameters, non-literal list entries and files with parse errors are not diagnosed. | Emitted |
| <a id="cw288"></a>CW288 | Warning | Provinces in no strategic region ({}): {} | HOI4: provinces of the `map/definition.csv` in effect that no `strategic_region` lists. One diagnostic gives the count and the first IDs. | Emitted |
| <a id="cw289"></a>CW289 | Warning | Land provinces in no state ({}): {} | HOI4: land provinces that no `state` lists. Sea provinces and lakes need none. One diagnostic gives the count and the first IDs. | Emitted |
| <a id="cw290"></a>CW290 | Warning | Province {} is listed more than once, also {} | HOI4: a province in more than one strategic region or more than one state, or twice in one list. Reported at each workspace entry. | Emitted |
| <a id="cw291"></a>CW291 | Warning | Sea province {} cannot be part of a state | HOI4: a `state` lists a sea province. | Emitted |
| <a id="cw292"></a>CW292 | Warning | Country tag {} is not defined | HOI4: a value or a `TAG = { ... }` block names a country tag that no file in `common/country_tags` or `common/country_tag_aliases` defines. A block's name counts only when it is two to four capitals and digits. That includes the outermost blocks of `common/countries/colors.txt`, `portraits`, `common/names`, `common/units/names` and the equipment designer's `graphic_db`. A value counts whenever it is a plain word that no tag, scope or variable has. | Emitted (needs a base-game index) |
| <a id="cw293"></a>CW293 | Error | Malformed row: expected {} | HOI4: a row of `map/railways.txt` or `map/supply_nodes.txt` lacks a level, province count or province ID, or has something there that is not a whole number from 0 up. | Emitted |
| <a id="cw294"></a>CW294 | Error | Railway declares {} provinces but lists {} | HOI4: a `map/railways.txt` row lists fewer provinces than its count. | Emitted |
| <a id="cw295"></a>CW295 | Error | Province {} is not in map/definition.csv | HOI4: a railway or supply node names a province that the map in effect lacks. Province 0 is always valid. | Emitted |
| <a id="cw296"></a>CW296 | Warning | Flag {} is never set | HOI4: a trigger or effect reads or clears a country, state, global or character flag that no loaded file sets. The game replaces a scope after an `@` with its tag or ID, so a flag set as `my_flag@FROM` counts for `my_flagGER`, `my_flag12` and `my_flag@ROOT`. It leaves a tag there and text after the scope as written: `my_flag@GER` and `my_flag@ROOT_done` are only set by the same name. While a script builds a whole flag name at run time, as in `set_country_flag = [NAME]`, no flag of that kind is reported. | Emitted (needs a base-game index) |
| <a id="cw297"></a>CW297 | Error | Event namespace {} is not declared with add_namespace | HOI4: an event ID such as `my_mod.1` uses a namespace that no loaded event file declares with `add_namespace`. Reported once per file, on the first event that uses it. | Emitted (needs a base-game index) |
| <a id="cw298"></a>CW298 | Warning | Array {} is never filled | HOI4: a trigger or effect reads or clears an array that no loaded file fills, for example with `add_to_array` or `set_variable = { my_array^0 = 1 }`, and that is not one of the game's own. The scope in front of the name does not matter, so `my_array` counts for `global.my_array`. | Emitted (needs a base-game index) |
| <a id="cw299"></a>CW299 | Warning | Event target {} is never saved | HOI4: `event_target:my_target`, `has_event_target` or `clear_global_event_target` names an event target that no loaded file saves with `save_event_target_as` or `save_global_event_target_as`. | Emitted (needs a base-game index) |
| <a id="cw302"></a>CW302 | Warning | This branch never runs, because {} | HOI4: an `if`, `else_if` or `else` that the game never enters. An earlier branch asks for the same or for less, as with `else_if = { limit = { date > 2012.1.1 } }` after `if = { limit = { date > 2010.1.1 } }`, the branches before it cover every case, or its `limit` contradicts the one around it. | Emitted |
| <a id="cw303"></a>CW303 | Warning | {} | HOI4: two conditions of a block can't both be true, such as `x > 61` and `x < 39` or `tag = GER` and `tag = FRA`, or an `OR` always is, as with `NOT = { tag = GER }` and `NOT = { tag = FRA }` in it. | Emitted |
| <a id="cw304"></a>CW304 | Warning | {} | HOI4: a `swap_ideas` whose `limit` asks for another idea than `remove_idea`, or says that the country lacks that idea, or one that swaps an idea for itself without `days`. The first is reported only when the `limit` asks for nothing but ideas, the branch does nothing else with them, and no condition around it names the removed idea. A swap in an `effect_tooltip` may be done already, so it is left alone. | Emitted |

**CW302 to CW304** compare the text of conditions: numbers, dates, names, `NOT`, `OR` and
`AND`. Nothing is reported where an effect in between, a temporary variable, a scripted
trigger that may write one, or `random` can change the answer. A `NOT` with several
conditions is left to CW223.

**CW293 to CW295** read one record per line: `<level> <count> <province>...` in
`map/railways.txt` and `<level> <province>` in `map/supply_nodes.txt`. `#` comments and
blank lines are skipped. Anything after the last expected province is not read. All
three need the HOI4 rules, and CW295 also needs a readable `map/definition.csv`.
Whether the provinces are adjacent or passable is not checked. A multi-mod workspace
is not checked in the editor.

**CW288 to CW291** need the HOI4 rules and a readable `map/definition.csv`. Province 0
is exempt, and an ID that is not on the map is left to CW240 or CW264. A multi-mod
workspace is not checked.

CW288 and CW289 are judged only when every region (or state) file the game would
load is known, following `replace_path` and same-path overrides. They stay quiet
when no such file is in effect; when one cannot be read, is ignored, has a syntax
error, or has a `provinces` list with `inline_script`, parameters, non-literal
entries or a repeat; when a folder holds a link or subfolder; and when base-game
files are needed (no `replace_path` hides them) but the base game is not loaded
from its folder, as with `--vanilla-cache` alone. A game folder opened as the
workspace counts as the base game.

A missing province has no script location, so it is reported on its row in the
workspace's `definition.csv`. When the map comes from a parent mod or the base
game, it is reported only on a workspace file that overrides, by the same path, a
lower file which listed it. In the editor the other side of a cross-file CW290
updates at once when that file is open, and at the next workspace scan otherwise.

### CW305 -- HOI4 provinces in the block of another state

| ID | Severity | Message | Meaning | Status |
|---|---|---|---|---|
| <a id="cw305"></a>CW305 | Warning | Province {} is {}, not in state {} | HOI4: a script names a province in the block of a state that the province is not in. | Emitted |

**CW305** compares a province written as a number with the state block around it, such as
`411 = { ... }`. It reads `add_building_construction`, `set_building_level`,
`any_province_building_level`, `free_building_slots`, `add_province_modifier`,
`remove_province_modifier` and the `prioritize_location` of `create_unit`. In a file of
`history/states` it also reads `victory_points` and the provinces in `buildings`.
`damage_building` and `remove_building` take a province in place of the state, so they are
left out.

`if`, `limit`, `random_list`, `hidden_effect` and the like keep the state in scope. Inside of
another scope, such as `OWNER = { ... }`, nothing is reported.

Like CW289, it is judged only when every state file the game would load is known. A province
that two states list is left to CW290, land in no state to CW289, and an ID that is not on the
map to CW240 or CW264. In the editor, open scripts are checked again when a state file changes,
and closed ones at the next workspace scan.

### CW254-CW268 -- Localisation file headers and content

| ID | Severity | Message | Meaning | Status |
|---|---|---|---|---|
| <a id="cw254"></a>CW254 | Error | Localisation files must be UTF-8 BOM, this file is not | A `.yml` loc file is not encoded as UTF-8 with BOM. The file on disk counts, also while it is open: an editor sends its text without the BOM. The fix adds the BOM to a file that only lacks that. A file in another encoding has to be converted. | Emitted |
| <a id="cw255"></a>CW255 | Error | Localisation file name should contain (and ideally end with) "l_language.yml" | A loc file name contains no recognisable `l_xxx` language tag. | Emitted |
| <a id="cw256"></a>CW256 | Error | Localisation file should start with "l_language:" on the first line (or a comment) | A loc file's first content line is not a language header. | Emitted |
| <a id="cw257"></a>CW257 | Error | Localisation file's name has language {} doesn't match the header language {} | The language in the file name and the `l_xxx:` header disagree. | Emitted |
| <a id="cw258"></a>CW258 | Information | Localisation file name should end with "l_language.yml" | Language tag is present but not at the end of the file name. F# defines this but leaves emission commented out as "only convention"; cwtools-rs matches that -- const defined, never fired. | Retired / not emitted |
| <a id="cw259"></a>CW259 | Error | This localisation string refers to itself | A loc key's value includes a `$KEY$` reference back to the same key. | Emitted |
| <a id="cw260"></a>CW260 | Error | Loc command {} used in wrong scope. In {} but expected {} | A loc command is used in a data scope that doesn't support it. | Emitted (see [where the loc command checks run](#where-the-loc-command-checks-run)) |
| <a id="cw261"></a>CW261 | Error | Key {} of type {} is defined multiple times | The project defines the same instance id of a `unique` type more than once. Project-wide: a duplicate in another file counts, and every definition site is flagged, since any one of them is the candidate for deletion. Base-game definitions are excluded, so a mod redefining one reads as an override. | Emitted (reconciled from Rust CW501) |
| <a id="cw262"></a>CW262 | Error | {} | An unexpected `key = { ... }` node where the rule doesn't allow one. Also fires on a bad key inside a [math expression](MATH_EXPRESSIONS.md). | Emitted |
| <a id="cw263"></a>CW263 | Error | {} | An unexpected `key = value` leaf where the rule doesn't allow one. Also fires on a mis-typed operator inside a [math expression](MATH_EXPRESSIONS.md). | Emitted |
| <a id="cw264"></a>CW264 | Warning | {} | An unexpected bare value where the rule doesn't allow one. | Emitted |
| <a id="cw265"></a>CW265 | Warning | {} | An unexpected `{ ... }` value clause where the rule doesn't allow one. | Emitted |
| <a id="cw266"></a>CW266 | Error | Localisation key {} uses command {} which does not exist in data type {}. | A loc command is not valid in the resolved data type for that scope. | Emitted (reconciled from Rust CW262; see [where the loc command checks run](#where-the-loc-command-checks-run)) |
| <a id="cw267"></a>CW267 | Error | Expected a {}, got {} | A plain value for a field that only takes a block. | Emitted |
| <a id="cw268"></a>CW268 | Warning | Localisation key {} doesn't start and end with double quotes | A loc value is missing its enclosing double-quote delimiters. | Emitted |

### CW269-CW279 -- Optimisation, precision, custom errors, inline scripts, invalid chars, key validation, operators, scripted GUIs

| ID | Severity | Message | Meaning | Status |
|---|---|---|---|---|
| <a id="cw269"></a>CW269 | Hint | Optimise by merging this with {} by using {} | Two lists could be merged for a minor script optimisation. | Defined, emission pending (vanilla data registries) |
| <a id="cw270"></a>CW270 | Warning | Value too small, only 3 decimal places are supported in this context | A numeric value has more decimal places than the engine supports here. | Emitted (32-bit `variable_field` with >3 decimal places) |
| <a id="cw271"></a>CW271 | Warning | Expected an integer | A field that requires an integer received a float or non-numeric value. | Emitted (`int_variable_field` given a fractional value) |
| <a id="cw272"></a>CW272 | Error | {} | A custom message attached to a rule via `## error_if_only_match = ...`, or a missing quote required by a quoted CWT value field. `## severity` can override Error for custom messages. | Emitted |
| <a id="cw273"></a>CW273 | Warning | Modifier type {} is not defined but is used | A modifier's type reference points to a modifier-type that isn't defined. | Defined, emission pending (modifier-type registry) |
| <a id="cw274"></a>CW274 | Error | {} | An `inline_script` call whose body could not be pulled in: the named script doesn't exist, the call names none, its value isn't a `{ ... }` block, or the chain calls itself or nests more than 5 levels deep. A body that does resolve is validated against the rules and scope in force at the call site; its own diagnostics keep their own codes and are reported on the call site, each message naming the script line it came from. | Emitted (needs the mod's `common/inline_scripts`; the CLI loads them at startup, the LSP keeps them current as they change) |
| <a id="cw275"></a>CW275 | Warning | Localisation value for {} contains unexpected characters, and may not render correctly | A loc value contains characters outside the expected set for that game. | Emitted |
| <a id="cw276"></a>CW276 | Warning | Localisation key {} contains invalid characters (spaces or special characters are not allowed) | A loc key contains a space or character not valid in a loc key (only alphanumeric, `_`, `.`, `-` are allowed). Rust-only (no F# equivalent). | Emitted |
| <a id="cw277"></a>CW277 | Warning | Validation stopped after reaching the alias branch limit | A file's recursive alias overloads exceeded the validator's per-file branch budget. Other diagnostics from that file, and project-wide unused-definition diagnostics from the run, may be incomplete. Rust-only (no F# equivalent). | Emitted |
| <a id="cw278"></a>CW278 | Error | Hearts of Iron IV has no '{}' operator, use {} | HOI4: a line uses `>=`, `<=`, `!=`, `==` or `?=`. The game reads only `=`, `<` and `>`. Write `num_of_factories >= 10` as `NOT = { num_of_factories < 10 }`, and `check_variable = { x >= 5 }` as `check_variable = { var = x value = 5 compare = greater_than_or_equals }`. Rust-only (no F# equivalent). | Emitted (`per_game::hoi4::unknown_operators`) |
| <a id="cw279"></a>CW279 | Warning | No interface element is named '{}' | HOI4: a name under `effects`, `triggers`, `properties`, `dynamic_lists` or `ai_weights` of a scripted GUI has to start with the `name` of a button, icon or other element in a `.gui` file, such as `my_button` in `my_button_right_click` or `my_button_visible`. The game ignores any other name, so the button does nothing. Checked when the `window_name` of the scripted GUI is a known window. Upper and lower case count as the same. Rust-only (no F# equivalent). | Emitted (`per_game::hoi4::scripted_gui`) |

---

## CW500 -- Type diagnostics (Rust-only)

| ID | Severity | Message | Meaning | Status |
|---|---|---|---|---|
| <a id="cw500"></a>CW500 | Error | Type '{}' not found | A type name referenced in rules or script has no definition. Names in a plain list, such as `add_ideas = { a b }`, are checked for HOI4 only. So is a name after `sp:`, `mio:`, `collection:` or `constant:`, or after the `@` of a built-in variable, as in `building_level@dockyard`, wherever it is written. So is the decision category that an outermost block in `common/decisions` is named after. Also a name the game builds from a value: a rule with `## required_instances = { spriteType = GFX_unit_$_icon_medium_black }` needs that sprite for the value in place of `$`. On a `subtype[...]`, `$` is the definition's own key and `## severity` sets the severity. The option takes several `type = name` pairs, and `## required_any_instance` asks for only one of its pairs. It still applies when another rule for the same key accepts the value. No F# equivalent. | Emitted (needs a base-game index: the check only runs once the type index is complete) |
| <a id="cw503"></a>CW503 | Warning | {} references '{}', which is a known '{}' but not a '{}' | A HOI4 name of another kind than its field takes: `activate_mission = <decision.mission>` with a decision that has no `days_mission_timeout`, or `has_design_based_on = <equipment.archetype_equip>` with a variant. The conditions of the `subtype[...]` decide the kind, `## only_if_not` included. A copy in `duplicate_archetypes` also has the kinds of its source. Not checked for events, since `country_event` and `news_event` both fire either kind, nor for a subtype without a single instance. No F# equivalent. | Emitted (needs a base-game index) |
| <a id="cw504"></a>CW504 | Warning | Nothing defines the {} '{}' | HOI4: a name that the game looks up in a set of definitions, and that no loaded file defines, such as `slot = polticial_advisor`. Checked for MIO traits, division templates, equipment variants, fonts, advisor and idea slots, cosmetic tags, game rule options, building tags, difficulty settings, AI equipment and template roles, and the sides and ranges of a balance of power. A definition that the game completes, such as `set_cosmetic_tag = [TAG]_REBEL`, counts for every name that starts and ends the same way. In place of `[ROOT.GetTag]` the name needs a country tag. | Emitted (needs a base-game index) |

CW501 (duplicate type) and CW502 (unused type) were Rust-invented IDs that have been retired in favour of their F# equivalents CW261 and CW239 respectively.

### CW505 -- HOI4 equipment variants

| ID | Severity | Message | Meaning | Status |
|---|---|---|---|---|
| <a id="cw505"></a>CW505 | Warning | '{}' is a variant of {}, not of {} | HOI4: `variant_name`, `version_name` or `equipment_variant` names a variant that `create_equipment_variant` makes only for another type, so the game does not find it for the type that is asked for. | Emitted (needs a base-game index) |

A name that nothing creates is left to CW504 and a type that does not exist to CW500. Nothing is
reported when the type asked for is an archetype, or when a script puts either type together at
run time.

---

## CW600-CW607 -- Rules config (Rust-only)

Both a rules directory and a single `.cwt` file passed to `rules` or `validate --rules` use these checks. Syntax recovery keeps successfully parsed rules; a single file that cannot be read still fails discovery.

Problems in the `.cwt` ruleset itself rather than in the script it checks. Emitted from `crates/rules` as the config loads and reported against the `.cwt` file that carries them, so a broken ruleset surfaces in `cwtools rules`, in a `validate` report and in the editor's Problems panel instead of degrading every later check in silence. An open `.cwt` file gets the same checks while you type. Only errors raise the message at startup. F# only ever printed these as text, so there is no ID to converge on.

| ID | Severity | Message | Meaning | Status |
|---|---|---|---|---|
| <a id="cw600"></a>CW600 | Error | Rules file could not be read: {} | A `.cwt` file or rules directory the loader could not read: a missing or unreadable path, an unreadable directory entry, or a file over the scan budget. The offending path is the diagnostic's file, so a directory-targeted one lands on the folder. | Emitted |
| <a id="cw601"></a>CW601 | Error | Rule references undefined {} `{}` | A rule names a type, enum or single_alias that no `.cwt` file defines. Resolved after every file is merged, so a cross-file definition counts. [CW607](#cw607) covers the other names. | Emitted |
| <a id="cw602"></a>CW602 | Error | {} | A `single_alias_right[...]` the post-processor refused to expand: a reference cycle, a chain past the depth limit, or the node budget. Reported on the `single_alias` definition it names, which is where the fix goes. | Emitted |
| <a id="cw603"></a>CW603 | Warning | {} | A `##` directive whose value the loader can't parse (a `cardinality` that is not a `min..max` range, an unrecognised `severity`, a `required_instances` or `required_any_instance` that is not `{ type = prefix$suffix }`), or that has a value but no `=` (`cardinality 0..1`), so the option silently falls back to its default. One rule under-checks; the ruleset still loads. | Emitted |
| <a id="cw604"></a>CW604 | Error | {} | A syntax error in a `.cwt` file, such as an unclosed clause or quote, or an extra `}`. The loader still builds a ruleset from what the parser recovered, so the rules that did parse keep working. The live lint of an open `.cwt` file reports the same error with the same code. | Emitted |
| <a id="cw605"></a>CW605 | Error | {} | A reserved root `alias[category:name]` or `single_alias[name]` key is missing brackets, names, or an alias category separator, or has unmatched brackets or trailing text. The malformed definition is skipped while other rules continue to load. Ordinary root type names and nested fields in valid alias names remain supported. | Emitted |
| <a id="cw606"></a>CW606 | Warning | {} | A field in a rule or an alias name that the loader can't read: a misspelled keyword (`vale[flag]`, `scalr`), a missing or extra bracket, text behind one (`enum[colors],`), two fields in one (`scope[country].value[variable]`) or a range that is not `min..max` (`int[1-100]`). It loads as literal text, or without its range, so the rule accepts something other than what it says. A keyword without brackets is only recognised as misspelled when it is a letter or two off. | Emitted |
| <a id="cw607"></a>CW607 | Warning | {} | A name in the rules that leads nowhere, so the check it belongs to is off or wrong: a subtype that its type does not have, a scope that `scopes` does not define, a value set that nothing fills, a modifier category that `modifier_categories` does not define, or an alias category without any alias, which makes the field take anything. Also an alias category that no rule uses. An option (`## cardinalty = 0..1`, `skip_rootkey`), a root block for no type or a value set that nothing reads is only reported when it looks like a misspelled name, because other tools have names of their own. Reported once per name and file. | Emitted |

---

## Reconciliations

These are intentional ID renumberings documented in `crates/error_codes/src/lib.rs`. All converge Rust-invented codes onto their F# equivalents so downstream baselines key off a single consistent number.

- **CW501 -> CW261** (`DuplicateTypeDef`): cwtools-rs originally emitted duplicate-type errors as CW501; converged to F#'s CW261. CW501 is retired.
- **CW502 -> CW239** (`UnusedType`): cwtools-rs reserved CW502 for unused-type errors; converged to F#'s CW239. CW502 is retired.
- **CW300 -> CW107** (`EventEveryTick`): cwtools-rs originally emitted this as CW300 at Warning severity; F# emits it as CW107 at Information (performance hint, not a defect). Converged to CW107.
- **CW262 -> CW266** (loc-command-not-in-data-type): cwtools-rs originally used CW262 for `LocCommandNotInDataType`; CW262 belongs to F#'s `ConfigRulesUnexpectedPropertyNode`. Renumbered to CW266.
- **CW400 -> CW247** (`ConfigRulesRuleWrongScope`): the `## scope` rule-requirement check originally emitted the Rust-invented CW400; converged to F#'s CW247. CW400 is retired.
- **CW201-CW205 -> CW262-CW265 / CW240 / CW242** (rules-engine structural codes): cwtools-rs invented CW200-CW205 for rules-engine mismatches. These were replaced with the exact F# IDs: CW262/263/264/265 for the four node-kind-specific "unexpected property" variants, CW240 for unexpected value, and CW242 for cardinality violations.

---

## Currently not emitted (pending subsystems)

63 of F#'s 71 codes have a Rust definition (see the note near the top of this
doc for the other 8). The codes below are defined but not yet emitted: each
needs a subsystem Rust doesn't have yet, and wiring it without that machinery
would false-positive on valid game config (which the project forbids). They
are kept so only the emission site remains to be built. None are HOI4/Millennium
Dawn blockers; most are Stellaris/other-game checks that need that game's
corpus to validate.

| Subsystem needed | Codes blocked |
|---|---|
| Event-target dataflow + cross-file event index | CW220, CW221 |
| Per-template field data (slots/sizes) + asset index | CW228, CW230, CW233 |
| List-merge optimisation hint | CW269 |
| Modifier-type registry | CW273 |

### Where the loc command checks run

**CW226, CW260, CW266** and **CW283** judge a `[command]` chain in a loc value against
the game's scopes and links, so they need a ruleset. Two passes run them, and
they see different things:

- `cwtools validate` and the language server run them at each reference site,
  seeded with the scope of the field using the key. That is the stricter answer:
  a chain valid in one scope and wrong in another is caught where it is wrong.
- `cwtools loc --game <game> --rules <path>` runs them over every entry in the
  scan, starting from an unknown scope. There are no game files to name a
  reference site, so only what is wrong in *every* scope is reported.

A text from the base game is never judged: a mod cannot fix it, and the base-game
cache holds only its key.

CW226's scripted-variable registry follows the same split. The two passes that
walk the game files collect one (the config's built-in `value[variable]` reads
plus every name the mod sets), so they check what a `?`-marked read names.
`cwtools loc` reads the `.yml` files and the ruleset only, and never walks the
game files the mod's own variable names come from; a registry holding just the
built-ins would call every mod-set variable undefined, so it is withheld and
every multi-segment chain stays lenient there. `validate` withholds it the same
way while its variable index is still empty, which is what the language server
sees before its first scan finishes.

A chain without the `?` ends in a terminal command or a scripted-localisation
name, and CW226 and CW266 need a second registry for that half: the
`defined_text` names the project defines. They are read from the folder
(`common/scripted_localisation`, or `common/scripted_loc` on the Jomini games)
rather than through the ruleset's `scripted_loc` type, because the HOI4 config
declares that type at Stellaris's path and so never matches a HOI4 file (#348).
The same withholding rule applies: no names, no judgment. Only the two passes
that walk the game files have them, so `cwtools loc` reports neither code on a
command tail and keeps CW260 alone, and `validate` is lenient until its scan
finishes. A base-game install contributes its names too, through the vanilla
cache.

HOI4's `[!name]` form bypasses normal scope-command handling and checks `name`
against a separate scripted-GUI callback registry. That registry contains only
direct keys under each GUI's `effects` and `triggers` containers in
`common/scripted_guis`, including base-game names restored from the vanilla
cache. A missing registry stays lenient; once populated, a missing callback
reports CW283 rather than CW226 or CW266.

`cwtools loc` without both settings loads no registry and reports none of these
four; the file-level loc checks (CW225, CW254-CW259, CW268, CW275, CW276) do
not need one and always run.

### Wired, runs by default (with an escape hatch)

The scope family is config-driven and ON by default; set `CWTOOLS_NO_SCOPE_CHECKS=1`
to disable: **CW104, CW105, CW106, CW243, CW244, CW245, CW247, CW248, CW260**.

The "variable has not been set" check (**CW246**) is also ON by default; set
`CWTOOLS_NO_VAR_CHECKS=1` to disable. It only applies to the `variable` value set
(and arrays, which the engine stores the same way), accepts the built-ins declared
in `variables.cwt`, and skips names that cannot be resolved statically (`@`-vars,
inline math, `$ARG$`-built names, and `prefix:` reads). Millennium Dawn reports 60
hits and Kaiserreich 1, all genuine unset variables.

### Rust-only extensions (no F# equivalent)

- **CW283** — a `[!name]` localisation call whose scripted-GUI callback does not exist.
- **CW500** — an `<type>` reference that resolves to no known instance (the event-specific case is F#'s CW222). A name of another subtype than a `<type.subtype>` reference wants passes, except in HOI4 (CW503). For HOI4, a name that only fits because the rules also allow a variable, a scope or another set there is reported too, unless something sets that name.
- **CW503** — a HOI4 `<type.subtype>` reference to a known instance of another subtype.
- **CW600-CW607** — problems in the `.cwt` ruleset itself, which F# only ever printed as text.

CW301 (pre-trigger at event root) was a Rust-invented ID that duplicated F#'s
CW120 on the same leaf; it has been retired in favour of CW120.

### Removed (experimental / dead, deleted from both engines)

CW111, CW112, CW114, CW115, CW116, CW117, CW118, CW119, CW224, CW232 had no
emission site in F# (several were flagged "Experimental, please report errors").
They were deleted from the F# source and the Rust catalog. The retired
renumbering placeholders CW252 and CW400 were also removed. If button/sprite,
static-modifier, modifier, mesh, or undefined-script-variable validation is wanted
later, it is a fresh feature with a fresh code, not parity work. (CW117's
"variable never defined" intent is covered by the live CW246.)
