//! What the base game defines, file by file. A mod's own file replaces the base game file with
//! the same path, so the names can only be put together once the mod is known.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use cwtools_file_manager::{ParsedFile as DiscoveredScript, name_in_pack};
use cwtools_parser::ast::ParsedFile;
use cwtools_rules::rules_types::RuleSet;
use cwtools_string_table::string_table::StringTable;

use crate::vanilla_cache::{VanillaCacheAux, VanillaCacheData};
use crate::{
    FileSymbols, SubtypeCollector, TypeIndex, TypeInstance, VarIndex,
    collect_type_instances_with_subtypes,
};

/// What one script or localisation file defines.
#[derive(Clone, Debug, Default, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct BaseGameFile {
    /// Where the file is on disk.
    pub source: String,
    /// What the game calls it, such as `events/a.txt`, also where a DLC pack holds the file.
    pub game_path: String,
    pub instances: Vec<(String, Vec<TypeInstance>)>,
    pub loc_keys: Vec<(String, Vec<String>)>,
    pub var_names: Vec<String>,
    pub complex_enum_values: Vec<(String, Vec<String>)>,
    pub value_set_values: Vec<(String, Vec<String>)>,
    pub scripted_loc_names: Vec<String>,
    pub scripted_gui_names: Vec<String>,
}

#[derive(Clone, Debug, Default, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct BaseGameFiles {
    pub files: Vec<BaseGameFile>,
    /// Every file a script can name, spelled as on disk.
    pub file_paths: Vec<String>,
}

impl BaseGameFile {
    fn defines_nothing(&self) -> bool {
        self.instances.is_empty()
            && self.loc_keys.is_empty()
            && self.var_names.is_empty()
            && self.complex_enum_values.is_empty()
            && self.value_set_values.is_empty()
            && self.scripted_loc_names.is_empty()
            && self.scripted_gui_names.is_empty()
    }
}

impl BaseGameFiles {
    pub fn collect(
        scripts: impl IntoIterator<Item = DiscoveredScript>,
        ruleset: &RuleSet,
        table: &StringTable,
        var_effects: &HashSet<String>,
        subtypes: SubtypeCollector,
    ) -> Self {
        use rayon::prelude::*;

        let scripts: Vec<DiscoveredScript> = scripts.into_iter().collect();
        let symbols: Vec<(String, String, FileSymbols)> = scripts
            .into_par_iter()
            .map(|file| {
                let source = cwtools_file_manager::path_identity(&file.path).into_owned();
                // Workspace-scan files, always parsed on the base table.
                let ast = ParsedFile::new(file.arena, file.root_children, vec![]);
                let path = file.logical_path.as_str();
                let types =
                    collect_type_instances_with_subtypes(ruleset, &ast, path, table, subtypes);
                let symbols =
                    FileSymbols::collect(ruleset, &ast, path, table, Some(var_effects), types);
                let game_path = name_in_pack(path).unwrap_or(path).to_string();
                (source, game_path, symbols)
            })
            .collect();

        let mut files = Vec::with_capacity(symbols.len());
        let mut positions = HashMap::with_capacity(symbols.len());
        // A subtype can hang on an instance of another file, so those are settled together.
        let mut index = TypeIndex::new();
        for (source, game_path, symbols) in symbols {
            let types = FileSymbols {
                types: symbols.types,
                ..FileSymbols::default()
            };
            index.merge_file_symbols(&source, types, false);
            positions.insert(source.clone(), files.len());
            let variables = symbols.variables.iter();
            files.push(BaseGameFile {
                source,
                game_path,
                var_names: once_each(variables.map(|variable| VarIndex::normalize(&variable.name))),
                complex_enum_values: lists(symbols.complex_enum_values),
                value_set_values: lists(symbols.value_sets),
                scripted_loc_names: once_each(symbols.scripted_locs),
                scripted_gui_names: once_each(symbols.scripted_guis),
                ..BaseGameFile::default()
            });
        }
        index.materialize_derived();
        for (type_name, instances) in index.into_map() {
            for (source, instance) in instances {
                let file = &mut files[positions[source.as_ref()]];
                match file.instances.last_mut() {
                    Some((name, of_type)) if *name == type_name => of_type.push(instance),
                    _ => file
                        .instances
                        .push((type_name.clone(), Vec::from([instance]))),
                }
            }
        }
        files.retain(|file| !file.defines_nothing());
        Self {
            files,
            file_paths: Vec::new(),
        }
    }

    pub fn instance_count(&self) -> usize {
        let of_types = self.files.iter().flat_map(|file| &file.instances);
        of_types.map(|(_, instances)| instances.len()).sum()
    }

    pub fn loc_language_count(&self) -> usize {
        let keys = self.files.iter().flat_map(|file| &file.loc_keys);
        keys.map(|(language, _)| language)
            .collect::<HashSet<_>>()
            .len()
    }

    /// What is left when a mod replaces the files whose game path `replaced` accepts.
    pub fn visible(self, replaced: impl Fn(&str) -> bool) -> VanillaCacheData {
        let mut per_type: HashMap<String, Vec<(Arc<str>, TypeInstance)>> = HashMap::new();
        // A key is hardly ever in two files, and the list is long: repeats stay.
        let mut loc_keys: HashMap<String, Vec<String>> = HashMap::new();
        let mut complex_enum_values: HashMap<String, HashSet<String>> = HashMap::new();
        let mut value_set_values: HashMap<String, HashSet<String>> = HashMap::new();
        let mut var_names = HashSet::new();
        let mut scripted_loc_names = HashSet::new();
        let mut scripted_gui_names = HashSet::new();
        for file in self.files {
            if replaced(&file.game_path) {
                continue;
            }
            let source: Arc<str> = Arc::from(file.source);
            for (type_name, instances) in file.instances {
                let instances = instances.into_iter().map(|i| (Arc::clone(&source), i));
                per_type.entry(type_name).or_default().extend(instances);
            }
            for (language, keys) in file.loc_keys {
                loc_keys.entry(language).or_default().extend(keys);
            }
            for (name, values) in file.complex_enum_values {
                complex_enum_values.entry(name).or_default().extend(values);
            }
            for (name, values) in file.value_set_values {
                value_set_values.entry(name).or_default().extend(values);
            }
            var_names.extend(file.var_names);
            scripted_loc_names.extend(file.scripted_loc_names);
            scripted_gui_names.extend(file.scripted_gui_names);
        }
        VanillaCacheData {
            per_type,
            aux: VanillaCacheAux {
                loc_keys: loc_keys.into_iter().collect(),
                file_paths: self.file_paths,
                var_names: var_names.into_iter().collect(),
                complex_enum_values: lists(complex_enum_values),
                value_set_values: lists(value_set_values),
                scripted_loc_names: scripted_loc_names.into_iter().collect(),
                scripted_gui_names: scripted_gui_names.into_iter().collect(),
            },
        }
    }
}

fn once_each(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let names: HashSet<String> = names.into_iter().collect();
    names.into_iter().collect()
}

fn lists<L: IntoIterator<Item = String>>(sets: HashMap<String, L>) -> Vec<(String, Vec<String>)> {
    let list = |(name, values)| (name, once_each(values));
    sets.into_iter().map(list).collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use cwtools_parser::parser::parse_string;
    use cwtools_rules::rules_converter::ast_to_ruleset;

    use super::*;

    const RULES: &str = r#"
types = { type[thing] = { path = "game/common/things" } }
enums = { complex_enum[stat] = { path = "game/common/stats" name = { enum_name = scalar } } }
alias[effect:set_flag] = value_set[flag]
alias[effect:set_variable] = { value_set[variable] = scalar }
"#;

    fn collect(scripts: &[(PathBuf, &str, &str)]) -> BaseGameFiles {
        let table = StringTable::new();
        let ruleset = ast_to_ruleset(&parse_string(RULES, &table), &table);
        let scripts = scripts.iter().map(|(path, logical_path, text)| {
            let parsed = parse_string(text, &table);
            DiscoveredScript {
                path: path.clone(),
                logical_path: logical_path.to_string(),
                arena: parsed.arena,
                root_children: parsed.root_children,
                errors: parsed.errors,
            }
        });
        let var_effects = crate::variable_defining_effects(&ruleset);
        let no_subtypes: SubtypeCollector = |_, _, _, _, _| {};
        BaseGameFiles::collect(scripts, &ruleset, &table, &var_effects, no_subtypes)
    }

    fn names(names: impl IntoIterator<Item = String>) -> Vec<String> {
        let mut names: Vec<String> = names.into_iter().collect();
        names.sort();
        names
    }

    /// The names of `kind` with the file that each instance is from.
    fn things(data: &VanillaCacheData) -> Vec<String> {
        let things = data.per_type.get("thing").into_iter().flatten();
        names(things.map(|(source, thing)| format!("{} {source}", thing.name)))
    }

    fn values(lists: &[(String, Vec<String>)], name: &str) -> Vec<String> {
        let list = lists.iter().find(|(list, _)| list == name);
        names(list.into_iter().flat_map(|(_, values)| values.clone()))
    }

    #[test]
    fn a_replaced_file_takes_only_the_names_no_other_file_has() {
        let mut base_game = collect(&[
            (
                "a".into(),
                "common/things/a.txt",
                "only_a = { set_flag = flag_a set_variable = { var_a = 1 } }
                 both = { set_flag = flag_both set_variable = { var_both = 1 } }",
            ),
            (
                "b".into(),
                "common/things/b.txt",
                "only_b = { set_flag = flag_b set_variable = { var_b = 1 } }
                 both = { set_flag = flag_both set_variable = { var_both = 1 } }",
            ),
            ("s".into(), "common/stats/s.txt", "stats = { speed = 1 }"),
            (
                "l".into(),
                "common/scripted_localisation/l.txt",
                "defined_text = { name = GetIt }",
            ),
            (
                "g".into(),
                "common/scripted_guis/g.txt",
                "scripted_gui = { a = { effects = { it_click = { } } } }",
            ),
        ]);
        base_game.files.push(BaseGameFile {
            game_path: "localisation/a_l_english.yml".into(),
            loc_keys: vec![("english".into(), vec!["key_a".into()])],
            ..BaseGameFile::default()
        });
        base_game.file_paths = vec!["common/things/a.txt".into()];

        let all = base_game.clone().visible(|_| false);
        assert_eq!(things(&all), ["both a", "both b", "only_a a", "only_b b"]);
        assert_eq!(
            values(&all.aux.value_set_values, "flag"),
            ["flag_a", "flag_b", "flag_both"]
        );
        assert_eq!(names(all.aux.var_names), ["var_a", "var_b", "var_both"]);
        assert_eq!(values(&all.aux.complex_enum_values, "stat"), ["speed"]);
        assert_eq!(all.aux.scripted_loc_names, ["GetIt"]);
        assert_eq!(all.aux.scripted_gui_names, ["it_click"]);
        assert_eq!(values(&all.aux.loc_keys, "english"), ["key_a"]);

        let left = base_game
            .clone()
            .visible(|path| path == "common/things/a.txt");
        assert_eq!(things(&left), ["both b", "only_b b"]);
        assert_eq!(
            values(&left.aux.value_set_values, "flag"),
            ["flag_b", "flag_both"]
        );
        assert_eq!(names(left.aux.var_names), ["var_b", "var_both"]);
        assert_eq!(
            left.aux.file_paths,
            ["common/things/a.txt"],
            "the file is still there"
        );

        let left = base_game.visible(|path| !path.starts_with("common/things/"));
        assert_eq!(values(&left.aux.complex_enum_values, "stat"), [""; 0]);
        assert_eq!(left.aux.scripted_loc_names, [""; 0]);
        assert_eq!(left.aux.scripted_gui_names, [""; 0]);
        assert_eq!(values(&left.aux.loc_keys, "english"), [""; 0]);
    }

    #[test]
    fn a_file_in_a_dlc_pack_goes_by_its_name_in_the_game() {
        let base_game = collect(&[(
            "dlc/dlc001/common/things/a.txt".into(),
            "dlc/dlc001/common/things/a.txt",
            "a = { }",
        )]);
        assert_eq!(base_game.files[0].game_path, "common/things/a.txt");
        assert_eq!(base_game.files[0].source, "dlc/dlc001/common/things/a.txt");
    }

    #[test]
    fn files_without_a_name_are_left_out() {
        let base_game = collect(&[
            ("a".into(), "common/things/a.txt", "# nothing"),
            ("b".into(), "common/things/b.txt", "b = { }"),
        ]);
        let paths: Vec<_> = base_game.files.iter().map(|file| &file.game_path).collect();
        assert_eq!(paths, ["common/things/b.txt"]);
        assert_eq!(base_game.instance_count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn paths_that_only_look_the_same_stay_apart() {
        use std::os::unix::ffi::OsStringExt;

        let path = |bytes: &[u8]| PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec()));
        let (first, second) = (path(b"/game/\x80.txt"), path(b"/game/\x81.txt"));
        assert_eq!(first.to_string_lossy(), second.to_string_lossy());

        let base_game = collect(&[
            (first.clone(), "common/things/first.txt", "first = { }"),
            (second.clone(), "common/things/second.txt", "second = { }"),
        ]);
        let id = |path| cwtools_file_manager::path_identity(path).into_owned();
        assert_eq!(
            things(&base_game.visible(|_| false)),
            names([
                format!("first {}", id(&first)),
                format!("second {}", id(&second))
            ])
        );
    }
}
