### Unreleased

### 4.2.4

* `cwtools validate --file` finds the file when a path holds `..`, as in `validate -d .. --file ideas/i.txt`, and warns about a file that the run doesn't check. Such a run used to report nothing and pass. (#2050)
* `cwtools validate` and `cwtools fix` accept a mod that holds only localisation, such as a translation. (#2054)
* A localisation folder can be checked on its own: `cwtools loc my_mod/localisation`, or a language folder in it. It used to count as a folder without localisation. (#2055)
* Validation and editor completion share one modifier name expansion. (#2028)
* "Fix all" and `cwtools fix` no longer write "Did you mean" suggestions. A suggestion is only the most similar name, so it could put another country or ship into your files. It stays a quick fix that you pick yourself, and `cwtools fix --suggestions` includes them. (#2048)
* Keep comments inside empty `if` and `limit` blocks. Quick fixes, "Fix all" and `cwtools fix` skip deletions that would remove a comment. (#2084)
* The suggestion for a misspelled field is one that still fits into the block. For `set_variable = { var = my_var val = 5 }` it is `value`, not `var` a second time. (#2049)
* "Format workspace" and "Fix all" change up to 50 files at a time. VS Code saves multi-file edits when `files.refactoring.autoSave` is on. Cancel stops before the next batch. Previously, the commands could leave thousands of unsaved tabs open and freeze VS Code for minutes. (#2059)
* "Format workspace" and `cwtools format` keep the tabs or spaces of each file, and a new script file gets tabs. They used to turn tabs into spaces. `auto` is the new default of `cwtools.formatting.indentStyle` and `--indent-style`. (#2060)
* The formatter keeps a comment between `=` and the value and puts it above the entry. It used to delete it. (#2053)
* The formatter leaves a file alone, and says so, when it would lose a part of it: the second `=` of `a = b = c`, or the end of a line with more than 65,535 characters. With `cwtools.formatting.trimTrailingWhitespace` off, spaces at the end of a line stay. (#2084)
* The language server can no longer hang when an editor changes hundreds of files at once.
* `cwtools validate --directory` uses `folders.cwt` and type paths to find scripts when pointed at a mod's subfolder, including nested siblings when a child happens to share the name of a game folder. (#2019)
* After a `git pull` or a branch switch, closed files no longer show errors for names that another file of the same change defines. They stayed until the next full scan, up to 30 minutes later. (#2045)
* Ordinary YAML files keep your own settings. The extension gave every `.yml` file in every project the settings for localisation, so new files were saved with a BOM and Enter no longer kept the indentation. (#2064)
* A Hearts of Iron IV mod without AI files is recognized by its focuses, characters, decision categories, equipment or states, also outside the game's mod folder. Before, it was checked without any rules unless the folder's name said which game it is for. Stellaris and Europa Universalis IV mods are recognized by more of their folders too. (#2070)
* The snippets `event_show` and `event_hidden` insert an event that fits every game. They wrote a Stellaris event with fields that Hearts of Iron IV does not have. (#2068)
* "Show graph from here" and "Reveal active file in loaded-files tree" are only offered where the extension runs. In other projects they failed with "command not found". (#2067)
* The text of `cwtools.trace.server` says that nothing is written until the log level of the CWTools output channel is Trace. (#2065)
* The diagnostics guard shares report preparation between current and comparison runs. (#2030)
* Script files over 2 MB are checked. They were left out without a word, so a sprite in Millennium Dawn's `MD_goals_shine.gfx` (9 MB) counted as missing and nothing in that file was checked. A file over 64 MB is still left out, but a warning names it. (#2051)
* `cwtools validate`, `fix` and `format` skip a top folder such as `events` or `common` when `--ignore-dir` or `ignore-dirs` names it. Only the folders inside it could be skipped. (#2044)
* A name that only a replaced base game file defines counts as missing. The game reads a mod's file in place of its own file with the same path, but the effects, events, sprites and texts of the replaced file still counted. On Millennium Dawn that hid 21 missing icons. Go to Definition shows only the mod's file, and a name that both files define can be renamed. (#2047)
* A wrong base game folder gets a message. With an empty folder, or one inside the game's such as `Hearts of Iron IV/common`, the names of the game were reported as missing without a word about the reason. Now the editor shows a warning and works on without that folder, **Select base game installation** does not save it, and `cwtools validate` and `cwtools cache-vanilla` fail with an error. "Regenerate game vanilla cache file" says so when there is no base game. (#2052)
* Navigation and workspace edits share document snapshot preparation. (#2029)
* Rename, "Find all references" and the reference counts catch a name that stands as a key or inside a longer name: `set_technology = { my_tech = 1 }`, the units of a division template, `communism_drift`, `party_popularity@communism`, and other spellings such as `has_government = Communism`. A rename used to leave those places behind. Where names would be left without a definition, such as the copies that `duplicate_archetypes` makes, the rename stops and says why. (#2046)

#### Graph

* **Show graph** starts from the open file. It follows links in both directions up to the chosen depth, even when two events fire each other. It used to draw the first 500 things of the same kind in the whole mod, and the open file was usually not among them. **Set graph depth** redraws that graph. It used to say that there is no graph for the file. (#2072)
* An open graph comes back after a window reload. The panel used to stay empty, with a message that the language server has no graph data. (#2061)
* **Save graph as image** makes an image twice as large, with a margin, so that small graphs can be read. A very large graph is scaled down until it fits. It used to fail with "The size of the OffscreenCanvas is zero". (#2062)
* The graph has the whole width of its panel, below the notice and the node list. Opening a node puts the cursor on its definition. (#2073)

### 4.2.3

* The Hearts of Iron IV rules update on their own. The extension looks for new rules at each start and downloads them, instead of waiting until someone moves a pinned version. Without a connection it keeps the ones it has. The Stellaris and Europa Universalis IV rules stay on a reviewed version.
* A rule option written without its `=`, such as `## cardinality 0..1`, gets a warning (CW603). It used to be ignored in silence, and the rule kept its default. (#1885)
* New Hearts of Iron IV rules. Versions 4.2.1 and 4.2.2 get them on the next start, without an update of the extension. Versions 4.2.0 and older keep their rules. This is the rules update that some entries below wait for. With the base game loaded, 4.2.2 reports 170 more problems in Millennium Dawn and 20 fewer. The changes that do not need a newer version:
  * Two definitions with the same name are reported (CW261) for 92 more types, such as events, decisions, technologies, opinion modifiers, equipment, traits, states and sprites. The second one is usually a copy that nobody renamed. A mod can still replace a definition of the base game.
  * Missing pictures are reported (CW500) for decisions and their categories, factions, military industrial organization policies, bookmarks and equipment. Completion lists the icons there. This needs the base game loaded.
  * Icons in `.gui` files are checked, for example for a sprite that does not exist, a tooltip without a text or a misspelled field such as `allwaystransparent`. So is the `hint_tag` of a button.
  * Numbers outside the range the game documents are reported (CW240), such as `fascism > 20` or `add_stability = -15`, where 1 stands for 100%.
  * More misspelled names are reported: equipment in `send_equipment` and `create_production_license`, tank and plane variants in technologies, special projects, units and air wings, modifiers that end in `_cost_factor`, the graphical culture of a country, portraits of officers in an order of battle, and states in `highlight_state_targets` and `army_manpower_in_state`.
  * Correct script that is no longer reported: sprites that `core.gfx` defines among its fonts, such as `GFX_preset_button_save`, equipment variant names without quotes, a second number for the pulse of a particle, the counter of a `for_loop_effect`, the math operators `xor` and `not`, the variable `old_ideology_token`, and about 65 effects and triggers in forms that the game's documentation shows.
  * Every effect and trigger has a hover text. About 40 described another effect, and 103 were written from bottom to top.
* CI: a pull request that changes the engine runs 10 jobs instead of 21, and one that leaves the engine alone runs 7 or 8. The same checks run in fewer jobs: the three diagnostics guards share one build, the Linux engine tests run once under coverage, and `PR checks` posts the coverage comment.
* Releases and pre-releases try again by themselves when GitHub has no macOS runner free. Since mid-December, four releases had to be re-run by hand and four pre-releases never came out because of that.
* The files of the DLC you own now count as base game files. Sprites, images, texts and script that only a DLC has were reported as missing, and completion did not offer them. Go to Definition opens a file inside a DLC archive read-only. The base game is read again once after this update. (#1714)
* The commands inside a base-game localisation text are no longer checked where a mod uses the text (CW226, CW260, CW266, CW283). A mod cannot fix them. The editor checked them, `cwtools validate --vanilla` only did on its first run, so the results changed once the base game was cached.
* Checking a whole mod is about 9% faster on Millennium Dawn, with the same results.
* Crusader Kings II and III, Victoria 2 and 3, Imperator: Rome and Europa Universalis V are no longer supported. If you use the extension for one of them, keep the version you have: its rules stay available. This version does not start for a mod in the launcher folder of such a game, and in any other folder it only reports syntax and localisation errors. The `cwtools.cache` settings of the six are gone, `cwtools validate --game` refuses them, and localisation in `.csv` files is no longer read. (#1783)
* A message tells you when the game of a mod is not recognized, and how to change that. Such a mod was checked for syntax and localisation errors only, without a word about it. (#1783)
* Code examples in hover texts keep their indentation.
* The Problems panel keeps the problems of a `.cwt` rules file when you open or close it. Opening one used to hide problems in `##` comments and alias names, so a mistake in them never showed while you were writing the rule, and closing it hid the rest. (#1907)
* A rule can now require a field for one kind of definition only, with `## cardinality = 1..1` inside a `subtype[...]` block. The cardinality of such a field used to be ignored, so a missing one was never reported. (#1938)
* A warning in the rules no longer raises the "rules-config error(s)" message at startup. It is still listed in the Problems panel and in the log. (#1907)
* Mistakes in the rules that the extension downloads only go to the log. The Problems panel listed them and errors raised a message at every start, although only the authors of the rules can correct them. The Crusader Kings 3 rules have 59 such errors. Mistakes in the rules of your own `cwtools.rules_folder` are shown as before. (#1959)
* `cwtools rules` and the startup check of the editor respect a `# cwtools-ignore` comment in a `.cwt` file, as `cwtools validate` does. (#1907)
* `cwtools fix` leaves a line alone when a `# cwtools-ignore` comment suppresses its report. (#2005)
* A warning about a missing name goes away in every open file once you add the name in another one, and comes back when you remove it. For flags, country tags, states, names in quotes and names inside a longer value, such as `mio:my_org` or `my_flag@ROOT`, it used to stay until you edited the file with the warning. (#1916)
* Hearts of Iron IV: a misspelled field name in a variable or array effect is reported, such as `set_variable = { var = treasury valu = 5 }`, and `Did you mean 'value'?` is offered as a quick fix. The wrong name used to count as a second variable. (#1983)
* Open files are checked again when a file they depend on changes on disk, such as after `git pull` or a branch switch. Only edits in the editor did that before. (#1916)
* A localisation file without the UTF-8 BOM stays reported while you have it open, and a new one is reported at once (CW254). The report used to go away when you opened the file. A quick fix, "Fix all" and `cwtools fix` add the BOM. (#2004)
* HOI4: a constant that its file does not define is reported (CW101), such as a misspelled `cost = @focus_cst`, with the closest name as a quick fix. The game reads an `@` constant only in the file that defines it. (#1931)
* Hearts of Iron IV: a misspelled tag in `has_cosmetic_tag` is reported (CW504) also when a `meta_effect` of the mod sets a tag such as `[ROOTTAG]`, which the game completes. One such line used to switch the check off for all cosmetic tags, as in Millennium Dawn. (#1979)
* `FROM.FROM` is checked as the `FROM` behind the first one, as the game reads it, and the same goes for `FROM.FROM.FROM`. It used to count as the first `FROM` again. In the Hearts of Iron IV on_action `on_operative_detected_during_operation`, where `FROM.FROM` is the state, `FROM.FROM = { add_resistance = 5 }` was reported and a country effect in its place was not. (#1929)
* Wrong scopes are now reported inside `OR`, `AND` and `NOT`, inside the block of a country tag or a character such as `GER = { ... }`, and inside the weights of `random_list`. There the scope counted as unknown, so `NOT = { is_coastal = yes }` passed on a country. The same goes for blocks named after something the mod defines, such as an upgrade in `common/ai_equipment`. Completion and hover know the scope in these blocks too, and completion lists what fits first. `PREV` inside a weight of `random_list` leads to the right scope.
* HOI4: a variable that nothing sets is also reported with a scope or `var:` in front of it, such as a misspelled `add = GER.tresury` (CW246). The game reads it as 0. With the base game loaded this goes for a variable that stands for a scope as well, such as `var:my_targte = { ... }` or `transfer_state = var:my_statee`. (#1981)
* HOI4: the outline and completion no longer show the effects inside a `for_loop_effect`, such as `if` and `country_event`, as variables. (#1981)
* An effect or trigger with several forms is checked against the ones for the scope it is used in. A form for another scope used to hide mistakes: `add_resource = { type = steel amount = 5 }` passed on a country, where `state` is needed, because on a state it is right. `capital_scope = { ... }` on a state is reported as well.
* A value that is the wrong kind of scope is reported (CW243): `owns_state = GER`, `is_owned_by = 25`, or `every_owned_state = { limit = { is_core_of = THIS } }`, where `THIS` is the state and not the country. Country tags, numbers and scope words in capitals such as `THIS`, `ROOT`, `FROM` and `PREV` were never checked.
* Hearts of Iron IV: a state that does not exist is reported wherever a state can go, such as the block `99999 = { add_core_of = GER }` or `set_capital = { state = 99999 }` (CW500). Only some fields reported it, such as `transfer_state = 99999`. A misspelled word such as `transfer_state = PERV` is reported too (CW244). This needs the base game loaded. (#1977)
* `PREV` inside `PREV = { ... }` is the scope around that block, as in the game: in `random_owned_state = { PREV = { transfer_state = PREV } }` the second one is the state. It counted as one level further up, so checks and hover had the wrong scope there. A chain such as `owner.capital_scope = { ... }` counts as one level too, not as two.
* HOI4: report operators the game does not have, such as `num_of_factories >= 10` or `tag == GER`, and say what to write instead (CW278). Only `=`, `<` and `>` exist in Hearts of Iron IV scripts, and cwtools accepted the others without a word.
* HOI4: a misspelled modifier in a dynamic modifier is reported (CW263), such as `stabilty_factor = my_variable`, and so is one in the `cost_modifiers`, `risk_modifiers` or `outcome_modifiers` of an operation (CW264). Any name used to pass there. (#1970)
* HOI4: warn about names in a scripted GUI that no button, icon or other interface element has, such as a misspelled `my_buton_click` (CW279). The game ignores such a name, so the button does nothing. The quick fix puts in the closest name. The base game is read again once after this update.
* HOI4: tooltip blocks such as `custom_effect_tooltip = { localization_key = my_text NAME = "..." }` are checked. A misspelled `localization_key` and a text that does not exist are now reported, and the parameters no longer get errors in places like a building's `missing_tech_loc`. (#1918)
* HOI4: a block in place of a single name, number or text is reported, such as `has_idea = { my_idea }` or `stability_factor = { 0.1 }` (CW240). Most fields took any block without a word, and nothing inside it was checked. (#1953)
* HOI4: mistakes inside a formula are reported, such as `set_variable = { my_var = { value = other_var mutliply = 2 } }`, and so is a variable in it that nothing sets (CW246). The game uses 0 for a formula that it cannot read. (#1953)
* A variable called `amount`, as in `set_variable = { amount = 5 }`, is known. Reading it was reported as never set (CW246), and completion did not offer it. The same goes for one that is only set in the short form `set_variable_to_random = my_var`.
* A name with a part that only the game can fill in, such as `GFX_bop_FIN_[GetLeaderBopIcon]_good_side`, is no longer reported as missing (CW500).
* Warnings say in plain words what belongs there, such as `expected a whole number between 1 and 5` or `expected one of europe, asia, africa`. Some used to print `expected Int { min: 1, max: 5 }` or `expected Enum("continents")`. The quick fix with the closest name now also knows the names in your mod, such as its continents and idea categories. (#1952)
* HOI4: a misspelled block name in a `.gfx`, `.gui`, event or equipment file is reported, with a fix for the spelling, as in `spritTypes = { ... }`, `containerWindwType = { ... }`, `contry_event = { ... }` or `equpments = { ... }`. The whole block used to be skipped without a word.
* Mistakes inside a flag block, such as `set_country_flag = { flg = my_flag value = 1 }`, are reported. The plain `set_country_flag = my_flag` form used to accept any block.
* HOI4: a misspelled name after the `@` of a built-in variable is reported, such as `building_level@dockyrd` or `modifier@stabilty_factor` (CW500), and an unknown country tag there, as in `opinion@GRE` (CW292). The game reads all of these as 0. This needs the base game loaded. (#1940)
* HOI4: a misspelled name after `sp:`, `mio:`, `collection:` or `constant:` is reported wherever it is written, such as `complete_special_project = sp:sp_missle_project` or `mio:GER_ruger_manufacturer = { ... }` (CW500). Most places used to accept any name there. This needs the base game loaded. (#1913)
* HOI4: warn about an event target that nothing saves (CW299), such as a misspelled `event_target:influence_sendr = { ... }` or `has_event_target = my_targte`. This needs the base game loaded. (#1913)
* HOI4: focuses that are placed relative to each other in a circle (CW286) are also found in focus trees that take in shared focuses, and among shared and joint focuses. Half of the focus trees in Millennium Dawn were never checked. (#1720)
* HOI4: an event whose ID uses a namespace that no event file declares with `add_namespace` is reported (CW297), once per file. This needs the base game loaded, and takes effect with the next Hearts of Iron IV rules update.
* Rules can ask for one of several names the game may look up, with `## required_any_instance = { spriteType = GFX_EMI_$ spriteType = GFX_SMI_$ }`. The Hearts of Iron IV rules will use it to warn about ship, plane and tank modules with no icon.
* These checks now also work on names in a list and can ask for a localisation key: `## required_any_instance = { spriteType = GFX_$ localisation = $ }`. The Hearts of Iron IV rules will use it to report focus search filters with neither an icon nor a text, such as a misspelled `FOCUS_FILTER_MILITARY_LAWS_LAWS`. (#1966)
* Hearts of Iron IV: warn about a name of the wrong kind (CW503), such as `activate_mission` with a decision that is no mission, `activate_decision` or `has_decision` with a targeted decision, or `has_design_based_on` with a variant instead of its archetype. Any decision or equipment that exists used to pass there, and the suggestions for `activate_decision` listed the targeted ones too. This needs the base game, which is read again once after the update. (#1922)
* Hearts of Iron IV: completion suggests the tank and plane variants that `duplicate_archetypes` copies, such as `medium_tank_flame_chassis_2`, and variants that are a plane or a ship only through their archetype. Go to Definition on a copied name opens the variant it was copied from and the `duplicate_archetypes` entry. (#1889)
* Completion of a file path, such as after `texturefile = `, offers each file as it is spelled on disk. It used to offer all of them in lower case, which `cwtools validate` then reported (CW113). It leaves out script and localisation files, works without a base game folder, and also completes the `icon` of a Stellaris job. (#2000)
* Hearts of Iron IV: renaming such a copied name is refused, and the message names the `duplicate_archetypes` entry it comes from. It used to change every use of the name, 94 places for `medium_tank_flame_chassis_2` in Millennium Dawn, and leave them all without a definition. (#1889)
* HOI4: warn about an array that is read or cleared but that nothing fills (CW298), such as a misspelled `for_each_scope_loop = { array = global.EU_membr }`. This needs the base game loaded. (#1893)
* HOI4: a flag with a country tag after the `@`, such as `has_country_flag = signed_by_@GER`, is reported when nothing sets it (CW296), and the quick fix takes the `@` out. The game replaces a scope there, so `signed_by_@ROOT` sets `signed_by_GER`, but it leaves a tag as written and never finds the flag. A scope in the middle, as in `signed_by_@ROOT_early`, stays as written too. (#1949)
* HOI4: a flag or array that only starts like one with an `@` is reported too, such as `signed_by_GRE` where a script sets `signed_by_@ROOT` and no country has the tag GRE (CW296, CW298). (#1949)
* HOI4: warn about a variable that nothing sets when `check_variable` reads it or `random_list` uses it as a weight, such as a misspelled `check_variable = { my_vra > 5 }` (CW246). A name that the game completes, such as `set_variable = { picked_[OPTION] = 1 }` in a `meta_effect`, counts for all that it can become. This needs the base game loaded and updated HOI4 rules. (#1896)
* HOI4: no longer warn that the game's own `sabotaged_<resource>` and `ai_desire_<resource>` variables are not set. (#1896)
* HOI4: a modifier outside of a block that takes modifiers is reported, such as `stability_factor = 0.1` directly in an idea instead of in its `modifier = { ... }`. It has no effect there, but the name of a modifier used to pass in any block. (#1974)
* Completion for an array, such as after `for_each_scope_loop = { array = `, offers arrays filled with the short form `add_to_array = { my_array = 1 }`. It offered only the long form `add_to_array = { array = my_array value = 1 }`, so `global.EU_member` was missing in Millennium Dawn. The base game is read again once after this update. (#1893)
* HOI4: the variables that `dynamic_lists` of a scripted GUI name with `index` and `value` are known, so completion offers them and using one is no longer reported as an unset variable. (#1893)
* HOI4: the text for the division in `create_unit` is checked like other script, so a misspelled field or a `division_template` that nothing creates is reported. This takes effect with the next Hearts of Iron IV rules update. (#1968)
* HOI4: warn about a name that nothing defines (CW504), such as a misspelled `slot = polticial_advisor` or `division_template = "Armored Divison"`. This covers MIO traits, division templates, equipment variants, fonts, advisor and idea slots, cosmetic tags, game rule options, building tags, AI roles, and the sides and ranges of a balance of power. Most warnings offer the closest name as a quick fix. This needs the base game loaded.
* HOI4: warn about a province in the block of a state that it is not in (CW305), such as `411 = { add_building_construction = { type = bunker province = 10826 } }` when province 10826 is in state 1154. `any_province_building_level`, `create_unit` and the victory points and buildings in `history/states` are checked too. All state files have to be known, so a mod that keeps those of the base game needs the base game loaded. (#1999)
* HOI4: report decisions under a category that does not exist, such as a misspelled `GER_econmy_category = { ... }` in `common/decisions` (CW500). Every decision needs a category from `common/decisions/categories`. This needs the base game loaded.
* HOI4: warn when the text of an event option does not exist (CW100), such as a misspelled `option = { name = my_evnt.1.a }`. Only the title and the description were checked. (#1961)
* A `subtype[...]` inside a block of a rule counts only for definitions of that subtype, as it does at the top level. The rules of all subtypes used to apply at once, which also hid wrong scopes in the `ai_weights` of HOI4 scripted GUIs. (#1961)
* HOI4: warn about a block for a country tag that does not exist in `common/countries/colors.txt`, `portraits`, `common/names`, `common/units/names` and the icon lists of the equipment designer (CW292). This needs the base game loaded.
* HOI4: report a picture that does not exist in `create_country_leader` and the other effects that create a leader, such as a misspelled `picture = "Rui_Roi.dds"` (CW113, or CW500 for a sprite). The game looks for a plain file name in the folder of the country, `gfx/leaders/<TAG>`. `cwtools validate` also reports a name that differs from the file only in capital letters. This needs the base game loaded. (#1957)
* A texture that is there as `.dds` instead of `.tga`, or the other way round, is no longer reported as missing by `cwtools validate` when its path has capital letters.
* Completion in an empty file, or between two blocks, lists the words the game reads there, such as `characters`, `technologies` or `country_event`, and in a decisions file the names of the categories. It used to list names from the rules, such as `decision`, or the fields of the block above.
* Completion fits the block you are typing in, even while a brace or a quote is still open and right after `=`. It used to go by the file as it was before the last edits, so it often listed unrelated names.
* HOI4: warn about an event that shows a text of another event, or the same text twice, although it has its own text that nothing uses (CW123), such as `my_event.12.a` in an option of `my_event.13` or `my_event.12.a` in two options while `my_event.12.b` is unused. Copying an event or an option easily leaves this behind. A quick fix puts in the right text.
* Completion finds a name by any word in it. When more than 1,000 names match, the ones that contain what you typed are kept, so `Olenga` brings up the picture `Francois_Olenga.dds`. Names that only have the same letters somewhere used to push it out of the list. (#1995)
* Completion offers the `@` constants of the open file with their values, after `@` and wherever a number can stand, such as after `cost = `. It used to offer none there, or only those of other files, which the game does not read. Stellaris also gets the shared ones from `common/scripted_variables`. (#1934)
* Hover on a value such as `cost = @focus_cost` shows what the constant is set to. (#1934)
* HOI4: the text of a `meta_effect` or `meta_trigger` is checked like any other script, so a misspelled `add_politcal_power = [POWER]` is reported. What a `[POWER]` stands for is left alone. Completion, hover, Go to Definition, Find All References and Rename work in there too, so renaming an idea no longer leaves its uses in such a text behind. From a `[POWER]` they lead to the `POWER = 42` next to the text, and completion offers these names after `[`. (#1988)
* Hearts of Iron IV: a branch that never runs is reported (CW302), such as `else_if = { limit = { date > 2012.1.1 } }` after `if = { limit = { date > 2010.1.1 } }`, which already takes all of its cases, or an `if` whose condition contradicts the one around it. (#1990)
* Hearts of Iron IV: conditions that can never be true together are reported (CW303), such as `check_variable = { x > 61 }` next to `check_variable = { x < 39 }`. So is an `OR` that is always true, such as `OR = { NOT = { tag = GER } NOT = { tag = FRA } }`. (#1990)
* Hearts of Iron IV: a `swap_ideas` that removes another idea than its `limit` asks for is reported (CW304), and one that swaps an idea for itself. (#1990)
* Completion treats a name with a dot, colon, dash, slash or `@` as one name. After `country_event = { id = belarus_LTB.` it lists the events of that namespace instead of 1,000 events of other files, and picking one no longer adds it behind the text that is already there. The same goes for event texts, `global.` variables and arrays, `mio:` names, names such as `GER_hans-peter_von_kirchbach`, constants such as `@my_const`, and file paths. A decimal such as `0.` no longer opens a list. (#1899)
* Completion offers a variable that is only set as `ROOT.my_var` by its own name, so it also completes after `THIS.` or a country tag. (#1899)
* Completion offers a flag that a script sets with a scope as `signed_by_@`, ready for the scope, and no longer as `signed_by_`, which is another flag. (#1949)
* Completion offers variables and arrays in the short forms, such as `check_variable = { treasury > 5 }`, `set_variable = { treasury = 5 }`, `add_to_array = { members = THIS }` and `random_list = { my_chance = { ... } }`. It used to list only `var`, `value` and `tooltip` there. Some Hearts of Iron IV effects need the next rules update as well. (#1902)
* Completion for a variable offers the game's own, such as `political_power` and `opinion@`, and no longer mixes in other names a mod defines, such as military industrial organization traits and focus filters. (#1902)
* Completion for a scope no longer lists `any_country`, `every_state` and similar names, which cannot be written as a scope. After `has_war_with = ` it lists 6 scope items instead of 21. (#1902)
* HOI4: completion in a scripted GUI lists the buttons, icons and texts of the window it shows, such as `my_button_click` in `effects` and `my_icon_visible` in `triggers`. It used to list 2,000 variables there. Go to Definition on such a name opens the element in the `.gui` file. In a focus inlay window, completion lists the elements of its own window instead of those of all windows. (#1969)
* Completing a key that already has its operator inserts only the key. Correcting `add_stabil = 0.05` used to give `add_stability =  = 0.05`, and on a block it inserted a second block. (#1904)
* Go to Definition works on names that script sets. A variable opens what sets it, starting with the closest `set_temp_variable` in the same block, and an array entry such as `party_pop_array^21` opens what writes that entry. An `@` constant opens its line in the same file. A flag, event target or game rule option opens every place that sets it. In localisation it works on `[?my_var]`, on a scripted text such as `[my_text]` and on `[GER.GetName]`. Before, most of these opened nothing. The game's own values, such as `THIS.id`, still have no definition to open.
* HOI4: warn about equipment that is asked for as a variant of the wrong type (CW505), such as `type = medium_tank_amphibious_chassis_1` with `variant_name = "BTR-3U Guardian"` when `create_equipment_variant` makes that one for `medium_tank_amphibious_chassis_2`. The game finds no such variant and says nothing. This needs the base game loaded. (#1997)
* Go to Definition on a country tag inside a value, such as `influence_target = GER` or `GER.my_var`, opens its line in `common/country_tags` instead of icon or portrait files that use the tag as a name. A scope word such as `FROM` no longer opens a scripted effect of that name.
* Go to Definition and Find All References no longer list every block named like the key when the value has no definition. In Millennium Dawn, `state = var:target_state` listed all 40,162 `state` blocks.
* Go to Definition works on a name with spaces, such as the division template in `has_template = "Light Infantry Division"` or an equipment variant. It used to open nothing. (#1963)
* Find All References on a word inside a longer name in quotes no longer lists other places with that word. On `No` in `has_dlc = "No Step Back"` it listed 41,943 places in Millennium Dawn. (#1963)
* Rename, Find All References and the reference counts above definitions find uses they missed before: names in a list (`traits = { a b }`), after `sp:`, `mio:` or `token:`, in `modules = { slot = my_module }` and `random_events = { 100 = my.1 }`, inside a character's block, and after another entry on the same line (`limit = { one = yes two = yes }`). A rename left those uses with the old name.
* Rename and Go to Definition work on a name inside a longer key, such as `corvette` in `corvette_design_cost_factor`. Rename used to stop with "could not be located in text" for every unit, trait or building with such a use.
* Find All References and Rename work from the `id` of an event.
* Find All References and Rename (F2) work on the flags, variables, arrays and event targets that script sets, from any use in script or localisation, such as `var:ROOT.my_var`, `[?my_flag:days_left]` or `[my_target.GetName]`. Rename changes the texts of every language too. It stops and says why when it could miss a use, such as for a flag that is set as `my_flag_@ROOT`. Find All References used to find nothing on most of these names, and Rename refused them all. Go to Definition now knows more ways to write them. (#1984)
* With the cursor before the first letter of a word, hover, Go to Definition and the other cursor commands use that word. They used to take the entry before it when both are on one line.
* The language server needs half the memory on a large mod, 650 MB instead of 1,300 MB on Millennium Dawn, and loads it about a quarter faster. (#1424)
* Localisation takes half the memory it did. On Millennium Dawn the language server uses about 130 MB less while it loads the mod, or 560 MB less with all languages loaded, and `cwtools validate` needs 920 MB instead of 1,460 MB. (#1428)
* Renaming a decision category also renames it around its decisions in `common/decisions`. They used to keep the old name, which nothing defines any more. Find All References and the reference count now include those blocks, and both commands work from them too.
* Completion offers the scopes that can open a block: `ROOT = { ... }`, `capital_scope = { ... }`, and once you start to type also country tags, states and characters, such as `GER = { ... }`. A field for a variable or a number offers the scopes that can stand in front, as in `ROOT.treasury`. (#1954)
* Completion after a prefix such as `event_target:`, `var:`, `sp:` or `mio:` lists the names that can follow it and nothing else. After `ROOT.` it lists scopes and variables, no longer 1,000 effects. (#1954)
* Completion after an `@` offers what the game takes there: resources after `resource_produced@`, buildings after `building_level@`, modifiers after `modifier@`, and scopes after the name of a flag. It used to offer nothing. (#1954)
* In an empty list such as `search_filters = { }`, completion offers the names that belong there. It used to show 2,000 variables until you typed a letter, and in `set_popularities` it never offered the ideologies. (#1954)
* Completion shows the entries of an array as one name, `my_array^`, no longer as one name per index, and offers variables and `num` after the `^`. (#1954)
* Completion puts quotes around a name with a space, such as the equipment variant `T-62 M`. (#1954)
* A field in a `.cwt` rule that cwtools cannot read is reported (CW606), such as `vale[flag]`, `enum[colors],` with a stray comma or `int[1-100]`, with the field it looks like. It used to load as plain text, so the rule only accepted that exact text and nothing said so. (#1909)
* A name in a `.cwt` rule that leads nowhere is reported (CW607), with the name it looks like: a subtype, scope, alias category, value set or modifier category that nothing defines, a block of rules for no type, or a misspelled option such as `## cardinalty = 0..1`. Such a typo used to turn a check off without a word. A field with `alias_name[efect]`, for example, took anything. (#1927)
* `no_scope` in a `## replace_scope` comment stands for any scope. It used to be ignored, so the scope around the block still applied. (#1927)

### 4.2.2

* Versions 4.2.0 and older stay on the Hearts of Iron IV rules from before idea pictures were checked. Those rules need 4.2.1, and on 4.2.0 they reported every idea `picture` as unknown, about 10,000 false errors on Millennium Dawn with a base game. Update to 4.2.1 or later for newer HOI4 rules.
* Format Document and Format Selection leave localisation files alone. They used to reformat a `.yml` file as script, which removed the space before every key and every blank line, so formatting on save rewrote the whole file. (#1850)
* Hover shows localisation text without its colour codes (`§G`, `§!`), and reads each `\n` as a space, so the text reads as it does in game. (#1863)
* Completion for a scope value offers only links that lead to the scope the field takes. After `add_state_core = ` it lists 11 scope items, such as `capital_scope`, instead of 129 that mostly led to countries or characters. (#1855)
* Completion for a scope value, such as after `add_state_core = `, no longer lists the names of scope types like `Aggressive`, `Army` or `Country`, which are not valid there and used to head the list. (#1852)
* Go to Definition on a country tag used as a scope key, as in `UKR = { annex = yes }`, opens its line in `common/country_tags` instead of icon or portrait files that use the tag as a name. Hover on such a key no longer calls it an effect. (#1867)
* Go to Definition on a country tag, as in `tag = UKR`, opens its line in `common/country_tags` instead of icon or portrait files that use the tag as a name. Values of other enums collected from the mod, such as technology categories, open where the mod defines them rather than the rules file. On `yes` or `no` it no longer opens a scripted effect of that name. (#1860)
* Find All References and Rename work on the key that defines a scripted effect, scripted trigger or other definition, as in `my_effect = { ... }`. They used to find nothing there and only worked from a use. (#1865)
* Rename and Find References now include names written inside a block of their rule, such as `path = { leads_to_tech = ... }`, `transport`, ship `module` and the `on_win` and `on_cancel` events of a border war. Renaming one used to leave those uses with the old name. (#1848)
* `cwtools cache-vanilla --directory <mod>` writes a base game cache that a mod with `replace_path` can use. Without it, `cwtools validate --vanilla-cache` ignored the file for such a mod and checked without the base game.
* `cwtools validate --vanilla-cache` warns when the cache was built with different rules. It used to say nothing, even though some base game names could be missing.
* `cwtools validate --inventory <FILE>` writes a JSON list of the script files the run read and of every scripted trigger and effect, each with the layer it comes from (mod, parent or base game). (#1712)
* Hearts of Iron IV modifiers accept variables, constants and `yes` or `no` when the base game is not loaded, as they do when it is. `war_support_factor = var:my_var` and `weekly_manpower = yes` were reported as not being a number. A plain word such as `stability_factor = high` is still reported. (#1842)
* Mistakes inside a Hearts of Iron IV equipment module slot are now reported, such as a module category that does not exist. The rules let a slot be a block or the word `inherit`, and the `inherit` rule used to accept any block. (#1841)
* HOI4: mistakes inside an event's `title = { ... }` and `desc = { ... }` are reported, including unknown triggers in `trigger = { ... }`. Nothing in those blocks was checked before.
* HOI4: report a misspelled country or scope where a country is expected, such as `original_tag = GERM` or `has_war_with = ROOTT`. Only names shaped like a tag, such as `ZZZ`, were reported before. This needs the base game loaded.
* HOI4: warn about a flag that is checked or cleared but that nothing sets (CW296), such as a misspelled `has_country_flag = my_flagg`. This needs the base game loaded.
* HOI4: flags, event targets and other names set inside `for_each_loop`, `for_loop_effect` and similar loops are now known, so completion offers them. The base game is read again once after this update.
* An idea's `picture` can name its sprite in full, as `GFX_idea_army_reform`, as well as by the short `army_reform`. Both are checked against the sprites, Go to Definition and Find References work from either, and a rename keeps the `GFX_idea_` part.

### 4.2.1

* A rules type can now set `name_prefix`, for names the game completes with a prefix. With it the HOI4 rules can offer idea pictures by the name you write, `egy_corrupt_army_idea` for the sprite `GFX_idea_egy_corrupt_army_idea`, check them, and keep the prefix when one is renamed. (#1796)
* Hearts of Iron IV `map/railways.txt` and `map/supply_nodes.txt` are now checked. A row with a missing or non-numeric field is reported (CW293), as are a railway that lists fewer provinces than its count (CW294) and a province that is not in the map (CW295). (#1722)
* Formatting keeps each row of `map/railways.txt` and `map/supply_nodes.txt` on its line. It used to put every number on its own line, which destroyed the file. (#1722)
* Format Selection no longer deletes what stands before the selection on the same line, such as `a = 1` when only `b = 2` is selected in `a = 1 b = 2`.
* Formatting a file with Windows line endings no longer adds a stray carriage return after every comment.
* Rules can now ask for names the game builds from a value, with `## required_instances = { spriteType = GFX_unit_$_icon_medium_black }`. A missing one is reported as CW500 when the base game is loaded. Millennium Dawn's stealth destroyer had no such sprite and showed the helicopter carrier icon in the naval battle results. On a `subtype[...]`, the name is built from the definition's own key instead. The Hearts of Iron IV rules will use this for ships and technology icons from their next update.
* Releases no longer fail when GitHub has no macOS runner free to test on. That stopped 4.0.18 and 4.2.0 on their first attempt, and held back daily pre-releases. A real macOS test failure still blocks publishing.
* Stellaris and Europa Universalis IV rules now come from the Millennium Dawn team's forks, so mistakes in them can be fixed directly. Versions up to 4.2.0 keep the Stellaris and Europa Universalis IV rules they have now, so update the extension to get newer ones.
* The Stellaris rules load with no errors. 110 of them were malformed or named something that does not exist, so they matched nothing. `is_market_leader` is now a known trigger. (MillenniumDawn/cwtools-stellaris-config#2, MillenniumDawn/cwtools-stellaris-config#3)
* `cwtools rules` on a directory that defines no types now fails with exit code 4, as `cwtools validate` does, so a wrong path no longer passes a check. `--allow-empty` accepts it. A `## cardinality` that is not a `min..max` range, such as `1` or `0.inf`, is now reported as CW603. (#1802)
* Editing rules files after the language server failed to start no longer logs reload errors to the CWTools output. (#1439)
* Europa Universalis V, Crusader Kings II and III, Victoria 2 and 3, and Imperator: Rome no longer have official support. They still load, but their rules are not maintained or tested here, so expect them to break. Hearts of Iron IV, Stellaris and Europa Universalis IV are the supported games.
* Europa Universalis IV country history no longer reports correct rulers and heirs as bad effects. A dated block such as `1444.11.11 = { ... }` was checked as an effect. The base game's own files go from 33,758 errors to 5,831. Ruler, heir and dynasty names in those blocks can now warn about missing localisation (CW100).
* With the base game loaded, unknown effects and triggers in Europa Universalis IV are now reported. Any unknown name used to pass as a scripted effect parameter.
* A `$PARAM$` in a Europa Universalis IV or Stellaris scripted effect is now accepted wherever the caller could pass a valid value: numbers, names, scopes, bare lines and block names. It was reported as a wrong value or an unknown name.
* Europa Universalis IV on_actions that run on a province or a unit are checked in that scope. The scope set on a rule's `subtype[...]` block was ignored, so province effects there were reported as used on a country.
* Types whose rules only tell their subtypes apart, such as Europa Universalis IV government mechanic powers, no longer report every other field as unexpected.
* A value that does not match its rule now uses the severity the rule sets with `## severity`. A focus `cost` that is not a number, for example, is a warning as the HOI4 rules ask, where it used to be an error. The same goes for references to unknown types and events. (#1801)
* Quoted text may span several lines, as the effects passed to Europa Universalis IV and Stellaris scripted effects do. The editor used to report an unclosed quote and check the lines inside as if they were outside the text. A quote that only lost its closing `"` is still reported.
* An extra `}` at the top level of a script or rules file is now an error. It used to be skipped without a message, and the formatter deleted it. The formatter now leaves such a file alone, as it does for other syntax errors. (#1808)
* Europa Universalis IV files under `common` are read and reported once. The rules list both `common` and most folders in it, so each file was read and its problems reported twice.
* `PREV` inside an Europa Universalis IV `trigger_switch` reaches the right scope. A value such as `anglican` counted as a scope of its own.
* A block named like a type from another folder is checked by the rules for its own folder. The Stellaris `government` and `technology` intel categories were checked as a government and a technology, and the Europa Universalis IV `luck` static modifier as the list of lucky nations.
* Localisation such as `AGE: "Age: $AGE$"` is no longer reported as referring to itself. The game fills in names written in capitals. `$playername$` and Europa Universalis IV's `$prov$` are no longer reported as missing.
* Variables set by `export_to_variable` in Europa Universalis IV are no longer reported as never set.
* Format Document keeps a block on one line when it is on one line already, such as `continuous_focus_position = { x = 2000 y = 1100 }` or `allow_branch = { NOT = { has_country_flag = my_flag } }`. It used to put every key on its own line. A block that would run past `cwtools.formatting.maxLineWidth` is still split. On a Millennium Dawn focus file, formatting now changes 24 lines instead of 328. (#1813)
* Value sets that a type's own fields declare are now collected, such as HOI4 idea slots from `slot = ...` in `common/idea_tags`. Completion used to offer no idea slot names and no slot cost modifiers such as `corruption_cost_factor`. (#1798)
* An `AND` or `OR` directly inside `calc_true_if` is no longer called unnecessary. That trigger counts its children, so removing the block would change the count. This covers Stellaris and Europa Universalis IV.
* Renaming an idea from `add_ideas = my_idea` renames that line too, along with every other place that uses the idea. Effects and triggers written as just a name, such as `add_ideas = <idea>`, were not counted as uses, so rename skipped them. When the rules give a type its localisation keys, renaming from a use also renames those keys. (#1811)
* Completion while typing now uses the text as it is, not the last validated version, whenever that text parses. A block opened in the last quarter second used to be missing, so typing `add_pol` in a new `on_add = { }` offered nothing after the third letter until you paused. Half-typed text that does not parse still falls back to the last validated version. (#1794)
* Renaming a focus, an idea or a localisation key is about five times faster. On Millennium Dawn, renaming a focus took over 6 seconds and now takes about 1, with the same edits. The rename used to read every script and localisation file in full, even files that never mention the name. (#1815)
* The Europa Universalis IV rules accept what the base game does: plain names for rulers and heirs, provinces checked as provinces, faction influence modifiers, dated Emperor history and more. With every fix in this version, the base game's own files go from 33,758 errors to 18, and from 38,795 warnings to 2,237. (MillenniumDawn/cwtools-eu4-config#1, MillenniumDawn/cwtools-eu4-config#2)
* HOI4 on_actions and continuous focus files are now checked. Mistakes inside them were never reported, because the rules also name each on_action and focus there and those names hid the rules for the contents. The same fix checks Stellaris civics and traditions and Europa Universalis IV religions. (#1816)
* A call to an event or decision that does not exist is reported once the base game is loaded. `country_event = nope.1` and `activate_mission = nope` passed without a message. (#1817)
* Mistakes inside `country_event = { ... }` and the other event effects are reported. The short form, `country_event = my_event.1`, used to accept any block. (#1817)
* HOI4: warn about a country tag that nothing defines (CW292), as in `tag = ZZZ` or `ZZZ = { ... }`. This needs the base game loaded. (#1821)
* HOI4: report an unknown state or character where the rules also allow a variable, such as `transfer_state = 99999`. This needs the base game loaded. (#1821)
* HOI4: report an unknown idea in `has_idea`, `add_ideas` and the like. Advisors count as ideas there, so their `idea_token` names are now read from character files. This needs the base game loaded. (#1821)
* HOI4: check the names in a plain list, such as `add_ideas = { a b }`, `traits = { a b }` or `enable_equipment_modules = { a b }`. An unknown name in a list passed before. This needs the base game loaded. (#1821)
* HOI4: report unknown equipment in a technology's `enable_equipments`, unless it is a tank or plane designer technology, and unknown names in lists that take their values from the game files, such as `categories = { a b }`. Both accepted any name before. This needs the base game loaded. (#1823)
* HOI4: report a name that the game files do not define where the rules take it from a list in those files, such as `category = my_typo` in `add_tech_bonus` or `research_bonus = { my_typo = 0.1 }`. Only plain lists were checked before. This needs the base game loaded.
* Completion now offers keys that the rules build from a template with text around the name, such as `enum[tech_category]_cost_factor`. They were left out unless the modifier list had them too, so on Millennium Dawn `cat_surface_ship_cost_factor` never appeared. (#1795)
* A long completion list now keeps its best 1,000 matches. It used to rank only the first 4,000 it came across. On Millennium Dawn, `has_completed_focus = u` offered no focus that starts with U, and about a third of the suggestions in an empty `modifier` block changed each time the editor started.
* Go to definition on a number such as `cost = 1` or `add_political_power = 50` no longer opens map files that happen to have that number as their id. A state given by its id, such as `owns_state = 669` or `state = 698` in a special project, still opens the state. On a key, go to definition now looks up the key before the value. (#1812)
* Where a field takes either a defined thing, such as an idea or a character, or a variable, completion lists the defined things first. On Millennium Dawn, `has_character =` offered 845 variables and no characters.
* Modifier keys complete with the capitals of their definition, such as `experience_gain_L_Inf_Bat_combat_factor` in Millennium Dawn and `BIOLOGICAL_species_trait_points_add` in Stellaris. They used to complete in lowercase.
* Hover on a scripted effect or scripted trigger call shows the comment written right above its definition, such as a Purpose and Parameters block. Hover on `= yes`, `= no` or a number no longer shows a localisation entry. A mod that defines a `YES` key used to see "Localisation: Yes" on every `my_effect = yes`. (#1814)
* HOI4: report a word on a modifier that takes a number, as in `stability_factor = high`. It passed without a message once the base game was loaded. Variables, `yes` and `no` still pass. (#1822)

### 4.2.0

* The editor now checks decisions, characters, game rules, dynamic modifiers and every other type whose rule sets `path_strict`. It used to skip them without a message, so expect new diagnostics in those files. (#1764)
* `cwtools validate` gives the same report whether `--directory` is relative or absolute. A relative path used to skip the same types. (#1764)
* Warn when `cwtools.rules_folder` points at a folder with no `.cwt` files. The extension used to load it as an empty rule set, check nothing and report no errors.
* One game's broken upstream rules no longer hold back rules updates for the other games. A rejected Victoria 3 commit had blocked the weekly update for every game since November. Maintainers can also refresh one game at a time.
* The engine tests now reject a pinned HOI4 rules commit that loads with any error.
* Download the standalone `cwtools` CLI and SHA256 checksums from GitHub releases for Linux, macOS and Windows. Run **Validate Millennium Dawn** manually in GitHub Actions to get a full mod report without gating pull requests.
* A keystroke now hashes the edited buffer once, when the server receives it. Validation and diagnostic publication reuse that stored hash instead of hashing the whole file twice more. (#1675)
* Parsed files no longer keep spare capacity in their node lists, and files loaded from the parse cache are sized exactly. On Millennium Dawn this lowers the editor's peak memory during the first workspace scan by about 130 MiB. (#1679)
* When a file has more diagnostics than the per-file cap, keep errors and warnings and drop hints and information first, so real errors are no longer cut off behind hints.
* Validation reuses the rule lookup tables for types whose rules depend on subtypes, such as HOI4 events and their options, instead of rebuilding them for every entity. The `subtype_entities` validation benchmark runs about 45% faster. (#1669)
* An edit that adds or renames a definition no alias-key reference names no longer re-collects reference sites from every open buffer. (#1674)
* A file opened with unsaved edits while a workspace scan is running is now indexed from those edits, not from the version on disk. (#1674)
* The editor does less work while it holds its shared document lock. It indexes the lines of an opened or edited file before taking the lock, and stores reference sites with fewer allocations. (#1676)
* The CLI no longer keeps the base game's localisation files for the whole run when it reads them from the install. It indexes them, so references still resolve, then drops them, as it already did with a base-game cache. (#1683)
* Warn when a HOI4 military industrial organization trait sets `num_parents_needed` higher than the number of traits its own `parent = { traits = { ... } }` block lists (CW287). (#1721)
* The weekly npm audit and the pull request dependency review now fail on moderate advisories, development tools included. Update `parse5` past a high-severity advisory that affected packaging only. (#1470)
* Release VSIX files and CLI archives now carry signed GitHub attestations. `gh attestation verify` confirms that this repository's publish workflow made a download. (#1472)
* Validation no longer searches the alias rules a second time when it resolves a key. It reuses what candidate matching already found, whether that was an exact key, a pattern or a scope command. Diagnostics are unchanged. (#1692)
* Looking up a word the parser has already seen is faster: the string interner now hashes ASCII words eight bytes at a time instead of one. (#1677)
* HOI4 province IDs now come from `map/definition.csv`: the mod's, else a parent's, else the base game's. A number that is not on the map is now reported wherever the rules expect a province, including strategic regions and state province lists, where nothing checked it before. Without a readable map, provinces are not checked. (#1718)
* Completion builds fewer of the entries that the list's size limit would throw away, for values such as flags, variables and type names and for effect, trigger and modifier keys. The list you get is the same. (#1667)
* HOI4: warn about a province in no strategic region (CW288), a land province in no state (CW289), a province listed more than once (CW290) and a sea province listed in a state (CW291). Missing provinces are only reported when every region or state file in effect has been read, so a mod that keeps base-game files needs the base game loaded. (#1776)

### 4.0.19

* Export graph images with one PNG encode instead of three, keeping full graph bounds and the node overlay. (#1697)
* Release the compressed vanilla cache as soon as decoding finishes, before rebuilding the index. (#1684)
* Read quoted semicolons in Crusader Kings II and Victoria II localisation without shifting translations into the wrong languages. CSV reference diagnostics point to the original value column. Vanilla caches now use the same quoting rules as a live scan. Rebuild explicit `.cwv` files with `cache-vanilla`. (#1715)
* Use one FNV-1a implementation for parse and vanilla cache keys, replacement paths and diagnostic hashes. Existing caches and hash baselines still match. (#1693)
* Validation and completion now respect explicitly quoted CWT value fields. An unquoted overload still accepts a bare value. (#1716)
* Reserve space for each file's parse cache string pool and use `FxHashMap` for lookups. The cache format is unchanged. (#1682)
* Drop the unused `cwtools_lsp` and `cwtools_cli` entries from the engine's workspace dependencies. No crate inherited them, and newer cargo warned about them on every build. (#1666)
* The CLI reuses the file metadata it already read for a parse cache lookup. It still checks for changes after reading the entry. (#1681)
* Remove a per-file reference refresh that could never run during a workspace scan. The server still refreshes open buffers from their unsaved text after rebuilding the index. (#1671)
* Batch and single-string interning now use the same code. On a miss, the string table prepares both spellings before taking the shard's write lock. (#1678)
* The CLI and editor flag proven circular `relative_position_id` chains in self-contained HOI4 focus trees. Prerequisites and conditional offsets are not layout anchors. (#1720)
* Update `semver` from 7.8.5 to 7.8.6 to fix excessive CPU use when parsing long version ranges (GHSA-rfgr-cjwv-66j6).
* Semantic highlighting reads lines directly from the document instead of copying each line into a character buffer. (#1680)
* Split the LSP validation tests by the behavior they exercise; watched-file tests now live beside the scanner. No validation behavior changes. (#1689)
* Watch `**/*.cwt` only when the selected rules folder is in the workspace. External rules folders keep their own watcher. (#1696)
* Resolve named CWT scope groups across config files. Validation checks target membership and completion filters known incompatible targets. Missing groups, empty groups, and groups with unknown members report CW601 at the reference without cascading into game scripts. (#1713)
* The client build no longer copies the Stellaris test workspace into `dist/extension/bin/client/test/workspaces`. Nothing read that copy, and the vsix already excluded it. (#1700)
* Modifier completions now share one scope list per category instead of copying it for every expanded key. (#1686)
* Warn when an explicit balance-of-power selector names another balance's side instead of one of its own. Dynamic and omitted selectors stay quiet. Out-of-range numeric literals are underlined at the value rather than the whole assignment. (#1719)
* Modifier completion now ranks `enum[...]` modifiers such as `enum[project_tag]_speed_factor` by their category's scopes. Before, the expanded keys were offered but had no scope entry, so they always ranked as neutral and never sank in a scope they do not support. (#1685)
* Use `--report-type json-detailed` with `validate`, `loc` or `rules` for versioned JSON with source positions, a report root and baseline suppression counts. The original `json` output is unchanged. (#1711)
* Add `cwtools validate --refresh-hashes` to keep known findings that still apply when writing `--output-hashes`. The report still hides them, and the default export still includes only new findings. (#1710)
* `clause_single_alias` now checks anonymous blocks against the referenced alias, even when another `.cwt` file defines it. (#1717)
* When an alias key has both a `= yes` overload and a block overload, a block value is now checked against the block overload. The `= yes` overload used to accept any block, so mistakes inside scripted effect calls like `my_effect = { ... }`, and inside scope blocks whose name matches a scripted effect, went unreported. Values written as `= yes` are unchanged. (#1202)
* A literal scalar overload no longer masks typos in a named block. Block alias scope and branch-budget checks also ignore inapplicable literal overloads. (#1728)
* Skip modifier lookups for scalar fields where the result cannot affect validation. Zero modifiers still report CW235. (#1670)
* Reuse one tooltip as you move between graph nodes instead of keeping a tooltip for every node you hovered over. Hold the pointer still for a second to see the details. (#1698)
* A graph request now takes one snapshot of open files instead of taking a new one for each node. (#1549)
* The fix-all and format-workspace commands share one handler, and the palette context keys come from one table that reads the server's command list once. The messages and the key states are unchanged. The comment that called the graph panel lazily imported now says it loads at every activation. (#1694, #1695)

* Benchmarks find the corpus and rule checkouts from nested linked worktrees. Explicit checkout paths still take precedence. (#1736)

### 4.0.18

* Run ELK in a web worker so the panel can stop a layout after 60 seconds. Only graph data goes to the worker. The panel applies the returned positions by node ID. (#1324)
* The release build now checks the server binaries before publication. Each packaged binary's ELF, Mach-O or PE header must match its platform directory. For local builds without a platform directory, the smoke test reads the platform from the header. The four natively built platforms (`linux-x64`, `linux-arm64`, `win-x64`, `osx-arm64`) run an LSP initialize, shutdown and exit exchange in their own build job, which records the binary's sha256, and the package job fails unless each VSIX member matches that hash. The cross-built `osx-x64` binary gets the header check only. A failure blocks publication. (#1217)
* Completion logs its per-request summary through one timings value instead of repeating the start time and three phase durations at each of its twelve exits. The logged fields are unchanged. (#1688)
* The flat fallback completion (no rule context) filters every known variable and event target by what you typed before capping the list at 2,000, so a matching name is always offered and the same input gives the same list in every session. Before, it kept whichever 2,000 the hash map listed first and filtered only those. (#1672)
* Cap the semantic token cache at 16 MiB of token data across open files and drop the least recently used stream when it is full, so many open scripts no longer hold every full stream. An evicted result ID gets a full response, just like an unknown one. Closing a document releases its cached stream. (#1429)
* The server scans one workspace folder. When a client opens several, it now warns that only the first is scanned and names the rest, instead of silently leaving them unindexed. The bundled extension runs one server per folder and is unaffected. (#1240)
* Find-references on a localization key skips closed script files that cannot hold the key. Only disk reads populate the word filters. Each repeat lookup checks the file's size and modification time before skipping it. Open buffers are never filtered, and files edited in the last two seconds are always read. (#1432)
* Create-localisation-key actions now collect the file's type instances once and resolve each language's fallback file once per request, instead of once per diagnostic. (#1553)
* Validation reuses the cardinality table cached with each wide rule list's candidate index instead of rebuilding a key map for every block. In a test that validates 50 blocks against a 20-field rule list, dispatch builds went from 50 to 0. Diagnostics and their order are unchanged, and short rule lists keep the linear scan. (#1433)
* The diagnostics guard reads corpus and rules revisions through one helper instead of two near-identical ones. A short `rev-parse` with empty output now also reports "not a git checkout". (#1699)
* `cwtools validate` with `--file` or `--since` no longer lints localization files the report would drop. Keys still come from every file, so the diagnostics are unchanged. (#1571)
* The diagnostics guard runs the current and comparison validate through one helper, so a comparison run that times out now prints the last lines of its log, as the current run already did. (#1673)
* Check Stellaris ship designs for unknown section and component templates (CW227, CW229) during the root block pass, instead of scanning the file's root blocks a second time. The diagnostics are unchanged. (#1563)
* A watched delete, rename away or newly ignored file now drops alias-key references to its definitions, matching a fresh load. (#1651)
* Remove the host test launcher's display note, which was always empty, and the two places that printed it. (#1701)

### 4.0.17

* On first launch, give managed rules up to five seconds to arrive before scanning without them. The editor starts immediately. Cached and manual rules still scan right away. (#1654)
* A rules reload reindexes open scripts from their unsaved text, so definitions no longer stick around under the old rules. (#1652)
* Graph hover restyles only the hovered neighborhood when you move between nodes, and one pass over the graph when the pointer enters or leaves it. Before, entering built the complement of the neighborhood and classed every other element, and every move wrote core scratch, which restyles the whole graph. On 5,000 nodes and 7,498 edges in the headless harness, over two runs the median enter went from 27 to 35 ms down to 8 to 10 ms, a move between nodes from 4.5 to 6.8 ms down to 0.1 to 0.2 ms, and a leave from 13 to 17 ms down to 8 to 10 ms. The ELK layout still runs on the webview's main thread. (#1324)
* A localization rename that pulls in coupled keys rescans only the script files those keys can reach, instead of every script file once per round. Edits and refusals are unchanged. On a synthetic 3,000-file workspace a three-round chain reads a third less text and takes about 28% less time, and a single-key rename is unaffected. (#1546)
* Add LSP tests that replay edits, closes, watched creates, deletes, modifications and renames, and rules reloads, then compare the index and open files' diagnostics with a fresh load of the same files. One sequence that exposes a difference is ignored until fixed. (#1231)
* Prepare each localisation file once per code action request instead of once per missing key, so a request with many keys aimed at one file no longer parses it and counts its lines again for every key. About 70x faster for 100 keys inserted after existing keys, and about 35x for 100 appends. (#1552)
* Go-to-definition, references and call hierarchy find a type's instances by name from the existing name index instead of scanning the whole type. On a 100,000-instance type that is about 2 ms down to 0.2 µs per lookup, and results keep their order and case rules. (#1548)
* Override `minimatch` to 11 and `glob` to 14 so the dev toolchain (test-cli, Mocha, c8, vsce) no longer pulls versions with the minimatch and glob audit advisories. `npm audit` is clean for both the full and production trees. (#1284)
* Fix the `path_key_detects_same_size_edit_with_restored_mtime` cache test failing when the rewrite lands in the same coarse ctime tick as the stored key. The test now waits for ctime to advance first. (#1644)
* `fix` resolves each edit's byte range once and reuses it to apply and preview, which cuts about 40% from applying and about 10x from previewing a large batch on long multibyte lines. A `--preview` of an edit that runs to the end of the file now shows the replaced tail instead of repeating the start of the file. (#1576)
* VSIX packaging moves each platform's server directory into place and back instead of copying the staged binaries twice. (#1583)
* Search for game executables with one workspace search instead of one per game when no folder or content hint identifies the game. The result is unchanged, and recognized workspaces still skip the search. (#1579)
* The diagnostics guard treats a validate run killed by a signal like any other failed run: it keeps the log and refuses to compare or bless the partial report it may have left. (#1581)
* `validate --watch` keeps the previous result sorted, so each reload sorts only its own diagnostics before printing what changed. (#1578)
* Share type names and lowercased keys in the alias-key index instead of copying them for every pattern and file, which cuts about 0.8 s and 250 MiB from a Millennium Dawn workspace scan. (#1613)
* The diagnostics guard keeps a diagnostic whose message spans several lines as one record, so it counts once in the totals and moves as one row in the diff. Line breaks inside a message are stored as plain newlines. (#1582)
* List the languages of a CSV localization file in column order, so two runs over the same files report missing-language diagnostics in the same order. (#1607)
* The `scan_memory` bench loads English localisation only, as the extension does by default, and `CWTOOLS_SCAN_LANGUAGES=all` runs the all-languages lane. The header says which lane ran. (#1617)
* Pick the graph entity under the cursor in one pass instead of collecting and sorting every containing instance. (#1555)
* The Rust coverage summary streams the LCOV report and keeps running totals per file instead of every hit, so a large report no longer sits in memory as a list of lines. The summary is unchanged, except that records before the first source file are no longer counted toward it. (#1584)
* Match an alias key written as `enum[name]` against the values collected for a complex enum, so `alias[trigger:enum[equipment_category]]` no longer makes every trigger key and value pass. Without the base game, an unknown trigger still passes but a bad value on a known one does not. (#1610)
* Check the Node and extension-host coverage summaries for missing modules with one shared function, with the same error messages as before. (#1585)
* Resolve `PREV` to the right scope inside `OR`, `AND` and `NOT`, which were mistaken for country tags. (#1610)
* Look up each distinct code's SARIF rule metadata once per report instead of once per diagnostic. The SARIF output is unchanged. (#1575)
* Accept variables where HOI4 reads a state, country or database object out of one: `controls_state = v`, `state = GER.my_state`, `has_tech = var:my_tech`. (#1610)
* While building the graph, copy a use site's owner only when it becomes a new node, not for every use site that points at an existing node or one past the node budget. (#1554)
* Index variables set inside unkeyed blocks, through another scope (`my_card:total`), or by `find_highest_in_array` and `find_lowest_in_array`, so they are not reported as unset. A variable set as `area_@GER` is also known as `area_GER`. (#1610)
* The "Fix all auto-fixable problems in workspace" command plans against the open and saved text it already captured instead of copying every file's text, and moves the planned edits into the workspace edit instead of copying them. (#1543)
* Expand `enum[...]` in modifier names, so `sp_tag_radar_speed_factor` and the other project tag modifiers are known. (#1610)
* Decide whether a Stellaris technology is exempt from the unused-technology check in one pass over its entries, with one key lookup each, instead of up to five passes. (#1564)
* Stop reporting a localisation formatter call such as `tech_effect|radio_detection` as a missing key. (#1610)
* `validate` and `loc` write `--output-hashes` through one shared function. The file, the status line and the exit code are unchanged. (#1577)
* Accept a known modifier with a plain value inside a block that also allows `<type> = { ... }` entries, instead of reporting it as a malformed block. (#1610)
* Compute localization outline ranges in one place for the flat and hierarchical outlines. The outline is unchanged. (#1556)
* Keep the language server's span-capture tests from losing spans when many tests run in parallel, which made the transport profiling tests fail at random under load. (#1603)
* Read a rule's `scope` and `replace_scopes` directives from the directives already collected for its options instead of scanning its comments three more times. (#1565)
* Use the Millennium Dawn HOI4 rules in the extension, engine tests and CI. The new rules recognize `include_constructions`, `not_tooltip`, subdoctrine reward `mastery` and map mode `target_array`, and accept decimals in ideology acceptance and resource costs.
* The parse cache fuzz target rebuilds the syntax tree from every archive that passes the format checks, and its seeds now include a clean archive and one for each kind of damaged index, so the CI replay reaches the rebuild's checks. The zstd checksum stops a mutated seed at the reader, so fuzzing does not derive new damaged archives from them. A test keeps the seeds in step with the cache format. (#1608)
* CI: the release PR runs only the build and cheap checks, docs-only PRs skip the build and engine jobs unless they touch `ERROR_CODES.md`, which the CLI embeds, macOS jobs run on main pushes only, and CodeQL scans only the languages a PR changes.
* Renaming a localisation key finds each coupled definition through one position lookup per file, built when the file's first instance needs it, instead of scanning the file's entries twice per instance. (#1545)

### 4.0.16

* Keep each CLI report source in one reused text buffer with line offsets instead of one string per line. (#1573)
* Normalize each file path once when matching complex enums, reference rules, root completions or file types. (#1557)
* Look up a reference's position by binary search while scanning open documents for use sites. (#1547)
* Skip the parse cache listing on a warm start that writes nothing, and prune the cache after a cancelled scan's writes instead of at the next start. (#1568)
* Share the code that fills `from` and `prev` scope slots without dropping deeper entries. (#1566)
* Write the base-game cache through one temporary file instead of staging it twice. (#1569)
* Borrow localization and modifier blocks while reading type rules instead of copying them before subtype resolution. (#1567)
* Order each caller file's definitions once to find the owner of every incoming call, instead of scanning them all for each call. (#1551)
* Track the last change to each rules file in a batch instead of copying and searching the pending events for every edit. (#1541)
* Check localization values for unsupported characters eight plain-text bytes at a time, and look up other characters in one sorted range table. (#1600)
* Check HOI4 equipment icons and redundant defaults in one walk of each file's blocks, and work out the designer-file path match only when a `pool` block appears. (#1560)
* Stop looking for document links after the first 200 candidates, including missing targets. (#1542)
* Check NOT and limit blocks for a second or any non-comment child without counting all of their children. (#1561)
* Use the current text of open scripts for type renames without first scanning their cached syntax trees. (#1544)
* Build the localization key index for all languages in parallel, with the same keys, languages and chosen entries as before. (#1598)
* Classify alias-key references from the pattern matches already made while indexing instead of comparing every site with every pattern again. (#1558)
* Keep only the earliest distinct graph seeds that fit the node budget instead of copying and sorting every instance. (#1550)
* Store each distinct key and string value once per parse cache file and refer to it by index, so a warm load looks up far fewer strings. Existing parse caches are rebuilt once. (#1601)
* Read a script's indexed source for the validate report only when one of its diagnostics passes the code filters, so a file whose diagnostics are all excluded is not read. (#1572)

### 4.0.15

* Retain synthetic completion benchmark samples with their source revision, toolchain, runner, and sampling settings on scheduled and manual runs. (#1232)
* Keep an inline script body edited or deleted during a workspace scan from being overwritten by the scan's stale registry snapshot. (#1239)
* Recognize `[[NAME]` and `[[!NAME]` conditional parameter blocks in the parser instead of accidental bare values, so their boundaries stop reporting CW264, their statements validate in their surrounding context, and scripted effect parameters come from the block headers. (#1205)
* Extract driver parent-layer discovery into its own module, reexported from the crate root so script and localisation layering and both front ends' entry points are unchanged. (#1441)
* Forward one rules-file change when VS Code 1.150 reports a single write twice, and update `@vscode/test-cli` to 0.0.16 so host coverage retries removing its temporary directory instead of failing after the tests pass. Its test runner stays on mocha 11, which the VS Code 1.91 floor can still load. (#1539)

### 4.0.14

* Consolidate ignored document cleanup while preserving versioned diagnostics. (#1467)
* Exercise the real standalone CLI and LSP against pinned CK3, EU5, and Vic3 rules with minimal positive and negative fixtures. (#1448)
* Verify the contents, target and version of the same checked VSIX set before uploading to any release destination. (#1471)
* Add keyboard-accessible graph node selection, relationship traversal and guarded source navigation alongside the existing pointer interactions. (#1233)
* Check translated locale inventories agree across manifest, runtime bundles and server modules. (#1453)
* Start one language server per shipped UI locale and check that its scan progress labels and a command reply with a substituted argument arrive translated, with an unknown locale falling back to English. (#1453)
* Prefer failed block alias overload diagnostics over leaf-shape mismatches for clause values, independent of overload order. (#1204)

* Move the language server's validation tests into separate files without changing their test names. (#1440)
* Share type-index name bookkeeping for individual and batch merges. (#1468)
* Compare standalone CLI and language server diagnostics for parent localization, unsaved edits and a disk rescan after close. (#1457)
* Compare watched-file index changes with fresh workspace scans. (#1231)
* Make the live localisation hover protocol test wait for each completed scan before checking the language settings. (#1452)
* Normalize initial localization and hover settings the same way as live updates. (#1426)
* Work out each live setting's effect once, and test settings changes that arrive during a scan or repeat a rules or baseline setting. (#1426)
* Test directory exclusion patterns against slices of the normalized path rather than allocating and rebuilding prefixes. (#1435)
* Run Python Git hooks with the repository’s locked tools, even outside an activated environment. (#1505)
* Add opt-in exact input fingerprints for diagnostics guards, so equal rows cannot hide changed corpus, rules, or base-game bytes. (#1454)
* Add profiling samples around the primary localization display pass. (#1388)
* Look up lowercase ASCII localization keys without constructing a temporary lowercase string. Other keys retain Unicode-aware case conversion. (#1388)
* Reuse one lowercase buffer for mixed-case ASCII keys in the localization display pass. On Millennium Dawn this cuts the all-language pass from 3.1 million to 1.25 million allocations. The benchmarks compare hover text and definition sites and measure timing separately from heap use. (#1388)
* Audit locked Python dependencies weekly, separating runtime scope from contributor tooling. (#1473)
* Hover over a scope-change inlay to see its resolved scope, or a title inlay to see the localization key it looked up. (#1445)
* Reject local prebuilt publishing without verified artifact provenance; use the hosted Publish workflow instead. (#1250)
* Show how many CWT enum values the hover can display, bound the preview by bytes, and explain reusable aliases without guessing their definition source. (#1446)
* Test the packaged script, CWT and localization grammars with VS Code's TextMate tokenizer. (#1449)
* Show each localization hover winner's workspace or fallback origin and the count of other known live definitions for its language, without exposing competing text or asserting the fallback's precise source. (#1447)
* Benchmark the discovery path filter over 50,000 synthetic paths, with an opt-in replay of tracked Millennium Dawn paths. (#1435)
* Show ROOT and PREV in scope hovers even when they have the same type as the current scope. (#1442)
* Use a shared lock for batch string lookups that find an existing base-table entry. The measured workloads did not show a repeatable speedup. (#1322)
* Borrow paths from both workspace layers when computing file and localization scan fingerprints; retain the same digest ordering and handling of duplicate and missing paths. (#1484)
* Use the same diagnostic report formatter for CLI rules checks and validation. Output formats and exit codes are unchanged. (#1462)
* Clear workspace indexes and closed-file diagnostics when the final LSP root is removed; wait for an active scan to finish before clearing, and repopulate on a later root addition. (#1219)
* Update `serde`, `serde_core` and `serde_derive` to 1.0.230 in the engine and fuzz lockfiles. Version 1.0.229 was yanked.
* Update `pin-project-lite` to 0.2.19 in the engine and fuzz lockfiles. The previous version was yanked.
* Update `serde_json` to 1.0.157 in the engine and fuzz lockfiles to address RUSTSEC-2026-0649 and RUSTSEC-2026-0650.
* Distinguish missing, invalid, and complete Millennium Dawn benchmark samples, with opt-in strict evidence mode for the memory and completion runners. (#1455)
* Reject incomplete or out-of-order scan phases in the memory benchmark instead of reporting a complete run. (#1456)
* Share benchmark selection and `--list` handling between the MD completion and memory runners. (#1463)
* Update the VS Code language client to 12.0.0 with a patched version of `minimatch`.

### 4.0.13

#### Engine

* Find the cursor line once per completion request, from the open document's line index, instead of scanning the document from the top several times. Completions and their ranges are unchanged, including on CRLF files, lines with emoji and a last line that ends in a lone `\r`. (#1430)
* Record how long an LSP request waits at the notification barrier separately from its handler, and how long a queued notification waits before its body starts. The profiling spans carry the method name and an outcome, never request params, and a request cancelled at the barrier is marked cancelled. Ordering and scheduling are unchanged. (#1392)
* Show every editor validation path in the profile once. Debounced edits, watched localization, cancellable runs and use-tracking validation now each get a `parse_and_validate`, `index_parsed_file` or `validate_prepared` span. `parse_and_validate` carries the trigger, and a cancelled or superseded run records its `outcome` instead of looking finished. (#1391)
* Share one walk of the base-game install between the cache payload, the file index and the session's localization on a cold batch load, and read each localization file once instead of twice. They used to walk it separately three times. A language filter now narrows the one read, and the cache payload is built only when a cache will be written. (#1369)
* Log current and process-lifetime peak memory at each workspace scan phase under `CWTOOLS_PROFILE`, including quiet scans and both sides of the parsed-tree release. A value the platform does not report reads `unavailable` instead of zero. (#1385)
* `CWTOOLS_PROFILE` now writes span timings to stderr in the CLI, so `cwtools validate` shows them next to its `[profile]` memory report. The language server still keeps them in its exportable log. `RUST_LOG` still picks the filter. Trace output on a piped stderr no longer carries color codes. (#1394)
* Add a span summary to the language server's profiling export, ahead of the raw log. It keeps the close count, total time and longest time for each span name, plus the ten slowest closes, so an early slow startup or edit survives after the 4 MB raw log rolls over. (#1393)
* A graph request rooted at one instance no longer copies and sorts every instance of its type to pick the root. It filters by name first. The chosen root and the graph are unchanged. (#1434)
* Hovering a variable lists up to five of its indexed assignment values as candidates, with how many are shown and a note that more exist when the list is cut off, instead of presenting them as the variable's current value. (#1443)

#### Tooling

* Reuse the mod and rules path prefixes when comparing diagnostic reports instead of resolving them once per row. Report rows and diagnostic comparisons are unchanged.

* Add a `scan_memory` bench that runs the real server on a cold cache and prints the scan time, the corpus and rules revisions, and each scan phase's memory samples. Benches also find the sibling corpus and rules checkouts from a linked worktree one folder below them. (#1386, #1387)
* Document one release path in the contributor guide and generated release PR: merge the release PR and rerun only a failed publisher in the original Publish run. Start Publish from the last main CI job, check the source commit, build each release server from scratch, and compile the release client once for all packages.
* Reuse the Node install for client checks and compilation. Run the Linux vanilla guard where the CLI is built and share that binary with the Millennium Dawn and Stellaris guards. Host tests cache VS Code downloads without restoring old profiles, and coverage jobs no longer cache instrumented Rust builds.
* Publish a pre-release once a day, at 04:00 UTC, for the newest commit that passed CI and has no tag yet, instead of one per push to `main`. A push still publishes a release when it merges the release PR, and every other push's Publish run stops at its first job.

#### Extension

* Correct the scope inlay-hints setting and documentation: recognized scope changes can show a hint when enabled. Changing the setting still requires a window reload.

* With `cwtools.profiling` on, record how long the extension host takes to handle each file-list update, with the file count and whether an unchanged list skipped the tree rebuild. **Export profiling log** appends the records under a separate extension-host heading. The time ends when the tree create or refresh call returns, not at UI paint. Refresh and deduplication are unchanged. (#1395)
* With `cwtools.profiling` on, the graph view times each graph on its own clock from receipt to layout completion, with node and edge counts and whether the layout completed, was replaced by a newer graph, timed out, or failed. **Export profiling log** adds the records under a separate graph webview heading. Layout completion is not first paint, and layout behavior is unchanged. (#1396)

### 4.0.12

#### Engine

* Resolve HOI4 file references against installed `integrated_dlc` packs at the game root. Mods no longer get false CW113 errors for voice lines and models they reference without the pack directory.

#### Tooling

* Reclaim build disk space with `npm run clean`, which removes the Rust target directories and stale VS Code test downloads. Host test runs now prune VS Code builds unused for 30 days instead of keeping every version, which had grown a long-lived checkout's `.vscode-test` to tens of gigabytes.
* Fix Windows CI by checking disk cleanup output with native path separators.

### 4.0.11

#### Engine

* Check each type's key filter once when picking the type of a root or wrapped definition, instead of a second time for its ranking. Type selection is unchanged. (#1372)
* Walk the workspace localization folder once per editor scan. The change signature, the parent-mod shadowing filter and the rebuild used to walk it separately, up to four times. The rebuild now reads the file list the signature was taken from, and a failed walk keeps the last good index and diagnostics. (#1367)
* Take the editor's localization fix hashes and inline suppressions from the text the rebuild parsed, instead of reopening a file that has a fixable diagnostic. They can no longer come from a different version of the file than the diagnostics. (#1368)
* Skip the editor's suppression reread for clean localization files while still clearing their previous diagnostics. Skip parent script and localization path processing in batch runs with no parent mods.
* Share one name index type between scripted localization and scripted GUI callbacks. Each namespace keeps its own instance, so lookups are unchanged. (#1371)
* Put a closed inline script's indexed syntax tree into the inline-script registry instead of parsing it again (CLI) or decoding it from the parse cache again (editor). An open buffer still takes precedence, and a script that changed after indexing is reloaded. (#1370)
* Fold the identical simple and complex type-reference shape checks into one match arm and drop the helper that ignored its type name. (#1373)

#### Tooling

* Find the `md_bench` example's corpus through the shared test-support checkout helper instead of a local copy of it. (#1375)

### 4.0.10

#### Tooling

* Lock the complete Python helper environment with `uv.lock`, which replaces `requirements-dev.txt`, and install it with `uv sync --locked` in CI. Gate Python line and branch coverage at measured floors and show it in the coverage comment. (#1225, #1226)

### 4.0.9

#### Engine

* Show one hover line per language. A mod key that replaces a base-game key used to list both texts, and the mod's own text is now the only one shown. Hovering a definition's key shows the title its type's localisation binds, such as an explicit `name` field, ahead of the `<key>` guess. A reference to a type titled by its own name, such as a building, no longer shows that title twice.
* Move localization and reference state when files are renamed, preserve hover and go-to-definition, and clear diagnostics at the old path. Revalidate pending edits and dependent references under the new path without waiting for a rescan. (#1238)
* Refresh descriptor-derived parent mods on each watch reload, adding and removing watched roots without restarting. Explicit CLI and config parents keep precedence. (#1347)
* Poll `validate --watch` through the loaders' own discovery instead of a copy of its rules, so hidden rules, explicit include folders, multi-mod members, ignore files and ignore dirs match what a pass reads. Resources are tracked by path only, so re-exporting art no longer revalidates, and the first poll after startup no longer reports a change when nothing was edited. (#1210, #1336)
* Preserve unset FROM and PREV depths when replacement scopes contain gaps. (#1242)
* Reject a Victoria 3 rules pin that adds an undefined type, enum, or single alias. `bec10017` comments out `terrain_manipulator` while `buildings.cwt` still references it, and no later upstream commit fixes that, so the pin stays at `ba728e59`. (#1315)
* Share one discovery file cap across the include directories and roots of a walk, and from a mod into its parent mods' script walks (and, in the CLI, their localisation walks). Count script and localisation files against the cap in the base-game auxiliary walk and the file index, and list resource files without counting them, so a large asset tree cannot fail a scan. Enforce an aggregate read budget over the scripts of a CLI run, and report validation as incomplete when a cap is exceeded. The editor's localisation walks and the other file-index walks keep a cap of their own. (#1266, #1247, #1246)
* When discovery skips files or reaches a cap, the editor now logs a warning, marks the index incomplete and retries on the next pass, instead of aborting the scan or leaving the background reindex disabled. Workspace-folder, watched-file and configuration rescans retry only while another scan is busy, base-game file indexing is retried after incomplete discovery, and a scan that loses the vanilla publication race clears its quiet-scan fingerprint. The base-game merge no longer holds its locks across filesystem work. (#1266, #1247, #1246)
* Embed the source commit in published server binaries and expose it in version output and setup reports; local builds without supplied identity report it as unavailable. (#1223)
* Accept either valid integer or floating-point color channels for dual-form color rules, while rejecting invalid counts, ranges, and mixed forms. (#1264)
* Run document color, inlay hint, highlight, symbol, go-to-definition, references, and prepare-rename walks outside async runtime workers. (#1326)
* Preserve PREV and PREVPREV traversal order when rules replace a scope stack. (#1243)
* Initialize empty, BOM-only, or whitespace-only language-named localization files with one BOM and language header when creating missing keys, including folded actions. (#1255)
* Stop stale or superseded localization validations, and watched reads of files that are open in the editor, from overwriting newer localization state. (#1325)
* Recycle localization text file slots after dead entries are swept, preserving translation precedence across edits. (#1259)
* Refuse to apply `fix` edits to a localization file that changed after it was loaded, as `fix` already does for scripts. The load records each file's byte length and content hash, and the fix rereads at most one byte past that length and compares. A grown, edited, renamed or deleted file stops the run before anything is written, and files that still match are fixed as before. (#1346)
* Keep document tokens from the accepted validation when an older validation finishes late. (#1256)
* Cover a dependent validation sweep that snapshots current text with an older syntax tree: it neither publishes stale diagnostics nor replaces newer type uses. (#1236)
* Refresh closed-file diagnostics when ignored error codes change. (#1257)
* Replace the active rules when a rules directory loads successfully but is empty, while retaining the last good rules on input acquisition failure. (#1258)
* Rebuild base-game value sets and variables when their collection rules change. (#1213)
* Index a boolean as `yes` or `no`, the way the script spells it, instead of `true` or `false`. A type instance named by a `name_field` set to `yes` is now found by a reference spelled `yes`, which no longer raises a false CW500, and variable names and values captured from `yes` or `no` follow the same spelling. Stellaris CW227, CW229, CW109 and CW250 also read a boolean `template`, `area` or `key` as `yes` or `no`. The vanilla cache format version moves to 17, so an existing `.cwv` file is rebuilt once. (#1334)
* Treat a zero script-file size limit as unlimited during parsing and cold-cache indexing, matching discovery. Keep positive limits and explicit hard-zero reads unchanged. (#1292)
* Reconcile localization keys with disk on close, including saves whose watched event arrived while the file was open. (#1237)
* Keep inline `# cwtools-ignore` directives when open documents are revalidated after a rescan, a background reindex or a settings change. Suppressed diagnostics used to come back until the next edit of the file. That pass now also runs off the async workers.
* Resolve hover, go-to-definition, highlights, references, rename, semantic tokens, inlay hints, colors, document links and the outline against the syntax tree of the current text. Between an edit and its debounced validation they used the previous version's tree under the new positions, and semantic tokens built that way stayed cached until the next edit. Completion still uses the last validated tree. A request and the validation of the same document version share one parse.
* Offer the whole name when renaming a dotted event id or localisation key from any segment. The range used to start after the last dot before the cursor.
* Keep parsing after an unclosed `@\[` expression. The scan for `]` ran past the end of the line, to the next `]` anywhere in the file or to its end, so the statements in between were missing from the tree while the expression was being typed. The expression now ends on its own line, and the error is still reported. The parse cache is invalidated once so unchanged files use the new recovery.
* Rebuild the base-game cache when a type's `path_strict`, `path_file`, `path_extension` or explicit localisation fields change, or a subtype's conditions or `only_if_not` change. Those decide the cached instances, subtype memberships and primary localisation keys but were not part of the cache key. Existing caches rebuild once.
* Collect an open document's reference sites under a read lock. Call hierarchy and the per-edit refresh no longer block hover, completion and validation while they walk the tree.
* Return changed names to their queue when the next keystroke aborts the dependent sweep that took them. In configs that track type uses, open files whose unused-instance status changed were otherwise never revalidated.
* Check every document link's target in one blocking task with the search roots resolved once, and keep the rule walk off the async workers. Each candidate used to resolve itself and every root in its own task, one after another.
* Store each complex enum and value-set string once across files, and reject lines without the searched name before scanning them for highlights and rename.

#### Tooling

* Run non-UI client and Python helper tests on Windows and macOS as well as Linux. (#1227)
* Clear stale instrumented Rust binaries before CI coverage so older compiler artifacts cannot distort the line coverage gate.
* Validate release tags against the manifest and release notes before any publishing jobs start. A failed validation opens the release fix pull request like any other release failure. (#1249)
* Require successful main-branch CI for the exact published commit before building or publishing. CI runs for pushes to main no longer cancel each other. (#1215)
* Run the pinned Stellaris diagnostics guard in CI and retain drift artifacts on failure. Update its baseline to remove seven CW601 false positives for the built-in `modifier` type and `scripted_effect_params` enum that #1088 already fixed. (#1224)
* Correct the error-code reconciliation note to name `crates/error_codes/src/lib.rs`, and list the `vscode-floor` and `parent-language` host labels CI runs.
* Check GitHub Actions workflow semantics in CI with checksum-pinned actionlint and ShellCheck. (#1228)
* Verify the publishing build checks out the requested commit while keeping the Rust lockfile enforced.
* Add an on-demand Ubuntu 26.04 build and extension-host smoke workflow, ahead of the `ubuntu-latest` move.
* Enforce the committed Rust lockfile in CI, coverage, guard and release builds. (#1218)
* Run bounded weekly fuzz discovery campaigns that carry their corpus between runs, show failures in the job summary, and keep replay metadata for each crash. (#1230)

#### Extension

* End pending rules-update progress when the server stops or fails to start, and prevent an old scan completion from reloading a stopped or restarted server. (#1270)
* Hide palette commands that are not registered yet. With CWTools disabled, no `descriptor.mod`, a missing server binary, or a stopped server, the restart, output, base-game, baseline, graph-from-JSON, profiling, reindex, cache, rules-reload and localisation commands no longer appear and fail with "command not found".
* Stop asking the server for file types when the focused editor is not a script file. Switching to settings, markdown or a diff no longer sends a request or logs a failure while the server is starting.
* Log a failed language change for an opened document instead of failing activation.
* Show each path component once in the Files view, using the server's logical path. (#1269)

### 4.0.8

#### Extension

* Refresh diagnostics when a related message, URI, or range changes, while continuing to suppress identical repeats. (#1260)
* Move the graph hover highlight between nodes by swapping the two neighborhoods instead of restyling every element. The dim now clears 100 ms after the pointer leaves a node, so a quick move to the next node skips the full clear. (#1324)

#### Engine

* Stop reading closed files to place workspace symbol and go-to-definition results. Their ranges now use the indexed column directly, which differs from the old result only for a symbol that follows astral-plane characters (such as emoji) on the same line under UTF-16 positions. Open documents still convert exactly. (#1323)
* Honor zero as an unlimited ScanBudget file count or per-file size when discovering scripts and loading rules and localization. Explicit hard-zero reads and nonzero limits are unchanged. (#1267)
* Report missing dollar-delimited localization references in CK2/VIC2 CSV descriptions as CW225, across all supported language columns. (#1245)
* Release the workspace scan's type index snapshot once pass 2 has validated, instead of holding it through publishing and the open-document revalidation. An index write in that window, such as an open document reindexed after the scan, no longer copies the whole index. An edit made while pass 2 is still validating still copies it, because that pass reads a stable snapshot. Diagnostics are unchanged. (#1321)
* Fail `cwtools parse <dir>` when a rules directory contains error-severity diagnostics, preserving its summary and errors. Loader warnings still exit successfully. (#1248)
* Check enums of every size against their listed members. Enums with six or more values accepted any non-empty value, so CW240 never fired for them, and the same cutoff let any key match an enum-keyed rule or alias pattern. Enums with no listed members or with `@` constant members still accept anything. (#1319)
* Check a quoted value against a `scope[...]` field without its quotes, so `id = "SER"` passes like `id = SER` and no longer reports a false CW244. An unknown quoted target still reports CW244. (#1319)
* When every overload of an alias fails with the same number of errors, report the one that fails furthest into the block instead of the first one declared. A wrong `id` is no longer blamed on the `type` enum of an unrelated overload, and a missing field counts as failing last. (#1319)
* Cut the `|format` suffix off localization commands before parsing a Jomini chain, as plain commands already do. `[Root.GetFoo('x')|0]` and `[a.b|U]` no longer end in a bogus `|0` or `b|U` segment that could surface as a false CW226. A `|` inside parentheses or quotes is kept. (#1320)

* Apply the configured min/max bounds to keyed variable_field values, reporting out-of-range numbers as CW240 instead of accepting them. Integer and floating values and numeric strings are checked against the same comparison bare values use. Dynamic values, variable references, and the int-only (CW271) and 32-bit precision (CW270) checks are unchanged. The pinned Millennium Dawn baseline gains three CW240 rows: set_war_support = -1 in common/national_focus/05_georgia.txt, add_war_support = -2 in events/05_australia_events.txt, and add_war_support = 15 in events/05_netherlands.txt. (#1241)
* Show boolean values as `yes` or `no` in CW240, CW264, CW267 and CW282 messages instead of `true` or `false`. A boolean inline-script argument (`ENABLED = yes`) is now substituted as `yes` or `no`, so `is_x = $ENABLED$` no longer raises a false CW240 on a `bool` field. (#1318)
* Watch an explicitly supplied `--vanilla` directory in `validate --watch`, deduplicated against the rules, workspace and parent roots, so an edit under the vanilla install reruns validation without another workspace change. Mod ignore-dir exclusions are not applied to the vanilla root, and an unset vanilla adds no root. (#1268)
* Report the missing UTF-8 BOM error (CW254) once per physical localisation file. Multi-language CSV files parsed one projection per language and repeated the file-level error for every projection; language-specific entry diagnostics are unchanged. (#1263)
* Accept a bare `yes` or `no` for an `enum[...]` field when the enum lists it. The parser reads these as booleans, which the enum check skipped, so `mode = yes` reported CW240. A value the enum does not list is still reported. (#1317)

### 4.0.7

#### Extension

* Reject a regular file configured as `rules_folder`, warn, and use the managed rules directory instead. Existing directories and path normalization are unchanged. (#1220)
* Show an error when saving a graph PNG or JSON fails. Canceling the save dialog stays silent, and a later export can still succeed. (#1221)
* Apply ignore-code quick fixes to the current settings buffer without discarding unsaved changes. Preserve JSONC comments and unrelated settings, create missing settings files, and merge legacy nested ignore lists into the flat setting. Refuse symlinked, unreadable, malformed, or nonregular settings targets. Ignore lists now follow the diagnostic's workspace folder. (#1234, #1235, #1252, #1253, #1254)

#### Engine

* Quote carriage returns in CLI CSV diagnostic fields so CSV readers preserve them within a single row. (#1222)
* Serialize loading-bar state checks and client notifications so a progress tick cannot reopen the bar after another operation closes it. (#1283)
* Recognize hyphenated localization references when checking for undefined keys. (#1261)
* Strip the file-leading UTF-8 BOM from CSV localization keys and headers while preserving value offsets. (#1244)
* Reject stale localisation create-key quick fixes in VS Code, including targets opened after the action was requested. Keep target versions in individual and batched edits, and resolve sibling insertion positions from the current target text. (#1251)
* Skip the rustdoc doc-test pass in the 14 library crates with no Rust doc examples by setting `doctest = false`. `cargo test --workspace` now runs doc tests only for `error_codes` and `i18n`. The workspace manifest check fails when a crate with `doctest = false` has a Rust doc example. (#1198)
* Retry `validate --watch` reloads after an unreadable rules file or workspace discovery failure, with a capped backoff, instead of waiting for another edit.
* Fence synchronous completion rule traversal and item building with `block_in_place` so large completion requests do not stall other Tokio worker tasks. (#1180)
* Reuse the references collected while indexing an edited script instead of walking the same AST again for its open-document reference snapshot.
* Skip repeat validation when saving an already validated localisation or rules file, while still validating new edits and reopened buffers.
* Apply variable-field precision checks consistently to exponent notation. (#1265)
* Read the watched-file debounce from `CWTOOLS_WATCHED_DEBOUNCE_MS`, in milliseconds. The default stays 500 ms when the variable is unset or not a number. The `lsp` test harness sets 50 ms and its watched-file drains wait 500 ms instead of 900 ms. (#1199)
* Fence semantic-token hashing, cache copies, delta diffing and encoding without changing token results or cache behavior. (#1181)
* Ignore trailing localization comments when collecting references and commands. (#1262)
* Skip global highlighting and CodeLens refreshes when a file-watcher batch only contains open or unchanged files.
* Keep escaped quotes and backslashes inside semantic string token spans. (#1271)
* Apply hover debug, hover scope display, and background-reindex timing changes without revalidating open documents or invalidating the workspace scan fingerprint.
* Read the core modifiers from a config's `logs/modifiers.log` when it has one, as the F# engine did. The Stellaris config has no `modifiers` section and lists them only there, so every core modifier in a `modifier` block was reported as an unexpected field (CW263). The `- name, Category: X` lines are merged with any `modifiers` section, which wins on a name both define, and other lines are ignored. On the Stellaris test corpus 274 of the 692 CW263 findings go away and nothing new appears. The block's values are still not checked as numbers, because `alias[modifier:<modifier>]` has no instances to match. (#1203)
* Fence synchronous script, localisation and post-lookup CWT hover resolution and markdown work so it does not hold an async worker; asynchronous CWT document reads remain outside. Hover contents, debug and scope behavior are unchanged. (#1183)
* Add `cwtools validate --watch`. After the first report it re-validates on each change to the rules or the mod and prints only the diagnostics that appeared or went away, with guard-style per-code counts, or `no change`. Ctrl-C exits 0. (#612)
* Stop copying every exported name into two owned sets on each edit. The before and after snapshots now hold the token hashes the open-document sweep already matches on. (#1182)
* Cancel a superseded or closed document's in-flight debounced rule validation at AST block boundaries, including inside alias and inline-script expansion, instead of letting the aborted task run its synchronous traversal to completion; a cancelled run never publishes diagnostics, marks its version validated, or installs tracked type uses from an obsolete document version. Preserve dependent revalidation and CodeLens refresh when a cancelled edit already changed the index; files using tracked-instance checks may be revalidated again to keep their diagnostics current. (#1196)
* Supply the `scripted_effect_params` enum the way the F# engine did, when a config uses it without defining it. Its values are the `$PARAM$` names (`$NAME|default$` counts as `NAME`) and the `[[NAME]` and `[[!NAME]` conditional-block names in `common/scripted_effects` and `common/scripted_triggers`, indexed per file so edits update them. Like CW500, the check needs the base game loaded. With it, a scripted trigger call that passes a name no scripted effect or trigger declares is reported (as CW240), ignoring case. Scripted effect calls are not checked yet, because the Stellaris config's `alias[effect:<scripted_effect>] = yes` overload accepts any block first. A `--vanilla` run that parses the install now keeps the base game's names, as a run that reads the cache already did. Completion inside a scripted call now offers those names, from every scripted effect and trigger rather than only the callee. A config that defines the enum or a complex enum of that name keeps its own. The base-game cache version moves, so older caches rebuild. (#1008)
* Rebuild the base-game index after a rules reload that changes the type or complex enum definitions, instead of keeping what the old rules found. A reload that leaves those alone keeps the index, and a rebuild with no members left clears the old ones. The base-game cache key now covers complex enum definitions, so a changed complex enum no longer reuses an older cache; cache files keep their layout. A live `--vanilla` run now also merges the base game's value-set members, as a run that reads the cache already did. (#1208)

#### Tooling

* Reject host and Node coverage reports that omit executable source modules, and require each module to have one coverage owner. Declaration and type-only files are excluded; coverage floors are unchanged. (#1229)
* Isolate extension-host test labels in separate VS Code profiles without restoring other windows. Include multi-root settings safety tests in the host coverage gate.
* Hold the watched-folder retry scan until its predecessor's release marker is consumed, so the regression test cannot lose a completion signal.
* Stop the rules-recovery test's watcher and restore file permissions if the test exits early.

### 4.0.6

#### Extension

* Add **Show Setup Report**, which opens a read-only document for support triage: the detected game and how it was detected, the rules directory in use (the `rules_folder` setting or the managed clone) with its git HEAD, a `rules_folder` that does not exist, the base-game directory and its cache state, index sizes, the last scan, the server binary and version, and the ignore lists. A button in the report's title bar copies it. The report still opens when the server is stopped or missing, with the server's part marked unavailable. (#610)
* Start the server-binary exec-bit fix-up (stat/chmod outside Windows) and the rules-cache resolve together on activation and wait for both before creating the language client, instead of running them back to back. Windows behavior, the missing-binary early return, logged-and-continued stat/chmod errors, and rules-cache rejection are unchanged. (#1155)
* Restart the server after a crash even when several queued writes fail against its dead pipe before the close event arrives. Those failures used to count toward the give-up limit, which stopped the client without using the restart budget, so no replacement started. The error handler now gives up on repeated write failures only while the server's stdin is open, and leaves the restart to the close handler otherwise. (#1160)
* **Show Setup Report** now also works where CWTools did not start. With `cwtools.enable` false, or no folder with a root `descriptor.mod`, it names the reason and the workspace folders. It starts no server, and the command now appears in the palette in every workspace. (#1174)

#### Engine

* Add the `getSetupReport` command, which returns the setup the server is running with: game, workspace roots, rules directory, base-game directory, index sizes, the last scan summary and the ignore lists. It reports the base-game cache as present, absent (no cache for the game), stale (only caches for another install or ruleset), version-mismatched or unreadable, which the log never told apart. It reads this when asked and records nothing during scans, validation or edits. (#610)
* Log a line naming the expected path when no base-game cache exists and the server is about to build one. A forced rebuild does not log it. (#1175)
* Canonicalize the base-game source paths on the rayon pool when merging the vanilla index, once there are 512 or more distinct files; smaller sets keep the serial loop. Paths that are missing or outside the install root are still dropped, and instance order and the resulting URIs are unchanged. (#1165)
* Fence pass 2's chunked parallel validation and the open-document uses region with `tokio::task::block_in_place`, as pass 1 already does, so their Rayon regions run as blocking sections on the multi-threaded runtime instead of blocking the async worker they start on while unrelated requests wait. Mapping order, chunk yielding, cancellation and diagnostics are unchanged. (#1152)
* Merging the base-game index no longer deep-copies its cached auxiliary payload on every workspace scan and re-merge. The payload is file paths, variable names, and scripted loc and scripted GUI name lists. The retained data is shared by reference until each consumer installs it, so repeated scans and file-index rebuilds stop paying a full copy of the base-game payload. (#1154)
* Take the per-file stat snapshot behind the workspace, localisation and parent-mod scan fingerprints on the rayon pool for large file lists; small lists keep the original streaming stat/hash fold and the digest is unchanged. (#1153)
* Merge the workspace scan's `<type>` uses outside the `type_uses` write lock, so an edit no longer waits for the whole-workspace merge. The lock now covers only the retain, the inserts and the retained open-buffer entries. The scan also seeds the merged-uses cache at the revision it publishes, so the open-document revalidation that follows reuses it instead of merging the whole workspace again. Unused-instance diagnostics are unchanged. (#1163)
* List each parse-cache directory once when pruning. A `.cwe` sidecar's size now comes from the same directory listing as its `.cwb` instead of a separate stat per entry, which opened every sidecar on Windows. The global prune reuses the listing of the directory just pruned, and the empty-directory sweep re-lists only a directory that has no entries left. Both entry caps, both byte caps (sidecar bytes included), eviction order and the ownership checks are unchanged. (#1164)
* Load the base-game cache by validating and reading the archive in place instead of deserializing all of it. Type names and file paths are allocated once per distinct value instead of once per instance, and no deserialized copy of the whole cache is built alongside the index. The `.cwv` format, its version, the instance order and the loaded data are unchanged. (#1166)
* Fence the dependent-document sweep with `tokio::task::block_in_place`, as the keystroke path already does, so revalidating open dependents no longer holds the async worker it starts on while unrelated requests wait. Publishing stays outside the fence. Diagnostics and the supersede check are unchanged. (#1171)

### 4.0.5

#### Extension

* Batch external `.cwt` watcher events into one `workspace/didChangeWatchedFiles` notification per 500 ms window, while preserving each event and forwarding it when automatic rules reload is disabled. (#1127)
* Dispose the loadingBar and updateFileList notification listeners with the extension instead of leaving them attached until the window closes. (#1139)
* Classify script files from automatically discovered parent mods as Paradox files, including files already open when discovery finishes. Keep parent roots separate from base-game roots and clear them when the server stops. (#1104)
* Skip drawing graph nodes whose body and shadow miss the visible viewport when the graph renders, and still draw every node when exporting an image. (#1138)
* Add a workspace diagnostics baseline and **Write Diagnostics Baseline** command. Suppress known diagnostics with CLI-compatible hashes, show the suppressed count, and restore diagnostics when the baseline is cleared or changed. Captures include unsaved buffers and reject stale or cancelled scans. (#604)
* Skip downloading the rules manifest body when the stored ETag still matches, keeping the cached pins on an HTTP 304 and asking again with If-None-Match on later checks. (#1136)
* Test that graph image export reports a rejected image merge or a FileReader error once, posts no image, and succeeds on the next export. (#834)

#### Engine

* End the background reindex loop when `shutdown` is handled, even mid-sleep. After it, no new workspace scan starts and no diagnostics are published. A scan already running finishes without publishing. (#1146)
* Warn once per document and reason when an open or change is refused for its size or the open-document limits. Quote the rejection reason, or one fixed sentence shared by every oversized URI, and warn again only after the document is admitted or closed. Opens outside the workspace folders and changes to unopened documents are only logged. The refused buffer is never loaded. (#1137)
* Expand a moved-in folder's watched event into eligible resource and script descendants so dependent filepath diagnostics update without a workspace reindex. Bound expansion, preserve workspace/ignore/symlink boundaries, and retry oversized folders through the existing scan path. (#1097)
* Count references inside parsed effect aliases in CodeLens. Resolve shared fields such as `id` against their enclosing rules so definitions and unrelated scalar fields do not count as references. Batch rule traversal through reference-bearing branches instead of resolving each field separately.
* Document and smoke-test standalone HOI4 LSP initialization, diagnostic completion, CLI comparison, host coverage limits, and read-only simplification audits. (#1126)
* Correct `ARCHITECTURE.md` and the CW274 entry in `ERROR_CODES.md`, which said inline-script validation was CLI-only. The LSP keeps its own inline-script registry, rebuilt on each scan and updated on edit, watched change, close, and delete. (#1144)
* Reuse the script parsing pipeline for multi-mod scans and remove the unused localisation folder walker. Keep its discovery regressions with the shared file manager.
* Rename localisation keys together with rule-linked entity IDs and their references, without changing unrelated same-spelling effects, flags, variables, or strings. Preserve translated keys and sibling references, and cancel conflicting renames instead of returning partial edits. (#844)
* Discover parent mods from descriptor dependencies in CLI `validate` and `fix` when neither `--parent` nor TOML `parents` supplies a nonempty list. Explicit parent paths still take precedence. (#1105)
* Decode CLI diagnostic hash source lines like the engine and ignore a leading BOM in content hashes. Regenerate older baselines for CP1252 files or diagnostics on a BOM's first line. (#604)
* Build modifier keys and scopes from a ruleset snapshot instead of under the rules write lock, so validation, hover, and completion no longer wait for the build. The write lock now covers only the store, which is skipped when a reload replaced the ruleset mid-build, and rebuilds run one at a time. (#1147)

#### Tooling

* Run the parent-language integration test in CI, measure base-game discovery and content roots in Node coverage, and exercise CodeLens reference commands through the extension host. Keep graph measurements in the benchmark runner and consolidate repeated listener-scaling checks without dropping their assertions.
* Analyze Python tooling in CodeQL alongside JavaScript/TypeScript, Rust, and GitHub Actions. (#526)
* Share workflow-test block extraction and Git preflight fixtures without dropping regression cases.
* Add a full HOI4 and Millennium Dawn index tier to the snapshot-clone benchmark and record its first-write copy cost. Keep production validation locks unchanged; the benchmark does not measure editor hover or queued-writer latency. (#868)
* Override `@azure/msal-node` to `^7.1.0` and raise the `serialize-javascript` override to `^7.1.3`, clearing the high MSAL and low serialize-javascript audit findings. `@azure/identity` and the mocha under `@vscode/test-cli` still ask for the old majors, so drop each override once they accept the fix. Neither flow is reachable from packaging or tests. (#1129)

### 4.0.4

#### Extension

* Add "Select base game installation", which lists the active game's Steam installs from every library in `libraryfolders.vdf`, including secondary drives, or lets you browse for a folder. The choice is saved to `cwtools.cache.<game>`, and the usual reload prompt applies it. Games that keep their data under `game/` get that folder stored whichever way you pick. (#609)

* Stop sending duplicate script, localisation, resource and `.cwt` file events after the server registers its own workspace watcher. The client still watches `.cwt` files to reload the rules. (#1107)
* Add **Show graph from here** to the script editor context menu and show a notice when a graph build reaches its node or edge cap. Canceling JSON restoration preserves a pending graph's root and depth-redraw state. (#606)

#### Engine

* Document the ownership and callback-lock differences behind the four helper pairs reviewed for #914; keep the helpers local where consolidation would add API surface or change callback behavior. (#914)
* Scripted effects and triggers answer call hierarchy requests: prepare from a definition or a call site, including case-variant references, then incoming and outgoing calls. (#613)
* Discover parent mods from descriptor dependencies when `cwtools.parentMods` is empty. Match exact names in launcher descriptors and skip missing or ambiguous names with a warning. Preserve EU5's game identifier in the client handshake so its dependencies resolve too. (#818)
* Auto-discover the script data root inside `game/` for CK3, Victoria 3, Imperator: Rome and EU5 installs, so vanilla definitions resolve with the converted rules paths. (#1106)
* Allow graph requests to start from one named entity and follow references from there, while preserving the existing type-wide graph when no root is supplied. (#606)
* Record the folder-move source trace for #1097. No runtime change is made; folder event counts and CW113 clearance still need a reproduction. (#1097)

#### Tooling

* Build and typecheck the client with TypeScript 7.0. `tsc` comes from the `@typescript/native` alias, and `typescript` now aliases `@typescript/typescript6`, because typescript-eslint still needs the TypeScript 6 API that 7.0 does not ship. `tsconfig.json` drops the `node10` resolution and `baseUrl` that 7.0 removed and resolves through package `exports` with `bundler`, so the `paths` workaround for the language client and its two lint suppressions are gone. It also lists its global `types`, since 7.0 no longer loads every `@types` package, and the webview's CSS import gets a module declaration for the side-effect import check that is now on by default. (#1109)

### 4.0.3

#### Engine

* Resolve HOI4 equipment names the game derives instead of declaring. A variant that is naval only through its `archetype`, like `corvette_hull_1`, now counts as `naval_equip`, and the renamed variants a `duplicate_archetypes` entry implies, like `medium_tank_artillery_chassis_1`, now exist. With the base game loaded, Millennium Dawn's OOBs reported about 4,300 false CW262s for these. The base-game cache now stores the derived names, so existing `.cwv` caches (now v15) rebuild once. (#1108)
* A semantic-token cache hit now updates the cached result id in place under one lock. A full request copies the token list once for its response, and an unchanged delta request copies none. A delta that needs a diff compares against the cached tokens without cloning them first. Responses and result ids are unchanged. (#1093)
* The server registers for watched-file notifications when the client supports dynamic registration, so editors other than VS Code get file create, change and delete updates. Clients without that support keep sending their own. (#479)
* Release what a watched folder delete leaves behind. The client can report a deleted folder as one event, so file-index entries and script, localisation and index state for files inside it stayed until a reindex. References to them kept resolving without CW113. The server now releases everything under the folder, matching whole path segments. A per-file delete also resolves its path when the parent folder is gone. (#1092)

#### Tooling

* Record the #1094 cache decode measurement: sizing the buffer from a frame's declared size moved declared-frame decode by -0.21%, inside the run-to-run noise, so it is not kept. (#1094)

### 4.0.2

#### Engine

* Revalidate open filepath dependents when a watched script adds a new indexed path, so CW113 clears without waiting for a workspace reindex. (#1083)
* Keep parent-mod and base-game file paths visible after deleting a workspace override, and in case-sensitive runs keep the highest layer's spelling of a path instead of the base game's. A watched delete of a single resource file now drops a workspace-only path when its folder still exists, and refreshes filepath errors in open documents. (#1067)
* Compare and restore saved scope states in the scope-transition probes instead of cloning the whole `ScopeContext` for each candidate. Probes no longer allocate copies of the scope stacks or compare the scope registry. Transitions are unchanged. (#558)
* Publish diagnostics for every closed file in workspace scans; the 2,000-file per-scan budget that kept larger total-conversion mods' closed-file errors out of Problems is gone, and "Fix all auto-fixable problems in workspace" now covers every closed file too. Turning `cwtools.diagnostics.workspaceWide` off still scopes Problems to open documents and now clears every closed file published earlier. (#1070)
* Repair the engine comments #643 cut off mid-sentence, and restore the reasons it deleted along with them, from the pre-#643 text where the code still matches. That covers cache bounds and checksums, file-index case sensitivity, LSP position encodings, Windows path behavior, lock order and the `#NNN` regression notes. Comments only; no code changes. (#908)
* Retained comment text is now stored in one pooled buffer per parse instead of a separate `String` per comment, and inline-script expansions share the script's pool instead of copying comment text. Because the `.cwb` parse-cache layout changed (now v6), existing v5 caches are rejected and re-parse their files once after upgrading. (#575)
* Recognize Stellaris' built-in `modifier` type and open `scripted_effect_params` enum when checking CWT references for CW601. Other unresolved type and enum names remain errors. (#1008)

#### Tooling

* Record Linux-only #1025 16-thread validation, coverage variance and the remaining CI work. (#1025)
* Record why the Node-facing build helpers, the host-test config and the ESLint and Vitest configs stay JavaScript, and why `build.sh` and `build.cmd` stay thin launchers. (#987)
* Smoke-test each packaged VSIX against the release version and record its SHA-256 digest in the artifact. The Marketplace job checks its downloaded copies against those digests and reruns the smoke test before publishing. (#544)
* Add a `residual_walks` bench for InfoService's per-file collection and record why combining its reference walks was not kept: the candidate stayed within run-to-run noise. (#481)
* Document the `md_bench` and parser `probe` examples in `docs/engine/PROFILING.md`: how `md_bench` finds its corpus, what each prints, and that neither is a repeatable benchmark. (#915)
* Update `ovsx` to 1.3.0, which shares the root `@vscode/vsce` 4 instead of nesting its own `@vscode/vsce` 3.9.2. That drops the nested copy's dependency tree and clears all six high-severity `npm audit` findings. (#1048)
* Add a weekly scheduled `npm audit` gate alongside the cargo-deny sweeps (now covering the fuzz workspace's lockfile too), pin the committed `fuzz/Cargo.lock` with `cargo metadata --locked` before the fuzz smoke runs, and give Dependabot a weekly pip entry for the Python toolchain and cover the fuzz lockfile in its cargo entry. (#595)
* Record the #868 hover and queued-writer measurement: releasing the InfoService read lock before validation cut a 374 ms hover wait to under 1 ms, but was not kept until its copy-on-write memory cost is measured on a full workspace. (#868)

#### Extension

* Drop the workspace diagnostics budget notice and the "Validate workspace" caveat about held-back closed files, since the server no longer holds any back. (#1070)
* Leave no editor-type lookup backoff timer behind when the extension is disposed. Disposal cancels a backoff in progress and stops a new one from starting, and classifying the active editor after disposal sends nothing to the server. (#877)

### 4.0.1

#### Engine

* Skip the validation a save starts when the open document's current version was already parsed and validated. The save no longer parses, indexes, validates and republishes identical text. Localisation and `.cwt` files never keep a syntax tree, so a save still revalidates them, and so does a save of a version that has not been validated yet. (#1063)
* Fuse the structural hint walk and the CW238 if/else order walk into one recursive pass, so each file pays one arena traversal for CW121, CW223, CW238, CW251 and CW281 instead of two. Diagnostics and their emit order are unchanged. (#597)
* Add new resource files to the file index from watched-file events. A texture, mesh or sound created mid-session updates the index only: the server never reads, parses, validates or publishes it. A texture folder copy no longer counts toward the 200-file rescan cap. When a new path is indexed, open documents revalidate in place, so a CW113 on a new texture clears without a reindex. Resource deletes are ignored, because the index merges workspace, parent and vanilla paths and a delete could hide a copy from another layer. Watched localisation extensions outside a localisation folder are ignored, as discovery already ignores them. Watched files now find their index path against the canonical workspace root, which also fixes new script files never reaching the file index on Windows, where the canonical `\\?\` path never matched the raw root. (#1023)
* Decode each character once in the parser's scan loops. `next_if` and `advance_while` consume a char from the one decode that tested it, replacing the `peek` then `advance` pairs, and the operator and `?=` checks match on bytes instead of decoding ahead. The AST, positions and errors are unchanged, so the parse cache keeps its version. (#576)
* Collect a file's `set_variable` definitions and its value-set members in one walk instead of two, in the language server's per-file index and the CLI's index, which now share `collect_variables_and_value_sets` with the vanilla index. The server also stops re-walking a file for `@` variables when indexing already found none. Results and their order are unchanged. (#481)
* Share open buffers with the text snapshots that references, rename and the edit commands build, instead of copying and rehashing them. An open document's text is now the same `Arc<str>` as the buffer and its content hash comes from the document store, so a request no longer copies or hashes every open file it touches while holding the document lock. Closed files are still read and hashed from disk. Results and the stale-snapshot checks are unchanged. (#1064)
* Stop reading and hashing every source file on an LSP start with a warm parse cache. The `.cwe` sidecar now also stores the source's content hash and its inline-ignore codes, so a metadata hit takes both from the cache and never opens the file, and inline scripts reload from the cache the same way. The sidecar format (`ERRORS_FORMAT_VERSION`) moves to 3, so an existing `.cwe` is a miss and each file is parsed once more after upgrading. Windows keeps its content-hash lookup, because stable `std` has no file id or ChangeTime to build a sound metadata key from; `PROFILING.md` says so. (#867)
* Build each file's index entry on the workspace scan's worker threads, and keep only the merge into the index serial. The scan used to walk every parsed file one at a time, most of it under the index write lock. Now type instances, variables, value sets, complex enums, scripted loc and GUI names, type references and alias-key candidates are collected during the parallel parse pass, and files merge in discovery order. Index contents and their order are unchanged. Pass 1 also stats a warm file twice instead of four times, because it reuses the metadata it read for the cache key. On Millennium Dawn (7,669 files, three interleaved runs each, medians) the indexing phase drops from 3.3 s to 1.8 s cold and from 2.8 s to 1.4 s warm, and server start to the end of the first scan from 6.6 s to 5.0 s cold and from 6.2 s to 4.6 s warm. Peak RSS rises about 1% on a cold start. (#1054)

#### Tooling

* Give each diagnostics guard validation binary a separate empty parse cache, keeping comparisons independent of the caller's cache and of each other. (#1055)
* Cover edit supersession while validation waits for a permit and while synchronous validation is in flight, checking latest-only diagnostics, AST replacement, task cleanup and permit recovery. (#868)
* Add a Stellaris diagnostics guard for the GPL-3.0 Universum Infinitum prescripted-country corpus and its pinned upstream rules. `python3 scripts/guard.py stellaris` uses only the mod's scripted data, with its own baseline and contributor guidance; it needs no game install or companion mods, and CI does not run it. (#320)
* Keep diagnostic baselines as readable CSV after measuring compressed and aggregate formats. When `--bless` changes rows, show the row diff before replacing the baseline and retain the full diff for review. (#988)

#### Extension

* Watch every workspace file so the server hears about new resources such as `.dds`, `.png` and `.mesh`. The watcher uses the same excluded file and directory filter as the script watchers, so `.git`, `target` and `node_modules` stay quiet. (#1023)

### 4.0.0

#### Engine

* Preserve empty key sides in type-declared `$` modifier templates, so bare `$` templates are validated and completed while ordinary non-template rules remain excluded.
* Finish deduplicating the test helpers. Ten `cwtools_lsp` unit-test `Backend` setups use `testing::test_backend()` or `test_backend_with_socket()`; the two that drive the `initialize` handshake keep their own. `write_tree` moves to `cwtools_test_support`, which also builds its two fixture workspaces with it, and `specific_keys` moves to the validation integration `common` module. The benches find their sibling checkouts through one `cwtools_test_support::checkout`, so the `semantic_tokens` corpus case now also honors `CWTOOLS_PROJECTS`. Test counts are unchanged at 2,592. (#1028)
* Give each shared test helper one definition. The dev-only `cwtools_test_rules` crate is now `cwtools_test_support` and also holds the Windows-safe `abs`/`abs_path`, `testfiles()`, the bench rules and projects lookup, the scratch home for spawned binaries, and the CW239 and alias branch-limit workspaces the driver and LSP tests both built. `cwtools_lsp` keeps one `#[cfg(test)]` `test_backend()`, completion tests use the navigation rule builders, and the two cache corrupt-file binaries share a `tests/common` module. Test counts are unchanged. The `rules_hot` bench now also finds a sibling `cwtools-hoi4-config` checkout, like the other two driver benches. (#883)
* Split the 20,871-line `lsp_tests.rs` into one `lsp` test binary with 24 feature modules, none over 1,371 lines, on a `TestServer` harness that replaces about 100 copies of the spawn, initialize and read code. Every read has a deadline, so a hung server fails its own test with the server's stderr and last frames instead of hanging the binary. An `error` response fails the test instead of reading as an empty result, stderr is captured instead of discarded, and the server is always stopped when its test ends. The 253 tests keep their names, apart from a `test_` prefix on four and two renamed after the helper they used was removed. (#882)
* Measure the Rust test suite and cut its slowest test. With #882, #883, #884 and #888, `cargo test --workspace` goes from 59 test binaries to 36 and from 40,264 `tests/` lines to 32,418, but wall time only from 12.55 s to 11.91 s on 24 cores, because fixed waits in the `lsp` binary dominate it. The graph depth test polled 20 times for references its decision query never has; it now relies on the harness's scan-completion signal and queries once, which cuts it from 5.8 s to 0.04 s. (#991)
* Read the Stellaris rules the engine tests use from `cwtools-stellaris-config` at the commit `rules-pins.json` pins, instead of three committed copies that had drifted from it. The new dev-only `cwtools_test_rules` crate fetches that commit with git into the user cache dir on first use and reads the cached copy after, so `cargo test` needs git and network access once per pin and a miss it cannot fetch fails naming the commit. The 55-file `performancetest2/.cwtools/config`, `stellaris-config/` in `cwtools_validation` and `test.cwt` in `cwtools_rules` are gone, 220 KB in all. The ethics subtype test parses an inline snippet now, because upstream `ethos` no longer has subtypes. The weekly rules-pins job runs the engine tests and the coverage floor against a bump before it opens the PR. The `semantic_tokens` bench's rules-backed cases parse the 19.6 KB upstream `events.cwt` in place of the 4.1 KB copy, so their numbers do not compare across this change. (#1005)
* Run the real HOI4 config load test in CI. `load_hoi4_config_dir` was `#[ignore]`d for lack of a checkout; it now reads `cwtools-hoi4-config` at its `rules-pins.json` commit through `cwtools_test_rules::hoi4_config()`, fetched and cached the same way as the Stellaris rules. The `CWTOOLS_HOI4_CONFIG` variable is gone. The guard and the benches still read the sibling checkout. (#1007)
* Cut the shared `engine/testfiles/performancetest2` corpus from 3.28 MB to 0.99 MB. The seven non-English localisation languages and the 13 event files over 20 KB that no test or bench names are gone, and the cache round-trip gate moves from 60 files to 50. Fixtures one crate uses now sit in that crate's `tests/fixtures/` (`configtests/test.cwt` in `cwtools_rules`, `stellaris-config/` in `cwtools_validation`), and `stellarisconfig/ethics.cwt` is dropped for the corpus's own copy. The HEAD tree shrinks 15%, from 15.22 MB to 12.94 MB of unique blobs, and Rust line coverage moves from 95.10% to 95.09%. (#989)
* Two format wire tests count refusal notices only once the server has exited. A notice is queued before its response but can reach the wire after it, which failed the coverage job at random.
* Look up instance locations and explicit primary localisation keys by instance name instead of scanning every instance, keeping duplicate order and removal behavior. The positions live in the per-type name sets the index already kept, and `TypeIndex::map` is now read through an accessor so nothing outside the index can put them out of step. (#485)
* `is_ignored_path` normalizes a path's slashes once, through the shared `normalize_slashes`, instead of again by hand after `is_ignored_logical_path` already had. (#913)
* Link the `cwtools_validation` integration tests as one `integration` binary with a shared `common` module (`ruleset`, `validate`, `codes`, `pos_of` and the one `Prepared` literal), replacing each file's own preamble and wrappers, and split the old `validation.rs` into five feature modules. `scope_probe_allocations` stays its own binary because it installs a global allocator. The 15 same-shaped "never reported unused" tests in `references.rs` become one table-driven test that names each failing case, and `test_new_field_variants` is split per field variant. The 295 integration tests keep their names. (#884)
* Raise the Rust line coverage floor from 92.3% to 94.4%, just under the measured 95.0%, so a one-point drop fails CI. (#965)
* Prefilter script files for localization references before allocating lowercase copies and line indexes, while retaining exact token matching. (#871)
* Load repeatable CLI `--parent` directories and `parents` from `cwtools.toml` for validate and fix, indexing parent scripts and localisation between the workspace and vanilla without validating or fixing parent files. Both commands share the same parent-aware vanilla cache. (#819)
* Filter enum, filepath, icon and plain-alias completion candidates before growing result collections or allocating snippets; cache plain alias indices by category and preserve deterministic ordering, overload aggregation and filtering-budget signals. (#869)
* Keep distinct non-UTF-8 file paths distinct in indexing, validation and fix grouping while retaining lossy path spellings only for display. (#497)
* Split `cli_tests.rs` (4,378 lines) and the driver's `smoke.rs` (2,654 lines) into one `cli` and one `driver` test binary with a module per area, none over 725 lines. The cli tests build their mod trees with one `write_tree` helper, the driver tests build every `SessionConfig` through one `session_config` helper, and the tests that only read the `performancetest2` session share one load, so the binary loads it twice instead of three times. Test names and counts are unchanged. (#888)
* Remove an unused test-only `Arc` placeholder from completion tests. (#966)
* Move the eight ignored perf tests into `cwtools_lsp` and `cwtools_cache` benches that find their checkouts under `CWTOOLS_PROJECTS`, like the existing benches. The per-test path variables and home-directory defaults are gone, and the indexing bench now reads Millennium Dawn files instead of a base-game install. With those unrun test bodies gone, the Rust line-coverage floor rises from 91.5 to 92.3. (#886)
* Fuzz the format and fix edit writers with committed smoke corpora, and property-test format/parse round trips for AST preservation. (#525)
* Add a `parse_rules` fuzz target for CWT parsing and conversion, using a temporary corpus generated from pinned Stellaris and HOI4 configs. The generator example now lives in the shared `cwtools_test_support` crate; upstream rules stay out of the repository.
* Give a lowercase string one string-table slot and one map entry instead of two, and skip the `to_lowercase` allocation for ASCII input with no uppercase. The Millennium Dawn string table drops from 1,050,164 to 916,655 entries. (#486)
* Index specific rule keys per rule body and bucket alias patterns by prefix byte, preserving candidate and overload order while avoiding repeated full scans. (#874)
* Cache root type-rule lookups and collect rule-defined variable sets in one path-filtered file traversal, avoiding per-clause key allocation when no variable rule matches. (#482)
* Cache per-document semantic-token line offsets, tokenize only requested range lines and binary-search AST siblings; reuse each matched rule candidate set and borrow nested rule bodies. (#870)
* Reuse the live scope context with save/restore while probing scope targets and validating math clauses, avoiding a full context clone per probe. (#558)
* Charge cached workspace files against the same cumulative scan-byte budget as cache misses. (#600)
* Key the reference index by type and lowercased name, with a reverse map from each file to its keys, so clearing a file and looking up an instance no longer scan every use site of the type. (#866)
* Resolve CodeLens instances by file position and reference lookups by indexed type/name; keep version-matched open-buffer references, and refresh moved definitions while skipping unchanged lenses. Account the open reference index in per-document and aggregate overlay budgets, rejecting over-budget replacements before publication. Refresh alias overlays outside the close-time document lock so closing a buffer cannot deadlock. (#865)
* Reuse one set of scratch buffers per typo-suggestion scan instead of allocating for every candidate, skip candidates of the wrong length before allocating anything, and lowercase the unknown key once. (#559)
* Preserve captured document versions when building rename edits and refuse stale results after edits or target open/close transitions, with deterministic wire coverage using the shared test hold helper. (#843)
* Validate rename replacements against constant, the shared localisation-key rule and script type syntax, rejecting constant, macro-parameter and scripted-localisation forms as type names, preserving valid dotted and quoted names and complete quoted target spans. (#845)
* Warn with CW284 when HOI4 equipment variant or designer-pool icons use raw texture paths that crash the air battle window on macOS/Linux. (#892)
* Invalidate parse caches from before speculative unclosed leaf-value quote diagnostics were suppressed, so unchanged files receive the current parser diagnostics after upgrading. (#556)
* Test completion field variants and enum, scope and boolean key helpers, asserting suggestion labels, kinds, insertion text and filtering. (#925)
* Report CW605 for malformed reserved alias and single_alias rules directives without rejecting ordinary root type names. (#484)
* Return RequestFailed for graph requests refused while the workspace index is building, rules are absent, or the index is empty, preserving the pre-initialization handshake rejection and sharing the navigation wire error code. (#833)
* Recognize inline ignores only in real script and localization comments, preserving quoted examples and applying localization CLI suppression consistently. (#848)
* Assert ignored-document save publications and typed-path and fallback getFileTypes responses over the LSP wire. (#929)
* Release string-table read locks before building cached AST records. (#494)
* Ignore trailing `#` comments when parsing `.cwt` directive values, including `type_key_filter`, while retaining quoted hashes and malformed-directive checks. (#903)
* Replace fixed language-server integration sleeps and timed scan/format holds with readiness signals and test-controlled gates, preserving cancellation, negative-result and scan-guard race assertions. (#887)
* Preserve the previous semantic-token snapshot across buffer edits so delta requests return edits; assert the wire edit, file-operation refresh behavior, and `genlocall` output over framed LSP traffic. (#519)
* Keep versioned diagnostic publications ordered with document changes so stale results cannot replace current diagnostics or fixes. A rules reload no longer publishes on-disk rule errors over an open `.cwt` file. (#478)
* Report syntax, directive and reference diagnostics for a single `--rules` file using the same loader as rules directories, retaining recovered rules. (#863)
* Add tests that make CW247 fire for a rule validated in the wrong scope, and stay quiet in the right one. (#922)
* Remove redundant scope-resolver borrows so the engine passes Rust 1.99 Clippy without changing scope resolution.
* Reclaim removed localisation URI references and recycle file records after sweeping their old sites, bounding metadata growth across repeated refreshes. (#846)
* Add tests for bare value clauses: CW265 when no rule allows one, and CW242 when their count is out of range. (#924)
* Avoid interning speculative parser keys, removing discarded numeric and boolean entries from bare clause values. (#547)
* Preserve explicit `rgb`, `hsv` and `hsv360` color keywords in the parser AST, formatter and color picker; `.cwb` caches with the previous AST layout are invalidated. (#578)
* Return `RequestFailed` instead of `ServerNotInitialized` for navigation and rename refusals. (#828)
* LSP wire tests run through the deadline helper now stop their server gracefully, so its coverage is recorded; the helper used to kill it every time. (#923)
* Hover and go-to-definition on a variable look its definitions up in a name-keyed index instead of scanning every file's defined variables under the info lock. (#872)
* Track which instance names enter or leave the index and reclassify only the cached alias-key sites that carry those names, instead of hashing every patterned instance and rebuilding the workspace alias index on each edit. (#864)
* Reuse alias matches for repeated script keys and normalized localisation keys across translations, preserving reference positions, case handling and command precedence.
* Add corpus benchmarks that separate workspace discovery, localisation parsing and indexing, and edit-time variable and reference collection. Runtime behavior is unchanged.
* Test fixtures stop assuming Unix paths: the position-resolver test writes its rules into a `tempfile` directory instead of a hard-coded `/tmp`, and every report test builds its repository root through the existing `abs()` helper. (#885)
* Remove three test-only public wrappers (`scope_transitions`, `LocService::from_folders`, `LocService::discover_files`) and two stale `too_many_arguments` allows. (#912)
* The per-edit ignored-file check reads the default exclude patterns from a shared static instead of building a whole `FileManagerConfig` per call. (#873)
* Cap cumulative text snapshots for references and rename requests, refusing incomplete navigation when the request budget is exhausted. The conservative 5× peak-memory reservation means a closed UTF-8 file larger than 25.6 MiB cannot fit within the 128 MiB request budget. (#569)
* Stream localization references and renames one workspace file at a time under a shared peak-memory budget, including open buffers and decoded closed-file text; abort exhausted requests instead of returning partial rename edits. Aggregate snapshot APIs remain cumulative. (#823)
* Reuse formatted text when constructing whole-file format edits, avoiding reparsing and the multi-edit planner. (#557)
* Share one `workspace_edit_for_snapshots` between format and fix-all instead of keeping two copies. (#909)
* Memoize subtype merges per file and precompute matcher key groups. (#492)
* Harden cache corruption handling, pin the `.cwb` archive layout with a golden fixture, and benchmark cache serialization and loading. (#520)
* Add tests for scope transitions through per-file and wrapper types, and for loading `colour[rgb]` and `colour[hsv]` rules. (#926)
* A submod can name its parent mods (`parentMods` init option, in load order). The server indexes them between the base game and the workspace with base-game provenance, so their scripted effects, triggers, variables, ideas, flags and localisation resolve and complete, and they never count toward CW261. A workspace file at the same path, or under a `replace_path` in the workspace's `descriptor.mod`, shadows the parent's copy. Parent files are never validated or diagnosed, and are readable but not editable through the server. (#786)
* Report syntax errors in `.cwt` rules files (an unclosed clause or quote) when loading a rules directory, as the new CW604. They reach `cwtools rules`, `validate` and the editor at startup, not only once the file is opened, and the live lint now reports them with the same code. The rules the parser recovered still load. (#847)
* Alias `value[...]` patterns now resolve regardless of ASCII case, like the `enum[...]` arm, so `political_power` on rules side matches any casing of a value-set member. (#483)
* Recover an unclosed quoted key as a leaf value without carrying over the speculative parse error, so an unclosed quote used as a leaf value no longer reports a parse diagnostic of its own. A quote whose missing end swallowed a following operator, a `{` shorthand or a closing `}` still reports its unclosed string, and the formatter keeps refusing any file with an unclosed quote so reformatting cannot corrupt it. Because such a file now parses clean, the refusal says why: `cwtools format` prints `<file>: unclosed quote on line N; skipping`, format document and format selection show a warning naming the line (once per file and line, and logged every time), and Format workspace counts those files apart from parse errors and lists them in the output. (#556)
* HOI4 `replace_path` now hides only files directly inside the named directory from lower-priority mod layers and the base game; nested descendants remain visible, including in vanilla assets and localisation. Base-game aggregate caches remain enabled and are keyed to the replacement view. When an explicit cache has a different replacement view, `validate` and `fix` warn and use a freshly indexed filtered view with `--vanilla`, then rebuild the cache. Without `--vanilla`, they skip that cache with a warning. (#820)
* Delete two functions with no callers: `InfoService::index_file` and `is_ignored_file`. (#910)
* Empty the 50 `.dds` images in the `performancetest2` test fixture. The engine indexes them by path and no test reads their bytes, so a checkout is 2.8 MB smaller. (#916)

#### Extension

* Clean up command progress state and dispose an acquired progress subscription when progress or cancellation subscription setup throws.
* Hold command-progress cancellation until the server opens its progress token, so an early Cancel click is not lost before the server registers it.
* The served-root watcher host test no longer sleeps 250 ms and hopes its observers are live. It rewrites a probe in each root until that root's observer reports it, the gate #960 added for external rules, so a slow host cannot drop the create event the test asserts. Five runs pinned to two busy cores pass. (#1027)
* Test four rules sync failure paths: a newer manifest is still used when caching it fails, a stale `.git` checkout with Git missing still gets the missing-Git warning, a manifest whose `content-length` is over the limit is skipped without reading the body, and a sync can run again after a failed fetch. Oversized manifests preserve cached pins, and streamed bodies are canceled when falling back to cached or bundled pins. (#996)
* Skip dependency lifecycle scripts in registry publisher installs so `keytar` cannot fetch an unverified native prebuild; smoke both registry CLIs with their optional platform binaries installed, while the package job keeps its existing full install and VSIX smoke. (#573)
* Wait for the connected-node ELK layout before positioning isolated nodes and fitting the initial graph view. Report layouts that do not finish within 60 seconds and discard pending callbacks when replacing the graph. (#564)
* Declare VS Code 1.91.0 as the minimum host version required by the shipped vscode-languageclient, and exercise activation plus language-server initialization at that floor in CI. (#849)
* Minify production extension and webview bundles, and generate source maps only for development builds. (#500)
* Keep the Fix All and Format Workspace protocol-error tests independent of delayed rules-config error notifications from the pinned Stellaris rules. (#959)
* Test four more graph request orderings: a cancelled newest request and a stale rejection after the newest graph renders leave the newest graph in place, an older import that finishes after a newer server graph does not replace it, and cancelling the next import dialog keeps a pending import. A failed selected JSON import also suppresses an older server result. (#995)
* Test the graph panel serializer that restores a graph after a window reload: a persisted server graph is requested again with its entity type and depth, a persisted JSON graph asks for the export and renders it, nothing persisted with no active file type sends no request, a newer show-graph request wins over a later restore, and a restore failure is logged. (#1000)
* Cover the remaining graph restore cases: canceled JSON reselection, fallback to the current entity type and depth when restore state is absent, guidance when the server lacks graph data, and JSON read failures. (#1000)
* Test that a crashed language server recovers, stops after its restart budget, and can be started manually again. (#928)
* Skip executable workspace scans during activation when folder-name or content hints already identify the game; retain executable detection for unrecognized roots. (#501)
* Delegate graph tooltips, retain only the active hover neighborhood, and clean up tooltip timers and scratch state when replacing a graph; assert node/core scratch collections stay bounded to the active neighborhood. (#503)
* Validate optional imported graph details, display names and file locations before replacement, and keep generic nodes safely hoverable without navigation metadata. (#842)
* Limit automatic plaintext language promotion to the selected mod, configured parent mods and the server's configured or auto-discovered vanilla content roots, including symlink targets used by definitions. Recheck open vanilla scripts after the server reports its install. (#836)
* Test that activation starts no language server when no workspace root has a `descriptor.mod` file, including a root where `descriptor.mod` is a directory, or when `cwtools.enable` is false. Two new host labels, `gate-descriptor` and `gate-disabled`, run in `test:smoke` and in CI with `multi-root` and `watched`. (#999)
* Exercise graph hover classes, drawing and canvas transforms against real headless Cytoscape, including lazy tooltip creation, detail expansion, simple/expanded mouseout behavior and replacement cleanup. (#881)
* Prefer game content markers over folder names and ignore unrelated ancestor names during game detection. The `common/dynasties` marker CK2 and CK3 share still follows a CK2 name. (#839)
* Keep server graphs, JSON imports and restored graphs ordered by the latest committed request; cancelling an import dialog preserves pending work. (#840)
* Add a capability-gated Validate workspace command with cancellable progress, a diagnostic summary, and a Show Problems action. The summary leaves out codes ignored with `cwtools.errors.ignore`, and says how many closed files the workspace diagnostics budget kept out of Problems. (#603)
* Fail `npm run check` when a host test file is missing from the configured labels, or when a configured host test no longer has a source file. Assert that an out-of-range hover position returns no results, and remove the stale skipped-test note. (#880)
* Test the graph panel's `goToFile` handler in the host suite: a path outside every trusted root prompts and stays closed when declined, a workspace file opens without a prompt at the 0-based position for the 1-based line and column sent, and a relative path is refused without a prompt. The message switch moves into a `GraphPanel` method so the tests can call it. Exercise the registered listener with a real editor open and zero-coordinate clamping. (#993)
* Test graph export end to end in the host suite: Save graph image writes a PNG of the rendered graph, Save graph JSON writes the nodes and edges it rendered, and a cancelled save dialog writes nothing. Verify PNG bytes match the webview payload and JSON exports preserve its raw bytes. (#994)
* Partition isolated and connected graph elements in linear time, preserving self-loops and edges while removing repeated component unions; verify degree checks, difference inputs and preservation with real Cytoscape. (#587)
* Measure watched-file exclusions from configured parent, vanilla and rules roots as well as the workspace (the rules root for `.cwt` files only), refreshing roots on restart or rules-folder changes. Add a real create/change/delete watcher regression. (#862)
* When the client drops watched-file events, skipped directory names (`.git`, `.claude`, `target`, `dist`, `out` and the rest) no longer count in the folders above the served workspace root. A mod checked out under a folder with one of those names, such as `.claude/worktrees/<mod>`, used to index at startup but ignore later external edits, checkouts and deletes. (#835)
* Report graph image export failures in the webview instead of leaving rejected promises unhandled, and allow a later export to succeed. (#834)
* Discard delayed plaintext language upgrades after editor focus changes or teardown, before sending stale focus notifications. (#837)
* Test that a late file type reply for the previous editor does not mark the current one as a graph file, that closing the last editor clears the type at once, that a timed-out request is cancelled and the next one backs off, and that nothing is written after shutdown. Disposing before classification begins cancels its debounce, and switches during timeout cooldown coalesce to the latest editor. (#997)
* Exercise automatic server crash/restart recovery in real extension-host tests, including all command contexts and a request to the replacement process. (#838)
* Extend the graph unit tests to cover exportImage's data-URI strip and the panel's saveImage and saveJson writes to the chosen file. (#523)
* The loaded-files tree is built on a `Map`, so a folder or file named `constructor`, `toString` or `__proto__` shows up instead of vanishing, integer-like names keep the server's order, and "Reveal active file" is one lookup in a URI index instead of a `Uri.parse` per node. (#876)
* Pin the client-required server executeCommand names in a shared contract and verify the live server advertises each one. (#522)
* Classify the shipped graph webview libraries as runtime dependencies and make dependency review fail for both runtime and development scopes. (#572)
* Add the `cwtools.parentMods` setting: the parent mods of a submod workspace, in load order. The docs replace the multi-root advice, which never gave a second folder's definitions to the first. (#786)
* Fix the flaky live-settings rules-reload host test. VS Code starts a watch on a folder outside the workspace asynchronously and reports no readiness, so an edit made right after `Watching rules in <folder>` could be dropped. The test now rewrites the rules file until the watcher delivers one reload, then asserts a reload for its own edit. (#960)
* Test the client's user-facing results again: the Validate workspace summary and its busy, cancelled and malformed replies, Generate missing loc opening each non-empty stub as an untitled document with a BOM or saying nothing is missing, one rules reload per burst of `.cwt` edits and none with `cwtools.rules.autoReload` off, crashes spread past the 3-minute window still restarting, and a reload-only settings change prompting once. The watcher globs and the restart window move into small exported pieces, unchanged, and a node test checks the globs against the extensions and loc folders the engine indexes. The node coverage report measures the restart window; the host report leaves that node-owned module out. (#998)
* Rules in the resolved rules folder now reload automatically after `.cwt` edits, and changing `cwtools.rules_folder` to a valid folder applies without restarting the window. Set `cwtools.rules.autoReload` to `false` to keep manual reloads. (#605)
* A late file type reply no longer marks the wrong editor, or no editor, as a graph file. Closing the last editor or switching tabs clears the graph state at once, a queued switch is dropped once a newer one supersedes it, and the pending tab-switch timer is cleared on shutdown. (#837)
* The graph, Fix All and Format Workspace commands now come back after the language server crashes and restarts on its own. They stayed hidden until a manual restart. (#838)
* The Set graph depth prompt now accepts only a whole number of at least 1. Blank, zero, negative, fractional and unsafe values are rejected with a message naming the minimum, so they no longer replace the remembered depth or send a request the server refuses. (#841)
* Log `Watching rules in <folder>` to the CWTools output when a `cwtools.rules_folder` change installs the rules watcher. The live-settings host test waits for that line before it edits a rules file. (#918)
* Fix the flaky rules-sync host test. It read `HEAD` once the fixture's marker file appeared, but checkout writes the tree before it moves `HEAD`, so the read could land in between. It now waits for both. (#1029)

#### Tooling

* Make automated extension-host tests Linux-only and fail closed without Xvfb or headless Ozone; strip inherited desktop variables, pin Xvfb runs to Electron's X11 backend, reject direct test-cli launches, and reserve visible native windows for explicit local debugging.
* Compile the client on Windows in its own CI job instead of inside the Windows Rust test job, where its `npm ci` and compile ran for about 164 s ahead of `cargo build`. No Rust test reads the compiled client.
* Cut the TypeScript test tree from 14,390 lines to 6,872. The node layer keeps pure logic and package invariants on the shared `vscode` stub. Modules that took a hand-built fake of VS Code, the language client or Cytoscape to test (`lspClient`, `documentLanguage`, `graphPanel`, `serverNotifications`, the activation gate, the graph webview) are now covered by the real-server host labels only, and the remaining suites collapse their per-case copies into tables. The `unit` host label and `npm run test:watch` are gone, `npm test` runs the node tests, and `hosttest.py` defaults to `smoke`. Coverage floors move with the cut: node branches 78 to 76, host lines and statements 80 to 77, host branches 71 to 69. The Stellaris sample workspace drops its textures, GUI files and non-English localisation, which no suite used. (#990)
* Run the extension-host coverage label once, retain the distinct live-settings, multi-root, watched-file and rules-sync suites, and reuse the build output instead of recompiling it in each test step. Skip npm installation in the Python-only coverage-report job. (#509)
* Host coverage now launches in a dedicated POSIX process group and terminates descendants on timeout or interruption, including children whose parent exits on SIGTERM. A SIGTERM or SIGHUP sent to the script itself gets the same cleanup, and a second signal during it no longer stops it before the kill step. (#851)
* `npm run bench:node` measures again: the client hot-path benchmark registered its three benches under Vitest 5 without running them, so it passed in a few hundred milliseconds with no results. Each bench is now run and its result asserted. (#878)
* The node coverage report now includes the webview's `canvas.ts` and `graphLabel.ts`, and its floors sit just under the measured numbers instead of about 15 points below. (#927)
* The Open VSX publish job replaces `HaaLeo/publish-vscode-extension` (stuck on a Node 20 target the runner force-upgrades with a deprecation warning) with `ovsx publish` from the dev dependencies through build.py, so the upload retries like the Marketplace publish does. The App token steps pass `client-id` instead of the deprecated `app-id`, with the App ID secret kept as the fallback. Both registry tokens now reach only their publish step, not the `npm ci` before it. (#812)
* The release PR body lists every pull request merged since the last stable tag, as the Utility Tool's release PR does. Dependabot bumps are left out. (#794)
* The VSIX smoke test now requires a nonempty `cwtools-server.exe` in the `win-x64` directory and a nonempty `cwtools-server` in every other platform directory, as the extension's resolver does. Flat layouts check each executable name present. A directory holding only other files, an empty binary, or the wrong suffix fails the package gate. (#850)
* The VSIX smoke test rejects any file under `bin/server` that is not one of those executables, such as a stray `.pdb` in the flat directory or in a platform directory, even if earlier build checks are bypassed. It reports unexpected files and missing or empty executables in one run. (#852)
* Delete `is_record` from the coverage script. It had no callers. (#910)
* Drop four npm overrides (`minimatch@3`, `minimatch@5`, `brace-expansion@1` and `uuid`) that matched nothing in the lockfile. (#911)
* The build helpers share one `require_executable` for the node and npm lookups, `set_release_version` and `prerelease_notes` have direct tests, and `scripts/pyrightconfig.json` moves to the repo root with `scripts/build` as its extra path. The Python CI job no longer saves an npm cache, which claimed the key the check and build jobs share. (#889)
* Compare release bundle defines with `CWTOOLS_TEST_*` reads in `extension/src`, and exercise the production esbuild arguments in CI. (#889)
* Rename `vitest.config.ts` to `vitest.config.mts` so Vite's native config loader can read it. The node test runs no longer print the config-loader warning. (#921)
* The node unit tests share one `vscode` stub, one logger mock and one per-test reset. The stub now provides `Uri`, `CancellationError`, `ProgressLocation`, `RelativePattern`, `EventEmitter`, `TreeItem` and `workspace.getConfiguration`. Vitest clears mocks before every test and restores real timers after it, and the executable test builds its temp files under `fs.mkdtemp`. (#879)

### 3.4.7

* Strengthen atomic-write, dispatch-routing, and activation regression tests. (#693)

#### Engine

* Scripted-localisation completion inside a defined_text block now offers the name/text fields instead of dumping workspace variables; variables are still offered inside text. (#785)
* Keyed cardinality checks use a map once a block's rule list is wide, instead
  of scanning every rule for every field. (#582)
* Consolidate client capability negotiation and remove redundant UTF-16 test
  wrappers. (#765)

#### Tooling

* guard.py learned --compare [REV] (default: merge-base with main), which builds the CLI from a temporary worktree at that revision and diffs the current validation against it on the same corpus and rules, so input drift cancels out. (#607)
* Add a scheduled, dry-run-by-default retention policy that keeps the newest
  30 automated `v*-pre.*` GitHub releases for roughly a week of rollback and
  cleans up their tags. This tracks the current Publish workflow shape; the
  superseded `v*-nightly.*` shape is left untouched. (#622)
* Fuzz the `.cwb`, `.cwe`, and `.cwv` cache readers in the CI smoke job. (#627)
* The PR build now smoke-tests the packaged VSIX (required files present; test corpora, build output, and source maps absent) and reports every missing expected platform instead of just the first; a lone flat server binary in the single-platform universal layout passes. (#524)

#### Extension

* Add the cwtools.enable setting (default true) so the extension can be switched off per workspace; when disabled, activation starts no server and registers no client or watchers. (#505)
* Keep graph commands gated by the live server capability and remove an unused
  webview export. (#765)

### 3.4.6

#### Tooling

* Update `qs` past the versions affected by the reported denial-of-service
  advisories.
* CI Cargo tools are pinned and each executable is cached by version separately
  from the Cargo registry. (#510)
* Test graph import errors and unavailable exports through the bundled webview.
  (#565)
* VSIX packaging now fails when staged server platforms are not in the release
  target list, keeping the release matrix and `VSIX_TARGETS` in sync. (#584)
* Cover flat and per-platform server staging and package target selection in
  build-tool tests. (#563)
* Reject VSIX files whose archived version differs from the release version
  before publishing to GitHub or the Marketplace. (#550)

#### Extension

* Multi-root activation now selects the first folder containing `descriptor.mod`
  for game detection, relative `rules_folder` resolution, and language-server
  scanning instead of authorizing an unrelated first folder. (#694)
* Malformed or incomplete graph JSON imports and exports before a graph loads
  now report errors instead of silently failing or throwing. (#565)
* Load the generated graph stylesheet for webview tooltips instead of keeping
  a copy of the dependency CSS. (#586)
* Add the live `cwtools.diagnostics.workspaceWide` setting (default `true`) to
  control publishing diagnostics for closed files, and offer **Show Output**
  the first time a scan reaches the closed-file diagnostics budget. (#608)

#### Engine

* Send one client notification when a workspace scan holds back closed-file
  diagnostics at the publication budget, and report held-back counts only when
  the closed-file budget is actually exceeded. (#608)
* Apply parser edits in one pass against the original text, skipping invalid or
  overlapping ranges instead of risking a replacement panic. (#577)
* Alias-branch budget errors inside expanded inline scripts now point to the
  caller and name the script line where validation stopped. (#579)
* Graph construction now bounds dense expansion to 4,000 edges and 64 use sites
  per expanded node, reports resulting omissions in graph details, and indexes
  per-file owner lookup. (#570)
* Graph use-site collection now bounds open-buffer and indexed matches before
  materializing graph results while preserving complete references and rename
  results. (#783)
* Type-keyed fields such as `<resource> = float` now reject unknown keys once
  the type index is complete, so a fake resource in state history is flagged.
  (#766)
* Share one token scanner for rename, references, and highlights while preserving
  case matching and source columns. (#764)
* Share the LSP's retry-until-scan-finishes loop while preserving command
  deadlines and cancellation behavior. (#760)
* Consolidate base-game state locking while preserving reload and localization
  fallback behavior. (#761)
* Share one parser quote-stripping helper across engine crates. (#763)
* Consolidate CLI config-field selection while preserving flag precedence and
  configuration announcements. (#759)
* Remove the deprecated workspace walker while retaining discovery coverage for sorting, ignore globs, symlinks, and file budgets. (#758)
* Delete the unused `RuleSetBuilder` and the orphaned `alias_exact_for` /
  `alias_category` accessors; callers use `alias_exact()` /
  `alias_categories()` directly. (#762)
* Requests now observe preceding document notifications without blocking later
  requests, while cancellation remains prompt. (#775)
* Formatter position lookups now share line-prefix scans, keeping long single-line
  value lists linear in their source length. (#702)

### 3.4.5

#### Extension

* The CWTools log channel is created only for enabled workspaces and now uses
  VS Code log levels. (#507)
* Graph restoration no longer overwrites a newer graph request after a delayed
  response. (#695)

#### Tooling

* Add the `/fix-issue` Claude Code skill (`.claude/skills/fix-issue`): it
  fetches a GitHub issue, gathers the context it touches, plans the fix,
  then implements, verifies, and opens the PR after approval.
* Host tests use the extension-host runner's TDD `suite`/`test` globals
  throughout; importing `describe`/`it` from the top-level mocha package broke
  the smoke suite because those helpers are not bound to the Mocha instance
  @vscode/test-cli runs. (#754)
* Client hot-path benchmarks now use Vitest 5's test-context benchmark API.
  (#737)
* Cargo-deny now allows BSD-3-Clause for the existing zstd dependency graph.
  (#743)
* `validate` now treats equivalent vanilla-cache game aliases as the same game
  while still warning for different and unknown identifiers. (#738)
* Restoring a graph panel now disposes the existing panel and its command
  handlers before wiring the replacement, so window reloads do not leave
  duplicate save commands behind. (#599)
* Marketplace publishing now passes the VSCE token through the child environment
  instead of command arguments. (#513)

#### Engine

* Hover, inlay titles and graph labels keep their localisation text per
  file, so renaming or deleting a key in an open loc file drops the old text
  on that edit instead of at the next full scan, editing one file no longer
  drops another file's (or the base game's) translation of the same key, a
  deleted loc file takes its text with it, and an edited file keeps its place
  among the other files' translations of a shared key, so an inlay or graph
  label does not flip to another file's text while typing. (#476)
* Parser source positions now account for a leading BOM, so line-1 fixes and
  formatting edits preserve the original file text. (#555)
* Vanilla cache instances are now accepted only from files inside the configured
  base-game directory. (#591)
* Bare values now keep their source range tight to the value, so comments and
  blank lines are preserved by formatting. (#546)
* Live vanilla indexing now preserves the real source URI for each base-game
  instance, matching cache-backed sessions. (#580)
* Modifier key validation now lazily lowercases ASCII keys while preserving Unicode matching. (#598)
* Watched-file batches, open-document revalidation and `didClose` now take a
  validation slot per file instead of per batch, so an edit made while a
  large batch runs (a `git checkout` touching many files) no longer waits for
  the whole batch before its diagnostics appear. (#477)

* Find-references and rename on a localisation key no longer read and parse
  the whole localisation tree, then every script file, on the pump task for
  each request (289 MB / 2 944 files per request on Millennium Dawn). The loc
  index now keeps every definition site per key, so references answer the
  definition half from memory, and usages come from a streamed scan on the
  blocking pool that holds only the files in flight. Rename still visits every
  loc file for `$key$` references and unconfigured languages, but streams
  them the same way. Listed definitions follow `localisation.languages`, the
  scope goto and hover already use, also for a file the watcher brings in
  between scans; a key the base game also defines falls back to that
  definition when the mod's file is deleted; and a definition whose file
  changed without a watcher event is found where it is now rather than
  dropped. Removing a file from the index is O(1). (#474)

#### Tooling

* The CLI now distinguishes usage, discovery, and empty-input failures from
  validation findings with their documented exit codes. (#493)
* Package input copying now removes stale files from `dist/extension` without
  deleting generated build artifacts. (#561)
* `fix` now warns when a supplied vanilla cache was built for another game.
  (#499)

#### Engine

* Ctrl+Click on `localization_key` in scripted localisation jumps to the loc
  entry even when the ruleset does not type that folder. HOI4 still points
  `type[scripted_loc]` at Stellaris's `common/scripted_loc`, so those files
  never matched and the key was not a loc ref. (#725)
* CodeLens reference counts for scripted effects (and other type-pattern aliases
  such as scripted triggers) now include `my_se = yes` call sites. Those uses are
  keys, not `field = <type>` values, so the reverse index never saw them and the
  lens stayed at 0. Call sites are cached as non-schema leaf keys and reclassified
  when the instance set changes or after a workspace scan, without walking ASTs
  or reading files on each lens resolve.

#### Extension

* Graph labels now repaint when the VS Code webview theme changes. (#585)

#### Extension

* Changing settings that require startup now prompts to reload the window (#504).

### 3.4.4

#### Tooling

* The release pipeline no longer races itself. Merging a release PR could leave
  a duplicate "Release x.y.z" PR open: the `Release PR` run for the push
  *before* the merge checked out a `main` that still had the Unreleased
  bullets and, by the time it looked for an open PR, the release had merged,
  so it opened a second one (#721 was that duplicate). The push step now
  yields when `main` moved since checkout, and the run with nothing to release
  closes any PR left on the branch. Separately, `Publish` serialized every run
  on one workflow-level group, and GitHub cancels the older pending run in a
  group, so a release queued behind a pre-release build was cancelled by the
  next push to `main` with no fix PR to show for it; only the three publish
  jobs serialize now, each on a group keyed on the channel. `Publish: GitHub`
  skips a release that already exists instead of deleting and recreating it on
  a re-run, and the hand-dispatched `publish-marketplace.yml` is gone — it
  published without `--pre-release`, so a pre-release tag would have gone out
  on the stable channel; dispatch `publish.yml` against the tag instead.

### 3.4.3

#### Tooling

* Publishing works again, and is now one `Publish` workflow instead of three.
  No stable release had ever published: `tag-release.yml` capped the reusable
  `release.yml` at `contents: read` while its publish job asked for
  `contents: write`, and a called workflow may only narrow the caller's token,
  so every run died at startup in under a second. Nothing had reached Open VSX
  either, from either channel — on the pre-release path the Marketplace step ran
  first in the same job and timed out on `/_apis/gallery` uploading all six
  VSIX files in one `vsce publish` call, which aborted the job before the Open
  VSX step. `pre-release.yml`, `release.yml`, and `tag-release.yml` are replaced
  by `publish.yml`: `check` picks the channel once, `verify` fails the run
  before the 45-minute matrix when a release is missing a publish token, and
  the Marketplace, Open VSX, and GitHub Releases each publish as their own job
  from one packaged artifact, so a failure names itself and re-running one job
  re-publishes one target. The Marketplace publish now uploads one VSIX per
  call with `--skip-duplicate` and retries, a release commit no longer also
  publishes a pre-release, the Git tag is created by the GitHub publish job (so
  a failed release is retried by the next push to `main`), and a failed release
  opens a draft `fix/release-v<x.y.z>` pull request naming the jobs that broke.
* Guard setup failures now explain the expected input checkouts and overrides.
  Validation also times out with the retained log tail, and vanilla guard pins are
  checked for clean revisions. (#515)

### 3.4.2

#### Engine

* LSP command progress coverage now waits for the startup scan's progress stream
  to close before issuing a re-index command. (#690)
* Reading an open document's text no longer copies the buffer. The LSP requests
  that fire at cursor-movement and scroll cadence — code actions, inlay hints,
  code lenses, document links, highlights, folding and selection ranges,
  formatting and semantic tokens — each took a full copy of the file every time
  they ran, and the semantic-token full and delta requests took two, so a large
  focus-tree or events file paid a document-sized allocation per request. They
  now share the open buffer. (#473)

#### Tooling

* Regression tests cover failed fix writes without losing source bytes or
  counting failed edits, plus incompatible and malformed error-cache sidecars.
  (#520, #693)
* Host tests require the activation API, CWTools command IDs, expected graph
  nodes and edges after creation and restoration, and nonempty, correct hover
  content within the latency limit. (#693, #717)

### 3.4.1

#### Tooling

* Publishing is now automatic on two channels. Every push to `main` publishes a
  pre-release to the Marketplace, Open VSX, and GitHub Releases, versioned on
  the odd minor above stable with the run number as the patch; releases are cut
  by merging an auto-maintained release PR, which promotes the changelog's
  `### Unreleased` section and moves the manifest, after which the merge is
  tagged and published. The nightly workflow is replaced by the pre-release one.
  (#696)
* Guard baselines now warn when corpus, rules, or vanilla inputs drift from
  their recorded revisions. (#611)
* The release PR is now opened by a GitHub App rather than a personal access
  token, so no individual is its author and its checks still run on the merge
  commit. (#710)

#### Extension

* Graph webviews now block remote images and form submissions without breaking
  graph rendering. (#602)

#### Engine

* The LSP's string table no longer grows with every keystroke. Mid-edit parses —
  both the debounced document validation and the speculative re-parse behind
  hover, goto, completion, semantic tokens and inlay hints — now intern strings
  the table has never seen into a per-document region that is released with the
  document, instead of appending to a table that had no removal at all. Inline
  script `$ARG$` substitutions follow the document's region too. Strings already
  in the base table still resolve to their existing ids, so ids stay comparable
  across documents; `doc_tokens` is now keyed by case-folded content hash rather
  than by interned id, which also fixes a stale diagnostic when a name first seen
  mid-edit was later defined elsewhere. (#475)
* LSP hover localisation text is escaped before entering Markdown, so mod values
  render as literal text. (#592)
* CLI `fix --apply` and `format --apply` now write atomically and fail on
  unreadable files. (#496)
* Show graph now discards superseded requests, so an older response cannot
  replace the graph selected by the user. (#588)

#### Engine

* Type dispatch now honors `starts_with` and `type_key_prefix` for validation
  and navigation. (#581)
* Bare-value lists now stay inline when their rendered width fits, and wrap at
  the configured width otherwise. CLI `--max-line-width` and the
  `cwtools.formatting.maxLineWidth` setting control that width. (#554)
* Cargo dependency advisory checks now deny yanked crates. (#594)
* `documentSymbol` and the other LSP position handlers now resolve a document's
  columns entirely through the one line index the request already builds, and no
  longer rescan the document per node, per cursor lookup, or per workspace file.
  A `document_symbol` criterion bench over a ~1 MB script file covers the
  handler in ASCII and mixed-encoding variants. (#471)
* Request handlers and document notifications now run off tower-lsp's message
  pump, which polls them on the same task that reads stdin and writes stdout. A
  long request no longer stops `didChange`, diagnostic publishes or anything
  else from being handled, and `$/cancelRequest` and
  `window/workDoneProgress/cancel` now reach a scan that is already running
  instead of waiting for it to finish. Notifications keep the order the client
  sent them, on a single worker. (#470)
* Code lens resolution no longer reads referencing files from disk. The
  reference index and the open-document walk now record where a referenced name
  starts, not just the enclosing key, so a lens answers from indexed data
  instead of re-reading every referencing file to recover the value column. The
  open-document walk also runs on a snapshot rather than holding the document
  store, the ruleset and the config for its duration, and no longer allocates a
  string per leaf. (#472)

#### Extension

* VSIX smoke tests now require a universal fallback package and fail when
  packaging produces no VSIX. (#560)
* Start the language server only when an opened workspace folder has a root
  `descriptor.mod`. Unrelated folders and nested test fixtures no longer
  trigger startup. (#655)
* Marketplace publishing now requires the locally installed `vsce` CLI instead
  of allowing `npx` to download it. (#596)

### 3.4.0

#### Extension

* A crashed language server is now restarted through the existing restart
  budget instead of being stopped permanently on the first broken pipe. (#675)
* The workspace-command gating host tests wait for the initial scan instead of
  racing server startup, and report the notification text and the client's
  state when one does fail. (#675)
* The source manifest now tracks the latest release version and tagged builds.
  (#512)
* Graph, workspace fix, and workspace format commands now clear their
  availability when the language server stops and explain how to restart it.
  (#506)
* `cwtools.rules_folder` is now application-scoped, so workspace settings
  cannot redirect the rules folder. (#539)

#### Engine

* Server-to-client requests now outlive the task that issued them, so a
  debounced validation aborted by the next keystroke no longer panics the
  server with `receiver already dropped` when the editor answers. (#675)
* LSP authorization no longer lets a rules directory above a workspace
  authorize files outside that workspace. (#539)
* Platform packaging now rejects a flat server binary when staging a universal
  VSIX. (#549)
* CLI validation now rejects a missing `--vanilla` directory instead of loading
  an empty base-game index. (#490)
* The CLI restores Unix's default SIGPIPE handling, so closed output pipes no
  longer cause a broken-pipe panic. (#498)
* Whole-file formatting now replaces saturated columns through the end of
  long final lines. (#553)
* LSP: removing a multi-root primary promotes and rescans the first
  surviving root; removing the final root still clears workspace state.
  (#661)
* LSP: formatWorkspace to a client that advertises
  `workspace.workspaceEdit.documentChanges` now has integration coverage
  asserting the open file's exact version, `null` for closed files, and no
  legacy `changes` map. (#663)
* Graph webview file navigation is pinned by tests: relative paths are refused,
  outside-root paths wait for confirmation, and 1-based graph positions reveal
  the clamped 0-based range. (#664)
* Host tests now drive the registered workspace command handlers and the
  language client's executeCommand middleware against a fake client, pinning
  the exact requests, capability gates, cancellation, success, and failure
  behavior, and verify formatWorkspace returns through a real
  workspace/applyEdit request. (#665)
* Strict path matching (`path_strict`) now distinguishes the documented
  `dlc/<id>/<pattern>` shape from unrelated relative parents, while absolute
  logical paths keep the suffix fallback. (#666)
* The rules feature test now asserts bounded variable/value field parsing
  through `ast_to_ruleset` with mandatory matches, covering every bounded form
  in `field_parser` (variable/value/scope-marker/int/float) and exact
  `is_int`/`is_32bit`/`min`/`max` values including `-inf`/`inf`, zero,
  negative, and off-by-one neighboring finite bounds. (#667)

#### Coverage

* Rust coverage includes the language server, enforces the 91.5% line floor,
  and removes stale summaries on failed runs. (#662)
* Node and extension-host coverage now enforce per-metric floors to catch
  regressions. (#526)
* Node coverage now reports `documentLanguage.ts`, while extension-host
  coverage drops it to keep the reports disjoint. (#642)

### 3.3.0

#### Extension

* `publish-prebuilt` now refuses to delete an existing GitHub release unless
  the run is a tag push. (#508)
* Remaining GitHub workflows now set `persist-credentials: false` on every
  `actions/checkout`. (#574)
* Release, marketplace, CodeQL, and build-bench checkouts now set
  `persist-credentials: false`. (#574)
* Opening a missing or invalid file from the files tree now shows an error that
  names the path. (#589)
* Release bundles compile the `CWTOOLS_TEST_*` rules-fetch env overrides out of
  the extension, and a git ref that begins with `-` is rejected. (#571)
* Host tests now verify diagnostics reach the editor, including diagnostic codes,
  ranges, and a clean-file case. (#517)
* The weekly rules-pin workflow runs npm and tests with read-only contents
  permissions before a separate write-enabled PR job. (#542)
* Language server restarts now re-read live settings during initialization. (#566)
* The diagnostics signature cache now retains a full 2,000-file workspace publish
  pass, avoiding repeat diagnostics. (#567)
* Development webview bundles now expose a development `process.env.NODE_ENV`.
  (#583)
* Issue templates now request reproduction steps, environment details, rules
  revision, and server logs for extension bugs, while maintenance issues use
  the `Task` type. (#629)
* Game detection no longer exposes an unused vanilla-folder flag. (#631)
* The extension exports `deactivate()`, which stops the language client. VS Code
  awaits that, unlike the disposal of `context.subscriptions`, so the LSP
  shutdown/exit handshake now finishes and the server exits on its own instead
  of being left to die with the extension host. (#502)
* A daily and manually dispatchable nightly workflow publishes smoke-tested
  Linux, macOS, Windows, and universal VSIX prereleases from `main` without
  using Marketplace or Open VSX credentials.
* Show graph reports when the active file has no graph. (#568)
* Graph overlays keep rendering for malformed entity types with empty segments
  or no abbreviation. (#551)
* Release workflow scopes Marketplace PATs to publishing steps instead of the
  whole job. (#543)
* Pins the `cytoscape-elk` Git dependency to a full commit SHA. (#545)
* EU5 workspaces in Europa Universalis V paths now detect as eu5 instead of eu4. (#552)
* The shared Cargo registry cache now restores the newest same-OS cache when
  the current `Cargo.lock` hash misses, avoiding a full dependency download.
  (#511)
* `npm run build -- release` now refuses untracked files and a `HEAD` that is
  not present on `origin/main`, naming the paths or commit before tagging.
  (#514)
* CI now runs the network-free `rules-sync` host label after staging the server;
  the weekly rules-pin gate builds that server and runs the same suite only when
  a pin changes. (#521)
* The workspace manifest CI gate now has focused tests for its checks and
  setup failure paths using test-owned files and mocked tools. (#632)
* VS Code cache keys now use the stable version only when the upstream response
  has a numeric semver; malformed responses use the existing unknown fallback.
  (#601)
* `scripts/guard.py` has end-to-end tests for clean, drift, bless, and setup
  failure paths using a stub validator and test-owned files. (#516)
* Host tests now monitor the running extension's LSP output, reject forbidden
  completions individually, and verify dotted Paradox identifiers use one word
  range. ESLint blocks runtime test imports from the extension entry point. (#518)
* `cwtools.restartServer` now gives the same EPERM/EACCES guidance as
  activation: if a restart fails because antivirus re-quarantined the server
  binary, the error dialog offers Reveal Server Binary and Antivirus Help
  instead of a raw error toast. The dialog is shared code
  (`serverBlockedDialog.ts`) so both failure paths stay in sync. (#455)
* A persistent status bar item shows the language server's state (starting,
  scanning n%, ready, stopped) even when idle. Clicking it offers Restart
  Server and Show Output. `cwtools.restartServer` stops and restarts the
  client, re-running the initial scan; `cwtools.showOutput` reveals the
  CWTools output channel. If the client's error handler gives up restarting
  after repeated crashes, the item says stopped instead of going quiet. (#440)
* Format Document and Format Selection work on Paradox script. Workspace-wide
  format is a palette command gated on the server advertising `formatWorkspace`.
  New `cwtools.formatting` settings cover indent style/size, trailing
  whitespace, and a final newline. The `[paradox]` editor default is 4 spaces
  so it matches the formatter. (#439, #441)
* Node coverage now reports `watchedFiles.ts`, `graphAvailability.ts`, and
  `trustedPaths.ts` next to the vitest suites that own them. The host report
  drops those three so the two numbers stay disjoint. (#446)
* `test:coverage` runs the `host` label instead of `unit`, so it measures
  modules like `graphPanel.ts` that only `extension.test.ts` exercises
  instead of reporting them at a misleadingly low, accidental number.
  `HOST_COVERAGE_DROPS` now matches `vitest.config.ts`'s `coverage.include`
  exactly, so vitest-owned modules (e.g. `commandProgress.ts`) stay out of
  the host report instead of leaking in with a stale, partial figure. (#220)
* `docs/CONTRIBUTING.md`'s coverage paragraph named the wrong label and called
  coverage a non-gate; it now says `test:coverage` runs `host`, and that CI's
  `Host coverage` step has no continue-on-error even though no percentage
  threshold gates a merge. (#448)
* The `pins` job's inline bash for reading and resolving the guard baseline's
  revision pins moved to `scripts/resolve_pins.py`, tested under
  `tests/scripts/`. (#381)
* `test:watch` reruns from compiled client output instead of repository
  bookkeeping, and test hosts disable Electron's crash reporter so interrupted
  sessions leave no detached Crashpad process. (#422)
* `tests/scripts/test_hosttest.py` now guards the real `hosttest.TEST_CLI` path
  when `node_modules/@vscode/test-cli` is installed, skipping cleanly when it
  is not. (#423)
* The host hover test for quoted `value[…]` localisation keys runs again. The
  in-repo engine already resolves those values through their unquoted
  localisation keys. (#219)
* The skipped `pop_faction_flag` completion test runs again. It was diagnosed
  as a per-file value set, but the index is workspace-wide; the real cause was
  requesting completion mid-token, which the subsequence filter narrows down
  to a same-file match. The test now uses an empty-token position and asserts
  a cross-file flag comes back too, backed by a new engine regression test
  that merges flags set in two different files. (#237)
* The Python helpers under `scripts/` get a real toolchain. `pyproject.toml` holds the ruff, black, pylint, mypy and pytest config, `requirements-dev.txt` pins the versions CI and the pre-commit hooks install, and `mypy.ini` is gone. ruff runs a wider rule set, mypy runs strict, and pylint is new and at 10.00. The suites in `tests/scripts/` are pytest-native rather than `unittest.TestCase`, and CI runs them with pytest in a `Python lint & tests` job of its own instead of `unittest discover` inside the Rust lint job. (#387)
* Extension-host tests no longer open a VS Code window on the developer's desktop. Every label runs through `scripts/build/hosttest.py`, which uses `xvfb-run` on Linux and fails with install instructions when it is missing rather than falling back to a visible window. macOS and Windows still run natively and say so. `CWTOOLS_TEST_DISPLAY` selects `xvfb`, `ozone` or `native`, and `npm run test:native` is the explicit visible-window runner. CI drops its own `xvfb-run` prefixes. (#406)
* Coverage comments and job summaries show one suite overview and keep per-file tables in collapsed sections. (#417)
* Build, package, release, coverage, and rules-pin helpers live under `scripts/build/` as Python. Tests moved to `tests/scripts/`. (#386)
* CI publishes extension-host coverage next to rust and node. The host runner forces the instrumented Electron process to exit after mocha and kills a leftover process tree if it hangs under xvfb. (#390)
* PR CI is one workflow. Test, Engine CI, cargo-deny and the diagnostics guards fold into `.github/workflows/ci.yml`, cargo-deny runs in the rust lint job, and the coverage comment reports rust and node together. (#388)
* The vanilla diagnostics guard runs on Windows as well as Linux, catching path and executable-resolution regressions in the cross-platform driver. (#383)
* Extension-host coverage follows the emitted JavaScript paths again after the repository reorganization. The command removes old artifacts first, rejects empty reports, and names its `unit` label and source scope in the rendered summary. (#402)
* CodeLens displays the number of references above type-instance definitions and opens VS Code's reference view. (#308)
* `scripts/guard.py` defaults `CWTOOLS_PROJECTS` to this repo's parent directory instead of `~/Documents/github-projects`, matching where the docs already say the sibling `Millennium-Dawn` and `cwtools-hoi4-config` checkouts live. (#464)

#### Engine

* LSP parse errors, loc diagnostics, and .cwt rule-parse errors now use the same per-file cap as validation errors. (#590)
* LSP color ranges clamp columns beyond the parser limit instead of wrapping.
  (#593)
* CLI integration coverage now exercises `cache-vanilla` writes and
  `validate --vanilla-cache` round trips. (#628)
* CW268 quote fixes skip unrepresentable ranges, and LSP position conversion
  clamps columns to the parser's `u16` limit. (#630)
* The per-reference localisation check now borrows the ruleset's loc-command set
  instead of deep-cloning it for every loc-bearing field, so a full-mod run stops
  paying ~86 allocations and a hash-set build per reference. (#548)
* LSP: document symbols, selection ranges, references, rename, inlay hints,
  document links, code actions, code lens, goto and formatting now resolve
  positions against one line index per request instead of rescanning the file
  for every node. Opening a large file no longer wedges the server: an outline
  over 100k clauses used to be quadratic in the file size. (#541)
* Ruleset duplicate types now use the first definition consistently, duplicate
  enums union their members, and built-in variable lookups avoid lowercasing
  already-lowercase names. (#488)
* Parse caches now preserve existing entries when `settings.sig` cannot be read,
  returning the read error instead of treating it as an invalidation miss. (#495)
* Corrupt parse caches are bounds-checked before their strings are interned. (#491)
* Parse cache loads also reject a clause that references itself or nests deeper
  than the parser goes, so a hand-built `.cwb` can no longer send the recursive
  AST walks into an unwinding-free stack overflow. (#540)
* LSP: closing an ignored file no longer deadlocks the server or leaves stale
  type, localisation, and watched-file indexes behind. (#469)
* Type-instance indexing releases interned node keys before recursive skip-root
  traversal and subtype hooks, avoiding writer-contention deadlocks. (#480)
* Inline script validation now caps per-file expansions to prevent hostile fan-out
  from wedging validation. (#538)
* `validate` and `loc` now fail when an explicit `--ignore-hashes` file cannot
  be read or an `--output-hashes` file cannot be written. (#489)
* LSP workspace-scan pass 2 snapshots the type index with an `Arc` pointer bump
  instead of cloning the full index while holding `info_service` for reading.
  On the current 258k-instance Millennium Dawn corpus, `snapshot_clone` measures
  5.2 ns for the snapshot instead of 84.4 ms for the deep clone. The first index
  write while pass 2 still owns its snapshot pays the copy-on-write cost instead,
  measured at 37.0 ms; later writes use the new unique copy. (#225)
* `discover_vanilla_dir` now maps `eu5` to its Steam install folder, "Europa
  Universalis V", so the editor auto-discovers an installed EU5 base game the
  same way it already does for ck3/vic3/ir. This turns on the vanilla-gated
  checks (CW113, CW222, CW500) for EU5 users with the game installed. (#339)
* Localisation scope validation now checks CK2 and VIC2 loc commands against
  their own hardcoded scope tables (`CK2_SCOPES`/`VIC2_SCOPES`) instead of
  silently falling back to HOI4's empty, config-driven one; only `None` and
  `Custom` still take the lenient HOI4 fallback. (#339)
* Re-blessed the Millennium Dawn guard baseline (`scripts/md-baseline.csv`)
  against the corpus and rules checkouts' current revisions: Millennium-Dawn
  @ e28bb72afe (was 44940966fe), cwtools-hoi4-config/Config @ 3a0a4e9 (was
  46d5886). The pinned baseline was stale; diagnostics moved 9208 -> 9760
  (-1651/+2203 rows), mostly CW272 (-1011/+1438) and CW100 (-559/+550) row
  churn from upstream mod content shifting, plus smaller moves in CW121,
  CW225, CW235, CW240, CW242, CW246, CW251, CW261, CW262, CW263, CW266,
  CW268, and CW275. The vanilla guard baseline is untouched. (#460)
* The hardcoded per-game scope tables and link loaders are gone. Every game's
  scopes and links come only from its config's `scopes.cwt`/`links.cwt`
  (`ScopeRegistry::from_config`), the way HOI4 already worked; a game with no
  config gets an empty registry and lenient scope checks. The scope-restriction
  checks (CW104/105/106, CW243-245, CW247, CW248) skip outright when no scopes
  are loaded, so a config without `scopes.cwt` no longer trips false positives
  where the hardcoded fallback used to resolve, and a `links.cwt` with no
  `scopes.cwt` warns that its links are dropped. The config-over-
  hardcoded backfill merge is deleted with the tables, and the vanilla guard
  fixture now declares a minimal `scopes`/`links` block so the guard builds its
  registry from config (none of that tier's codes resolve scopes, so this
  covers construction only). Scope-engine tests and benches run on small config
  fixtures instead of the deleted tables. (#373)
* LSP: the editor now expands `inline_script` call sites against the mod's
  `common/inline_scripts` bodies, matching `cwtools validate`. A call site's
  substituted body is validated against the caller's rules and scope, and a
  call to a script that can't be pulled in reports CW274. The registry is
  built during the workspace scan and kept current per file on an edit or a
  watched-file event, which also revalidates open files that call the changed
  script. (#259)
* The CLI driver now merges mod-file complex-enum members into the index, the
  same way it already does for value-set members and the vanilla cache does
  for both. Completion-only: batch diagnostics don't read `complex_enum_values`
  yet, so this closes an asymmetry between the driver and `collect.rs`'s index
  builder rather than changing any output. (#454)
* LSP: a test now covers the sampler guard that stops a late or refused
  progress tick from opening the scan's `workDoneProgress` stream on its own.
  (#433)
* LSP: the bar-stays-closed scan test could not actually fail — its fixture
  finished before any phase sampler's first tick, so the guard it names could
  be deleted without turning it red. It now holds the startup scan inside
  Parse (a new `CWTOOLS_PARSE_HOLD_MS`/`CWTOOLS_PARSE_HOLD_FILE` test hook,
  since Discover has no per-item counter to sample) while `cacheVanilla`
  closes the shared bar out from under it, so a stray sampler tick reopening
  a bar someone else already closed is something the test can catch, not just
  hope doesn't happen. (#434)
* The parser reprints script from the AST (indent, trailing whitespace, final
  newline). Parse errors yield no edits. `textDocument/formatting` and
  `textDocument/rangeFormatting` are advertised, `formatWorkspace` applies one
  workspace edit, and `cwtools format` dry-runs with exit 1 when files would
  change. (#439, #441)
* LSP: the startup scan's progress bar moves inside a phase instead of only at
  the six phase boundaries, so a long validation pass no longer sits on
  "Validating workspace… 70%" and reads as a hang. Every visible scan gets a
  phase sampler now, not just one a client drove with a `workDoneToken`, and
  each phase logs how long it took. A phase running past 30 seconds says so in
  the output channel, with its file count, so a slow scan is distinguishable
  from a wedged one. (#221)
* LSP progress integration tests now assert that both cancel paths close their
  client-owned `workDoneToken`, so a cancelled command cannot strand its bar.
  (#437)
* The startup-scan progress tests no longer hardcode the i18n phase labels or
  a copy of `Phase::span()`'s boundary percentages. One derives its expected
  labels from the count of distinct `Scan phase finished:` log lines, and the
  other reads each phase's opening percentage back from the `loadingBar`
  stream, so rewording a `progress.*` string or re-weighting `Phase::span()`
  no longer breaks or silently weakens either test. (#436)
* LSP workspace-scan tests now prove pass 2 leaves concurrent info-service
  and localisation-index writers unblocked while it validates against
  snapshots. (#235)
* LSP: a quiet scan carrying a command `workDoneToken` now reports its phases
  against that token again. `quiet` means "do not touch the server's own
  `loadingBar`/`$/progress` indicator", not "say nothing" — a client that
  explicitly asked for progress on a quiet call was getting none. (#435)
* Workspace discovery now supplies scripts, localisation, resources, and file
  indexes through one driver API. CLI and LSP localisation scans, signatures,
  references, and create-key actions share root-relative ignores, limits,
  symlink handling, and failure reporting. Vanilla scans keep workspace ignores
  out. (#250)
* Multi-mod discovery now honors `ignoreDirectories` (`exclude_dir_patterns`) during the walk, so single- and multi-mod workspaces agree on directory ignore semantics. (#412)
* Driver discovery smoke tests now pin unsorted multi-mod Session/direct parity, empty `include_dirs`, and global lexical order across folders. (#234)
* LSP: workspace diagnostic publishing injects its 1ms batch throttle, while normal tests skip the elapsed wait and a deterministic scan test covers the publish boundary. (#228)
* LSP: `validateWorkspace` now has a contention test that it gives up with `{ "busy": true }` when another scan holds the guard past the retry deadline. (#223)
* Localisation key changes now revalidate only other open localisation files whose cached `$ref$` set mentions a changed key. Parsed buffers are reused, while stale, missing, and fatally malformed buffers fall back to full revalidation. (#396)
* LSP: deleting a watched localisation file now revalidates affected open
  localisation and game files, so stale CW225/CW100 diagnostics return
  immediately. (#398)
* LSP: localisation cross-file revalidation now respects ignored files and
  inline `cwtools-ignore` directives. (#395)
* LSP integration tests now stop their server processes cleanly, so coverage
  includes the real server paths and the Rust coverage gate reflects the suite.
  (#404)

### 3.2.1

#### Engine

* LSP: added unit and end-to-end coverage for missing workspace roots, asserting discovery failures are logged via `window/logMessage` at ERROR level. (#231)
* Saving immediately after an edit no longer starts a second validation while that buffer's debounced validation is still pending. The `$ref$` cache keeps its 240k modifier/type names separate from live localisation keys, so adding a key rebuilds only the small overlay and leaves unrelated completion caches alone. On the committed Millennium Dawn-scale fixture, the full name build takes 76.5 ms; rebuilding a 4k-key overlay takes 0.24 ms instead of 25.7 ms to clone and merge an already-built base. A newly added self-referencing loc key also reports CW259 immediately rather than being mistaken for a modifier/type reference.

### 3.2.0

This is the first release with the engine in-repo under `engine/`. The extension and engine now share one version number; there is no separate submodule pin to report.

#### Extension

* `.pre-commit-config.yaml` is back at the repo root and now both gates and fixes. The fixers (`cargo fmt`, `ruff check --fix`, `black`, `eslint --fix`) rewrite staged files so the commit is always clean; the gates (`cargo clippy -D warnings`, `mypy`) still fail on anything they can't fix, and `cargo test` / `pytest` gate every push. Every hook matches only the files it owns, so a docs-only change runs nothing. The repo was brought to clean: the `subprocess.run` calls in `scripts/` got explicit `check=False` (PLW1510), the seven `scripts/*.py` that carry a shebang are now executable (EXE001, git mode 100755), and `scripts/guard.py` was re-formatted by black. (#382)

* Repo helper scripts live under `scripts/` as Python, so the same commands run on Linux and Windows. `python3 scripts/guard.py corpus|md|vanilla` replaces the three `*-guard.sh` wrappers; coverage, workspace-manifest, syntax-sync, vsix-smoke and binary-staging moved there too.

* The merged repository is organized by product. `extension/` owns the TypeScript host, webview, tests and checked-in VSIX inputs; `engine/` owns the Rust workspace; and product documentation is under `docs/`. Builds assemble a disposable extension under `dist/extension/` and put packaged VSIX files under `artifacts/vsix/`, so packaging no longer writes generated files or release versions into the checked-in manifest. `./build.sh quick` still builds both halves, and `CWTOOLS_RUST_WORKSPACE` can still point it at another engine checkout. The old [MillenniumDawn/cwtools](https://github.com/MillenniumDawn/cwtools) repository remains the engine history archive.

* The hoi4 rules fixture repo carries only what a bare repo needs to serve a fetch. #211 checked it in the way `git init --bare` leaves it, so the 13 `hooks/*.sample` files, `description` and `info/exclude` came along: roughly 900 lines of stock text that nothing in the suite reads and that git never runs for a local-path clone. `HEAD`, `config`, `objects/` and `refs/` are what the `rules-sync` label actually fetches from, and that is all that is left. (#214)
* Three changes toward #216, the `test:host` run that stops with no mocha summary, the extension host reporting `exited with code: 0` and the runner `Exit code: 1`. The graph tests no longer close a webview that is still starting up: every test in the two graph suites created a panel and disposed it again from a synchronous teardown, so a webview whose `ready` message was still in flight got torn down mid-handshake, about ten times a run, and teardown now waits up to two seconds for the panel to leave the `New` state first. The host label also loads a root-hook-only spec that records the in-flight test and prints it from `process.on("exit")`, so a run that dies without a summary says where it was instead of just stopping (verified against a spec that calls `process.exit` mid-test). And every label launches with `--disable-gpu`, which puts a developer machine with a working GPU on the software rendering CI has had all along (#210's logs show `Failed to send GpuControl.CreateCommandBuffer` under xvfb) and takes a GPU-process crash off the list of suspects. None of this is a fix, and #216 stays open. The abort came back twice while this was being written, both times with all three changes in place: once between the last FileExplorer test and the first hover suite, and once on the `live` label after the third of its four tests. The second one settles the question, since the live-settings suite never opens a webview at all, so the graph handshake cannot be what breaks the run; the teardown wait was still worth doing, it is just not the cause. That is also why the diagnostic spec is first in every label's file list rather than only in `host`: the abort is not host-specific and the run it happened on had nothing loaded to record it. (#216)

* The older `GraphPanel Tests` suite runs its setup and teardown as mocha hooks. It called hand-rolled `before()` and `after()` helpers inline from each `it()` body, so a test that failed before reaching its last line never ran the teardown and left a live panel and a temp directory behind for whatever ran next, which is a poor neighbour for a suite already being investigated for cross-test interference. They are `setup`/`teardown` now and run either way, and the two tests that were `async` only to await those helpers are plain functions again.

* The cytoscape render check no longer accepts a reply meant for an earlier check. `checkCytoscapeRendered` kept a single unlabelled pending promise, so once #212 gave it a one-second answer for a webview that never replies, a reply that arrived after that deadline resolved whichever check happened to be in flight by then. The poll loop asks every 25 ms, so overlap is the normal case, not the odd one, and the answer it read could describe the graph as it was a second earlier. The check now carries an id the webview echoes back, and a reply whose id does not match the pending check is dropped. Its timer is cleared once a reply lands, rather than left to fire into a settled promise a second later.

* That check also has tests now. It was the fix for a flake (#210) and shipped without any, and the host suite cannot supply them: a real webview replies, so the host only ever walks the happy path. Four node tests drive the panel against a fake webview with fake timers and pin the reply, the one-second answer when none comes, the fresh post per call the poll loop depends on, and the late reply being ignored. Each was confirmed to fail against the behaviour it describes (widening the time bound fails two of them; accepting any reply id fails the fourth).

* The hover and completion suites hook the LSP error monitor after activation instead of before it. The monitor wraps `defaultClient`'s output channel, and `defaultClient` only exists once activation has built the client, so calling it first meant the first test of a run was never monitored (later tests re-tried the hook and got it). It caught nothing in practice, because the host label runs those suites after others have already activated the extension, but it made the guard depend on file ordering for no reason.

* The skipped hover assertion for MillenniumDawn/cwtools#317 says why it is still skipped rather than that it is broken. The `value[…]` localisation preview is fixed upstream in 786a11bb and passes against a server built from it, but the pinned engine (d38febcd) predates that commit and the pin is what CI builds, so the test comes back when the pin moves. The completion skip for MillenniumDawn/cwtools#318 is unchanged; that one is still open upstream.

* The extension ships in Arabic, French, German, Italian, Spanish, Simplified Chinese and Traditional Chinese, alongside the English it has always had. Two string sets were involved and only one of them existed. The manifest side already went through `package.nls.json`, but the only translation was `package.nls.zh.json`, and several of its entries were written against wording the English file has since outgrown (the localisation-languages, error-code, ignore-files and nine game-path descriptions all say more than they did); it is refreshed and renamed to `package.nls.zh-cn.json`, since with `zh-tw` now present as well a bare `zh` would have served Simplified to Traditional readers via VS Code's region-stripping fallback. The runtime side had no translation route at all: 41 strings the extension shows itself — every warning and error toast, the graph-depth prompt, the progress-notification titles, the antivirus and trusted-path dialogs and their buttons — were inline literals. They now go through `vscode.l10n.t()` against `l10n/bundle.l10n.<locale>.json`, which the manifest points at with a new `l10n` field. The bundled server reads the same display language out of the `initialize` handshake and translates its diagnostics, progress, code-action titles and hover labels to match (MillenniumDawn/cwtools#118), so a translated window is translated end to end rather than half-and-half. Paradox script keywords and setting ids stay untranslated everywhere: `FROM`/`ROOT`/`PREV`, `cwtools.profiling`, `glob`, the `CWxxx` codes. (#118, #119, #120, #121, #122, #123, #124, #125)

* The nls guard covers all of it and finds new files by itself. It reads the locale list off disk instead of a hard-coded array, so a `package.nls.<locale>.json` is checked the moment it lands; it fails a manifest locale that has no runtime bundle, a bundle key no `l10n.t()` call passes, and a translation that drops or adds a `{0}` placeholder — which is silent at runtime and eats the value the message was naming. The two `inlayHints` keys the pseudo-locale file was missing are filled in.

* Arabic is included with the caveat that VS Code ships no Arabic language pack, so it is reachable only by setting `"locale": "ar"` in `argv.json`, and the surrounding editor chrome stays English. The translations themselves are a first pass rather than reviewed by native speakers; corrections are welcome on the per-language issues.

* The `host` label (hover and completion, on top of the existing smoke suite) now gates `pr.yml`'s `build` job. It turns out the sample workspace has detected as `stellaris` since #185 added `common/species_classes` as an (unrelated, incidental) content marker; the header comment in `.vscode-test.mjs` claiming otherwise was stale, and nothing needed to change in the fixture. The two assertions that are red against genuine engine gaps (a `value[…]` string hover, and the per-file `pop_faction_flag` value set) are now `test.skip` instead of failing, tracked at MillenniumDawn/cwtools#317 and #318 as before. (#139)
* The smoke suite's cytoscape render check no longer hangs when the graph webview is slow to start. `checkCytoscapeRendered` posts a message to the webview and resolved only on the reply, but a webview that hasn't attached its listener yet drops the message, so the reply never came and the probe promise never settled; `waitUntil` awaits the probe before it can enforce its own deadline, so the whole test sat until mocha's 30s timeout. On loaded CI runners the webview lost that startup race roughly half the time (three of five `pr.yml` runs on 2026-08-18). The check now answers not-rendered after a second with no reply, so the poll loop re-posts until the webview is up and the test budget is enforced by `waitUntil` again. (#210)
* Added a `rules-sync` host suite that exercises the real activation-triggered rules sync, which the existing suites never touch: the shared sample workspace detects as the generic `paradox` language on purpose, which has no rules repo, so `resolveRulesCache`/`fetchRulesInBackground` returned before running any sync logic. A new `client/test/sample-hoi4` fixture detects as hoi4 instead, and `games.ts` and `rulesManifest.ts` now read `CWTOOLS_TEST_HOI4_REPO`/`CWTOOLS_TEST_HOI4_REF`/`CWTOOLS_TEST_RULES_MANIFEST_URL` (unset in every real install) to point that sync at a checked-in bare repo under `client/test/fixtures/hoi4-rules.git` instead of the network, so it clones a real, known commit with zero network access and asserts the pin lands correctly and the shallow fetch left the previous commit unreachable. It still needs a real `cwtools-server` binary, since `activate()` returns before the rules sync runs when the binary is missing, so it is wired up as its own `rules-sync` label and `npm run test:rules-sync`, not folded into `test:smoke`. (#171)
* The `workspaceContains` activation events still hard-coded the narrow directory list #203 removed from the file watchers, so a mod laid out outside `events/common/decisions/...` and without a `descriptor.mod` never activated the extension. They're now keyed on extension like the watchers: any `txt`, `gui`, `gfx`, `sfx`, `asset`, or `map` file anywhere in the workspace, and `yml`, `yaml`, or `csv` under a localisation directory. (#204)
* `mapIgnoreOptions` no longer rewrites `cwtools.errors.ignorefiles` entries into `**/<name>` globs before sending them to the server. That rewrite existed because the server only matched a slashless pattern against a path's last segment; the v2.6.1 engine pin now matches such a pattern at any depth on its own (MillenniumDawn/cwtools#244), so the client-side prefixing was redundant and is dropped. User-facing behaviour is unchanged with that engine. (#196)

#### Engine

* Saving immediately after an edit no longer starts a second validation while that buffer's debounced validation is still pending. The `$ref$` cache keeps its 240k modifier/type names separate from live localisation keys, so adding a key rebuilds only the small overlay and leaves unrelated completion caches alone. On the committed Millennium Dawn-scale fixture, the full name build takes 76.5 ms; rebuilding a 4k-key overlay takes 0.24 ms instead of 25.7 ms to clone and merge an already-built base. A newly added self-referencing loc key also reports CW259 immediately rather than being mistaken for a modifier/type reference.

* The Millennium Dawn guard baseline drops 614 CW266 rows on scripted-GUI `[!callback]` localisation (`!foo_click`, `!foo_click_enabled`). The engine already resolved those against scripted-GUI effects/triggers (MillenniumDawn/cwtools#350); the baseline had not been re-blessed. Five other CW266 rows remain.

* LSP: opt-in workspace-wide diagnostics control. A new `workspaceWideDiagnostics` setting (default `true`) decides whether the scan publishes diagnostics for closed files; set it to `false` to keep the Problems panel scoped to open documents only. A new `validateWorkspace` execute command runs a full scan and returns a JSON summary (`totalFiles`, `filesWithErrors`, `totalErrors`, `totalWarnings`, `totalInfos`, `totalHints`) regardless of the setting, so "is my mod clean?" has a direct answer. The scan also caps closed-file `publishDiagnostics` traffic at 2,000 files per pass and yields every 50 publishes so a 10k-file mod cannot flood the client. (MillenniumDawn/cwtools#106)

* The server speaks Arabic, French, German, Italian, Spanish, Simplified Chinese and Traditional Chinese. It reads the display language from the `locale` the client sends in `initialize` (`initializationOptions.locale` also works for a client that sends neither), and answers in it: the 64 diagnostic messages that carry English text of their own, the scan progress and status-bar phases, the `reloadrulesconfig` / `clearAllCaches` / `reindexWorkspace` result toasts, the ten code-action titles, and the hover's `Scope` / `Resolves to` / `Required scopes` / `Localisation` / `Description` labels. A code or key a language has not translated falls back to English rather than showing a placeholder, and nothing sets a locale in the CLI, so batch runs, SARIF and the corpus baselines stay English. Paradox script keywords are left alone throughout: `NOT`/`NOR`/`AND`, `ROOT`/`PREV`/`FROM`, `set_name`, `l_language.yml`, `mean_time_to_happen` and the `CWxxx` codes all read the same in every language. (#118)

* LSP: workspace scan pass 2 no longer holds the index locks across the whole validation. It snapshots the type and loc indexes under brief read guards and validates in 256-file chunks with yields, so a keystroke that needs `info_service.write()` no longer blocks for the full scan. (MillenniumDawn/cwtools#288)

* `cwtools validate` no longer changes its diagnostics when the same mod sits on a different filesystem. Loc discovery and `.cwt` loading sort each directory, and a loc key's command-validation representative is the English entry when English exists, even if that string has no `[command]`s. A Brazilian `[Grécia]` (or any other language's commands) can no longer turn a valid `desc = EUevent.5.d` into CW267. (MillenniumDawn/cwtools#313)

* LSP: the server no longer goes silent a moment after startup. Asking for semantic tokens twice on an unedited document hit a cache fast path that re-locked a mutex it was already holding, and the thread it wedged is the one carrying stdin, dispatch and stdout together, so the whole server stopped: no further log lines, no diagnostics, no answer to any request. The last line in the output channel was whichever one the workspace scan happened to have reached, usually `Parse cache: hit (settings match)`, which made it look like an indexing failure rather than a stall in front of it. The same shape is fixed in the delta request and in the rename handler. Introduced in 2.6.0; 2.5.0 was unaffected. (MillenniumDawn/cwtools#334)

* LSP: the watched-file drain now applies the same ignore predicate as the workspace scan. Files under a directory matched by `cwtools.ignore.directories` (and the engine's directory exclusions) are skipped before they are read or validated, so an ignored directory can no longer produce diagnostics through a watcher event. (MillenniumDawn/cwtools#314)

* A localisation string that calls a scripted localisation is no longer reported as calling something that does not exist. `[ROOT.Western_Autocracy_L]` gave CW226 and `[Western_Autocracy_L]` gave CW266, on every use, in every HOI4 mod. The engine looked scripted localisations up through the ruleset's `scripted_loc` type, which the HOI4 config declares at Stellaris's `common/scripted_loc`; nothing under HOI4's `common/scripted_localisation` ever matched, so the set was always empty and an empty set read as "flag everything". Names now come from the folder itself, base game included, and a bare `[SomeName]` bracket is judged against them the same way a dotted chain is. A misspelt name still reports. (MillenniumDawn/cwtools#348)

* **Behavioral:** HOI4 `[!name]` localisation calls now resolve `name` against the direct callback keys under scripted GUIs' `effects` and `triggers` containers. Known callbacks no longer report CW226 or CW266, while an unknown callback reports the new Rust-only CW283 once callback data is available. Workspace and base-game callbacks are indexed separately from scripted localisations, and the vanilla cache format moves to version 13 to carry the base-game names. Existing `.cwv` files rebuild once. (MillenniumDawn/cwtools#350)

* **Behavioral:** a loc-typed field is judged against the English string when English exists. The MD guard baseline drops two CW267 rows on `events/EU_events.txt` (`EUevent.5.d` / `EUevent.7.d`) and one CW266 on `events/Iran.txt` (`axis_of_resistance_events.2.t`), all of which were other languages' `[command]`s winning the representative.

* **Behavioral:** with no scripted-localisation data at hand, an unknown command tail is no longer called a typo. Nothing can tell a `defined_text` from a misspelling without the names, so CW226 and CW266 stay quiet there, the way a `?`-marked variable read already does without a variable index. Two passes see that: the editor before its first workspace scan finishes, and `cwtools loc`, which reads the `.yml` files and the ruleset and walks no game files at all. `loc --game --rules` still reports CW260 for a scope link used from a scope that does not accept it.

* **Behavioral:** the vanilla cache format (`CACHE_VERSION`) moves to 12 and carries the base game's scripted-localisation names. An existing `.cwv` is a clean miss and the install is re-indexed once.

* **Behavioral:** the parse cache fingerprint (`CACHE_VERSION`) moves to 8 and now includes the display locale. The `.cwe` sidecar stores each file's diagnostics as finished text, so a cache written in one language would otherwise be replayed verbatim in another. Existing caches are a clean miss on first run after upgrading, and changing the editor's display language costs one cold re-index.

* The diagnostic catalog is enumerated once, as `cwtools_error_codes::CATALOG`, instead of being hand-mirrored in the CLI. `cwtools-rs/crates/cli/src/codes.rs` reads it, and the test that diffed the mirror against the consts moved to `error_codes` beside both.

* `cargo bench -p cwtools_driver --bench snapshot_clone` times the workspace-scan pass 2 index snapshot, the clone that is the whole `info_service` lock hold, and splits it between the type maps and the two dynamic-value indexes. On Millennium Dawn's 249k instances the clone is 41ms, of which the dynamic-value indexes are about 7%, so the maps are what a future change has to move. Runs against a synthetic index when no corpus checkout is present. (MillenniumDawn/cwtools#332)

* Workspace scan pass 2's chunked walk is now a helper with the chunk size as a parameter, so tests can assert the chunked and unchunked results are the same sequence. They run the boundary sizes (0, 1, 255, 256, 257, 300, 512), every chunk size from 1 up to one big enough to swallow the input, and pin that a cancelled walk returns nothing rather than the chunks it had finished. A companion test pins that `instances_in_file` read off a `TypeIndex` clone still answers from the snapshot after the live index compacts its slots. (MillenniumDawn/cwtools#328)

### 3.1.1

* The engine pin moves to v2.6.1, which fixes a Windows-only false positive that made 3.1.0 close to unusable there. Every server-side index is keyed on the raw URI string, and nothing canonicalised those keys, so a file reaching the server under two spellings was indexed twice. On Windows that is every open file: VS Code percent-encodes the drive colon (`file:///d%3A/mod/x.txt`) while the workspace scan builds its keys with `Url::from_file_path` (`file:///d:/mod/x.txt`), so the scan's "skip documents the editor already has open" string compare never matched and each open document was indexed a second time from disk. It stayed invisible until 2.6.0 changed CW261 to ask the type index how many times the *project* defines an id, at which point every `## unique` definition in every opened file reported as defined twice — and because the span is the whole definition block, a focus-tree file squiggled end to end. Incoming document URIs and the workspace folder URIs are now folded onto one spelling at the same boundary. (MillenniumDawn/cwtools#319)

### 3.1.0

* The engine pin moves back to `3309db2`. Dependabot PR #197 bumped it from `3309db2` to `29b9a1c`, which is an *ancestor*, so it reverted both `dcea7893` (apply LSP settings without restart) and `3309db2` (incremental semantic tokens) while two entries in this file said they had shipped. The `automerge-engine.yml` guard added in #179 refuses exactly this move, so #197 did not come through auto-merge; the fast-forward check is worth extending to whatever path did merge it. This went unnoticed because the one suite that covers live settings was never running in CI, which the entry below fixes.

* The engine pin moves the rest of the way to the tagged v2.6.0, which `release.yml` requires exactly (`git describe --tags --exact-match`). Past `3309db2`, that release adds LSP validation of `inline_script` bodies at their call site instead of only from the CLI (MillenniumDawn/cwtools#259), populates the file index so CW113 (missing `filepath`) actually fires in the editor (MillenniumDawn/cwtools#311), widens rule-aware scope inlay hints and the `cwtools-ignore` workspace action (MillenniumDawn/cwtools#275, MillenniumDawn/cwtools#282), and hardens `FilepathField` probes to stay inside the search roots alongside a Windows drive-letter parsing fix (MillenniumDawn/cwtools#233, MillenniumDawn/cwtools#307).

* Activation no longer parks forever when the server binary is missing, which is what had been hanging `pr.yml`'s check job for its full 20 minutes on every run since 2026-08-12. The "no language server binary found" path did `await window.showErrorMessage(...)`, and an error notification stays up until somebody dismisses it, so in a headless extension host that await never resolves. VS Code waits for the extension under development to finish activating before it hands control to the test runner, so mocha printed nothing at all and the job ran to the timeout. The check job builds no server (it doesn't check out the submodule), so it took that path every time. The notification is now fired and forgotten, as the same file already does for the `client.start()` failure, and the "you opened a file directly" warning gets the same treatment. Reproduced by forcing `serverExe` to resolve to nothing: before, no mocha output and a hang; after, 17 passing in 86 ms. The two host test steps in `pr.yml` also carry a `timeout-minutes` now, so the next hang fails in minutes rather than eating the job budget. (#205)

* The live-settings suite has never run in CI. `.vscode-test.mjs` gave it a second config labelled `smoke`, but `@vscode/test-cli` resolves `--label` with `config.tests.find()`, so only the first `smoke` entry ever ran and the sample-live workspace was silently dropped. Labels are unique now, and `test:smoke` passes both `--label smoke` and `--label live`. That put four previously unrun tests into the gate, two of which were failing: the fixture's localisation files had the language header and the entry on one line and carried no BOM, so nothing was indexed and every hover came back without localisation text. Both files now match the layout the main sample uses.

* The host suites poll instead of sleeping. `retryAsync` multiplied a retry count by a coarse delay, which tied poll granularity to the time budget: a check that would pass 20 ms later still paid the full 500 ms, and raising the budget for a loaded runner slowed the fast path too. It is replaced by `waitUntil`, which polls every 25 ms against a deadline, and the fixed `wait(1000)` before the cytoscape render check is gone. `waitForLSP` and `waitForLanguageServer` are deadline-based for the same reason. The full `host` label drops from 8.9 s to 5.7 s wall (4 s to 2 s of mocha), `smoke` from 3 s to 0.8 s, and the live-settings suite from 15 s to 1 s. The tight budgets those tests used to run under (three tries at 500 ms) are now 10 s, so they are less likely to fail on a busy runner rather than more.

* The hover and completion suites assert what the Rust engine actually returns. Their expectations were written against the old F# hover format and never updated, so they required a scope table reading `Any` / `Country` / `ROOT` / `THIS` while the engine renders `**Scope**: country` and `**Root**: country`. The descriptions and scopes were all being served correctly; only the assertions were stale. Both hover tests now pin the trigger name, its rule description, and the scope lines, including the ROOT/PREV pair that survives a scope change. Three completion tests that could not fail were removed or replaced: two restated the "we got items, none of them Text kind" precondition their own helper already asserts, and a third allowed 5 seconds for a request that takes single-digit milliseconds. In their place the trigger and effect contexts are asserted as a pair, each naming what it must offer and what it must not offer from the other context, which is a check that scope awareness can actually fail. Two host tests remain red against genuine engine gaps, now tracked: a `value[…]` string hover reports the enclosing trigger instead of previewing the localisation it resolves to (MillenniumDawn/cwtools#317), and the `pop_faction_flag` value set is built per file, so a flag set in `common/button_effects` is not offered in `common/pop_faction_types` (MillenniumDawn/cwtools#318).

* The four graph editor/title commands (**Show graph**, **Save graph as image**, **Set graph depth**, **Save graph as json**) now carry a codicon instead of showing their full title text in the tab bar. (#144)
* `client/webview/graph.ts` now shows up in a coverage report. The host run excludes `client/webview/**` and the vitest `include` list never listed it, so the 642-line module counted in neither report, even after #135 added node tests that drive `setupTooltips` and the graph build. It is now a vitest-owned module, which grows that report's denominator and drops the node totals once, from 80.5% to 73.6% lines; graph.ts itself lands at 59.5% lines and 45.3% branches. The host run still excludes the webview, so the two reports stay disjoint. (#190)
* `publish-marketplace.yml`'s manual republish uploaded only the universal vsix. Both the publish and dry-run steps picked the release's vsix with `find | sort | head -n 1`, so the per-platform packages were downloaded and then silently dropped. Both steps now collect every downloaded vsix into one list and pass the whole set to a single `vsce publish --packagePath` (and `ls-publish` for the dry run), matching how `build.ts`'s `publish-prebuilt` already treats a release's vsixes as one set. (#131)
* `check` and `build` in `pr.yml` no longer re-download a full VS Code build on every run. `.vscode-test/` is cached via `actions/cache`, keyed on the OS plus the stable version resolved from the same update API `vscode-test` uses for the `vscode: "stable"` pin in `.vscode-test.mjs`, so a new cache entry is written only when stable moves. Restore-keys seed the newest prior cache if the resolve fails, and `vscode-test` tops it up. (#137)
* A pin bump that replaces an already-cached rules checkout is no longer silent. `syncPinnedRules` now logs the commit being replaced alongside the one replacing it, and shows an information message on that path, distinct from the (still silent) first-time download. The already-current path is untouched. (#168)
* Locations the server reports are now checked before anything opens them. Clicking a node in the graph or a file in the CWTools files tree passed the path straight to `showTextDocument`, so nothing but the engine's own discipline kept an arbitrary local path off the screen, and on Windows a UNC path would have started an SMB auth handshake with whatever host it named. Both handlers now require an absolute `file:` path, and open it directly only when it sits under a known root: a workspace folder, the extension's cache directory, the rules folder in use, or the configured base-game install. Anything else gets a modal naming the path and opens only if you confirm. Containment is lexical, so `..` can't climb out and a sibling that merely shares a root's name prefix doesn't match. (#134)

* Opening a large graph no longer builds every node's tooltip up front. `setupTooltips` created the header twice and the full details table for each node at setup time, so a graph with thousands of nodes made tens of thousands of detached DOM elements before the layout even ran, for tooltips most of which are never seen. The tooltip DOM is now built inside tippy's `content` closures and memoized there, matching the existing `popperRef` deferral: the header is built on first hover, and the details table only on a hover held past the expand timeout. The dummy tippy anchor moved into the same lazy path. While in there, the edge dedup in `go()` dropped its per-edge `JSON.stringify` key for a NUL-delimited template literal and now builds the deduped list in one pass, instead of materializing an intermediate array of every reference first. (#135)

* The settings schema now declares string `items` for the three array settings (`cwtools.errors.ignore`, `cwtools.errors.ignorefiles`, `cwtools.ignore_patterns`), so the Settings editor renders them as string lists instead of free-form entries. Descriptions that embed error codes, globs, or a reload caveat moved from `description` to `markdownDescription`, with the tokens in code spans and the reload instruction bolded. `cwtools.graph.zoomSensitivity` is now `window` scoped; it was the only `resource`-scoped setting despite being a window-level UI preference. (#143)

* `npm run build -- release` cuts a real release again. It pushed a bare `2.5.0` tag, because the CHANGELOG heading regex captures the version without the `v` and nothing put it back, so `release.yml` (which triggers on `v*`) never fired. The command then packaged and published from the dev machine instead: with no per-platform binaries staged locally, that is a single vsix carrying only the release machine's own server binary, published to the Marketplace with no matrix build and no smoke test. `release` now checks the CHANGELOG section exists, refuses a dirty tree or a tag that already exists locally or on origin, pushes `v<x.y.z>`, and stops. CI does the build, the smoke test, and the publish. The `v` is added where the tag is derived, so a `workflow_dispatch` run no longer cuts a bare-version GitHub release either. (#128)

* Extension highlighting no longer lags or flashes disco colors on large edits and after moving files. The server now serves `textDocument/semanticTokens/full/delta` with a per-file result cache and content-hash memoization so repeated polls skip the walk, and pushes `workspace/semanticTokens/refresh` after a bulk reindex, rules reload, or a watched-file batch so visible editors re-request without a tab switch. File renames are handled via `workspace/didRenameFiles` (with `didCreate`/`didDelete`) and the delta cache is moved to the new URI, so a moved file recolors immediately. `full` now advertises `delta:true` and the file-operations capability covers `**/*.{txt,gui,gfx,asset,yml,cwt}`. (#184)

* Localisation languages and hover preferences now apply without reloading the window. Changing the languages or whether hovers show every language rebuilds the localisation index and diagnostics; debug classification and resolved scopes affect the next hover. `cwtools.rules_folder` and the base-game install-path settings still need a reload, which each description now says. (#142)

* The engine auto-merge no longer accepts a bump that points the submodule backwards. `automerge-engine.yml` checked only that Test passed and that the PR touched nothing but the gitlink, so a Dependabot PR moving the engine to an *older* commit merged like any other — #177 was one (back to `v2.4.0`), stopped only by main's ruleset refusing an unapproved merge. Being tagged is no defense either: `release.yml` refuses an untagged engine, but an older tag clears that gate and would ship a regressed engine. The workflow now reads the gitlink on the base branch and on the PR head and merges only when the move is a fast-forward (GitHub's `compare` status is `ahead`, the API equivalent of `git merge-base --is-ancestor`), leaving anything else for review with a line in the run summary. The changed-path check asserts the file count rather than relying on a one-file PR rendering as a single line, and the header comment no longer claims main is unprotected. (#179)

* The long bulk commands now show a real progress bar, and Cancel actually stops the work. **Clear all caches and reindex**, **Re-index workspace**, **Regenerate game vanilla cache file**, **Reload config rules**, **Generate missing loc**, **Fix all auto-fixable problems in workspace** and the graph build each run inside a cancellable notification that carries the engine's own phase text ("Indexing workspace…", "Validating workspace…") and a percentage that moves during the long parallel passes, instead of an indeterminate spinner with no detail. Cancel now sends `window/workDoneProgress/cancel`, which the engine acts on *while* the scan is running — it stops within a file rather than at the next phase boundary, which on a large mod could be tens of seconds away — and the command returns and reports what happened ("Re-index cancelled.") rather than vanishing silently. Cancelling **Clear all caches** after the purge no longer leaves the base-game index dropped: the rebuild is handed to a background retry and the message says so. Requires MillenniumDawn/cwtools#223; against an older engine the notification keeps its previous indeterminate-spinner behaviour, detected from `executeCommandProvider.workDoneProgress`. (#145)

* One progress indicator per operation instead of three. A bulk command used to light up the extension's status-bar item, a second status-bar spinner from the language client's `$/progress` handling, and the command notification, all for the same scan. The engine now reports a command's progress against the token the client supplies rather than opening its own stream, and the status-bar item stands down while a command notification owns the screen. The status bar still shows the percentage for scans nobody asked for (startup, the periodic background pass). (#145)

* `package-prebuilt` no longer loses the staged server binaries if one platform's `vsce` run fails partway through. `packageAllVsixes` keyed its `finally` restore on whether `release/bin/server` still existed, but a mid-loop failure leaves the failing platform's binary there, so the restore was skipped and the holding directory (the only complete copy) was deleted. The restore is now gated on a success flag, and the partial directory is wiped before the full set is copied back. (#129)

* Edits made outside the editor are picked up for every file the server indexes, not just a hand-picked subset. The client watched `.txt` only under nine named directories, `.gui`/`.gfx`/`.sfx`/`.asset` only under `interface`/`gfx`/`fonts`/`music`/`sound`, and localisation only as `.yml`, while the server's workspace scan walks the whole tree and takes any `txt`, `gui`, `gfx`, `sfx`, `asset` or `map` file, plus `yml`, `yaml` and `csv` under a localisation folder. A git checkout or an external tool touching, say, `portraits/`, `dlc/` or a `.map` file left the index stale until a reload. The watchers are now keyed on those extensions instead of a directory list, with localisation still scoped to `localisation`/`localisation_synced`/`localization` because that is what the server's own loc check requires. Binary resources (`.dds`, `.mesh`) stay unwatched: the server reads a watched file as script, and the file index that filepath checks resolve against is not built in the editor at all. Because extension-keyed globs also catch files the server's own walk skips, and its watched-file path does not re-apply that skip list, the client now drops watched events for the names and directories the engine excludes (`Changelog.txt`, `README.txt`, `LICENSE.txt`, markdown, and anything under `.git`, `node_modules`, `dist`, `target` and the rest); the user's own ignore globs stay a server-side concern. Localisation `.yaml` files also open as Paradox Localisation now, and `.yaml`/`.csv` loc reaches the server on open. (#117)

* A missing `git` on `PATH` no longer surfaces as a cryptic `spawn git ENOENT` inside the rules-download warning. `runGit` translates the spawn ENOENT into a `GitNotFoundError`, and the initial-clone warning now says CWTools needs Git on your PATH (and to install Git and reload) instead of pointing at the network. (#169)
* `publish-marketplace.yml`'s dry run called `vsce ls-publish`, which isn't a real vsce subcommand, and hid the failure behind `|| true`, so every dry run reported success without validating anything. It now runs `vsce generate-manifest --packagePath` against each downloaded vsix, which actually opens the package and fails the step if one is missing or corrupt. (#193)

### 3.0.1

* 3.0.0 was tagged but never shipped. A release refuses to bundle an untagged engine, and the submodule pointed at a branch commit, so every platform job stopped at that gate and no vsix was built. The pin is now the tagged engine v2.5.0, which carries the same ROOT fix, merged as MillenniumDawn/cwtools#221.

* Installs are on extension 2.5.0, which bundled engine v2.4.0, so this release brings everything in between. **Fix all auto-fixable problems in workspace** has a server side now, so the command the client gates on capability actually runs, and CW100 gains a quick fix for a missing localisation key (MillenniumDawn/cwtools#128). Go-to-definition resolves an enum value. CW113's filepath check gets an opt-in case-sensitive mode, scope fallback no longer breaks on a mixed-case block key, and a subtype-qualified reference counts toward the unused check. On the hardening side, generated workspace edits stay inside the workspace, cache deletion is constrained to cwtools-owned entries, LSP file reads go through a URI access boundary, symlinks are rejected in every discovery walk, and a panic in a background task is logged and recovered instead of taking the server down.

* The `fixAllWorkspace` smoke test asserted the bundled engine does not advertise the command, and predicted in its own comment that a future engine would flip it. v2.5.0 does, so the test now pins the other branch: the server advertises `fixAllWorkspace`, and running the command produces neither the upgrade warning nor a raw protocol error. Activation exposes `serverCommands()` so the host suite can read the advertised commands without loading a second copy of the extension's modules.

### 3.0.0

* `ROOT` inside an event now resolves to the event's own scope instead of the file default. The engine seeded an event's `## push_scope` onto the current-scope stack but never updated ROOT, so `ROOT = { … }` blocks in HOI4's hybrid-scope `unit_leader_event`/`state_event` were falsely checked against country — `add_max_trait` and other unit-leader effects in `ROOT` fired a bogus CW105. The pinned engine now sets ROOT from the event's scope (lenient `any` for the hybrid types), matching the original F# behavior. (#152)

* Long-running commands now show a cancellable notification and pass cancellation to the language server without an error toast. Server status cleanup is tracked in MillenniumDawn/cwtools#204. (#145)

* The graph panel now survives a window reload. The webview persists the request parameters (entity type, depth), and a `WebviewPanelSerializer` re-opens the panel and re-requests the graph from the server; a graph imported from JSON prompts for the file again, since that data isn't persisted. (#146)

* The rules repos are now pinned. Each game in `client/extension/games.ts` carries the exact commit the extension fetches, and the fetch is a shallow `git fetch <repo> <commit>` plus a detached checkout instead of a clone or pull of whatever the default branch happened to hold. Pushing to one of the nine upstream rules repos no longer reaches every install on its next activation: pins move through a reviewed PR (`build/rulesPins.ts`, run weekly by `rules-pins.yml`) and publish in the reviewed `rules-pins.json` manifest. A cache already sitting on the selected pin skips the git fetch and rules reload. (#133)

* Reviewed rules updates now reach installed extensions without a full extension release. On activation, CWTools refreshes `rules-pins.json` in the background, then fetches only the full SHA selected for the detected game. An invalid, stale, or offline refresh keeps the cached manifest or bundled fallback, and a manifest cannot change a repo URL or name a branch. (#167)

* The **CWTools loaded files** tree is now navigable. It has a collapse-all button, and a file's context menu offers **Reveal in File Explorer** and **Copy Path** (both built-in commands that read the item's `resourceUri`). A new **Reveal active file in loaded-files tree** button in the view title finds the active editor's file and selects it, expanding its ancestors via a new `getParent` on the tree provider. (#147)

* Release and Marketplace publishing jobs now have bounded runtimes, so a hung
  job cannot hold the release queue indefinitely. (#136)

* ESLint now runs type-checked rules (`recommendedTypeChecked`) via `projectService`, so `no-floating-promises`, `no-misused-promises` and the `no-unsafe-*` family actually run — previously only the non-type-aware `recommended` set was active, which couldn't catch a swallowed promise. Flipping it on surfaced 140 issues across 26 files, all fixed: bare `window.show*Message`/graph calls are `void`-prefixed or awaited, LSP `sendRequest`/middleware payloads and `JSON.parse` results are explicitly typed instead of `any`, needless `async`/`await` pairs on sync helpers (`getState`, `getChildren`, test predicates) are gone, and the graph webview's tooltips build DOM nodes via `textContent` instead of `innerHTML`. Two lib getter/`String()` fallbacks that `tsc` types fine but the type-aware lint can't resolve keep a scoped disable comment. `npm run check` is clean. (#141)

* CI and the type surface now share a runtime. The setup-node composite action ran everything on Node 20, which is past end-of-life, while `@types/node` pinned the Node 26 API surface, so a Node 21+ API in the build scripts would typecheck clean and fail at runtime. CI now runs Node 26 and `engines.node` states the supported range, so the two can't drift again. (#140)

* **Fix all auto-fixable problems in workspace** is now gated on the running language server advertising the `fixAllWorkspace` command, matching how **Show graph** gates on `getGraphData`. The pinned engine doesn't advertise it, so the command previously failed with a raw protocol error toast; it's now hidden from the palette on unsupported servers, and running it directly shows a clear "needs a newer language server" warning instead. (#127)

* A tagged release now fails instead of silently shipping `--generate-notes` when `CHANGELOG.md` has no section matching the tag's version. `releaseNotes()` throws rather than returning an empty body, so a typo'd or missing CHANGELOG entry can no longer reach GitHub as generic auto-generated release notes. The `release` command checks it before pushing the tag, not after the build. The parsing moved into a pure `build/changelog.ts` module under vitest, and `build/` is now type-checked by `npm run check` (it previously ran under tsx with no typecheck, which let a `FileCoverage` cast bug in `coverage-summary.ts` slip through). `setReleaseVersion` also names the file it failed to parse instead of raising a bare `JSON.parse` error. (#138)

* Cleaned up the client. One `errorMessage` helper replaces the six copies of `err instanceof Error ? err.message : String(err)` (and the near-twin inside `logError`). The activation test asserts the `graphPanel` API is present instead of `assert.ok(true)`, the `currentEngine()` test helper that always returned `'rust'` is gone with its guards folded in, the file explorer's change emitter is disposed with the extension, `fnv1a` gains a unit test, the diagnostics-signature cache stops growing past 1000 entries, and game detection checks content hints with async fs instead of blocking activation on `existsSync`.
* The bundled themes now paint the language server's semantic tokens, which resolve the TextMate ambiguity a static grammar can't (a CK2 define key vs a scope keyword, `capital` as a keyword vs a field). Each theme opts in via `semanticHighlighting` and carries a small `semanticTokenColors` block for the structurally-classified tokens (`type`, `enumMember`, `variable`, `namespace`, `function`); the rest fall back to their scope colors. `editor.semanticHighlighting.enabled` defaults on for `paradox` files. Added [a themes guide](docs/extension/themes.md) covering the semantic token legend and how to add a theme.

* `npm run test:watch` now starts both watchers on Windows. The script ran `tsc -w` and the test watcher joined with `&`, which npm executes sequentially through cmd.exe, so the never-exiting compiler watcher starved the test watcher; it worked on Linux only because `&` backgrounds there. The two now run under `concurrently`, and `-k` stops the test watcher when the compiler dies rather than rerunning stale output. (#132)
* A failed language-server start no longer causes an unhandled rejection whenever the active tab changes. The failed focus notification is logged instead. (#130)

### 2.5.0

* Upgraded to v2.4.0 of the cwtools rust engine. The `NOT`/`NOR`/`NAND` hint and the unnecessary-`AND`/`OR` hint now underline the operator itself instead of every line of the block it opens (#107), and squiggles in general no longer run one line past their content. The "Remove empty if" quick fix is withheld when an `else_if` or `else` follows the block, where applying it deleted valid script (and it was reachable from fix-all-on-save). `localisation_synced/` is walked for localisation, so HOI4 synced keys index and resolve instead of reading as missing. The rules-config error popup names the first error inline, and the per-file rule diagnostics are held until the handshake completes instead of being silently dropped (#98).
* Double-clicking a dotted id like `namespace.1` selects the whole id again, and go-to-definition resolves it without splitting at the dot. The #39 word-pattern fix was applied to the detected game's language id, and those ids were removed when the per-game languages merged into `paradox` in 2.4.0, so it had quietly become a no-op.
* The engine pin updates itself now. Dependabot checks the submodule daily instead of weekly, and a new workflow merges the bump once CI passes. CI builds that engine and runs the activation smoke suite against it, so a broken engine commit can't land, and releases still refuse to bundle an untagged engine.
* Fixed the unstable "disco" highlighting (#112). When the per-game grammars merged into one in 2.4.0, all four games' keyword lists became always-on, and 465 of the ~4,300 words sat in two or three color buckets at once, so the color a key got was an accident of pattern order. Worse, the CK2 list had dumped 824 define keys and generic data keys (`years`, `window`, `which`) into the scope-color bucket, which also outranked every other list. Each word now lives in exactly one bucket: the CK2 dump moved to the plain definition-token color, booleans beat scopes beat effects beat conditions beat data keys, `any_`/`count_` iterators color as condition scopes and `every_`/`random_` iterators as command scopes, an `if`/`else`/`else_if` chain is one color, and `yes`/`no` are no longer claimed as keys. A unit test now fails if any word ever appears in two buckets again. Colors move around once as a result; that is the point.
* An unterminated string colors only to the end of its line instead of flooding everything down to the next quote in the file, and a `{` at the start of a line, after a comparison operator, or after `rgb`/`hsv` now opens a block, so its `}` no longer closes the enclosing block and shifts every color after it by one nesting level. Lines longer than 10,000 characters (generated name lists, gfx dumps) stop tokenizing at that point, down from the editor's 20,000 default, since the merged keyword table makes each pass pricier.

### 2.4.0

* Upgraded to v2.3.0 of the cwtools rust engine, from the v1.25.0 (engine version 2.1.0) the extension had been pinned to. Validating a large mod is about three and a half times faster and uses about 40% less memory, from sharding the engine's string interner: interning took one process-wide lock, so parsing got slower as cores were added and the validator actually ran faster on six threads than on twenty-four. Four crashes are gone, two of which could take the server down mid-session. A single `'` inside a localisation command was enough to kill it, and a deeply nested file overflowed the worker stack with no depth limit to stop it, which a 48 KB file could trigger and which repeated on every restart because the file stayed on disk. The structural checks now recognise every casing of `if`, `limit`, `not`, `and`, `or` and `nor`, having silently skipped all but one spelling, and they no longer misread the arithmetic `and`/`or`/`not` of a dynamic value block as boolean logic. A corrupted cache file is no longer handed back as a valid parse tree. This release also brings the earlier v2.2.0 work, which the extension never shipped: suggested fixes with quick actions, multi-mod workspaces, and precise diagnostic ranges.
* Intel Macs get a server binary. The client resolves `osx-x64` there, but the release only ever built linux-x64, win-x64 and osx-arm64, so every Intel Mac install ended at "no language server binary found". The release matrix now also builds osx-x64 and linux-arm64, and the vsix smoke test is given the platform list so a silently shrunken matrix fails the release.
* Downloads are about a third the size. The release publishes one vsix per platform (`vsce --target`), each carrying a single server binary, plus a universal build with all five as the fallback for anything else. The smoke test now runs before the publish rather than after, so a broken package can't reach the Marketplace.
* **Show graph** works. Building a graph live needs the server's `getGraphData` command, which the Rust engine had never ported, so the command failed with "command 'getGraphData' not found" and the whole feature sat dark. The engine implements it as of v2.3.0: a breadth-first walk outward from the requested entity type, bounded by the depth you set, capped at 500 nodes with any truncation reported on the nodes themselves. **Show graph** and **Set graph depth** are still gated on what the running server advertises, so they stay hidden rather than erroring for anyone on an older engine, and **Recreate graph from json** never needed a server at all. One rough edge worth knowing: some entity types come back with nodes but no edges, because the engine's reference index only records string-valued references at the top level of a type rule, which leaves a focus tree's `prerequisite` links and numeric references like `capital = 1` invisible to it.
* Fixed three bugs in the client half of the graph, each of which only the first live `getGraphData` call could expose, and all three of which would have broken the feature the moment the engine bump above made it reachable. `getGraphData` reached the `vscode` module through `await import('vscode')`, which esbuild keeps as a native dynamic import, and that resolves through Node's ESM loader, which never sees the extension host's `require('vscode')` interception, so the very first call would have thrown `ERR_MODULE_NOT_FOUND` before a panel was ever created. Double-clicking a node to jump to its source fed the payload's 1-based line and column straight into a 0-based `vscode.Range`, so it landed a line and a column off. And the webview's content security policy named the `vscode-resource:` scheme, which VS Code replaced in 1.55 with a `cspSource` origin, so `site.css` was blocked and the graph container rendered with no height. The webview now also tolerates a node that arrives with no `references` array instead of failing the whole render on it.
* Two context keys the graph menus read were never seeded, which left the **Show graph** button in the editor title bar unable to appear at all. Its condition is `cwtoolsWebview == false` and only the graph panel ever wrote that key, so on a fresh window it was unset, which does not satisfy `== false`; the button only became reachable after a panel had been opened and closed once, and that button was the sole entry point outside the palette. `cwtoolsGraphFile` had the same shape, since it is written from the active-editor change event, which never fires for the editor that was already focused when the extension activated, so the file type stayed unknown and a graph opened from the palette right after startup sent an empty entity type. Both are seeded at activation now, the second by classifying the already-focused editor once the server can answer.
* PR CI builds the pinned engine and runs the host suite against it. Neither happened before: the workflow never checked out the submodule, so a submodule bump was first compiled by the release tag that published it, and the "unit" label it ran covers two files. There is a new `smoke` label (activation, commands, graph and file explorer, against the real server) that CI gates on, and the PR artifact is now an installable vsix with the server in it instead of a client-only shell.
* Fixed ten host tests that had been failing on "command already exists". They imported `graphPanel.ts` directly while the extension host runs the esbuild bundle, so they held a second copy of the module with its own panel, and creating a panel re-registered the panel's commands. `activate()` now returns an API the tests reach the extension's own modules through. The remaining host failures are the hover and completion suites, which need rule data the sample workspace can't resolve (it has no game name in its path and no game-specific content dir, so it detects as the generic `paradox` language, which has no rules repo).
* Added `cwtools.backgroundReindex.idleSeconds` (default 15), the inactivity window before a background re-index pass may start. The engine has read it since 1.23.0; the client never sent it.
* Added `cwtools.inlayHints.locTitles` (default on) and `cwtools.inlayHints.scopes` (default off). The engine has read both keys since engine 2.2.0, but the extension declared neither setting and sent neither, so the loc-title hints were on with no way to switch them off. Both are read once when the server starts, so a change needs a window reload, which the descriptions say. The scopes hint is scaffolding on the engine side and produces nothing yet, and its description says that too rather than leaving you to wonder why nothing shows up.
* `.cwt` rule files are watched for changes now. They have their own grammar, a structural lint and a place in the document selector, but no watcher glob covered them, so editing a rules file outside the editor (a branch switch, another tool) left the server on the old content until **Reload config rules** was run by hand. Two limits worth knowing: the watcher only reaches rules that live inside the workspace, and it refreshes that file's own diagnostics rather than rebuilding the ruleset, so **Reload config rules** is still what makes a rules change affect script validation.
* Declared what the extension needs to run: it does not support untrusted or virtual workspaces (it launches a bundled binary and shells out to git), and it runs on the workspace side in remote/WSL setups. Added the `homepage` and `bugs` manifest fields.
* Three commands (`clearAllCaches`, `reindexWorkspace`, `Export profiling log`), four settings and every settings-page group title had their text inlined in the manifest, so no translation could reach them. They go through the nls files now, the Chinese translation covers them, and the pseudo-locale file is regenerated complete. A new test fails on a `%key%` with no entry, a dead entry, or a stale key in a translation.
* Cleaned the sample mod's `.vscode/settings.json`, which pointed `cwtools.rules_folder` at a `D:\` path on another machine and set a `cwtools.rules_version` that isn't a setting. It made every host run pop a "rules_folder could not be found" warning.
* Cleared the npm advisory backlog, 24 down to zero. The `overrides` block had pinned `brace-expansion`, `fast-uri` and `undici` to exact versions that later became the vulnerable ones, so `npm audit fix` could never move them. Every override is a caret range now, and `diff` is forced to 8.x since mocha and sinon ask for `^7`, which has no patched release.
* Dependabot splits security fixes from routine version bumps into separate grouped PRs, so a security PR never queues behind a version bump. It also scans the composite action under `.github/actions/`, which was previously missed, and applies commit prefixes and a fixed weekly schedule.
* Added CodeQL analysis for the TypeScript client and for the workflows themselves, on push, on PRs and weekly. Nothing was scanning either before.
* PRs now run a dependency review that fails on a new high severity dependency, so a vulnerable package gets caught before merge instead of showing up as an alert afterwards.
* Added a SECURITY.md pointing reports at private vulnerability reporting rather than a public issue.

### 2.3.0

* No engine change. The original entry here claimed an upgrade to "v3.0.0 of the cwtools rust engine"; there is no such version, and the submodule pin was untouched, so 2.3.0 shipped the same v1.22.0 engine as 2.0.0 through 2.2.0. Corrected in 2.4.0, which does move the pin.

### 2.2.0

* The output panel no longer force-reveals itself when the server logs an error; the error still lands in the panel, but focus stays where you were. `getFileTypes` timeouts now log at info level instead of warn. File-list refreshes skip re-rendering when the incoming list is identical to what's already shown, and per-file diagnostics that are unchanged since the last publish are dropped client-side instead of re-applied (that cache is cleared on a server restart, so a fresh server's first batch always applies). (cwtools-vscode#95)
* The loadingBar progress notification reuses one status bar item, updated in place, instead of disposing and recreating it on every progress tick; the item is now also disposed on deactivate. (cwtools-vscode#96)
* The graph webview skips the node shadow pass above 300 nodes or below 0.4 zoom, where the blur was invisible but still cost a full render pass, and caches draw labels and hover-neighborhood lookups instead of recomputing them every frame or every hover. (cwtools-vscode#96)
* Housekeeping: deduped the FNV-1a hash used by the diagnostics and file-list signatures into a shared module, removed a tautological `shouldRefreshFileList` wrapper in favor of the inline comparison, and added a committed `clientPerf` benchmark for the client's hot-path functions, run with `npm run bench:node`. (cwtools-vscode#96)

### 2.1.0

* Activation no longer blocks on the first-run rules download. The extension used to wait for the rules download (git clone/pull, up to a minute on first run or a slow network) behind a progress notification before the language server would start. Now the server starts immediately against whatever rules are already on disk, the clone/pull runs in the background, and once it lands the server reloads the rules in place, no window reload needed. The editor is usable right away on first launch. (cwtools-vscode#93)
* The graph view scales to graphs with thousands of nodes. Edge styling and node/edge insertion were merged into a single pass (the old edge-highlight step was quadratic in nodes times edges), and tooltip DOM elements are now created lazily on first hover instead of one per node up front. Duplicate edges are now actually deduped (the old check compared object references and never matched), the cytoscape plugins register once instead of on every redraw, and image export was rewritten to use FileReader. (cwtools-vscode#93)
* Game detection no longer scans for the other eight games' executables once the workspace folder has already identified one, skipping the redundant globbing at activation with no behavior change.
* Housekeeping: removed the unused `GAME_DISPLAY`, `GAME_FOLDER` and `GAME_IDS` exports and a dead virtual-document provider that only ever returned an empty string.

### 2.0.0

* Consolidated the release manifest: `release/CHANGELOG.md` is no longer committed, since the build script regenerates it from the root `CHANGELOG.md`. The two had drifted out of sync.

### 1.21.0

* Upgraded to v1.23.0 of the cwtools rust engine.

### 1.20.0

* Removed the dead server-notification handlers (debugBar, createVirtualFile, promptReload, forceReload, promptVanillaPath) and the reload plumbing behind them. The engine only ever sends loadingBar and updateFileList. The `cwtools.reloadExtension` command is gone too; it was never in the palette, but keybindings or macros referencing it will now error. (cwtools-vscode#84)
* The graph commands are now namespaced: `showGraph`, `setGraphDepth`, `graphFromJson`, `saveGraphImage` and `saveGraphJson` became `cwtools.showGraph` and so on. Custom keybindings referencing the old bare IDs need updating. (cwtools-vscode#85)
* The `cwtools.localisation.hoverShowAllLanguages` setting now shows up in the settings UI; it was read but never declared.
* Release CI now builds the engine from the pinned submodule and fails unless it points at a tag, so a release can't silently bundle whatever engine main happens to be. The submodule is pinned to v1.22.0, the version 1.19.0 already shipped. (cwtools-vscode#83)
* Housekeeping: dropped the redundant onLanguage activation events, the FAKE-era build target aliases and two needless submodule checkouts in CI, and moved the ignore-settings mapping into a unit-tested module. (cwtools-vscode#87, cwtools-vscode#88)

### 1.19.0

* Fixed a feedback loop where a busy language server could make the extension spam "getFileTypes request timed out" and stay stuck: the 5s guard now actually cancels the in-flight request (instead of just giving up locally and leaving it queued on the server), and the editor-tracking retry backs off for a couple of seconds after a timeout instead of firing again immediately. (cwtools-vscode#90)
* The "did focus file" hint is no longer re-sent when the active editor is the file it was last sent for.
* Removed a file watcher on the extension's own rule cache that only generated redundant lint traffic against the server.
* Upgarded to v1.22.0 of the engine.

### 1.18.0

* A failed first-time download of the language rules now raises a warning notification, instead of silently leaving the extension with no rules and only a line in the output log. A failed offline refresh (rules already present) stays quiet.
* Documented the background reindex in the README: the idle-gated periodic rescan, the `Re-index workspace` command, and the `cwtools.backgroundReindex.intervalMinutes` setting.
* Refreshed the theming docs for the single merged `paradox` grammar (the per-game grammars were folded into it in 1.16.0).
* Removed the dead `cwtools.logging.diagnostic` setting, which did nothing.
* Housekeeping: bumped the bundled Rust engine submodule to v1.20.0, and made local and PR-CI vsix builds stamp the CHANGELOG version instead of the committed manifest version.

### 1.17.0

* Added a background reindex: the server re-scans the workspace on an interval (default 30 minutes, and only after you've gone idle), so files changed outside the editor and definitions moved between files no longer go stale until a window reload. `cwtools.backgroundReindex.intervalMinutes` tunes the interval; 0 disables it.
* Added a "Re-index workspace" command to run the same rescan on demand.
* `history/` script files are now watched, so external edits to them reach the server without a reload.

### 1.16.0

* Fixed identifier highlighting: a letter after a digit inside an id (`my_focus_2b`) was colored differently from the rest of the id. Dates, floats, negative numbers and real event ids (`civil_war.1`) are unaffected. (cwtools-vscode#73)
* Collapsed the nine vestigial per-game language IDs down to `paradox` and `cwt`, folding the per-game keyword grammars into the base `paradox` grammar. Highlighting is unchanged (no keywords or scopes lost) and the extension manifest is about 450 lines smaller.
* Removed dead command-palette entries and settings that no longer did anything, and wired the ignore and diagnostic-suppression settings (`ignore_patterns`, `errors.ignorefiles`, `errors.ignore`) through to the server so they take effect live. Added a manifest test that fails if a contributed command is not registered.
* Corrected the README: removed a stale code-action claim and added Victoria 2 and EU5 to the supported games.
* Upgrades to v1.19.0 of the Rust cwtools engine:
  * Completion no longer dumps saved variables where a specific value is expected (`add_tech_bonus` name, focus `x`/`y`, country flags); `mio:` scope keys are suggested inside effect blocks; effect and modifier completion is scope-aware; and `has_dlc` completion inserts a well-formed snippet that quotes DLC names. (cwtools-vscode#74, cwtools-vscode#75, cwtools-vscode#76, cwtools-vscode#77, cwtools-vscode#78, cwtools-vscode#79)
  * New editor features: document outline, folding, document highlight, and Find All References and Rename across closed files.
  * New localisation-stub (`genlocall`) and rules-reload (`reloadrulesconfig`) commands, plus diagnostic suppression by error code.

### 1.15.0

* The extension now activates only in Paradox mod workspaces instead of every window. Activation triggers on a Paradox language, a `descriptor.mod` / `.metadata/metadata.json`, or a game executable or content folder at the workspace root, and the cwtools file view only appears once activated. (Opening a lone game script with no folder open no longer auto-activates, which previously only surfaced the "open the mod folder" warning anyway.)
* Fixed Crusader Kings III and Victoria 3 mod folders being detected as CK2/Vic2: the 2-numbered folder hint matched first, so a "III" folder substring-matched the "II" game. 3-suffixed games are now checked first.
* The graph view reuses its webview when you change depth instead of tearing it down and re-parsing the 4.6MB bundle each time, so redraws are much faster. Game-exe detection, tooltips and node lookups were also trimmed along the way.
* The rules folder download (git clone/pull, up to a minute on first run) now runs under a progress notification instead of appearing to hang silently.
* Upgrades to 1.18.0 of the Rust cwtools engine.
  * Supports stellaris
  * Auto completion improvements
  * Memory improvements + performance improvements

### 1.14.0

* Fixed loc highlighting: text left over outside a quoted value (e.g. a stray character after the closing quote, or bare text instead of a quoted value) was colored as part of the string. It's now flagged in red as invalid, across all bundled themes. (cwtools-vscode#70)

### 1.13.0

* Fixed localisation `.yml` highlighting eating across lines on an unterminated string. (cwtools-vscode#59)
* Updated the cwtools engine with autocomplete, linting and go-to-definition fixes:
  * Localisation now flags unterminated quotes and invalid keys. (cwtools-vscode#59)
  * Better autocomplete context-awareness in alias blocks; scripted effects and dynamic modifiers are suggested; boolean aliases complete with `= yes/no`; duplicates removed. (cwtools-vscode#60, cwtools-vscode#64, cwtools-vscode#65, cwtools-vscode#66, cwtools-vscode#67)
  * Go-to-definition no longer shows duplicate results. (cwtools-vscode#62)
  * Missing required-field warnings point at the block key. (cwtools-vscode#63)

### 1.12.0

* Updated to v1.15.0 of the cwtools engine
  * The cwtools engine upgrade focus on math expressions support for Hearts of Iron IV + improve auto completion and context awareness

### 1.11.2

* Updated to v1.14.1 of the cwtools engine improving auto completion robustness and snappiness

### 1.11.1

* Improved minimalism of the classic theme.

### 1.11.0

* Improved localisation highlighting.
* Improved themes for various theme structures.
* Improved intellisense for localisation as a whole.
* Updated to v1.13.0 the cwtools engine.

### 1.10.0

* Added dedicated highlighting for Paradox localisation `.yml` files: a new `paradox-localisation` language, scoped to `localisation`/`localisation_synced`/`localization` folders so ordinary YAML is untouched. Strings now run to the last quote on the line (an embedded `"` or `#` no longer breaks coloring), `KEY:0` version suffixes and keys with no leading whitespace parse correctly, and `[commands]`, `$references$`, `§` colour codes and `£icons` are highlighted. It reuses the Paradox script grammar's scope names, so the bundled themes and editor defaults color it with no theme changes. (cwtools-vscode#56)
* Loc hover tooltips no longer append a trailing `#` comment, and no longer truncate a value that legitimately contains a `#`. (cwtools-vscode#50)
* Loc hover now falls back to the vanilla string for keys defined in the base game but not the mod, and refreshes live as you edit `.yml` files instead of needing a reload. (cwtools-vscode#51, cwtools-vscode#53)
* Go-to-definition follows a focus/event/decision after it is moved to another file, without a window reload. (cwtools-vscode#52)
* `visible`/`available` blocks in decisions now complete triggers instead of effects. (cwtools-vscode#57)
* Added the `## default_bool = yes|no` rule directive: a bool field explicitly set to its declared default gets an info-level hint (CW282) that the line can be omitted. (cwtools-vscode#26)

### 1.9.0

* Reworked the bundled themes. Every theme now paints the full scope set from both grammars (game scripts and `.cwt` rule files) plus a generic baseline, so coloring no longer falls flat in `.cwt` files or on the scopes most themes used to miss.
* Renamed the themes to `Paradox - <name>` (`Paradox - Nord`, `Paradox - Kate`, ...). If you had one of the old names set, reselect it in the Color Theme picker.
* Retuned `Paradox - Kate`/`Kate Light`, the `High Contrast` pair, and `Paradox - Syntax` (now a Dark+ flavored default), and converted `Paradox - Dimmed` and `Paradox - Quiet Light` to the full theme format while keeping their look.
* `.cwt` grammar: rule keys on the left of an assignment (`key = ...`) are now scoped, so they pick up theme colors instead of rendering as plain text.
* Added a node test that fails if any shipped theme leaves a grammar scope unstyled.

### 1.8.0

* Updated to v1.12.0 of the cwtools engine.

### 1.7.0

* Vendored the TextMate grammars from [cwtools/paradox-syntax](https://github.com/cwtools/paradox-syntax) directly into the extension, so highlighting ships with `cwtools-md-edition` and no longer needs the [tboby.paradox-syntax](https://marketplace.visualstudio.com/items?itemName=tboby.paradox-syntax) extension pack.
* Added a themes block: `Paradox-Syntax` (minimal), `Paradox-Kate` and `Paradox-Kate-Light` (modeled on the Kate syntax's `defStyleNum` token categorization), `Paradox-Nord` (Nord palette), `Paradox-HighContrast` and `Paradox-HighContrast-Light` (accessibility), plus the upstream `Paradox-Dimmed` and `Paradox-QuietLight` re-homed here.
* Added [`tools/sync-paradox-syntax.sh`](tools/sync-paradox-syntax.sh) to re-vendor the upstream grammars on demand without touching the themes.
* The per-game `stellaris`/`hoi4`/`eu4`/`ck2` grammars are intermediate. The end state is a single merged `paradox.tmLanguage.json` with game-specific keywords injected on top; this release keeps the per-game split for now to make the upstream diff trivial to track.

### 1.6.0

* Updated to v1.11.0 of the cwtools engine.

### 1.5.0

* Updated to v1.10.0 of the cwtools engine.

### 1.4.0

* Updated to v1.9.0 of the cwtools engine

### 1.3.4

* Updated to v1.8.4 of the cwtools engine.
* Fixed the hover for a resource trigger (`oil`, `steel`, …) showing the wrong tooltip: it read "Check ratio of this type of unit for commander" with scopes `unit_leader`/`combat` instead of "Check amount of resource state or country has" with scopes `country`/`state`. The engine was skipping `common/resources` when it indexed the mod, so resources were never recognized and the hover fell through to an unrelated rule. It now indexes `common/resources` and resolves the resource trigger correctly.

### 1.3.3

* Updated to v1.8.3 of the cwtools engine.
* Autocomplete now finishes effects and triggers as usable snippets. Block ones like `if` complete to `if = { limit = { } }` with the brackets and required fields filled in and tab stops to move between them; value ones like `add_political_power` complete to `add_political_power =` with the cursor ready for the value.

### 1.3.2

* Updated to v1.8.2 of the cwtools engine.
* Fixed a parser bug where a names/callsigns list mixing quoted and unquoted entries (e.g. `{ "Sunshine" Demon }`) reported a false "unclosed clause" error and dropped the rest of the file. Affected `common/names` and unit name files.
* Fixed resource triggers (`oil`, `steel`, …) being wrongly flagged "used in incorrect scope … expected combat or unit_leader" when used in a state scope.
* A numeric state-id block (`129 = { ... }`) now resolves to the state scope, so triggers and effects inside it (and the hover) show state. `random_list` weight buckets keep the surrounding scope.

### 1.3.1

* Updated to v1.8.1 of the cwtools engine.
* Adding a localisation key now clears the missing-localisation warning on the event (or other game file) that uses it as you type, instead of only after a window reload or rescan.
* Fixed the status bar getting stuck on "Indexing workspace…" when the scan hit an empty workspace or an error mid-scan.

### 1.3.0

* Updated to v1.8.0 of the cwtools engine.
* `.cwt` rule config files now open as their own language with dedicated syntax highlighting, and are linted against the loaded ruleset (undefined type, enum, or single_alias references) instead of being validated as game script. Opening the rules folder no longer floods every field with errors or hangs on indexing.
* Added the `cwtools.hover.scopeDisplay` setting. `resolved` adds a `Resolves to` line to hover tooltips showing the scope a link or FROM/ROOT/PREV keyword evaluates to; `context` (default) shows only the current scope.
* Go-to-definition and double-click treat a dotted event/decision id (`namespace.1`) as one word instead of splitting at the dot, so Ctrl+Click jumps to the event or decision.
* Hovering an event id shows its localised title.
* Localisation errors appear and clear as you type instead of only after reloading the window.
* Autocomplete recovers to real rule suggestions after a partial edit instead of getting stuck on generic word suggestions.
* Hover tooltips separate their sections (documentation, required scope, current scope) with a divider for readability.

### 1.2.1

* Updated to v1.7.1 of the cwtools engine

### 1.2.0

* Updated to v1.7.0 of the cwtools engine.
* Fixed `cwtools.rules_folder` being ignored on Windows: backslash paths, `~`, `%VAR%` environment variables, quoted values, and workspace-relative paths now resolve instead of silently cloning the upstream rules.
* Changed the extension to warn (log + popup) when `cwtools.rules_folder` is set but the folder can't be found, instead of silently falling back to the bundled rules.
* Fixed the `cwtools.rules_version` setting description to match its actual behavior.

### 1.1.0

* Order of battle references (`load_oob`, `oob`, `set_naval_oob`, `set_air_oob`) resolve on Windows again instead of being reported as missing from `history/units`.
* `NOT = { AND = { ... } }` is no longer flagged as an unnecessary AND. HOI4 `NOT` acts as a NOR, so the AND is a meaningful NAND.
* An `AND` inside a `count_triggers` block is no longer flagged as unnecessary. Each direct child is a separately counted condition, so the AND groups several into one counted unit.
* A localisation value that embeds an inline `[...]` command with a literal suffix (e.g. a `meta_effect` variable `"[?ROOT...GetTokenKey]_subtype"`) is no longer flagged as undefined localisation. It resolves at runtime.
* Built-in game variables like `faction_leader` work without the `var:` prefix instead of being flagged as unset.
* Event and news pictures set through scripted localisation (`picture = "[SomeFunction]"`) are no longer flagged as an unknown sprite.
* Localisation `$...$` references to dynamic modifiers, game objects, and script variables no longer show as undefined. Real typos still do.
* Filepath references with a redundant double slash (`gfx//interface/...`) resolve the way the engine treats them.
* Windows: trigger and effect documentation tooltips (the `###` lines), Ctrl+Click, and validation now work for files whose paths use backslashes.
* Hover tooltips show the current scope at the cursor.
* Hover and Ctrl+Click work on nested `$KEY$` references inside localisation .yml files. Hover shows the referenced entry's text, Ctrl+Click jumps to it.
* A broken rules config is flagged: a `.cwt` rule that references an undefined type, enum, or single_alias reports an error on the offending line.
* Autocomplete on a field key inserts `name =` with the cursor after the `=`, and works on a fresh line after a field again (it was only offering plain word suggestions, most noticeable in shared_focus and focus files).
* Objects whose type declares required localisation are flagged when that loc key is missing, so missing localisation is visible again.

### 1.0.22

* First stable (non-preview) release of CWTools MD Edition.

### 1.0.13-beta

* Fix release pipeline: the staging step referenced a removed `osx-x64` artifact after the macOS build switched to native ARM. Extracted staging into a platform-agnostic script so adding or removing platforms only requires editing the CI matrix.

### 1.0.9-beta

* Bundle the client with esbuild. The vsix now ships two bundles instead of the full `node_modules` tree, dropping it from 353 files to 90 (173 JS files to 2) and speeding up activation.
* Internal cleanup with no user-facing change: removed dead build artifacts and the unused Paket tooling, unified the five host-test configs into one, aligned the toolchain version pins, and moved the build/test helper scripts to TypeScript.

### 1.0.8-beta

* Millennium Dawn fork (CWTools MD Edition). The changes below are relative to upstream 0.10.31.
* Rust language server (cwtools-rs) is the only engine, shipped as a standalone per-platform binary.
* Linux, macOS, and Windows server binaries are packaged into a single vsix.
* Tag-driven release pipeline: push a `v*` tag to build, package, and publish the GitHub release.
* Rebranded to CWTools MD Edition under the `milleniumdawnmodteam` publisher.

### 0.10.31

* Stellaris: Allow "(", ")" as values, to allow parsing (but not proper support for) `@[()]`
* Fix a bug with document symbols

### 0.10.30

* HOI4: Add country_metadata, music, portraits, and sound folders to cache

### 0.10.29

* Add "integrated_dlc" directory

### 0.10.28

* Add basic support for EU5
* Fix DLC references
* Fix completion replacement range

### 0.10.27

* Remove unused config settings
* Added chinese localisation for extension setings and actions
* Various performance improvements

### 0.10.26

* Fix stellaris log parsing
* Fix empty zip crash (thanks @nikitalita!)
* Updated to net9.0 (security + performance)

### 0.10.25

* Add better warning when localisation contains characters that are possibly invalid

### 0.10.24

* Stellaris: Even more optimisation related to scripted_effects/triggers

### 0.10.23

* Stellaris: Reduce CPU usage related to scripted_effects/triggers

### 0.10.22

* Try to reduce CPU usage

### 0.10.21

* Fix extension highlighting

### 0.10.20

* Stellaris: Remove some obsolete validators

### 0.10.19

* Fix default values in settings (vanilla shouldn't validate by default anymore)
* Add new setting for enabling/disabling diagnostic logging from cwtools server
* HOI4: More performance improvements

### 0.10.18

* HOI4: Significant performance improvements
* Stellaris: inline_scripts now show related errors and don't go away when you open the inline_script file

### 0.10.17

* Stellaris: inline_scripts will now show errors caused by params

### 0.10.16

* Stellaris: Fix trigger docs parsing

### 0.10.15

* Stellaris: Add limited (and flawed!) support for inline_scripts

### 0.10.14

* Try and fix osx

### 0.10.13

* Double performance of cwtools

### 0.10.12

* Attempt to fix failure to start extension when a non-script file is open when the extension loads
* Slight performance improvements

### 0.10.11

* EU4: Support global_event_target in localisation commands

### 0.10.10

* Fix EU4 encoding confusion

### 0.10.9

* Support parsing "?=" as an operator

### 0.10.8

* Handle corrupt ZIP files

### 0.10.7

* Rules: Hotfix previous

### 0.10.6

* Rules: support type-based modifiers generated from rules in stellaris

### 0.10.5

* VIC3: support type-based modifiers generated from rules
* VIC3: Warn when a modifier is used but not defined in modifier_types

### 0.10.4

* Rules: Support `replace_scope` on top level type rules

### 0.10.3

* EU4: Add PREV_PREV
* Completion will now wrap items in quotes when necessary
* Fix spurious "tree view" errors

### 0.10.2

* Fix publishing error

### 0.10.1

* Victoria 3: Fix vanilla caching

### 0.10.0

* Victoria 3: Add initial support

### 0.9.16

* Stellaris: Remove obsolete localisation validation
* Stellaris: Add new languages (Korean/Japanese)

### 0.9.15

* Further completion performance improvements
  * If <2000 possible items then full VS Code fuzzy matching will apply
  * If >2000 possible items it will only suggest items where the text so far is contained in the item
* Fix completion for items you are only supposed to have one of
* Stellaris: Support parameter default value syntax on LHS
* Stellaris: Fix some missing underscores in modifiers

### 0.9.14

* Hotfix: Fix completion after tabs

### 0.9.13

* Support alias_key_field in links
* Stellaris: remove old forced scope changes for variable effects

### 0.9.12

* Hotfix: excessive debug logging

### 0.9.11

* Stellaris: Add support for script_value param syntax (value:something|PARAM|Value)
* Stellaris: Add validation for script_value param usage, checking if the param used will cause an error
* Significantly improved performance for completion (most notable in CK3)

### 0.9.10

* Stellaris: Fix auto-generated modifiers

### 0.9.9

* Stellaris: Suppress `[[FLAG]]` errors
* Fix occasional extension corruption

### 0.9.8

* Hotfix: Add prev/this/root/from to completion

### 0.9.7

* Hotfix: Allow "@" variables in value fields

### 0.9.6

* Add intelligent completion for scope/variable dot chains on the RHS
* Add different icons in the completion list for scopes/variables/values
* Add support for Stellaris variables and triggers
* Fix Stellaris script docs parsing

### 0.9.5

* Fix longstanding issues with newer linux distros
* Fix "tree-view" error
* 20-30% performance improvement

### 0.9.4

* Improved modifier support for stellaris
* Event targets in stellaris localisation

### 0.9.3

* Expose localisation links into config files (see stellaris)
* Expose scope groups into config files (see stellaris)

### 0.9.2

* Fix CK3 vanilla cache

### 0.9.1

* Fix CK3 path

### 0.9.0

* Add basic CK3 support
* Add simple CK3 GUI file support

### 0.8.41

* Rules: Add `## error_if_only_match` for custom error messages
* Rules: Add `should_be_used` for types, errors if type not used anywhere (experimental)

### 0.8.40

* Rules: Improve `alias_key_field`
* Rules: Add `variable_field_32` and `int_variable_field_32` for variables limited to 3 decimal places
* Rules: Fix subscopes

### 0.8.39

* Fix formatting on save
* Stellaris: Fix federation and tile scopes

### 0.8.38

* Add a setting for the placeholder localisation text
* Add stellaris federation scope
* Add "Export all types" command

### 0.8.37

* Hotfix redundant OR

### 0.8.36

* Support simple chinese
* Add redundant AND/OR validator to HOI4

### 0.8.35

* Fix random freezing when performing many actions in short succession

### 0.8.34

* Add `only_if_not` option for subtype, to add dependancies on other subtypes
* Fix DLC zips

### 0.8.33

* Add `datetime_field` for `YYYY.MM.DD.HH`
* Support DLC zips
* Support dynamic values, e.g. values that are set with `_@ROOT` and used as `_FRA`
* Support multiple complex enum defs

### 0.8.32

* Remove mixed block valdidator
* Rules: Add support for mandatory quotes in rules
* Rules: Add `localisation_inline` field, which is intended for things like `set_blah_name` where you don't want a quoted loc key.
* Fix HSV/RGB caps

### 0.8.31

* Increase missing quotes to warning
* HOI4: Better handle event_target variables
* HOI4: Increase validate loc character range to include more western
* HOI4: Handle `?` in variables
* HOI4: Support `?10` numbers in loc

### 0.8.30

* Better completion in files such as `on_actions`
* Fix floats formatting
* Supress localisation missing ref errors when dollars are used... as dollars
* HOI4: Handle starting `?` in loc commands
* CK2: Minor fix to titles

### 0.8.29

* Fix saving graph as image
* HOI4: Validate localisation
* Rules: Add `= ignore_field` which will ignore the subtree on the right
* Localisation: Validate that localisation starts and ends with quotes

### 0.8.28

* Significant performance improvement for large mods (30%)
* Support `^` on the LHS
* Rules: Allow `enum[]` in predefined variables
* Misc: Update Libgit2, removing the dependecy on libcurl3 on linux

### 0.8.27

* Add maxfilesize setting
* Improved performance for large files
* Rules: Add better support for flags

### 0.8.26 (skipped 0.8.25)

* Fixes for dynamic predefined values
* Naive support for HOI4 `?`, `^` and quoted scope changes

### 0.8.24

* Rules: Add support for dynamic predefined values (party_popularity@<ideology>)

### 0.8.23

* Imperator: Support jomini interface script structures
* Imperator: Add completion in localisation

### 0.8.22

* Add "Go to definition" for localisation keys
* Rules: Suppport the HOI4 array "^"
* Rules: "Go to definition" and hover works better for complicated types

### 0.8.21

* Rules: Add `## cardinality ~1..2` where the `~` means that values between 0 and 1 only show a warning
* Stellaris: Improved econ category modifiers

### 0.8.20

* Stellaris: Add "stellaris_name_format" rule field for random_names
* Rules: Add "alias_keys_field\[trigger\]"

### 0.8.19

* Hotfix scripted effect param validator performance
* Rules: Standardise path definitions between types and enums

### 0.8.18

* Add document formatting
* Rules: Recursively check subtypes

### 0.8.17

* Intelligently determine errors for scripted effects based on actual usage (Stellaris/EU4)
* Add "Set graph depth" to graphs, controlling how far back links are displayed
* Stellaris: Validate that all economic categories have an ai_budget

### 0.8.16

* Add "zoomSensitivity" setting for graph scroll speed
* Add support for configuring graphs from config files

### 0.8.15

* Significantly improved performance across the board
* Some tweaks to graph display

### 0.8.14

* New feature: Event graphs
Press "Show event graph" in an event file in order to visualise your events
* Add "Save graph to image"
* Add "Save graph to json", as well as "Recreate graph from json"
* Double click on nodes to go to event definition
* Hover over nodes to see defined event targets, flags, etc

### 0.8.13

* Hotfix

### 0.8.12

* Fix EU4 trade node scope
* Better default language settings

### 0.8.11

* Fix EU4 localisation commands

### 0.8.10

* Remove old Stellaris 2.1 validators
* Add warning for "If" without any effects inside it
* Rules: Add support for config defined scopes (which were previously hardcoded)

### 0.8.9

* Vic2: Better Vic2 vanilla detection
* Improved completion and hover for certain types of files (type_per_file = yes)

### 0.8.8

* Rules: support multiple skip_root_key

### 0.8.7

* Support workspaces (opening multiple folders in the same vscode window)
* Opening vanilla files at the same time as your mod no longer causes problems
* F12 (go to definition) on vanilla things in your mod is now safe and will show you the vanilla file!

### 0.8.6

* Bugfix reading log files from rules

### 0.8.5

* Smaller, faster cache files
* Add stellaris 2.3 scopes
* Add stellaris scripted effect params ($PARAM$)

### 0.8.4

* Pre_trigger code actions for stellaris
* Initial Vic2 support
* Add "unique" keyword for rule types that enforces just one definition
* Complex enums now properly recurse

### 0.8.3

* Fix localisation caching for Imperator
* Add configu rule support for "filepath[prefix]" and "ir_family_name_field"

### 0.8.1

* Fix EU4 scopes

### 0.8.0

* Surprise! Day 1 Imperator support!

### 0.7.14

* Update Stellaris to 2.2.6

### 0.7.13

* Fix links

### 0.7.12

* Add support for rule-based event target links in rule config

### 0.7.11

* Minor performance improvements

### 0.7.10

* Add support for event target links in rule config

### 0.7.9

* Hovering over fields will now show documentation where it exists
* Show subtype localisation in tooltips
* Further improvement to CK2 titles
* CK2 provinces

### 0.7.8

* CK2 landed titles

### 0.7.7

* Further improve CK2 localisation
* Add "starts_with" setting for config rule types
* Support multiple "path" settings for config rule types
* Support config rule types localisation being references to loc keys inside

### 0.7.6

* Improve CK2 localisation

### 0.7.5

* Fix CK2 loading
* Only load cached files if necessary
* Add CK2 DNA/Properties

### 0.7.4

* Better handling of changes to localisation files (update validation properly)

### 0.7.3

* Add support for CK2

### 0.7.2

* Validation context switches in localisation
* Reduce errors in debug output

### 0.7.0

* Complete EU4 support
* Prevent validation of vanilla files
* Make errors a little clearer

### 0.6.24

* Add completion for `@` script variables
* Add more detailed localisation in the hover tooltip for types (mainly eu4 for now)
* Sort completion list, moving items used in the same file to the top

### 0.6.23

* Significant performance improvements

### 0.6.22

* Enabled Code Outline

### 0.6.21

* Configure localisation commands from a config file called `localisation.cwt`
* Add modifier categories for HOI4

### 0.6.20

* Support other languages for EU4/HOI4

### 0.6.19

* Fix localisation of types
* Validate on swapping file

### 0.6.18

* Add "manual" setting for "rules_version", which combined with "rules_folder" to use a specific folder for config rules
* Provide completion for "event_target:"
* Add error for localisation that refers to itself
* Add stellaris building cap modifiers

### 0.6.16/17

* Add vanilla caching process for EU4 and HOI4

### 0.6.15

* Performance improvements
* Validation of localisation strings for EU4

### 0.6.14

* Add localisation for EU4/HOI4

### 0.6.13

* Update to 2.2.2

### 0.6.12

* Improved scope checking for effects/trigger/modifiers

### 0.6.11

* Automatically restart on rules update
* Improved validation of flags

### 0.6.10

* Add a warning when a file is opened instead of a mod folder
* Add features for rules: localisation can now be defined on types

### 0.6.9

* Add features for rules: `variable_field`

### 0.6.8

* Add some generated 2.2 modifiers

### 0.6.7

* Update to Stellaris 2.2

### 0.6.6

* Performance hotfix

### 0.6.5

* Add `folders.cwt` to manually override folders to be validated

### 0.6.4

* Fix crash when cachefile missing

### 0.6.3

* Add ability to cache vanilla files for Stellaris/EU4/HOI4 to use instead of embedded files
  Ctrl-Shift-p "cwtools: Generate cache"
* Remove requirement for git
* More fixes
* More hotfixes

### 0.6.2

* Basic HOI4 support

### 0.6.1

* Hotfixes!

### 0.6.0

* Enabled rule-based validation by default. Every file in your mod now gets detailed validation!
* Enabled completion by default. Every file in your mod should get intelligent auto-completion!
* Added auto-updating rules, controlled by the setting `cwtools.rules_version`.

### 0.5.38

* Updated rules
* Potential fix for linux/osx
* Reduced severity of localisation naming validators
* Add `severity` option for rules to manually set the severity of that rule (normally lower, from error to warning)

### 0.5.37

* Improved autocompletion (should now work everywhere)
* Increased resiliancy to errors, now won't restart on error
* Performance improvements

### 0.5.36

* Performance improvements and hotfix

### 0.5.35

* Add "Reload config rules" command to reload config rules

### 0.5.34

* Hotfix vanilla embedded files
* Performance improvements

### 0.5.33

* Fix locale issue with floats
* Fix scope hover info
* Slightly improve startup speed
* Fix crash on tooltip hover
* Add validation of localisation file encoding, header and name

### 0.5.32

* Performance improvements
* Hotfix some rules

### 0.5.31

* Improved config base validation
* Validation of value clauses
* Fix prescripted_countries embedded content
* Include syntax highlighting by default

### 0.5.30

* Update to 2.1.2
* Reduce flag usage to a warning
* Improve flag usage validator coverage
* Add megastructure/planet_class model validator

### 0.5.29

* Add flag usage validator

### 0.5.28

* Update config rules

### 0.5.27

* Fix completion

### 0.5.26

* Update config rules

### 0.5.25

* Add config rules for interface/gfx/sounds/music/fonts
* Add `path_strict` option for types which prevents subfolders being searched
* Add `severity = warning` option for types which reduces errors to warnings
* Add Alliance scope
* Add `percentage` value for config rules

### 0.5.24

* Reduce false-positives for localisation_synced references
* Add remaining missing scope commands
* Update config rules

### 0.5.23

* Add improved redundant AND and OR checks
* Update config rules

### 0.5.22

* Add "Find all references" (currently only works when right clicking on a reference)
* Update config rules with most of A-M

### 0.5.21

* Update config rules

### 0.5.20

* Add "Go to definition" (currently only works for mod defined types)
* Support "FROM" scopes
* Add `replace_scope` for config rules
* Add unnecessary AND validator

### 0.5.19

* Add basic support for HOI4

### 0.5.18

* Enable improved completion by default

### 0.5.17

* Add command "Generate missing loc for all files"

### 0.5.16

* Significantly improved general performance
* Validated anomaly localisation

### 0.5.15

* Fix completion in multi-mod projects
* Improve performance of config based validation
* Fix negative value parsing

### 0.5.14

* Add tile blocker localisation
* Add static_modifier desc localisation
* Add `push_scope` for config rules

### 0.5.13

* Add planet_killer localisation and other validation

### 0.5.12

* Add scope information tooltip
* Add support for `scope` rules
* Update config rules

### 0.5.11

* Update config rules
* Add support for localisation_synced rules

### 0.5.10

* Update config rules
* Add support for <type.subtype>

### 0.5.9

* Update config rules

### 0.5.8

* Add support for 'complex_enum'

### 0.5.7

* Bugfix <types>

### 0.5.6

* Add support for `localisation` value for cwt config

### 0.5.5

* Add support for more complicated keys in aliases for cwt config
* Add support for `type\_key\_filter` on subtypes for cwt config

### 0.5.4

* Add support for multiple rules with the same key for cwt config

### 0.5.3

* Add support for left hand side type values for cwt config (e.g. `<technology> = bool` for `tech_something = yes`)

### 0.5.2

* Add support for left hand side values for cwt config (e.g. `int = { }` for random_list `1 = { }`)

### 0.5.1

* Update config files
* Add support for .cwtools folder with config files in it

### 0.5.0

* Add support for new config file format, see <https://github.com/tboby/cwtools/wiki/.cwt-config-file-guidance>
* Check correct ordering of if/else/else_if

### 0.4.28

* Support opening a folder containing `.mod` files (that isn't the mod folder)
* Remove errors from list when a file is deleted

### 0.4.27

* Add nested if/else effect deprecation warning
* Add temporary if/else effect ambiguity warning

### 0.4.26

* Update to 2.1.0
* Add solar\_system\_initializer star class check
* Add anomaly migration warning
* Update validation to new anomaly format

### 0.4.25

* Add experimental completion

### 0.4.24

* Reduce memory usage
* Support syntax highlighting
* Fix vanilla syntax errors

### 0.4.23

* Add info for "REPLACE_ME" localisation
* Add localisation checks for starbase\_buildings, starbase\_modules, starbase\_types and special\_projects

### 0.4.22

* Sort generate localisation by order in file
* Override trigger\_docs and show error for pop/tile use of set\_variable and similar

### 0.4.21

* Update to stellaris 2.0.4

### 0.4.20

* Improved icon validators
* Ensure a final validation happens after changes stop

### 0.4.19

* Handle mod overwriting of vanilla files
* Add localisation tooltips
* Promote ship design validation from experimental
* Add mesh validation (experimental)
* Add graphical entity validation (experimental)
* Add ship\_size/component/section graphical entity validation (experimental)

### 0.4.18

* Add temporary error for 2.0.2 bug with after
* Add validation of ship designs, check that section slot type and component type match (behind experimental flag)
* Warn if tech has no effect (and has weight > 0)
* Fix .yml parsing bug

### 0.4.14

* Add validation of $refs$ in localisation
* Add validation of [commands] in localisation
* Add a command to create a .csv of all errors
    To use, press ctrl-shift-p, then "write all errors"

### 0.4.13

* Revert a change to localisation parsing

### 0.4.12

* Update to stellaris 2.0.2
* Check for ambiguous use of NOT operators

### 0.4.11

* Add localisation checking for opinion modifiers
* Fix localisation checking for war goals
* Check modifiers for opinion modifiers

### 0.4.10

* Significant performance improvements
* Display syntax errors immediately while validation is ongoing

### 0.4.9

* Add yes/no to autocomplete
* Add weights checking for
  * Event options
  * Agendas
  * Anomalies
  * Ascension perks
  * Bombardment stances
  * Buildings
  * Component templates
  * Country Customization
  * Country types
  * Deposits
  * Edicts
  * Ethics
  * Governments
  * Megastructures
  * Observatation station missions
  * Personalities
  * Planet modifiers
  * Policies
  * Pop faction types
  * Section templates
  * Species rights
  * Starbase buildings
  * Starbase modules
  * Starbase types
  * Technologies
  * Terraform
  * Tile blocks
  * Traditions
  * War goals

### 0.4.8

* Add localisation checking for war goals
* Add localisation checking for custom\_tooltip everywhere

### 0.4.7

* Correctly validate effects/triggers inside if, while and event_targets

### 0.4.6

* Fix bug with event\_target check when you reference an event that doesn't exist

### 0.4.5

* Improve event\_target checking to handle loops (still behind experimental setting)

### 0.4.4

* Add file "ignore" list to filter filenames that won't return validation errors
* Stop validation "random_names" as it's so non-standard

### 0.4.3

* Improve responsiveness of validation when make rapid changes (by only checking the latest version of a file not every changed version)
* Add scripted_effect event_target checking (still behind experimental setting)

### 0.4.2

* Add (experimental) event_target checking (hidden behind experimental flag)
* Add tooltip info for scripted_effects/triggers (taken from comments above definition)

### 0.4.1

* Add (experimental) modifier existence and scope checking for:
  * Buildings
  * Agendas
  * Ascension perks
  * Component templates
  * Edicts
  * Ethics
  * Governments
  * Policies
  * Ship sizes
  * Species rights
  * Starbase buildings
  * Starbase modules
  * Strategic resources
  * Technologies
  * Tradition categories
  * Traditions
  * Traits

### 0.4.0

* Add OSX support
* Update embedded interface to 2.0
* Significantly improve performance for large mods
* Add effect and trigger validation for:
  * Anomalies
  * Armies
  * Ascension perks
  * Bombardment stances
  * Buildable pops
  * Buildings
  * Bypasses
  * Casus belli
  * Diplomatic actions
  * Edicts
  * Ethics
  * Mandates
  * Megastructures
  * Observation stations
  * Personalities
  * Policies
  * Pop faction types
  * Ship sizes
  * Solar system initializers
  * Species rights
  * Starbase buildings
  * Starbase modules
  * Starbase types
  * Start screen messages
  * Subjects
  * System types
  * Technology
  * Terraform
  * Tradition categories
  * Traditions
  * Traits
  * War goals

### 0.3.3

* Fix bug with scope usage through prev
* Add simple scope commands to autocomplete
* Properly parse hsv/rgb with 4 values

### 0.3.2

* Check scope usage through "AND", "OR", etc
* Properly parse files with only values
* Properly parse "rgb"
* Give better feedback for parser errors when there is no matched brace

### 0.3.1

* Update localisation to 2.0

### 0.3.0

* Add simple autocomplete (triggers, effects, and modifiers)
* Add documentation for autocomplete (usage information and supported scopes)
* Add action to generate .yml for missing localisation keys
* Ignore missing keys that are just scripted loc (e.g. "[GetName]")
* Check correct scope of static modifiers use in has_modifier and remove_modifier

### 0.2.19

* Support scripted_variables
* Fix bug with checking variables in nested blocks
* Check correct scope of static modifiers use in add_modifier effects

### 0.2.18

* Add Stellaris 2.0 scopes
* Set 2.0 trigger_docs as default

### 0.2.17

* Check effectFile and textureFile against actual files, throw an error if the file isn't found

### 0.2.16

* Add "cwtools.errors.ignore" setting to allow ignoring of specific error codes
* Handle "hidden" prefix on scopes

### 0.2.15

* Update scope checking to support PREV and check inside scopes
* Check effects and triggers in more parts of events (options, desc triggers)

### 0.2.14

* Add experimental option to enable experimental features
* Added 2.0 effects/triggers behind experimental flag

### 0.2.13

* Check button_effects used in .gui files are defined
* Check spriteTypes used in .gui files are defined

### 0.2.12

* Fix ambient_object localisation checks
* Support recursive triggers and effects

### 0.2.10

* Add localisation_synced checking in events

### 0.2.9

* Add localisation for pop\_faction\_types
  * pft
  * pft plus "_desc"
* Add localisation for static_modifiers
  * modifier
  * modifier plus "_desc"
* Add localisation for spaceport modules
  * "sm_" plus module
* Add localisation for traits
  * trait
  * trait plus "_desc"
* Add localisation for governments
  * government key
  * ruler\_title, ruler\_title\_female, heir\_title, heir\_title\_female
  * civic
  * civic plus "_desc"
  * civic description
* Add localisation for personalities
  * "personality_" plus personality
  * peronality plus "_desc"
* Add localisation for ethics
  * ethics
  * ethics plus "_desc"
* Add localisation for planet_classes
  * planet class
  * planet class plus "_desc"
  * if colonizable
    * planet class plus "_tile"
    * planet class plus "\_tile\_desc"
    * "trait\_" plus planet class plus "\_preference"
    * preference plus "_desc"
    * planet class plus "_habitability"
* Add localisation for edicts
  * "edict\_" plus edict name
  * "edict\_" plus edict name plus "\_desc"
* Add localisation for policies
  * "policy\_" plus policy
  * "policy\_" plus policy plus "\_desc"
  * policy option name
  * policy option name plus "\_desc"
  * policy option flags
* Add more localisation for technology
  * feature_flags
  * feature\_flags + "\_desc"
* Add localisation for section_templates
  * key
* Add localisation for species\_name
  * "\_desc"; "\_plural"; "\_insult\_01"; "\_insult\_plural\_01"; "\_compliment\_01";"\_compliment\_plural\_01";"\_spawn";"\_spawn\_plural";
                                "\_sound\_01";"\_sound\_02";"\_sound\_03";"\_sound\_04";"\_sound\_05";"\_organ";"\_mouth"
* Add localisation for strategic_resources
  * resource
  * resource + "\_desc"

### 0.2.8

* Temporarily remove research leader checks

### 0.2.7

* Add localisation for armies and army_attachments
  * army name
  * army name plus "_plural"
  * army name plus "_desc"
  * attachtment is the same three but starting "army_"
* Add localisation for aura in component_templates
* Add localisation for diplo phrases
* Check technology "research_leader"'s "has\_trait" matches the technology category
* Add localisation for ship_sizes
* Add localisation for pop\_faction\_types
* Add localisation for technology gateway
* Add localisation for species_rights
  * right name
  * right name plus "_tooltip"
  * right name plus "\_tooltip\_delayed"
* Add localisation for map setup_secnarios
* Add localisation for megastructurew
  * megastructure name
  * megastrcture name plus "_DESC"
  * megastructure name plus "\_MEGASTRUCTURE\_DETAILS"
  * megastructure name plsu "\_CONSTRUCTION\_INFO\_DELAYED"

### 0.2.6

* Add more validation for technologies
  * All "research_leader" must have an area, which should match the technology

### 0.2.5

* Add localisation checks for buildings
  * building name
  * build name plus "_desc"
  * all "fail_text" under buildings
* Add localisation checks for component_templates
  * key
* Add localisation checks for traditions
  * use tradition_categories to determine traditions
  * tradition name for all
  * tradition_desc for start + traditions
  * tradition_delayed for traditions
  * tradition_effect for start and finish

### 0.2.4

* Add localisation checks for technology
  * technology name
  * technology name plus "_desc"
  * all "title" and "desc" keys under "prereqfor_desc"
* Add localisation checks for component_sets
  * component\_set's "key", but only is "required\_component\_set" is false
