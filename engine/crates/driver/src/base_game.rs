//! The base game's part of a [`Session`](crate::Session): its definitions, dynamic names,
//! file list and localisation, read from the on-disk cache or from the install.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use cwtools_file_manager::file_manager::{FileError, LayerShadow, ScanBudget};
use cwtools_game::constants::Game;
use cwtools_index::TypeIndex;
use cwtools_index::vanilla_cache::VanillaCacheData;
use cwtools_localization::{Lang, LocIndex, LocService};
use cwtools_rules::rules_types::RuleSet;
use cwtools_string_table::string_table::StringTable;

use crate::{
    DiscoveryPolicy, VanillaCacheAuto, VanillaFiles, build_file_index_with_vanilla_shadow,
    filter_vanilla_index, index_game_dir_with_parse_cache_and_shadow, index_game_dir_with_shadow,
    load_fresh_vanilla_cache, localisation_paths, read_vanilla_loc,
    replacement_aware_vanilla_fingerprint, vanilla_cache_aux, vanilla_cache_path,
    vanilla_loc_paths, vanilla_walk, write_vanilla_cache_checked,
};

pub(crate) struct BaseGameLoader<'a> {
    pub game: Game,
    pub game_id: &'a str,
    pub directory: &'a Path,
    pub parent_roots: &'a [PathBuf],
    pub install: Option<&'a Path>,
    pub shadow: &'a LayerShadow,
    pub ignore_files: &'a [String],
    pub ignore_dirs: &'a [String],
    pub case_sensitive_files: bool,
    pub loc_languages: Option<&'a [Lang]>,
    pub cache_auto: Option<&'a VanillaCacheAuto>,
    pub parse_cache_dir: Option<&'a Path>,
    pub ruleset: &'a RuleSet,
    pub table: &'a StringTable,
    pub var_effects: &'a HashSet<String>,
}

#[derive(Default)]
pub(crate) struct BaseGame {
    /// The index holds base game data.
    pub loaded: bool,
    /// Something of the base game could not be read.
    pub failed: bool,
    /// The list of files a `filepath` can name is missing entries.
    pub files_incomplete: bool,
    loc: BaseGameLoc,
}

#[derive(Default)]
enum BaseGameLoc {
    #[default]
    Unread,
    /// Keys by language name, from the cache.
    CachedKeys(Vec<(String, Vec<String>)>),
    Read(LocService),
}

/// Where a freshly built index is saved: the cache file and its fingerprint.
type CacheTarget = Option<(PathBuf, String)>;

impl BaseGameLoader<'_> {
    /// Add the base game to `index`. `cache` is one the caller loaded; without it the managed
    /// cache is tried, then the install.
    pub fn load(&self, cache: Option<VanillaCacheData>, index: &mut TypeIndex) -> BaseGame {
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

    fn load_cache(&self, cache: VanillaCacheData, index: &mut TypeIndex) -> BaseGame {
        let mut loaded = BaseGame {
            loaded: true,
            ..BaseGame::default()
        };
        if let Some(install) = self.install.filter(|dir| !dir.is_dir()) {
            loaded.failed = true;
            report_discovery_failure(install, &FileError::MissingRoot(install.to_path_buf()));
        }
        index.merge_base_game_with_uris(match self.install {
            Some(install) => filter_vanilla_index(cache.per_type, install, self.shadow),
            None => cache.per_type,
        });
        let aux = cache.aux;
        for name in &aux.var_names {
            index.var_index.add_name(name);
        }
        let files = VanillaFiles::Cached(self.game, Cow::Owned(aux.file_paths));
        self.build_file_index(files, index, &mut loaded);
        index.complex_enum_values.merge_file(
            "<vanilla-cache>",
            aux.complex_enum_values.into_iter().collect(),
        );
        index.value_set_values.merge_file(
            "<vanilla-cache>",
            aux.value_set_values.into_iter().collect(),
        );
        index
            .scripted_loc_index
            .set_vanilla_names(&aux.scripted_loc_names);
        index
            .scripted_gui_index
            .set_vanilla_names(&aux.scripted_gui_names);
        loaded.loc = BaseGameLoc::CachedKeys(aux.loc_keys);
        loaded
    }

    fn load_install(&self, install: &Path, target: CacheTarget, index: &mut TypeIndex) -> BaseGame {
        let mut loaded = BaseGame::default();
        let install_index = match self.index_install(install) {
            Ok(install_index) => install_index,
            Err(error) => {
                loaded.failed = true;
                report_discovery_failure(install, &error);
                return loaded;
            }
        };

        // One walk and one localisation read feed the cache, the file index and
        // the session (#1369).
        let mut walked_paths = None;
        match vanilla_walk(install, ScanBudget::default()) {
            Ok(report) => {
                loaded.loaded = true;
                let loc_paths = vanilla_loc_paths(&report, install, Some(self.shadow));
                let loc = if target.is_some() {
                    // The cache keeps every language; the session narrows its copy.
                    let mut loc = read_vanilla_loc(loc_paths, None, Some(self.game));
                    let aux = vanilla_cache_aux(&report, &loc, &install_index, Some(self.shadow));
                    self.write_cache(&target, &install_index, Ok(aux));
                    if let Some(langs) = self.loc_languages {
                        loc.retain_languages(langs);
                    }
                    loc
                } else {
                    read_vanilla_loc(loc_paths, self.loc_languages, Some(self.game))
                };
                loaded.loc = BaseGameLoc::Read(loc);
                walked_paths = Some(
                    report
                        .files
                        .into_iter()
                        .map(|file| file.root_relative_path)
                        .collect(),
                );
            }
            Err(error) => {
                loaded.failed = true;
                eprintln!("error: base-game auxiliary discovery incomplete: {error}");
                self.write_cache(&target, &install_index, Err(error));
            }
        }

        index.var_index.merge(&install_index.var_index);
        index.complex_enum_values.merge_file(
            "<vanilla-dynamic>",
            install_index
                .complex_enum_values
                .export()
                .into_iter()
                .collect(),
        );
        index.value_set_values.merge_file(
            "<vanilla-dynamic>",
            install_index
                .value_set_values
                .export()
                .into_iter()
                .collect(),
        );
        let names: Vec<String> = install_index
            .scripted_loc_index
            .names()
            .map(str::to_string)
            .collect();
        index.scripted_loc_index.set_vanilla_names(&names);
        let names: Vec<String> = install_index
            .scripted_gui_index
            .names()
            .map(str::to_string)
            .collect();
        index.scripted_gui_index.set_vanilla_names(&names);
        index.merge_base_game_with_uris(filter_vanilla_index(
            install_index.into_map(),
            install,
            self.shadow,
        ));
        // A failed walk goes back to the install, which reports its own failure.
        let files = match walked_paths {
            Some(paths) => VanillaFiles::Cached(self.game, Cow::Owned(paths)),
            None => VanillaFiles::Install(self.game, install),
        };
        self.build_file_index(files, index, &mut loaded);
        loaded
    }

    fn index_install(&self, install: &Path) -> Result<TypeIndex, FileError> {
        if !install.is_dir() {
            return Err(FileError::MissingRoot(install.to_path_buf()));
        }
        let refresh = self.cache_auto.is_some_and(|auto| auto.refresh);
        match self.parse_cache_dir {
            Some(cache_dir) if !refresh => index_game_dir_with_parse_cache_and_shadow(
                install,
                self.ruleset,
                self.table,
                self.var_effects,
                cache_dir,
                self.game_id,
                self.shadow,
            ),
            _ => index_game_dir_with_shadow(
                install,
                self.ruleset,
                self.table,
                self.var_effects,
                self.shadow,
            ),
        }
    }

    fn write_cache(
        &self,
        target: &CacheTarget,
        install_index: &TypeIndex,
        aux: Result<cwtools_index::vanilla_cache::VanillaCacheAux, FileError>,
    ) {
        let Some((path, fingerprint)) = target else {
            return;
        };
        match write_vanilla_cache_checked(install_index, self.game_id, fingerprint, path, aux) {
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
        let service = match std::mem::take(&mut loaded.loc) {
            BaseGameLoc::CachedKeys(keys) => {
                let typed: Vec<(Lang, Vec<String>)> = keys
                    .into_iter()
                    .filter_map(|(name, ks)| Lang::from_name(&name).map(|l| (l, ks)))
                    .filter(|(lang, _)| self.loc_languages.is_none_or(|ls| ls.contains(lang)))
                    .collect();
                loc_index.merge_cached_keys(typed, self.loc_languages);
                return;
            }
            BaseGameLoc::Read(service) => service,
            BaseGameLoc::Unread => {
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
                        .filter(|path| !self.shadow.hides_file_under(install, path))
                        .collect(),
                    Err(error) => {
                        eprintln!("error: base-game localisation discovery incomplete: {error}");
                        loaded.failed = true;
                        Vec::new()
                    }
                };
                read_vanilla_loc(paths, self.loc_languages, Some(self.game))
            }
        };
        let base_game = LocIndex::build_scoped(&service, None);
        loc_index.merge_from(&base_game, self.loc_languages);
    }
}

fn report_discovery_failure(install: &Path, error: &FileError) {
    eprintln!(
        "error: discovery failed for vanilla {}: {}",
        install.display(),
        error
    );
}
