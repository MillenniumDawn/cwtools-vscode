//! The base game's part of a [`Session`](crate::Session): its definitions, dynamic names,
//! file list and localisation, read from the on-disk cache or from the install.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use cwtools_cache::workspace as workspace_cache;
use cwtools_file_manager::file_manager::{
    DiscoveredFile, FileError, FileKind, FileManager, LayerShadow, ScanBudget,
    discover_packed_paths,
};
use cwtools_file_manager::name_in_pack;
use cwtools_game::constants::Game;
use cwtools_index::vanilla_cache::{self, VanillaCacheAux, VanillaCacheData};
use cwtools_index::{BaseGameFile, BaseGameFiles, FileIndex, TypeIndex, variable_defining_effects};
use cwtools_localization::{Lang, LocIndex};
use cwtools_rules::rules_types::RuleSet;
use cwtools_string_table::string_table::StringTable;

use crate::{
    DiscoveryPolicy, VanillaCacheAuto, VanillaFiles, build_file_index_with_vanilla_shadow,
    load_fresh_vanilla_cache, localisation_paths, open_parse_cache,
    parse_discovered_files_for_index, read_vanilla_loc, replacement_aware_vanilla_fingerprint,
    script_type_paths, search_config_for_paths, vanilla_cache_path, vanilla_walk,
};

/// Read what the install at `dir` defines, without the files that `shadow` hides. Parsed files
/// are kept in the folder `parse_cache` names, for the game it names.
pub fn index_base_game(
    dir: &Path,
    ruleset: &RuleSet,
    table: &StringTable,
    parse_cache: Option<(&Path, &str)>,
    shadow: &LayerShadow,
) -> Result<BaseGameFiles, FileError> {
    let mut base_game = index_scripts(dir, ruleset, table, parse_cache, shadow)?;
    add_files_and_loc(&mut base_game, dir, shadow, None, ScanBudget::default())?;
    Ok(base_game)
}

fn index_scripts(
    dir: &Path,
    ruleset: &RuleSet,
    table: &StringTable,
    parse_cache: Option<(&Path, &str)>,
    shadow: &LayerShadow,
) -> Result<BaseGameFiles, FileError> {
    // Every game has one. A folder inside the game's has scripts too, but not where rules look.
    if dir.is_dir() && !dir.join("common").is_dir() {
        return Err(FileError::NoGameFiles(dir.to_path_buf()));
    }
    let cache = parse_cache.and_then(|(cache_dir, game)| open_parse_cache(cache_dir, game, dir));
    let config = search_config_for_paths(dir, &ruleset.folders, script_type_paths(ruleset));
    let mgr = FileManager::with_string_table(config, table.clone());
    let mut discovered = mgr.discover_files()?;
    let packed = discover_packed_paths(&mgr.config, &[FileKind::Script]);
    for failure in &packed.failures {
        if failure.is_file_count_budget() {
            return Err(FileError::FileCountBudget(dir.to_path_buf()));
        }
        eprintln!(
            "warn: skipping DLC file {}: {}",
            failure.path.display(),
            failure.error
        );
    }
    let mut packed: Vec<_> = packed
        .files
        .into_iter()
        .map(|file| DiscoveredFile {
            path: file.path,
            logical_path: file.root_relative_path,
        })
        .collect();
    for files in [&mut discovered, &mut packed] {
        files.retain(|file| !shadow.hides(&file.logical_path));
    }
    let files = parse_discovered_files_for_index(discovered, table, cache.as_ref(), &mgr.config);
    // Before `?`, so a scan that fails on one file still prunes what it wrote.
    if let Some(cache) = &cache
        && cache.wrote.swap(false, Ordering::Relaxed)
    {
        workspace_cache::prune(&cache.dir, cache.fingerprint);
    }
    let mut files = files?;
    files.extend(mgr.parse_files(packed));
    Ok(BaseGameFiles::collect(
        files,
        ruleset,
        table,
        &variable_defining_effects(ruleset),
        cwtools_validation::subtype_membership_for_instance,
    ))
}

/// Add every file of the install that a script can name, and the localisation keys in
/// `languages`, or in all of them. One walk, so scripts and localisation share the file cap.
fn add_files_and_loc(
    base_game: &mut BaseGameFiles,
    dir: &Path,
    shadow: &LayerShadow,
    languages: Option<&[Lang]>,
    budget: ScanBudget,
) -> Result<(), FileError> {
    let report = vanilla_walk(dir, budget)?;
    let mut file_index = FileIndex::new();
    let paths = report.files.iter().map(|file| &file.root_relative_path);
    file_index.add_paths(paths.filter(|path| !shadow.hides(path)));
    base_game.file_paths = file_index.spellings().map(str::to_string).collect();

    // The walk finds a file of a mounted DLC folder under both of its names.
    let mut loc_files = BTreeMap::new();
    for file in &report.files {
        let path = file.root_relative_path.as_str();
        let game_path = name_in_pack(path).unwrap_or(path);
        if file.kind == FileKind::Localisation && !shadow.hides(game_path) {
            loc_files.insert(file.path.to_string_lossy(), (&file.path, game_path));
        }
    }
    let paths = loc_files.values().map(|(path, _)| path.to_path_buf());
    let loc = read_vanilla_loc(paths.collect(), languages);
    for file in loc.files() {
        if let Some(language) = file.lang {
            let keys = file.entries.iter().map(|entry| entry.key.to_lowercase());
            base_game.files.push(BaseGameFile {
                game_path: loc_files[file.path.as_str()].1.to_string(),
                source: file.path.clone(),
                loc_keys: vec![(language.to_string(), keys.collect())],
                ..BaseGameFile::default()
            });
        }
    }
    Ok(())
}

pub(crate) struct BaseGameLoader<'a> {
    pub game: Game,
    pub game_id: &'a str,
    pub directory: &'a Path,
    pub parent_roots: &'a [PathBuf],
    pub install: Option<&'a Path>,
    /// The base game files a `replace_path` hides. The cache is made for them.
    pub shadow: &'a LayerShadow,
    /// Those and the ones that a file of the mod or of a parent replaces.
    pub replaced: &'a LayerShadow,
    pub ignore_files: &'a [String],
    pub ignore_dirs: &'a [String],
    pub case_sensitive_files: bool,
    pub loc_languages: Option<&'a [Lang]>,
    pub cache_auto: Option<&'a VanillaCacheAuto>,
    pub parse_cache_dir: Option<&'a Path>,
    pub ruleset: &'a RuleSet,
    pub table: &'a StringTable,
}

#[derive(Default)]
pub(crate) struct BaseGame {
    /// The index holds base game data.
    pub loaded: bool,
    /// Something of the base game could not be read.
    pub failed: bool,
    /// The list of files a `filepath` can name is missing entries.
    pub files_incomplete: bool,
    /// Localisation keys by language name, once they are read.
    loc_keys: Option<Vec<(String, Vec<String>)>>,
}

/// Where a freshly built index is saved: the cache file and its fingerprint.
type CacheTarget = Option<(PathBuf, String)>;

impl BaseGameLoader<'_> {
    /// Add the base game to `index`. `cache` is one the caller loaded; without it the managed
    /// cache is tried, then the install.
    pub fn load(&self, cache: Option<BaseGameFiles>, index: &mut TypeIndex) -> BaseGame {
        let mut target = None;
        let cache = cache.or_else(|| {
            let (auto, install) = (self.cache_auto?, self.install?);
            let fingerprint =
                replacement_aware_vanilla_fingerprint(install, self.ruleset, self.shadow);
            let path = vanilla_cache_path(&auto.dir, self.game_id, &fingerprint);
            let cache = (!auto.refresh)
                .then(|| load_fresh_vanilla_cache(&path, self.game_id, &fingerprint))
                .flatten();
            if cache.is_none() {
                target = Some((path, fingerprint));
            }
            cache
        });
        match (cache, self.install) {
            (Some(cache), _) => self.load_cache(cache, index),
            (None, Some(install)) => self.load_install(install, target, index),
            (None, None) => BaseGame::default(),
        }
    }

    fn load_cache(&self, cache: BaseGameFiles, index: &mut TypeIndex) -> BaseGame {
        let mut loaded = BaseGame {
            loaded: true,
            ..BaseGame::default()
        };
        if let Some(install) = self.install.filter(|dir| !dir.is_dir()) {
            loaded.failed = true;
            report_discovery_failure(install, &FileError::MissingRoot(install.to_path_buf()));
        }
        let data = self.merge(cache, index);
        let files = VanillaFiles::Cached(self.game, Cow::Owned(data.file_paths));
        self.build_file_index(files, index, &mut loaded);
        loaded.loc_keys = Some(data.loc_keys);
        loaded
    }

    fn load_install(&self, install: &Path, target: CacheTarget, index: &mut TypeIndex) -> BaseGame {
        let mut loaded = BaseGame::default();
        let mut base_game = match self.index_install(install) {
            Ok(base_game) => base_game,
            Err(error) => {
                loaded.failed = true;
                report_discovery_failure(install, &error);
                return loaded;
            }
        };

        // The cache keeps every language; the session narrows its copy.
        let languages = self.loc_languages.filter(|_| target.is_none());
        let budget = ScanBudget::default();
        match add_files_and_loc(&mut base_game, install, self.shadow, languages, budget) {
            Ok(()) => {
                loaded.loaded = true;
                self.write_cache(&target, &base_game);
            }
            Err(error) => {
                loaded.failed = true;
                eprintln!("error: base-game auxiliary discovery incomplete: {error}");
            }
        }

        let data = self.merge(base_game, index);
        // A failed walk goes back to the install, which reports its own failure.
        let files = if loaded.loaded {
            loaded.loc_keys = Some(data.loc_keys);
            VanillaFiles::Cached(self.game, Cow::Owned(data.file_paths))
        } else {
            VanillaFiles::Install(self.game, install)
        };
        self.build_file_index(files, index, &mut loaded);
        loaded
    }

    /// Add what the mod leaves of the base game to `index`, and return the rest of it.
    fn merge(&self, base_game: BaseGameFiles, index: &mut TypeIndex) -> VanillaCacheAux {
        let VanillaCacheData { per_type, mut aux } =
            base_game.visible(|game_path| self.replaced.hides(game_path));
        index.merge_base_game_with_uris(per_type);
        for name in &aux.var_names {
            index.var_index.add_name(name);
        }
        let values = std::mem::take(&mut aux.complex_enum_values);
        index
            .complex_enum_values
            .merge_file("<vanilla>", values.into_iter().collect());
        let values = std::mem::take(&mut aux.value_set_values);
        index
            .value_set_values
            .merge_file("<vanilla>", values.into_iter().collect());
        index
            .scripted_loc_index
            .set_vanilla_names(&aux.scripted_loc_names);
        index
            .scripted_gui_index
            .set_vanilla_names(&aux.scripted_gui_names);
        aux
    }

    fn index_install(&self, install: &Path) -> Result<BaseGameFiles, FileError> {
        if !install.is_dir() {
            return Err(FileError::MissingRoot(install.to_path_buf()));
        }
        let refresh = self.cache_auto.is_some_and(|auto| auto.refresh);
        let parse_cache = self.parse_cache_dir.filter(|_| !refresh);
        index_scripts(
            install,
            self.ruleset,
            self.table,
            parse_cache.map(|dir| (dir, self.game_id)),
            self.shadow,
        )
    }

    fn write_cache(&self, target: &CacheTarget, base_game: &BaseGameFiles) {
        let Some((path, fingerprint)) = target else {
            return;
        };
        match vanilla_cache::save(base_game, self.game_id, fingerprint, path) {
            Ok(n) => eprintln!(
                "  Cached {} base-game instances to {} ({})",
                n,
                path.display(),
                fingerprint
            ),
            Err(e) => eprintln!(
                "  warn: could not write base-game cache {}: {}",
                path.display(),
                e
            ),
        }
    }

    fn build_file_index(
        &self,
        files: VanillaFiles<'_>,
        index: &mut TypeIndex,
        loaded: &mut BaseGame,
    ) {
        match build_file_index_with_vanilla_shadow(
            self.directory,
            self.parent_roots,
            self.ignore_files,
            self.ignore_dirs,
            files,
            self.case_sensitive_files,
            Some(self.shadow),
        ) {
            Ok(file_index) => index.file_index = file_index,
            Err(error) => {
                eprintln!("error: file index discovery incomplete: {error}");
                loaded.files_incomplete = true;
                loaded.failed = true;
            }
        }
    }

    /// Add the base game's localisation keys to `loc_index`, reading the files when
    /// [`load`](Self::load) did not get to them.
    pub fn merge_loc(&self, loaded: &mut BaseGame, loc_index: &mut LocIndex) {
        if let Some(keys) = loaded.loc_keys.take() {
            let typed: Vec<(Lang, Vec<String>)> = keys
                .into_iter()
                .filter_map(|(name, ks)| Lang::from_name(&name).map(|l| (l, ks)))
                .filter(|(lang, _)| self.loc_languages.is_none_or(|ls| ls.contains(lang)))
                .collect();
            loc_index.merge_cached_keys(typed, self.loc_languages);
            return;
        }
        let Some(install) = self.install else {
            return;
        };
        let paths = match localisation_paths(
            &[install.to_path_buf()],
            &[],
            &[],
            DiscoveryPolicy::Vanilla,
        ) {
            Ok(paths) => paths
                .into_iter()
                .filter(|path| !self.replaced.hides_file_under(install, path))
                .collect(),
            Err(error) => {
                eprintln!("error: base-game localisation discovery incomplete: {error}");
                loaded.failed = true;
                Vec::new()
            }
        };
        let service = read_vanilla_loc(paths, self.loc_languages);
        loc_index.merge_from(&LocIndex::build_keys(&service), self.loc_languages);
    }
}

fn report_discovery_failure(install: &Path, error: &FileError) {
    eprintln!(
        "error: discovery failed for vanilla {}: {}",
        install.display(),
        error
    );
}

#[cfg(test)]
mod tests {
    use cwtools_test_support::write_tree;

    use super::*;

    #[test]
    fn the_file_cap_counts_scripts_and_localisation_but_not_resources() {
        let tmp = write_tree(&[("gfx/a.dds", ""), ("gfx/b.dds", ""), ("gfx/c.dds", "")]);
        let root = tmp.path();
        let listed = |max_files| {
            let budget = ScanBudget {
                max_files,
                ..ScanBudget::default()
            };
            let mut base_game = BaseGameFiles::default();
            add_files_and_loc(&mut base_game, root, &LayerShadow::default(), None, budget)?;
            Ok::<_, FileError>(base_game.file_paths.len())
        };
        assert_eq!(listed(1).unwrap(), 3, "resources are listed past the cap");

        std::fs::create_dir_all(root.join("common")).unwrap();
        std::fs::write(root.join("common/a.txt"), "x").unwrap();
        assert_eq!(listed(1).unwrap(), 4, "an exact cap is complete");
        std::fs::write(root.join("common/b.txt"), "x").unwrap();
        assert!(listed(1).is_err());

        std::fs::remove_file(root.join("common/b.txt")).unwrap();
        std::fs::create_dir_all(root.join("localisation")).unwrap();
        let loc = root.join("localisation/a_l_english.yml");
        std::fs::write(loc, "l_english:\n key:0 \"hi\"\n").unwrap();
        assert!(
            listed(1).is_err(),
            "script and loc files share one file cap"
        );
        assert_eq!(listed(2).unwrap(), 5);
    }
}
