//! Load-and-validate pipeline shared by the CLI and the LSP. `Session` is the CLI's
//! batch path; the LSP keeps its own incremental state and calls the helpers here.
//! Parent-layer discovery lives in `parent_discovery`, reexported below so both
//! front ends keep naming one path.

mod parent_discovery;
pub mod parent_mods;
mod province_map;

pub use province_map::{
    province_map_file, province_snapshot, read_province_map, uses_province_map,
};

pub use parent_discovery::{
    ContinuedScan, discover_parent_localisation_files_with_budget,
    discover_parent_script_files_sharing, visible_parent_files,
};
use parent_discovery::{
    ParentDiscoveryStatus, discover_parent_localisation_files_inner,
    discover_parent_script_files_inner,
};

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub mod diagnostic_hash;

use cwtools_cache::workspace::{self as workspace_cache, SourceCacheKey};
use cwtools_file_manager::file_manager::{
    DirectoryType, DiscoveredFile, DiscoveredPath, DiscoveryReport, FileError, FileKind,
    FileManager, FileManagerConfig, LayerShadow, ScanBudget, ScanBytes, classify_directory,
    discover_paths, discover_paths_multi_mod, read_text_reserved,
};
use cwtools_file_manager::read_text;
use cwtools_game::constants::Game;
use cwtools_game::scope_registry::ScopeRegistry;
use cwtools_index::vanilla_cache::{self, VanillaCacheData};
use cwtools_index::{
    CollectedVariablesAndValueSets, FileIndex, TypeIndex, collect_type_instances_with_subtypes,
    collect_variables_and_value_sets, index_discovered_files, variable_defining_effects,
};
use cwtools_localization::{Lang, LocDiagnostic, LocIndex, LocService};
use cwtools_parser::ast::{ParseError, ParsedFile};
use cwtools_parser::parser::parse_string_without_comments;
use cwtools_rules::rules_types::RuleSet;
use cwtools_rules::ruleset_loader::{
    RuleParseError, load_ruleset_from_dir, load_ruleset_from_file, load_ruleset_from_file_typed,
};
use cwtools_string_table::string_table::StringTable;
use cwtools_validation::inline_ignore::extract_inline_ignored_codes;
use cwtools_validation::per_game::hoi4::check_province_coverage;
use cwtools_validation::references::{UsedInstances, check_unused_instances, needs_use_tracking};
use cwtools_validation::{
    ErrorSeverity, FilePaths, InlineScripts, Prepared, ValidationError, build_modifier_keys,
    build_scope_registry_arc, checks_from_env, validate_prepared, validate_prepared_tracking_uses,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveryPolicy {
    Workspace,
    Vanilla,
}

pub struct WorkspaceDiscoveryRequest {
    pub roots: Vec<PathBuf>,
    pub kinds: Vec<FileKind>,
    pub config: FileManagerConfig,
    pub policy: DiscoveryPolicy,
}

pub struct SourceFile {
    pub path: PathBuf,
    pub logical_path: String,
    fingerprint: SourceFingerprint,
}

#[derive(Clone, PartialEq, Eq)]
struct SourceFingerprint {
    metadata: Option<SourceCacheKey>,
    content_hash: Option<u64>,
    source_size: u64,
}

struct ParsedFileSource {
    path: PathBuf,
    logical_path: String,
    parsed: ParsedFile,
    fingerprint: SourceFingerprint,
}

struct LoadedParse {
    parsed: ParsedFile,
    fingerprint: SourceFingerprint,
}

struct ParseCache {
    dir: PathBuf,
    fingerprint: u64,
    wrote: AtomicBool,
}

struct ParseReadBudget<'a> {
    max_file_size: u64,
    max_scan_bytes: u64,
    bytes: &'a ScanBytes,
    incomplete: &'a AtomicBool,
}

#[derive(Clone, Copy)]
enum ParseCacheUse {
    Full,
    Index,
}

fn open_parse_cache(cache_dir: &Path, game: &str, root: &Path) -> Option<ParseCache> {
    let fingerprint = workspace_cache::settings_fingerprint(game, root);
    match workspace_cache::validate_or_clear(cache_dir, fingerprint) {
        Ok(_) => Some(ParseCache {
            dir: cache_dir.to_path_buf(),
            fingerprint,
            wrote: AtomicBool::new(false),
        }),
        Err(error) => {
            eprintln!(
                "warn: parse cache unavailable at {}: {}",
                cache_dir.display(),
                error
            );
            None
        }
    }
}

fn load_or_parse(
    path: &Path,
    table: &StringTable,
    cache: Option<&ParseCache>,
    cache_use: ParseCacheUse,
    read_budget: Option<&ParseReadBudget>,
    snapshot_size: Option<u64>,
) -> Result<Option<LoadedParse>, FileError> {
    // Charge the source size before either reading it or accepting a metadata
    // cache hit. A bounded cold read may not exceed this reservation if the
    // file grows while the scan is in progress.
    let bounded = read_budget.is_some() || snapshot_size.is_some();
    let source = if bounded {
        Some(std::fs::metadata(path)?)
    } else {
        std::fs::metadata(path).ok()
    };
    let source_size = source.as_ref().map_or(0, std::fs::Metadata::len);
    if let Some(budget) = read_budget {
        if source_size > budget.max_file_size {
            return Err(FileError::OverLimit {
                path: path.to_path_buf(),
                limit: budget.max_file_size,
            });
        }
        if !budget.bytes.try_reserve(source_size, budget.max_scan_bytes) {
            budget.incomplete.store(true, Ordering::Relaxed);
            eprintln!(
                "warn: skipping {}: scan byte budget exceeded",
                path.display()
            );
            return Ok(None);
        }
    } else if snapshot_size.is_some_and(|size| size != source_size) {
        return Err(FileError::Io(std::io::Error::other(
            "source changed during scan",
        )));
    }
    // Look up the exact snapshot used for the size check. Both loads confirm
    // the key against the source again after reading the cached tree.
    let lookup_key = source
        .as_ref()
        .map(|source| workspace_cache::source_cache_key_from_metadata(path, source));
    if let (Some(cache), Some(key)) = (cache, lookup_key.as_ref()) {
        let cached = match cache_use {
            ParseCacheUse::Full => {
                workspace_cache::load_path_with_key(&cache.dir, cache.fingerprint, path, key, table)
                    .map(|(parsed, _)| parsed)
            }
            ParseCacheUse::Index => workspace_cache::load_path_for_index_with_key(
                &cache.dir,
                cache.fingerprint,
                path,
                key,
                table,
            ),
        };
        if let Some(parsed) = cached {
            return Ok(Some(LoadedParse {
                parsed,
                fingerprint: SourceFingerprint {
                    metadata: lookup_key,
                    content_hash: None,
                    source_size,
                },
            }));
        }
    }

    // A miss can mean the source changed during the cache read. Fingerprint
    // the cold read separately, still enforcing the original reservation.
    let metadata = workspace_cache::source_cache_key(path);
    let text = if bounded {
        let (text, read) = read_text_reserved(path, source_size)?;
        if read != source_size || workspace_cache::source_cache_key(path) != lookup_key {
            return Err(FileError::Io(std::io::Error::other(
                "source changed during scan",
            )));
        }
        text
    } else {
        read_text(path)?
    };
    let use_content_cache = !workspace_cache::PATH_METADATA_CACHE_SUPPORTED || metadata.is_none();
    let cached = if use_content_cache {
        cache.and_then(|cache| match cache_use {
            ParseCacheUse::Full => {
                workspace_cache::load(&cache.dir, cache.fingerprint, &text, table)
            }
            ParseCacheUse::Index => {
                workspace_cache::load_for_index(&cache.dir, cache.fingerprint, &text, table)
            }
        })
    } else {
        None
    };
    let cache_hit = cached.is_some();
    let parsed = match cached {
        Some(parsed) => parsed,
        None => parse_string_without_comments(&text, table),
    };
    let metadata =
        metadata.filter(|key| workspace_cache::source_cache_key(path).as_ref() == Some(key));
    if let Some(cache) = cache
        && !cache_hit
    {
        if let Some(source_key) = metadata.as_ref()
            && workspace_cache::PATH_METADATA_CACHE_SUPPORTED
        {
            let source =
                workspace_cache::SourceMeta::new(&text, extract_inline_ignored_codes(&text));
            workspace_cache::store_path(
                &cache.dir,
                cache.fingerprint,
                path,
                source_key,
                &parsed,
                &source,
                table,
            );
            cache.wrote.store(true, Ordering::Relaxed);
        } else {
            workspace_cache::store(&cache.dir, cache.fingerprint, &text, &parsed, table);
            cache.wrote.store(true, Ordering::Relaxed);
        }
    }
    Ok(Some(LoadedParse {
        parsed,
        fingerprint: SourceFingerprint {
            metadata,
            content_hash: use_content_cache.then(|| workspace_cache::content_hash(&text)),
            source_size,
        },
    }))
}

fn parse_discovered_files(
    files: Vec<DiscoveredFile>,
    table: &StringTable,
    cache: Option<&ParseCache>,
    read_budget: &ParseReadBudget,
) -> Vec<ParsedFileSource> {
    use rayon::prelude::*;

    files
        .into_par_iter()
        .filter_map(|file| {
            match load_or_parse(
                &file.path,
                table,
                cache,
                ParseCacheUse::Full,
                Some(read_budget),
                None,
            ) {
                Ok(Some(loaded)) => Some(ParsedFileSource {
                    path: file.path,
                    logical_path: file.logical_path,
                    parsed: loaded.parsed,
                    fingerprint: loaded.fingerprint,
                }),
                Ok(None) => None,
                Err(error) => {
                    read_budget.incomplete.store(true, Ordering::Relaxed);
                    eprintln!("warn: skipping {}: {}", file.path.display(), error);
                    None
                }
            }
        })
        .collect()
}

fn parse_discovered_files_for_index(
    files: Vec<DiscoveredFile>,
    table: &StringTable,
    cache: Option<&ParseCache>,
    config: &FileManagerConfig,
) -> Result<Vec<cwtools_file_manager::file_manager::ParsedFile>, FileError> {
    use rayon::prelude::*;

    let bytes = ScanBytes::new();
    let exhausted = AtomicBool::new(false);
    let read_budget = ParseReadBudget {
        max_file_size: config.read_cap(),
        max_scan_bytes: config.scan_budget.max_bytes,
        bytes: &bytes,
        incomplete: &exhausted,
    };
    let parsed = files
        .into_par_iter()
        .filter_map(|file| {
            match load_or_parse(
                &file.path,
                table,
                cache,
                ParseCacheUse::Index,
                Some(&read_budget),
                None,
            ) {
                Ok(Some(loaded)) => {
                    let parsed = loaded.parsed;
                    Some(cwtools_file_manager::file_manager::ParsedFile {
                        path: file.path,
                        logical_path: file.logical_path,
                        arena: parsed.arena,
                        root_children: parsed.root_children,
                        errors: parsed.errors,
                    })
                }
                Ok(None) => None,
                Err(error) => {
                    exhausted.store(true, Ordering::Relaxed);
                    eprintln!("warn: skipping {}: {}", file.path.display(), error);
                    None
                }
            }
        })
        .collect();
    if exhausted.load(Ordering::Relaxed) {
        return Err(FileError::Io(std::io::Error::other(
            "base-game script acquisition incomplete",
        )));
    }
    Ok(parsed)
}

pub enum RulesInput {
    Dir(PathBuf),
    File(PathBuf),
}

impl RulesInput {
    pub fn from_path(path: PathBuf) -> Self {
        if path.is_dir() {
            RulesInput::Dir(path)
        } else {
            RulesInput::File(path)
        }
    }
}

/// # Examples
pub fn vanilla_gated_checks(game: Game, has_vanilla: bool) -> &'static [&'static str] {
    if has_vanilla {
        return &[];
    }
    match game {
        Game::Stellaris => &["CW113", "CW222", "CW227", "CW229", "CW250", "CW500"],
        Game::Hoi4 => &[
            "CW113", "CW222", "CW292", "CW296", "CW297", "CW298", "CW299", "CW500", "CW504",
        ],
        _ => &["CW113", "CW222", "CW500"],
    }
}

/// Auto-managed on-disk cache of the base-game index, so a batch run does not
/// re-parse the whole install every time. Only used when `vanilla` is a directory
/// and no explicit `vanilla_cache` was supplied.
#[derive(Debug, Clone)]
pub struct VanillaCacheAuto {
    /// Directory holding one cache file per game + fingerprint. Same layout and
    /// filename as the LSP's, so the CLI and the editor share warm caches.
    pub dir: PathBuf,
    pub refresh: bool,
}

pub struct SessionConfig<'a> {
    pub game: Game,
    pub rules: RulesInput,
    pub directory: PathBuf,
    /// Higher-priority script/localisation layers between the workspace and
    /// vanilla game. Parents are indexed for references but never validated.
    pub parent_roots: Vec<PathBuf>,
    pub vanilla: Option<PathBuf>,
    pub vanilla_cache: Option<VanillaCacheData>,
    pub vanilla_cache_auto: Option<VanillaCacheAuto>,
    pub ignore_files: &'a [String],
    pub ignore_dirs: &'a [String],
    pub loc_languages: Option<Vec<Lang>>,
    /// Match CW113 `filepath` references to the mod's own files by exact case. Off by
    /// default for Windows-authored mods; enable for mods that also target Linux/Mac,
    /// so a reference that differs from the file only by case is flagged.
    pub case_sensitive_files: bool,
    pub on_rules_diagnostic: Option<&'a mut dyn FnMut(RuleParseError)>,
}

pub struct Session {
    game: Game,
    rules_table: StringTable,
    ruleset: RuleSet,
    type_index: TypeIndex,
    modifier_keys: HashSet<String>,
    inline_scripts: InlineScripts,
    loc_service: LocService,
    loc_index: LocIndex,
    loc_languages: Option<Vec<Lang>>,
    registry: Option<Arc<ScopeRegistry>>,
    directory: PathBuf,
    parse_cache: Option<ParseCache>,
    /// Parent-layer script files as (path, logical path). Their trees are dropped
    /// after indexing; the names are kept for the workspace inventory.
    parent_files: Vec<(PathBuf, String)>,
    vanilla: Option<PathBuf>,
}

impl Session {
    pub fn load(config: SessionConfig) -> SessionWithFiles {
        Self::load_with_parse_cache(config, None)
    }

    pub fn load_with_parse_cache(
        config: SessionConfig,
        parse_cache_dir: Option<PathBuf>,
    ) -> SessionWithFiles {
        let SessionConfig {
            game,
            rules,
            directory,
            parent_roots,
            vanilla,
            mut vanilla_cache,
            vanilla_cache_auto,
            ignore_files,
            ignore_dirs,
            loc_languages,
            case_sensitive_files,
            on_rules_diagnostic,
        } = config;
        let vanilla_shadow = vanilla_replacement_shadow(&directory, &parent_roots);

        let rules_table = StringTable::new();
        let mut rules_acquisition_failed = false;
        let (ruleset, rule_errors) = match &rules {
            RulesInput::Dir(dir) => load_ruleset_from_dir(dir, &rules_table, ScanBudget::default()),
            RulesInput::File(file) => {
                load_ruleset_from_file_typed(file, &rules_table, ScanBudget::default())
                    .unwrap_or_else(|e| {
                        rules_acquisition_failed = e.retryable_io;
                        eprintln!("error: {}", e);
                        (RuleSet::new(), Vec::new())
                    })
            }
        };
        if let Some(sink) = on_rules_diagnostic {
            for error in rule_errors {
                sink(error);
            }
        }
        let game_id = game.to_string();
        let parse_cache = parse_cache_dir
            .as_deref()
            .and_then(|dir| open_parse_cache(dir, &game_id, &directory));
        let vanilla_parse_cache_dir = vanilla_cache_auto
            .as_ref()
            .and_then(|_| parse_cache.as_ref().map(|cache| cache.dir.clone()));

        let mut fm_config = workspace_discovery_config(&directory, Some(&ruleset));
        if !ignore_files.is_empty() {
            fm_config
                .exclude_patterns
                .extend(ignore_files.iter().cloned());
        }
        if !ignore_dirs.is_empty() {
            fm_config
                .exclude_dir_patterns
                .extend(ignore_dirs.iter().cloned());
        }

        let script_bytes = ScanBytes::new();
        let script_incomplete = AtomicBool::new(false);
        let script_read_budget = ParseReadBudget {
            max_file_size: fm_config.read_cap(),
            max_scan_bytes: fm_config.scan_budget.max_bytes,
            bytes: &script_bytes,
            incomplete: &script_incomplete,
        };

        let scan_budget = fm_config.scan_budget;
        let discovery = discover_workspace(WorkspaceDiscoveryRequest {
            roots: vec![directory.clone()],
            kinds: vec![FileKind::Script, FileKind::Localisation],
            config: fm_config,
            policy: DiscoveryPolicy::Workspace,
        });
        let mut discovery_incomplete = false;
        let mut primary_examined = 0;
        let (files, loc_paths, primary_scripts, primary_loc_paths, discovery_failed) =
            match discovery {
                Ok(discovery) => {
                    primary_examined = discovery.examined;
                    discovery_incomplete = !discovery.failures.is_empty();
                    for failure in discovery.failures {
                        eprintln!(
                            "warn: discovery skipped {}: {}",
                            failure.path.display(),
                            failure.error
                        );
                    }
                    let primary_scripts: Vec<DiscoveredFile> = discovery
                        .files
                        .iter()
                        .filter(|file| file.kind == FileKind::Script)
                        .map(|file| DiscoveredFile {
                            path: file.path.clone(),
                            logical_path: file.root_relative_path.clone(),
                        })
                        .collect();
                    let primary_loc_paths: Vec<DiscoveredPath> = discovery
                        .files
                        .iter()
                        .filter(|file| file.kind == FileKind::Localisation)
                        .cloned()
                        .collect();
                    let loc_paths = primary_loc_paths
                        .iter()
                        .map(|file| file.path.clone())
                        .collect();
                    let files = parse_discovered_files(
                        primary_scripts.clone(),
                        &rules_table,
                        parse_cache.as_ref(),
                        &script_read_budget,
                    );
                    (files, loc_paths, primary_scripts, primary_loc_paths, false)
                }
                Err(e) => {
                    eprintln!("error: discovery failed for {}: {}", directory.display(), e);
                    (Vec::new(), Vec::new(), Vec::new(), Vec::new(), true)
                }
            };
        let mut parent_status = ParentDiscoveryStatus::after_primary(scan_budget, primary_examined);
        let parent_scripts = discover_parent_script_files_inner(
            &parent_roots,
            &directory,
            &primary_scripts,
            Some(&ruleset),
            ignore_files,
            ignore_dirs,
            &mut parent_status,
        );
        let parsed_parents = parse_discovered_files(
            parent_scripts,
            &rules_table,
            parse_cache.as_ref(),
            &script_read_budget,
        );
        discovery_incomplete |= script_incomplete.load(Ordering::Relaxed);
        let parent_loc_paths = discover_parent_localisation_files_inner(
            &parent_roots,
            &directory,
            &primary_loc_paths,
            ignore_files,
            ignore_dirs,
            &mut parent_status,
        );
        discovery_incomplete |= parent_status.incomplete;
        if let Some(cache) = &parse_cache
            && cache.wrote.swap(false, Ordering::Relaxed)
        {
            workspace_cache::prune(&cache.dir, cache.fingerprint);
        }

        let mut parsed = files;
        let primary_file_count = parsed.len();
        parsed.extend(parsed_parents);

        use rayon::prelude::*;
        type PerFileResult = (
            HashMap<String, Vec<cwtools_index::TypeInstance>>,
            HashMap<String, Vec<cwtools_index::TypeInstance>>,
            cwtools_index::DerivedNames,
            Vec<String>,
            HashMap<String, Vec<String>>,
            HashMap<String, Vec<String>>,
            Vec<String>,
            Vec<String>,
            Option<cwtools_index::ProvinceList>,
        );
        let var_effects = variable_defining_effects(&ruleset);
        let per_file: Vec<PerFileResult> = parsed
            .par_iter()
            .map(|src| {
                let collected = collect_type_instances_with_subtypes(
                    &ruleset,
                    &src.parsed,
                    &src.logical_path,
                    &rules_table,
                    cwtools_validation::subtype_membership_for_instance,
                );
                let mut names = collect_variables_and_value_sets(
                    &src.parsed,
                    &ruleset,
                    &rules_table,
                    Some(&var_effects),
                );
                cwtools_index::collect_type_value_sets(
                    &ruleset,
                    &src.parsed,
                    &src.logical_path,
                    &rules_table,
                    &mut names,
                );
                let CollectedVariablesAndValueSets {
                    variables,
                    value_sets,
                } = names;
                let var_names = variables.into_iter().map(|d| d.name).collect();
                let complex = cwtools_index::dynamic_values::collect_complex_enum_values(
                    &ruleset,
                    &src.parsed,
                    &src.logical_path,
                    &rules_table,
                );
                let scripted_locs = cwtools_index::collect_scripted_loc_names(
                    &src.parsed,
                    &src.logical_path,
                    &rules_table,
                );
                let scripted_guis = cwtools_index::collect_scripted_gui_callback_names(
                    &src.parsed,
                    &src.logical_path,
                    &rules_table,
                );
                let provinces = cwtools_validation::per_game::hoi4::collect_province_list(
                    &src.parsed,
                    &rules_table,
                    &src.logical_path,
                );
                (
                    collected.instances,
                    collected.subtype_instances,
                    collected.derived,
                    var_names,
                    value_sets,
                    complex,
                    scripted_locs,
                    scripted_guis,
                    provinces,
                )
            })
            .collect();

        let mut type_index = TypeIndex::new();
        for (
            (file_index, src),
            (
                instances,
                subtype_instances,
                derived,
                var_names,
                value_sets,
                complex,
                scripted_locs,
                scripted_guis,
                provinces,
            ),
        ) in parsed.iter().enumerate().zip(per_file)
        {
            let file_uri = cwtools_file_manager::path_identity(&src.path);
            let is_parent = file_index >= primary_file_count;
            if is_parent {
                type_index.merge_base_game(&file_uri, instances);
            } else {
                type_index.merge(&file_uri, instances);
                if let Some(provinces) = provinces {
                    type_index.province_lists.merge_file(&file_uri, provinces);
                }
            }
            if !subtype_instances.is_empty() {
                if is_parent {
                    type_index.merge_base_game(&file_uri, subtype_instances);
                } else {
                    type_index.merge(&file_uri, subtype_instances);
                }
            }
            type_index.merge_derived(&file_uri, derived);
            for n in &var_names {
                type_index.var_index.add_name(n);
            }
            type_index
                .value_set_values
                .merge_file(&file_uri, value_sets);
            type_index
                .complex_enum_values
                .merge_file(&file_uri, complex);
            type_index
                .scripted_loc_index
                .merge_file(&file_uri, scripted_locs);
            type_index
                .scripted_gui_index
                .merge_file(&file_uri, scripted_guis);
        }
        // The indexing parse is already the correct tree for closed inline
        // scripts. Move only those trees into the registry; other ASTs are
        // released immediately, preserving the batch driver's memory bound.
        // Parents sit after primary files and also supply inline scripts.
        let (mut source_files, inline_scripts, inline_incomplete) =
            take_indexed_inline_scripts(parsed);
        discovery_incomplete |= inline_incomplete;
        let parent_files = source_files
            .drain(primary_file_count.min(source_files.len())..)
            .map(|file| (file.path, file.logical_path))
            .collect();

        let mut cache_write_target: Option<(PathBuf, String)> = None;
        let mut force_vanilla_rebuild = false;
        if let (None, Some(auto), Some(vanilla_dir)) =
            (&vanilla_cache, &vanilla_cache_auto, &vanilla)
        {
            let fingerprint =
                replacement_aware_vanilla_fingerprint(vanilla_dir, &ruleset, &vanilla_shadow);
            let path = vanilla_cache_path(&auto.dir, &game_id, &fingerprint);
            if !auto.refresh {
                vanilla_cache = load_fresh_vanilla_cache(&path, &game_id, &fingerprint);
            }
            if vanilla_cache.is_none() {
                cache_write_target = Some((path, fingerprint));
                force_vanilla_rebuild = auto.refresh;
            }
        }

        let missing_vanilla = vanilla.as_ref().filter(|dir| !dir.is_dir()).cloned();
        let mut vanilla_discovery_failed = false;
        let mut has_vanilla_data = vanilla_cache.is_some();
        let mut cached_loc_keys: Option<Vec<(String, Vec<String>)>> = None;
        let mut base_game_loc: Option<LocService> = None;
        if let Some(cache) = vanilla_cache {
            if let Some(vanilla_dir) = &missing_vanilla {
                vanilla_discovery_failed = true;
                eprintln!(
                    "error: discovery failed for vanilla {}: {}",
                    vanilla_dir.display(),
                    FileError::MissingRoot(vanilla_dir.clone())
                );
            }
            let vanilla_per_type = if let Some(vanilla_root) = vanilla.as_deref() {
                filter_vanilla_index(cache.per_type, vanilla_root, &vanilla_shadow)
            } else {
                cache.per_type
            };
            type_index.merge_base_game_with_uris(vanilla_per_type);
            let aux = cache.aux;
            for n in &aux.var_names {
                type_index.var_index.add_name(n);
            }
            match build_file_index_with_vanilla_shadow(
                &directory,
                &parent_roots,
                ignore_files,
                ignore_dirs,
                VanillaFiles::Cached(game, Cow::Owned(aux.file_paths)),
                case_sensitive_files,
                Some(&vanilla_shadow),
            ) {
                Ok(index) => type_index.file_index = index,
                Err(error) => {
                    eprintln!("error: file index discovery incomplete: {error}");
                    discovery_incomplete = true;
                    vanilla_discovery_failed = true;
                }
            }
            type_index.complex_enum_values.merge_file(
                "<vanilla-cache>",
                aux.complex_enum_values.into_iter().collect(),
            );
            type_index.value_set_values.merge_file(
                "<vanilla-cache>",
                aux.value_set_values.into_iter().collect(),
            );
            type_index
                .scripted_loc_index
                .set_vanilla_names(&aux.scripted_loc_names);
            type_index
                .scripted_gui_index
                .set_vanilla_names(&aux.scripted_gui_names);
            cached_loc_keys = Some(aux.loc_keys);
        } else if let Some(vanilla_dir) = &vanilla {
            let vanilla_index = if let Some(missing_vanilla) = &missing_vanilla {
                Err(FileError::MissingRoot(missing_vanilla.clone()))
            } else if let Some(parse_cache_dir) = &vanilla_parse_cache_dir
                && !force_vanilla_rebuild
            {
                index_game_dir_with_parse_cache_and_shadow(
                    vanilla_dir,
                    &ruleset,
                    &rules_table,
                    &var_effects,
                    parse_cache_dir,
                    &game_id,
                    &vanilla_shadow,
                )
            } else {
                index_game_dir_with_shadow(
                    vanilla_dir,
                    &ruleset,
                    &rules_table,
                    &var_effects,
                    &vanilla_shadow,
                )
            };
            match vanilla_index {
                Ok(vanilla_index) => {
                    let write_cache = |aux| {
                        let Some((path, fingerprint)) = &cache_write_target else {
                            return;
                        };
                        match write_vanilla_cache_checked(
                            &vanilla_index,
                            &game_id,
                            fingerprint,
                            path,
                            aux,
                        ) {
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
                    };
                    // One walk and one localisation read feed the cache, the file index and
                    // the session (#1369).
                    let mut walked_paths = None;
                    match vanilla_walk(vanilla_dir, ScanBudget::default()) {
                        Ok(report) => {
                            has_vanilla_data = true;
                            let loc_paths =
                                vanilla_loc_paths(&report, vanilla_dir, Some(&vanilla_shadow));
                            base_game_loc = Some(if cache_write_target.is_some() {
                                // The cache keeps every language; the session narrows its copy.
                                let mut loc = read_vanilla_loc(loc_paths, None, Some(game));
                                write_cache(Ok(vanilla_cache_aux(
                                    &report,
                                    &loc,
                                    &vanilla_index,
                                    Some(&vanilla_shadow),
                                )));
                                if let Some(langs) = &loc_languages {
                                    loc.retain_languages(langs);
                                }
                                loc
                            } else {
                                read_vanilla_loc(loc_paths, loc_languages.as_deref(), Some(game))
                            });
                            walked_paths = Some(
                                report
                                    .files
                                    .into_iter()
                                    .map(|file| file.root_relative_path)
                                    .collect(),
                            );
                        }
                        Err(error) => {
                            vanilla_discovery_failed = true;
                            eprintln!("error: base-game auxiliary discovery incomplete: {error}");
                            write_cache(Err(error));
                        }
                    }
                    type_index.var_index.merge(&vanilla_index.var_index);
                    type_index.complex_enum_values.merge_file(
                        "<vanilla-dynamic>",
                        vanilla_index
                            .complex_enum_values
                            .export()
                            .into_iter()
                            .collect(),
                    );
                    type_index.value_set_values.merge_file(
                        "<vanilla-dynamic>",
                        vanilla_index
                            .value_set_values
                            .export()
                            .into_iter()
                            .collect(),
                    );
                    let scripted_loc_names: Vec<String> = vanilla_index
                        .scripted_loc_index
                        .names()
                        .map(str::to_string)
                        .collect();
                    type_index
                        .scripted_loc_index
                        .set_vanilla_names(&scripted_loc_names);
                    let scripted_gui_names: Vec<String> = vanilla_index
                        .scripted_gui_index
                        .names()
                        .map(str::to_string)
                        .collect();
                    type_index
                        .scripted_gui_index
                        .set_vanilla_names(&scripted_gui_names);
                    let vanilla_per_type = filter_vanilla_index(
                        vanilla_index.into_map(),
                        vanilla_dir,
                        &vanilla_shadow,
                    );
                    type_index.merge_base_game_with_uris(vanilla_per_type);
                    // A failed walk goes back to the install, which reports its own failure.
                    let vanilla_files = match walked_paths {
                        Some(paths) => VanillaFiles::Cached(game, Cow::Owned(paths)),
                        None => VanillaFiles::Install(game, vanilla_dir),
                    };
                    match build_file_index_with_vanilla_shadow(
                        &directory,
                        &parent_roots,
                        ignore_files,
                        ignore_dirs,
                        vanilla_files,
                        case_sensitive_files,
                        Some(&vanilla_shadow),
                    ) {
                        Ok(index) => type_index.file_index = index,
                        Err(error) => {
                            eprintln!("error: file index discovery incomplete: {error}");
                            discovery_incomplete = true;
                            vanilla_discovery_failed = true;
                        }
                    }
                }
                Err(error) => {
                    vanilla_discovery_failed = true;
                    eprintln!(
                        "error: discovery failed for vanilla {}: {}",
                        vanilla_dir.display(),
                        error
                    );
                }
            }
        }

        if uses_province_map(game, &ruleset)
            && let Some(map_file) = province_map_file(
                &directory,
                &parent_roots,
                vanilla.as_deref(),
                ignore_files,
                ignore_dirs,
            )
        {
            type_index.provinces = read_province_map(&map_file);
            if type_index.provinces.is_some() {
                type_index.province_lists.set_snapshot(province_snapshot(
                    &directory,
                    &parent_roots,
                    vanilla.as_deref(),
                    &map_file,
                    &rules_table,
                ));
            }
        }

        let modifier_keys = build_modifier_keys(&ruleset, &type_index);

        // Only the workspace's service is kept; parents and the base game only feed the index.
        let loc_service = LocService::from_paths_for_game(
            loc_paths,
            ScanBudget::default(),
            loc_languages.as_deref(),
            Some(game),
        );
        let mut loc_index = LocIndex::build_scoped(&loc_service, loc_languages.as_deref());
        {
            let parent_loc_service = LocService::from_paths_for_game(
                parent_loc_paths.into_iter().map(|file| file.path).collect(),
                ScanBudget::default(),
                loc_languages.as_deref(),
                Some(game),
            );
            let parent_loc_index =
                LocIndex::build_scoped(&parent_loc_service, loc_languages.as_deref());
            loc_index.merge_from(&parent_loc_index, loc_languages.as_deref());
        }
        if cached_loc_keys.is_none()
            && let Some(v) = &vanilla
        {
            let vanilla_loc = match base_game_loc {
                Some(loc) => loc,
                None => {
                    let vanilla_paths: Vec<_> = match localisation_paths(
                        std::slice::from_ref(v),
                        &[],
                        &[],
                        DiscoveryPolicy::Vanilla,
                    ) {
                        Ok(paths) => paths
                            .into_iter()
                            .filter(|path| !vanilla_shadow.hides_file_under(v, path))
                            .collect(),
                        Err(error) => {
                            eprintln!(
                                "error: base-game localisation discovery incomplete: {error}"
                            );
                            vanilla_discovery_failed = true;
                            Vec::new()
                        }
                    };
                    read_vanilla_loc(vanilla_paths, loc_languages.as_deref(), Some(game))
                }
            };
            let vanilla_index = LocIndex::build_scoped(&vanilla_loc, None);
            loc_index.merge_from(&vanilla_index, loc_languages.as_deref());
        }
        if let Some(keys) = cached_loc_keys {
            let typed: Vec<(Lang, Vec<String>)> = keys
                .into_iter()
                .filter_map(|(name, ks)| Lang::from_name(&name).map(|l| (l, ks)))
                .filter(|(lang, _)| loc_languages.as_ref().is_none_or(|ls| ls.contains(lang)))
                .collect();
            loc_index.merge_cached_keys(typed, loc_languages.as_deref());
        }

        if has_vanilla_data && !vanilla_discovery_failed {
            type_index.complete = true;
        }

        let registry = build_scope_registry_arc(&ruleset, Some(game));

        Session {
            game,
            rules_table,
            ruleset,
            type_index,
            modifier_keys,
            inline_scripts,
            loc_service,
            loc_index,
            loc_languages,
            registry,
            directory,
            parse_cache,
            parent_files,
            vanilla,
        }
        .with_source_files(
            source_files,
            discovery_failed || vanilla_discovery_failed,
            discovery_incomplete || rules_acquisition_failed,
        )
    }

    fn with_source_files(
        self,
        files: Vec<SourceFile>,
        discovery_failed: bool,
        discovery_incomplete: bool,
    ) -> SessionWithFiles {
        SessionWithFiles {
            session: self,
            files,
            discovery_failed,
            discovery_incomplete,
            validation_incomplete: AtomicBool::new(false),
        }
    }

    fn prepared(&self) -> Prepared<'_> {
        let (scope_checks, var_checks) = checks_from_env();
        Prepared {
            ruleset: &self.ruleset,
            table: &self.rules_table,
            game: Some(self.game),
            type_index: Some(&self.type_index),
            modifier_keys: Some(&self.modifier_keys),
            loc_index: Some(&self.loc_index),
            extra_loc_keys: None,
            inline_scripts: Some(&self.inline_scripts),
            registry: self.registry.as_ref(),
            scope_checks,
            var_checks,
        }
    }

    pub fn loc_project_diagnostics(&self) -> Vec<LocDiagnostic> {
        let extra = self.loc_extra_valid_refs();
        cwtools_localization::validate_loc_project_with_union(
            &self.loc_service,
            self.loc_languages.as_deref(),
            self.loc_index.union(),
            &extra,
        )
    }

    /// Localisation diagnostics for the files `keep` accepts, for a caller that drops the
    /// rest of the report. Keys still come from every file, so the cross-file checks match
    /// [`Self::loc_project_diagnostics`] and the result is that report filtered by path.
    pub fn loc_project_diagnostics_where(
        &self,
        keep: impl FnMut(&str) -> bool,
    ) -> Vec<LocDiagnostic> {
        let extra = self.loc_extra_valid_refs();
        cwtools_localization::validate_loc_project_where(
            &self.loc_service,
            self.loc_languages.as_deref(),
            self.loc_index.union(),
            &extra,
            keep,
        )
    }

    pub fn loc_extra_valid_refs(&self) -> HashSet<String> {
        let mut extra = self.modifier_keys.clone();
        extra.extend(self.type_index.loc_bindable_names());
        extra
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn string_table(&self) -> &StringTable {
        &self.rules_table
    }

    pub fn ruleset(&self) -> &RuleSet {
        &self.ruleset
    }

    pub fn type_index(&self) -> &TypeIndex {
        &self.type_index
    }

    pub fn modifier_keys(&self) -> &HashSet<String> {
        &self.modifier_keys
    }

    pub fn inline_scripts(&self) -> &InlineScripts {
        &self.inline_scripts
    }

    pub fn loc_index(&self) -> &LocIndex {
        &self.loc_index
    }

    pub fn registry(&self) -> Option<&Arc<ScopeRegistry>> {
        self.registry.as_ref()
    }
}

pub struct SessionWithFiles {
    session: Session,
    files: Vec<SourceFile>,
    pub discovery_failed: bool,
    /// A partial discovery walk failed; used by watch reloads.
    pub discovery_incomplete: bool,
    validation_incomplete: AtomicBool,
}

impl std::ops::Deref for SessionWithFiles {
    type Target = Session;
    fn deref(&self) -> &Session {
        &self.session
    }
}

impl SessionWithFiles {
    /// Whether discovery or later source acquisition left validation incomplete.
    pub fn is_incomplete(&self) -> bool {
        self.discovery_incomplete || self.validation_incomplete.load(Ordering::Relaxed)
    }

    /// Read the indexed source snapshot for report hashing and inline directives.
    /// A changed or unreadable source makes the validation pass incomplete.
    pub fn read_source_text(&self, source: &SourceFile) -> Result<String, FileError> {
        let result = read_source_snapshot(source);
        if result.is_err() {
            self.validation_incomplete.store(true, Ordering::Relaxed);
        }
        result
    }

    /// Read an indexed script for fix application without accepting changed
    /// content or converting non-UTF-8 scripts into UTF-8 on write.
    pub fn read_source_utf8(&self, source: &SourceFile) -> Result<String, FileError> {
        let bytes = match read_source_snapshot_bytes(source) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.validation_incomplete.store(true, Ordering::Relaxed);
                return Err(error);
            }
        };
        let text = String::from_utf8(bytes).map_err(|error| {
            FileError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, error))
        })?;
        if source
            .fingerprint
            .content_hash
            .is_some_and(|hash| workspace_cache::content_hash(&text) != hash)
        {
            self.validation_incomplete.store(true, Ordering::Relaxed);
            return Err(FileError::Io(std::io::Error::other(
                "source changed after indexing",
            )));
        }
        Ok(text)
    }

    /// Read a localisation file for fix application only if it is byte-identical to
    /// what was parsed at load, and UTF-8, so a write cannot convert its encoding.
    pub fn read_loc_source_utf8(&self, path: &Path) -> Result<String, FileError> {
        let key = path.to_string_lossy();
        let loc = &self.session.loc_service;
        let bytes = loc
            .source_len(&key)
            .ok_or_else(source_changed)
            .and_then(|len| read_loc_snapshot_bytes(path, len));
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(error) => {
                self.validation_incomplete.store(true, Ordering::Relaxed);
                return Err(error);
            }
        };
        let text = String::from_utf8(bytes).map_err(|error| {
            FileError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, error))
        })?;
        if !loc.source_matches(&key, text.as_bytes()) {
            self.validation_incomplete.store(true, Ordering::Relaxed);
            return Err(source_changed());
        }
        Ok(text)
    }

    pub fn validate_all(&self) -> Vec<(PathBuf, Vec<ValidationError>)> {
        self.validate_selected(None)
    }

    /// Provinces the map in effect has that no strategic region or state takes, reported on
    /// the workspace's `definition.csv`. That file is not a source file, so these are not
    /// in [`Self::validate_all`].
    pub fn province_diagnostics(&self) -> Option<(PathBuf, Vec<ValidationError>)> {
        let type_index = &self.session.type_index;
        let map_file = type_index
            .province_lists
            .snapshot()?
            .workspace_map
            .clone()?;
        let name = cwtools_file_manager::path_identity(&map_file).into();
        let errors = check_province_coverage(type_index, &name);
        (!errors.is_empty()).then_some((map_file, errors))
    }

    pub fn validate_selected(
        &self,
        only: Option<&HashSet<PathBuf>>,
    ) -> Vec<(PathBuf, Vec<ValidationError>)> {
        use rayon::prelude::*;

        let prepared = self.session.prepared();
        let track_uses =
            prepared.type_index.is_some() && needs_use_tracking(prepared.ruleset, prepared.game);
        let only = only.filter(|_| !track_uses);
        let mut results: Vec<(PathBuf, Vec<ValidationError>, UsedInstances)> = self
            .files
            .par_iter()
            .filter(|src| only.is_none_or(|wanted| wanted.contains(&src.path)))
            .map(|src| {
                let file_str: cwtools_validation::FilePath = std::sync::Arc::from(
                    cwtools_file_manager::path_identity(&src.path).into_owned(),
                );
                let file_display = src.path.display().to_string();
                let changed_error = || {
                    self.validation_incomplete.store(true, Ordering::Relaxed);
                    (
                        src.path.clone(),
                        vec![ValidationError {
                            message: format!(
                                "file changed after indexing: {file_display}; rerun validation"
                            ),
                            severity: ErrorSeverity::Error,
                            line: 0,
                            col: 0,
                            file: std::sync::Arc::clone(&file_str),
                            code: None,
                            fix: None,
                            end: None,
                            related: Vec::new(),
                        }],
                        UsedInstances::default(),
                    )
                };
                if workspace_cache::source_cache_key(&src.path) != src.fingerprint.metadata {
                    return changed_error();
                }
                let parsed = match load_or_parse(
                    &src.path,
                    &self.session.rules_table,
                    self.session.parse_cache.as_ref(),
                    ParseCacheUse::Full,
                    None,
                    Some(src.fingerprint.source_size),
                ) {
                    Ok(Some(loaded)) if loaded.fingerprint == src.fingerprint => loaded.parsed,
                    Ok(_) => return changed_error(),
                    Err(error) => {
                        self.validation_incomplete.store(true, Ordering::Relaxed);
                        return (
                            src.path.clone(),
                            vec![ValidationError {
                                message: format!("could not parse {file_display}: {error}"),
                                severity: ErrorSeverity::Error,
                                line: 0,
                                col: 0,
                                file: file_str,
                                code: None,
                                fix: None,
                                end: None,
                                related: Vec::new(),
                            }],
                            UsedInstances::default(),
                        );
                    }
                };
                let mut errors = parse_errors_to_validation(&parsed.errors, &file_str);
                let paths = FilePaths {
                    identity: &file_str,
                    logical: &src.logical_path,
                };
                let used = if track_uses {
                    let (errs, used) = validate_prepared_tracking_uses(&parsed, paths, &prepared);
                    errors.extend(errs);
                    used
                } else {
                    errors.extend(validate_prepared(&parsed, paths, &prepared));
                    UsedInstances::default()
                };
                // CW100: objects defined here whose `## required` loc keys no loc file
                // provides. Gated on a non-empty loc index, or a mod with no
                // `localisation/` would report every key as missing.
                if let (Some(loc), Some(type_index)) = (prepared.loc_index, prepared.type_index)
                    && !loc.union().is_empty()
                {
                    let instances = type_index.instances_in_file(&file_str);
                    errors.extend(cwtools_validation::missing_loc::check_missing_localisation(
                        &instances,
                        &src.logical_path,
                        &file_str,
                        prepared.ruleset,
                        |k| loc.exists_any(k),
                    ));
                }
                (src.path.clone(), errors, used)
            })
            .collect();

        if track_uses && let Some(type_index) = prepared.type_index {
            let mut used = UsedInstances::default();
            for (_, _, file_used) in &mut results {
                used.absorb(std::mem::take(file_used));
            }
            for (path, errors, _) in &mut results {
                let file_str: cwtools_validation::FilePath =
                    std::sync::Arc::from(cwtools_file_manager::path_identity(path).into_owned());
                let instances = type_index.instances_in_file(&file_str);
                errors.extend(check_unused_instances(
                    prepared.ruleset,
                    prepared.game,
                    &instances,
                    &used,
                    &file_str,
                ));
            }
        }

        results
            .into_iter()
            .map(|(path, errors, _)| (path, errors))
            .collect()
    }

    pub fn parsed_files(&self) -> &[SourceFile] {
        &self.files
    }

    /// The script files this run read, from the mod and its parents, sorted by
    /// logical path. A parent file the mod overrides or a `replace_path` hides
    /// was never discovered, so it is not listed.
    pub fn effective_files(&self) -> Vec<InventoryFile> {
        let mut files: Vec<InventoryFile> = self
            .files
            .iter()
            .map(|file| InventoryFile {
                layer: Layer::Mod,
                logical_path: file.logical_path.clone(),
                path: file.path.clone(),
            })
            .chain(
                self.session
                    .parent_files
                    .iter()
                    .map(|(path, logical_path)| InventoryFile {
                        layer: Layer::Parent,
                        logical_path: logical_path.clone(),
                        path: path.clone(),
                    }),
            )
            .collect();
        files.sort_by(|a, b| {
            (a.logical_path.as_str(), a.layer, &a.path).cmp(&(
                b.logical_path.as_str(),
                b.layer,
                &b.path,
            ))
        });
        files
    }

    /// Every indexed definition of `type_name` with the layer it comes from,
    /// sorted by name, then layer (mod first), then file and line.
    pub fn type_definitions(&self, type_name: &str) -> Vec<InventoryDefinition> {
        let mut origin: HashMap<String, (Layer, &str)> = HashMap::new();
        for file in &self.files {
            origin.insert(
                cwtools_file_manager::path_identity(&file.path).into_owned(),
                (Layer::Mod, file.logical_path.as_str()),
            );
        }
        for (path, logical_path) in &self.session.parent_files {
            origin.insert(
                cwtools_file_manager::path_identity(path).into_owned(),
                (Layer::Parent, logical_path.as_str()),
            );
        }
        let Some(instances) = self.session.type_index.map().get(type_name) else {
            return Vec::new();
        };
        let mut definitions: Vec<InventoryDefinition> = instances
            .iter()
            .map(|(uri, instance)| {
                let (layer, logical_path) = match origin.get(uri.as_ref()) {
                    Some((layer, logical_path)) => (*layer, (*logical_path).to_string()),
                    None => (Layer::BaseGame, self.base_game_logical_path(uri)),
                };
                InventoryDefinition {
                    name: instance.name.clone(),
                    layer,
                    logical_path,
                    line: instance.location.line,
                }
            })
            .collect();
        definitions.sort_by(|a, b| {
            (a.name.as_str(), a.layer, a.logical_path.as_str(), a.line).cmp(&(
                b.name.as_str(),
                b.layer,
                b.logical_path.as_str(),
                b.line,
            ))
        });
        definitions
    }

    /// A base-game source relative to `--vanilla`, with `/` separators. A
    /// source outside it (a cache built from another install) keeps its path.
    fn base_game_logical_path(&self, uri: &str) -> String {
        let path = Path::new(uri);
        self.session
            .vanilla
            .as_deref()
            .and_then(|root| path.strip_prefix(root).ok())
            .map_or_else(
                || uri.to_string(),
                |relative| relative.to_string_lossy().replace('\\', "/"),
            )
    }
}

/// The layer a file or definition comes from, highest priority first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    Mod,
    Parent,
    BaseGame,
}

impl Layer {
    pub fn as_str(self) -> &'static str {
        match self {
            Layer::Mod => "mod",
            Layer::Parent => "parent",
            Layer::BaseGame => "base_game",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InventoryFile {
    pub layer: Layer,
    pub logical_path: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InventoryDefinition {
    pub name: String,
    pub layer: Layer,
    pub logical_path: String,
    pub line: u32,
}

fn read_source_snapshot_bytes(file: &SourceFile) -> Result<Vec<u8>, FileError> {
    use std::io::Read as _;
    if workspace_cache::source_cache_key(&file.path) != file.fingerprint.metadata {
        return Err(FileError::Io(std::io::Error::other(
            "source changed after indexing",
        )));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&file.path)?
        .take(file.fingerprint.source_size)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != file.fingerprint.source_size
        || workspace_cache::source_cache_key(&file.path) != file.fingerprint.metadata
    {
        return Err(FileError::Io(std::io::Error::other(
            "source changed after indexing",
        )));
    }
    Ok(bytes)
}

/// Read at most one byte past `len`, so a file that grew is caught without reading
/// all of it.
fn read_loc_snapshot_bytes(path: &Path, len: u64) -> Result<Vec<u8>, FileError> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(len.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != len {
        return Err(source_changed());
    }
    Ok(bytes)
}

fn source_changed() -> FileError {
    FileError::Io(std::io::Error::other("source changed after indexing"))
}

fn read_source_snapshot(file: &SourceFile) -> Result<String, FileError> {
    let (text, _) =
        cwtools_file_manager::file_manager::decode_bytes(read_source_snapshot_bytes(file)?);
    if file
        .fingerprint
        .content_hash
        .is_some_and(|hash| workspace_cache::content_hash(&text) != hash)
    {
        return Err(FileError::Io(std::io::Error::other(
            "source changed after indexing",
        )));
    }
    Ok(text)
}

/// Retain already-indexed inline trees after checking the source still matches
/// the indexing snapshot. Metadata-less/content-cache sources use the existing
/// bounded snapshot comparison rather than silently accepting stale content.
fn take_indexed_inline_scripts(
    files: Vec<ParsedFileSource>,
) -> (Vec<SourceFile>, InlineScripts, bool) {
    let mut sources = Vec::with_capacity(files.len());
    let mut scripts = InlineScripts::default();
    let mut incomplete = false;
    for file in files {
        let source = SourceFile {
            path: file.path,
            logical_path: file.logical_path,
            fingerprint: file.fingerprint,
        };
        if InlineScripts::is_script_path(&source.logical_path) {
            let unchanged = if source.fingerprint.metadata.is_some()
                && source.fingerprint.content_hash.is_none()
            {
                (workspace_cache::source_cache_key(&source.path) == source.fingerprint.metadata)
                    .then_some(())
                    .ok_or_else(source_changed)
            } else {
                read_source_snapshot(&source).map(|_| ())
            };
            match unchanged {
                Ok(()) => {
                    scripts.insert(&source.logical_path, file.parsed);
                }
                Err(error) => {
                    incomplete = true;
                    eprintln!(
                        "warn: skipping inline script {}: {}",
                        source.path.display(),
                        error
                    );
                }
            }
        }
        sources.push(source);
    }
    (sources, scripts, incomplete)
}

fn parse_errors_to_validation(
    errors: &[ParseError],
    file_path: &cwtools_validation::FilePath,
) -> Vec<ValidationError> {
    errors
        .iter()
        .map(|ParseError::Pos(line, col, msg)| ValidationError {
            message: msg.clone(),
            severity: ErrorSeverity::Error,
            line: *line,
            col: *col,
            file: std::sync::Arc::clone(file_path),
            code: None,
            fix: None,
            end: None,
            related: Vec::new(),
        })
        .collect()
}

fn checked_discovery(report: DiscoveryReport) -> Result<DiscoveryReport, FileError> {
    if let Some(failure) = report.failures.first() {
        if failure.is_file_count_budget() {
            return Err(FileError::FileCountBudget(failure.path.clone()));
        }
        return Err(FileError::Io(std::io::Error::other(format!(
            "discovery skipped {}: {}",
            failure.path.display(),
            failure.error
        ))));
    }
    Ok(report)
}

fn localisation_paths_with_budget(
    roots: &[PathBuf],
    ignore_files: &[String],
    ignore_dirs: &[String],
    policy: DiscoveryPolicy,
    budget: ScanBudget,
) -> Result<Vec<PathBuf>, FileError> {
    let mut config = FileManagerConfig {
        scan_budget: budget,
        ..Default::default()
    };
    if policy == DiscoveryPolicy::Workspace {
        config.exclude_patterns.extend(ignore_files.iter().cloned());
        config
            .exclude_dir_patterns
            .extend(ignore_dirs.iter().cloned());
    }
    let report = checked_discovery(discover_workspace(WorkspaceDiscoveryRequest {
        roots: roots.to_vec(),
        kinds: vec![FileKind::Localisation],
        config,
        policy,
    })?)?;
    Ok(report.files.into_iter().map(|file| file.path).collect())
}

fn localisation_paths(
    roots: &[PathBuf],
    ignore_files: &[String],
    ignore_dirs: &[String],
    policy: DiscoveryPolicy,
) -> Result<Vec<PathBuf>, FileError> {
    localisation_paths_with_budget(
        roots,
        ignore_files,
        ignore_dirs,
        policy,
        ScanBudget::default(),
    )
}

fn read_vanilla_loc(paths: Vec<PathBuf>, langs: Option<&[Lang]>, game: Option<Game>) -> LocService {
    #[cfg(test)]
    probe::LOC_READS.with_borrow_mut(|reads| reads.extend(paths.iter().cloned()));
    LocService::from_paths_for_game(paths, ScanBudget::default(), langs, game)
}

pub fn load_loc_service(
    dirs: &[&Path],
    langs: Option<&[Lang]>,
    ignore_files: &[String],
    ignore_dirs: &[String],
    game: Option<Game>,
) -> Result<LocService, FileError> {
    let roots: Vec<PathBuf> = dirs.iter().map(|dir| (*dir).to_path_buf()).collect();
    let paths = localisation_paths(
        &roots,
        ignore_files,
        ignore_dirs,
        DiscoveryPolicy::Workspace,
    )?;
    Ok(LocService::from_paths_for_game(
        paths,
        ScanBudget::default(),
        langs,
        game,
    ))
}

/// Cache file for `game` at `fingerprint` under `dir`. The name comes from the cache
/// module, so a cache warmed by either side is reused by the other and neither
/// drifts from what `clearAllCaches` recognizes.
fn vanilla_cache_path(dir: &Path, game: &str, fingerprint: &str) -> PathBuf {
    dir.join(vanilla_cache::cache_file_name(game, fingerprint))
}

/// Cache a replacement-filtered vanilla view separately from the unfiltered
/// install so loading a cache never mixes auxiliary indexes from two views.
pub fn replacement_aware_vanilla_fingerprint(
    dir: &Path,
    ruleset: &RuleSet,
    shadow: &LayerShadow,
) -> String {
    let fingerprint = vanilla_cache::combined_fingerprint(dir, ruleset);
    if shadow.has_replace_paths() {
        format!("{fingerprint}|{}", shadow.replacement_fingerprint())
    } else {
        fingerprint
    }
}

// `save` already writes a temp file and renames it into place.
fn write_vanilla_cache_checked(
    index: &TypeIndex,
    game: &str,
    fingerprint: &str,
    path: &Path,
    aux: Result<cwtools_index::vanilla_cache::VanillaCacheAux, FileError>,
) -> Result<usize, FileError> {
    Ok(vanilla_cache::save(index, game, fingerprint, path, aux?)?)
}

/// Read a cached base-game index, but only if it was built for this game from this
/// exact install and ruleset. Anything else reads as a miss so the caller
/// re-indexes; a stale cache is never silently used.
fn load_fresh_vanilla_cache(
    path: &Path,
    game: &str,
    fingerprint: &str,
) -> Option<VanillaCacheData> {
    if !path.exists() {
        return None;
    }
    match vanilla_cache::load(path) {
        Ok((cache_game, cache_fp, data)) if cache_game == game && cache_fp == fingerprint => {
            let total: usize = data.per_type.values().map(|v| v.len()).sum();
            eprintln!(
                "  Loaded {} base-game instances from cache {} ({})",
                total,
                path.display(),
                fingerprint
            );
            Some(data)
        }
        Ok((cache_game, cache_fp, _)) => {
            eprintln!(
                "  Base-game cache {} is stale (cached {}/{}, install {}/{}); re-indexing",
                path.display(),
                cache_game,
                cache_fp,
                game,
                fingerprint
            );
            None
        }
        Err(e) => {
            eprintln!(
                "  warn: could not read base-game cache {}: {}",
                path.display(),
                e
            );
            None
        }
    }
}

/// `XDG_CACHE_HOME`/`LOCALAPPDATA`, else `~/.cache` (Linux) or `~/Library/Caches`
pub fn default_cache_dir() -> Option<PathBuf> {
    if let Ok(x) = std::env::var("XDG_CACHE_HOME")
        && !x.is_empty()
    {
        return Some(PathBuf::from(x).join("cwtools"));
    }
    if let Ok(la) = std::env::var("LOCALAPPDATA")
        && !la.is_empty()
    {
        return Some(PathBuf::from(la).join("cwtools"));
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        let home = PathBuf::from(home);
        #[cfg(target_os = "macos")]
        {
            return Some(home.join("Library/Caches/cwtools"));
        }
        #[cfg(not(target_os = "macos"))]
        {
            return Some(home.join(".cache/cwtools"));
        }
    }
    Some(std::env::temp_dir().join("cwtools"))
}

pub enum VanillaFiles<'a> {
    /// Owned moves into the index; borrowed spares a retaining caller a copy (#1154).
    Cached(Game, Cow<'a, [String]>),
    Install(Game, &'a Path),
}

/// Build the index a `filepath` reference (CW113) resolves against. Both front ends build it
/// here, so the editor and the CLI answer the same reference the same way (#283).
/// `parent_roots` are parent mods (#786): a submod may reference any file they ship.
pub fn build_file_index_with_vanilla_shadow(
    workspace_root: &Path,
    parent_roots: &[PathBuf],
    workspace_ignore_files: &[String],
    workspace_ignore_dirs: &[String],
    vanilla: VanillaFiles<'_>,
    case_sensitive: bool,
    shadow: Option<&LayerShadow>,
) -> Result<FileIndex, FileError> {
    let mut index = FileIndex::new();
    index.set_case_sensitive(case_sensitive);
    let workspace_paths = discover_file_index_paths(
        workspace_root,
        workspace_ignore_files,
        workspace_ignore_dirs,
        DiscoveryPolicy::Workspace,
    )?;
    // The workspace claims its own paths so a watched delete knows what to drop (#1067).
    for path in &workspace_paths {
        index.claim_workspace(path);
    }
    // No same-path shadowing by the workspace: a parent file it overrides must still be
    // seen to survive the override's delete. `replace_path` still hides (#1067).
    let mut parent_error = None;
    let parent_paths = visible_parent_files(
        parent_roots,
        workspace_root,
        &[],
        |root| match discover_file_index_paths(
            root,
            workspace_ignore_files,
            workspace_ignore_dirs,
            DiscoveryPolicy::Workspace,
        ) {
            Ok(paths) => paths,
            Err(error) => {
                parent_error.get_or_insert(error);
                Vec::new()
            }
        },
        String::as_str,
    );
    if let Some(error) = parent_error {
        return Err(error);
    }
    index.add_paths(parent_paths);
    add_vanilla_file_paths(&mut index, vanilla, shadow)?;
    Ok(index)
}

fn add_vanilla_file_paths(
    index: &mut FileIndex,
    vanilla: VanillaFiles<'_>,
    shadow: Option<&LayerShadow>,
) -> Result<(), FileError> {
    let (game, paths) = match vanilla {
        VanillaFiles::Cached(game, paths) => (game, paths),
        VanillaFiles::Install(game, dir) => (
            game,
            Cow::Owned(discover_file_index_paths(
                dir,
                &[],
                &[],
                DiscoveryPolicy::Vanilla,
            )?),
        ),
    };
    let visible = |path: &str| !shadow.is_some_and(|shadow| shadow.hides(path));
    // HOI4 mounts each integrated pack at the game root. Keep physical spellings in the cache.
    let mut mounted = Vec::new();
    if game == Game::Hoi4 {
        for path in paths.iter() {
            if let Some((pack, relative)) = path
                .strip_prefix("integrated_dlc/")
                .and_then(|p| p.split_once('/'))
                && !pack.is_empty()
                && !relative.is_empty()
                && visible(path)
                && visible(relative)
            {
                mounted.push(relative.to_owned());
            }
        }
    }
    match paths {
        Cow::Owned(paths) => index.add_paths(paths.into_iter().filter(|p| visible(p))),
        Cow::Borrowed(paths) => {
            index.add_paths(paths.iter().map(String::as_str).filter(|p| visible(p)))
        }
    }
    index.add_paths(mounted);
    Ok(())
}

fn discover_file_index_paths_with_budget(
    root: &Path,
    ignore_files: &[String],
    ignore_dirs: &[String],
    policy: DiscoveryPolicy,
    budget: ScanBudget,
) -> Result<Vec<String>, FileError> {
    let mut config = FileManagerConfig {
        include_dirs: vec![".".to_string()],
        scan_budget: budget,
        ..Default::default()
    };
    if policy == DiscoveryPolicy::Workspace {
        config.exclude_patterns.extend(ignore_files.iter().cloned());
        config
            .exclude_dir_patterns
            .extend(ignore_dirs.iter().cloned());
    }
    let report = file_index_report(root, config, policy)?;
    Ok(report
        .files
        .into_iter()
        .map(|file| file.root_relative_path)
        .collect())
}

/// Walk `root` for the file index. The file cap bounds script and localisation
/// files; resource files are only listed, so a large asset tree can neither
/// fail the walk nor be cut short and read as missing files.
fn file_index_report(
    root: &Path,
    config: FileManagerConfig,
    policy: DiscoveryPolicy,
) -> Result<DiscoveryReport, FileError> {
    let cap = config.scan_budget.max_files;
    let request = |kinds, config| WorkspaceDiscoveryRequest {
        roots: vec![root.to_path_buf()],
        kinds,
        config,
        policy,
    };
    let mut report = checked_discovery(discover_workspace(request(
        vec![FileKind::Script],
        config.clone(),
    ))?)?;
    let mut uncapped = config;
    uncapped.scan_budget.max_files = 0;
    let rest = checked_discovery(discover_workspace(request(
        vec![FileKind::Localisation, FileKind::Resource],
        uncapped,
    ))?)?;
    let localisation = rest
        .files
        .iter()
        .filter(|file| file.kind == FileKind::Localisation)
        .count();
    if cap != 0 && report.examined.saturating_add(localisation) > cap {
        return Err(FileError::FileCountBudget(root.to_path_buf()));
    }
    report.examined = report.examined.saturating_add(rest.examined);
    report.files.extend(rest.files);
    Ok(report)
}

fn discover_file_index_paths(
    root: &Path,
    ignore_files: &[String],
    ignore_dirs: &[String],
    policy: DiscoveryPolicy,
) -> Result<Vec<String>, FileError> {
    discover_file_index_paths_with_budget(
        root,
        ignore_files,
        ignore_dirs,
        policy,
        ScanBudget::default(),
    )
}

pub fn build_vanilla_cache_aux(
    vanilla_dir: &Path,
    index: &TypeIndex,
    game: Option<Game>,
    shadow: Option<&LayerShadow>,
) -> Result<cwtools_index::vanilla_cache::VanillaCacheAux, FileError> {
    build_vanilla_cache_aux_with_budget(vanilla_dir, index, game, shadow, ScanBudget::default())
}

fn build_vanilla_cache_aux_with_budget(
    vanilla_dir: &Path,
    index: &TypeIndex,
    game: Option<Game>,
    shadow: Option<&LayerShadow>,
    budget: ScanBudget,
) -> Result<cwtools_index::vanilla_cache::VanillaCacheAux, FileError> {
    let report = vanilla_walk(vanilla_dir, budget)?;
    let loc = read_vanilla_loc(vanilla_loc_paths(&report, vanilla_dir, shadow), None, game);
    Ok(vanilla_cache_aux(&report, &loc, index, shadow))
}

/// Walk a base-game install for its file index, script and localisation files. One report
/// so script and loc files share the file cap with the file-index paths.
fn vanilla_walk(vanilla_dir: &Path, budget: ScanBudget) -> Result<DiscoveryReport, FileError> {
    file_index_report(
        vanilla_dir,
        FileManagerConfig {
            include_dirs: vec![".".to_string()],
            scan_budget: budget,
            ..Default::default()
        },
        DiscoveryPolicy::Vanilla,
    )
}

/// The localisation files of a walked install that no `replace_path` hides.
fn vanilla_loc_paths(
    report: &DiscoveryReport,
    vanilla_dir: &Path,
    shadow: Option<&LayerShadow>,
) -> Vec<PathBuf> {
    report
        .files
        .iter()
        .filter(|file| file.kind == FileKind::Localisation)
        .map(|file| file.path.clone())
        .filter(|path| !shadow.is_some_and(|shadow| shadow.hides_file_under(vanilla_dir, path)))
        .collect()
}

/// The cache payload for a walked install. `loc` must hold every language.
fn vanilla_cache_aux(
    report: &DiscoveryReport,
    loc: &LocService,
    index: &TypeIndex,
    shadow: Option<&LayerShadow>,
) -> cwtools_index::vanilla_cache::VanillaCacheAux {
    let loc_keys = cwtools_localization::loc_index::per_language_keys(loc);
    let mut file_index = cwtools_index::FileIndex::new();
    // Preserve disk spelling so a case-sensitive run can check vanilla references.
    file_index.set_case_sensitive(true);
    let file_paths = report
        .files
        .iter()
        .map(|file| file.root_relative_path.as_str())
        .filter(|path| !shadow.is_some_and(|shadow| shadow.hides(path)));
    file_index.add_paths(file_paths);
    cwtools_index::vanilla_cache::VanillaCacheAux {
        loc_keys,
        file_paths: file_index.paths_exact().cloned().collect(),
        var_names: index.var_index.names().cloned().collect(),
        complex_enum_values: index.complex_enum_values.export(),
        value_set_values: index.value_set_values.export(),
        scripted_loc_names: index
            .scripted_loc_index
            .names()
            .map(str::to_string)
            .collect(),
        scripted_gui_names: index
            .scripted_gui_index
            .names()
            .map(str::to_string)
            .collect(),
    }
}

pub fn index_game_dir(
    dir: &Path,
    ruleset: &RuleSet,
    table: &StringTable,
    var_effects: &HashSet<String>,
) -> Result<TypeIndex, FileError> {
    index_game_dir_with_cache_and_shadow(dir, ruleset, table, var_effects, None, None)
}

pub fn index_game_dir_with_shadow(
    dir: &Path,
    ruleset: &RuleSet,
    table: &StringTable,
    var_effects: &HashSet<String>,
    shadow: &LayerShadow,
) -> Result<TypeIndex, FileError> {
    index_game_dir_with_cache_and_shadow(dir, ruleset, table, var_effects, None, Some(shadow))
}

pub fn index_game_dir_with_parse_cache(
    dir: &Path,
    ruleset: &RuleSet,
    table: &StringTable,
    var_effects: &HashSet<String>,
    cache_dir: &Path,
    game: &str,
) -> Result<TypeIndex, FileError> {
    let cache = open_parse_cache(cache_dir, game, dir);
    index_game_dir_with_cache_and_shadow(dir, ruleset, table, var_effects, cache.as_ref(), None)
}

pub fn index_game_dir_with_parse_cache_and_shadow(
    dir: &Path,
    ruleset: &RuleSet,
    table: &StringTable,
    var_effects: &HashSet<String>,
    cache_dir: &Path,
    game: &str,
    shadow: &LayerShadow,
) -> Result<TypeIndex, FileError> {
    let cache = open_parse_cache(cache_dir, game, dir);
    index_game_dir_with_cache_and_shadow(
        dir,
        ruleset,
        table,
        var_effects,
        cache.as_ref(),
        Some(shadow),
    )
}

fn index_game_dir_with_cache_and_shadow(
    dir: &Path,
    ruleset: &RuleSet,
    table: &StringTable,
    var_effects: &HashSet<String>,
    cache: Option<&ParseCache>,
    shadow: Option<&LayerShadow>,
) -> Result<TypeIndex, FileError> {
    let mut config = search_config_for(dir);
    apply_config_folders(&mut config, &ruleset.folders);
    let mgr = FileManager::with_string_table(config, table.clone());
    let discovered = mgr.discover_files()?;
    let discovered: Vec<_> = discovered
        .into_iter()
        .filter(|file| !shadow.is_some_and(|shadow| shadow.hides(&file.logical_path)))
        .collect();
    let files = parse_discovered_files_for_index(discovered, table, cache, &mgr.config);
    // Before `?`, so a scan that fails on one file still prunes what it wrote.
    if let Some(cache) = cache
        && cache.wrote.swap(false, Ordering::Relaxed)
    {
        workspace_cache::prune(&cache.dir, cache.fingerprint);
    }
    Ok(index_discovered_files(
        files?,
        ruleset,
        table,
        Some(var_effects),
        Some(cwtools_validation::subtype_membership_for_instance),
    ))
}

pub(crate) fn apply_config_folders(config: &mut FileManagerConfig, folders: &[String]) {
    if folders.is_empty() {
        return;
    }
    if folders.iter().any(|f| config.root.join(f).is_dir()) {
        config.include_dirs = outermost_folders(folders);
    }
}

/// `folders` without those inside another listed one, whose walk finds their files
/// already. The EU4 rules list `common` and most folders in it.
fn outermost_folders(folders: &[String]) -> Vec<String> {
    let covered = |index: usize| {
        folders.iter().enumerate().any(|(other, parent)| {
            folders[index]
                .strip_prefix(parent.as_str())
                .is_some_and(|rest| rest.starts_with('/') || (rest.is_empty() && other < index))
        })
    };
    (0..folders.len())
        .filter(|&index| !covered(index))
        .map(|index| folders[index].clone())
        .collect()
}

/// Build the `FileManagerConfig` a workspace scan should use, narrowed to the ruleset's
/// `folders`. A multi-mod workspace gets exactly those folders, since its root lacks the
/// game folders themselves. Shared so the CLI and the editor discover the same files (#284).
pub fn workspace_discovery_config(root: &Path, ruleset: Option<&RuleSet>) -> FileManagerConfig {
    let mut config = search_config_for(root);
    if let Some(ruleset) = ruleset {
        apply_config_folders(&mut config, &ruleset.folders);
        if classify_directory(root) == DirectoryType::MultipleMod && !ruleset.folders.is_empty() {
            config.include_dirs = outermost_folders(&ruleset.folders);
        }
    }
    config
}

/// Discover the workspace's script files from a config built by
/// [`workspace_discovery_config`]. Handles single-mod and multi-mod workspaces, so the
/// CLI and LSP share one branching point (#284).
pub fn discover_workspace_files(
    config: FileManagerConfig,
) -> Result<Vec<DiscoveredFile>, FileError> {
    discover_workspace_files_with_usage(config).map(|(files, _)| files)
}

/// The files from [`discover_workspace_files`] plus how many eligible files the
/// shared cap consumed, so a later parent walk can continue from the remainder.
pub fn discover_workspace_files_with_usage(
    config: FileManagerConfig,
) -> Result<(Vec<DiscoveredFile>, usize), FileError> {
    let (files, failures, examined) = discover_workspace_files_with_failures(config)?;
    if let Some(failure) = failures
        .iter()
        .find(|failure| failure.is_file_count_budget())
    {
        return Err(FileError::FileCountBudget(failure.path.clone()));
    }
    Ok((files, examined))
}

fn discover_workspace_files_with_failures(
    config: FileManagerConfig,
) -> Result<
    (
        Vec<DiscoveredFile>,
        Vec<cwtools_file_manager::file_manager::DiscoveryFailure>,
        usize,
    ),
    FileError,
> {
    let (kind, mut failures) =
        cwtools_file_manager::file_manager::classify_directory_with_failures(&config.root);
    let manager = FileManager::new(config);
    let (files, walk_failures, examined) = if kind == DirectoryType::MultipleMod {
        manager.discover_files_multi_mod_with_usage()
    } else {
        let (files, failures) = manager.discover_files_with_failures()?;
        let examined = files.len();
        (files, failures, examined)
    };
    failures.extend(walk_failures);
    Ok((files, failures, examined))
}

/// The replace paths of the primary mod and any parents, applied to vanilla
/// files below them. Their order does not affect which base-game paths are
/// hidden, so this shadow is only used against the lower-priority game index.
pub fn vanilla_replacement_shadow(primary_root: &Path, parent_roots: &[PathBuf]) -> LayerShadow {
    let mut shadow = LayerShadow::default();
    shadow.claim_descriptor(primary_root);
    for root in parent_roots {
        shadow.claim_descriptor(root);
    }
    shadow
}

/// Remove indexed vanilla instances under a higher-priority mod layer's
/// `replace_path`s. `source` is the install-root path preserved by the vanilla
/// cache; matching is against its logical path and shares `LayerShadow`'s
/// separator, case and directory-boundary rules. A shadow without
/// `replace_path`s hides nothing, so the instances pass through untouched.
pub fn filter_vanilla_index(
    per_type: impl IntoIterator<Item = (String, Vec<(Arc<str>, cwtools_index::TypeInstance)>)>,
    vanilla_root: &Path,
    shadow: &LayerShadow,
) -> HashMap<String, Vec<(Arc<str>, cwtools_index::TypeInstance)>> {
    if !shadow.has_replace_paths() {
        return per_type.into_iter().collect();
    }
    // A source under the root as given needs no filesystem call. Only an
    // aliased one is resolved, once per distinct source, against a root
    // resolved once.
    let resolved_root =
        std::fs::canonicalize(vanilla_root).unwrap_or_else(|_| vanilla_root.to_path_buf());
    let mut visible_sources: HashMap<Arc<str>, bool> = HashMap::new();
    per_type
        .into_iter()
        .filter_map(|(type_name, instances)| {
            let visible: Vec<_> = instances
                .into_iter()
                .filter(|(source, _)| {
                    *visible_sources
                        .entry(Arc::clone(source))
                        .or_insert_with(|| {
                            let path = Path::new(source.as_ref());
                            let root = if path.starts_with(vanilla_root) {
                                vanilla_root
                            } else {
                                &resolved_root
                            };
                            !shadow.hides_file_under(root, path)
                        })
                })
                .collect();
            (!visible.is_empty()).then_some((type_name, visible))
        })
        .collect()
}

pub fn discover_and_parse_workspace(
    config: FileManagerConfig,
) -> Result<Vec<cwtools_file_manager::ParsedFile>, FileError> {
    let is_multi_mod = classify_directory(&config.root) == DirectoryType::MultipleMod;
    let mut manager = FileManager::new(config);
    if is_multi_mod {
        manager.discover_and_parse_multi_mod()
    } else {
        manager.discover_and_parse()
    }
}

pub fn discover_workspace(
    request: WorkspaceDiscoveryRequest,
) -> Result<DiscoveryReport, FileError> {
    let WorkspaceDiscoveryRequest {
        mut roots,
        kinds,
        mut config,
        policy,
    } = request;
    if roots.is_empty() {
        roots.push(config.root.clone());
    }
    #[cfg(test)]
    probe::WALKS.with_borrow_mut(|walks| walks.extend(roots.iter().cloned()));
    if policy == DiscoveryPolicy::Vanilla {
        let defaults = FileManagerConfig::default();
        config.exclude_patterns = defaults.exclude_patterns;
        config.exclude_dir_patterns = defaults.exclude_dir_patterns;
    }

    let mut report = DiscoveryReport::default();
    let unlimited = config.scan_budget.max_files == 0;
    let mut remaining = config.scan_budget.files_remaining();
    if kinds.contains(&FileKind::Script) {
        for root in &roots {
            let mut script_config = config.clone();
            script_config.root = root.clone();
            // A one-file probe detects an omitted eligible file when the shared
            // countdown is already zero; zero in ScanBudget means unlimited.
            script_config.scan_budget.max_files = if unlimited { 0 } else { remaining.max(1) };
            let (files, failures, examined) =
                discover_workspace_files_with_failures(script_config)?;
            if !unlimited && remaining == 0 && examined > 0 {
                report.failures.push(
                    cwtools_file_manager::file_manager::DiscoveryFailure::file_count_budget(
                        root.clone(),
                    ),
                );
                return Ok(report);
            }
            remaining = remaining.saturating_sub(examined);
            report.examined = report.examined.saturating_add(examined);
            report.failures.extend(failures);
            report
                .files
                .extend(files.into_iter().map(|file| DiscoveredPath {
                    path: file.path,
                    root_relative_path: file.logical_path,
                    kind: FileKind::Script,
                }));
            if report
                .failures
                .iter()
                .any(|failure| failure.is_file_count_budget())
            {
                return Ok(report);
            }
        }
    }

    let other_kinds: Vec<FileKind> = kinds
        .into_iter()
        .filter(|kind| *kind != FileKind::Script)
        .collect();
    if !other_kinds.is_empty() {
        for root in &roots {
            let mut other_config = config.clone();
            other_config.root = root.clone();
            other_config.scan_budget.max_files = if unlimited { 0 } else { remaining.max(1) };
            let discovered = if classify_directory(root) == DirectoryType::MultipleMod {
                discover_paths_multi_mod(&other_config, &other_kinds)
            } else {
                discover_paths(&[root], &other_config, &other_kinds)?
            };
            if !unlimited && remaining == 0 && discovered.examined > 0 {
                report.failures.push(
                    cwtools_file_manager::file_manager::DiscoveryFailure::file_count_budget(
                        root.clone(),
                    ),
                );
                return Ok(report);
            }
            remaining = remaining.saturating_sub(discovered.examined);
            report.examined = report.examined.saturating_add(discovered.examined);
            report.files.extend(discovered.files);
            report.failures.extend(discovered.failures);
            if report
                .failures
                .iter()
                .any(|failure| failure.is_file_count_budget())
            {
                return Ok(report);
            }
        }
    }
    Ok(report)
}

pub fn discover_localisation_files(
    roots: &[PathBuf],
    ignore_files: &[String],
    ignore_dirs: &[String],
    policy: DiscoveryPolicy,
) -> Result<DiscoveryReport, FileError> {
    let mut config = FileManagerConfig::default();
    if policy == DiscoveryPolicy::Workspace {
        config.exclude_patterns.extend(ignore_files.iter().cloned());
        config
            .exclude_dir_patterns
            .extend(ignore_dirs.iter().cloned());
    }
    discover_workspace(WorkspaceDiscoveryRequest {
        roots: roots.to_vec(),
        kinds: vec![FileKind::Localisation],
        config,
        policy,
    })
}

pub fn search_config_for(directory: &Path) -> FileManagerConfig {
    let known_script_folders = [
        "common",
        "events",
        "history",
        "interface",
        "decisions",
        "missions",
        "gfx",
        "sound",
        "music",
        "static_modifiers",
        "buildings",
        "technologies",
        "ethics",
        "policies",
        "ship_sizes",
        "pop_faction",
        "starbases_consolidated",
        "traits",
        "edicts",
        "traditions",
        "ascension_perks",
        "governments",
        "country_types",
        "bypass",
        "dlc_list",
        "subject_types",
        "casus_belli",
        "war_goals",
        "bombardment_stances",
        "armies",
        "deposits",
        "planet_classes",
        "tile_blockers",
        "species_rights",
        "observation_station_missions",
        "star_classes",
        "ambient_objects",
        "name_lists",
        "notification_modifier",
        "component_tags",
        "event_chains",
        "personalities",
        "global_ship_designs",
        "graphical_cultures",
        "species_archetypes",
        "resources",
        "species_classes",
        "buildable_pops",
        "opinion_modifiers",
        "leader_class_enum",
        "asteroid_belt",
        "solar_system_initializers",
        "fallen_empires",
    ];
    let dir_name = directory.file_name().and_then(|n| n.to_str()).unwrap_or("");

    let script_exts = cwtools_file_manager::file_manager::SCRIPT_EXTENSIONS;
    let has_script_files = std::fs::read_dir(directory)
        .ok()
        .is_some_and(|mut entries| {
            entries.any(|e| {
                if let Ok(entry) = e {
                    entry
                        .path()
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| script_exts.contains(&ext))
                } else {
                    false
                }
            })
        });

    if known_script_folders.contains(&dir_name) || dir_name.ends_with(".txt") || has_script_files {
        FileManagerConfig {
            root: directory.to_path_buf(),
            include_dirs: vec![".".into()],
            ..Default::default()
        }
    } else {
        FileManagerConfig {
            root: directory.to_path_buf(),
            ..Default::default()
        }
    }
}

pub fn load_rules(
    rules: &RulesInput,
    table: &StringTable,
) -> Result<(RuleSet, Vec<RuleParseError>), String> {
    match rules {
        RulesInput::Dir(dir) => Ok(load_ruleset_from_dir(dir, table, ScanBudget::default())),
        RulesInput::File(file) => load_ruleset_from_file(file, table, ScanBudget::default()),
    }
}

#[cfg(test)]
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Per-thread record of the root walks and base-game localisation reads a load makes.
/// `Session::load` runs both on the calling thread, so parallel tests do not mix.
#[cfg(test)]
mod probe {
    use std::cell::RefCell;
    use std::path::PathBuf;

    thread_local! {
        pub(crate) static WALKS: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
        pub(crate) static LOC_READS: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loaded_parse_keeps_the_fingerprint_it_was_parsed_from() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("source.txt");
        std::fs::write(&path, "a = 1\n").unwrap();
        let loaded = load_or_parse(
            &path,
            &StringTable::new(),
            None,
            ParseCacheUse::Full,
            None,
            None,
        )
        .unwrap()
        .expect("uncapped load");

        std::fs::write(&path, "a = 200\n").unwrap();
        assert_ne!(
            workspace_cache::source_cache_key(&path),
            loaded.fingerprint.metadata
        );
    }

    #[test]
    fn load_or_parse_without_a_budget_preserves_warm_load_modes_and_fingerprints() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("source.txt");
        let text = "a = \"unterminated";
        std::fs::write(&path, text).unwrap();
        let table = StringTable::new();
        let cache = open_parse_cache(tmp.path(), "hoi4", tmp.path()).unwrap();
        let load = |mode, snapshot_size| {
            load_or_parse(&path, &table, Some(&cache), mode, None, snapshot_size)
                .unwrap()
                .unwrap()
        };
        let cold = load(ParseCacheUse::Full, None);
        assert!(!cold.parsed.errors.is_empty());
        assert_eq!(cold.fingerprint.source_size, text.len() as u64);
        assert_eq!(
            cold.fingerprint.metadata,
            workspace_cache::source_cache_key(&path)
        );
        cache.wrote.store(false, Ordering::Relaxed);

        for snapshot_size in [None, Some(text.len() as u64)] {
            let full = load(ParseCacheUse::Full, snapshot_size);
            assert_eq!(full.parsed.errors.len(), cold.parsed.errors.len());
            assert!(full.fingerprint == cold.fingerprint);
            let index = load(ParseCacheUse::Index, snapshot_size);
            assert!(index.parsed.errors.is_empty());
            assert!(index.fingerprint == cold.fingerprint);
        }
        assert!(!cache.wrote.load(Ordering::Relaxed));
    }

    #[test]
    fn parse_discovered_files_for_index_treats_a_zero_cap_as_unlimited() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("mod");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "x = 1\n").unwrap();
        let cache_dir = tmp.path().join("cache");
        std::fs::create_dir_all(&cache_dir).unwrap();

        let table = StringTable::new();
        let cache = open_parse_cache(&cache_dir, "hoi4", &root).expect("parse cache");
        let config = FileManagerConfig {
            root: root.clone(),
            max_file_size: 0,
            ..Default::default()
        };
        let parsed = parse_discovered_files_for_index(
            vec![DiscoveredFile {
                path: root.join("a.txt"),
                logical_path: "a.txt".to_string(),
            }],
            &table,
            Some(&cache),
            &config,
        )
        .unwrap();
        assert_eq!(parsed.len(), 1, "a zero cap must not refuse the file");
        assert_eq!(
            parsed[0].root_children.len(),
            1,
            "the file must be parsed whole"
        );
    }

    #[test]
    fn parse_discovered_files_for_index_rejects_the_whole_input_over_a_positive_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("mod");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "x = 1\n").unwrap();
        let cache_dir = tmp.path().join("cache");
        std::fs::create_dir_all(&cache_dir).unwrap();

        let table = StringTable::new();
        let cache = open_parse_cache(&cache_dir, "hoi4", &root).expect("parse cache");
        let config = FileManagerConfig {
            root: root.clone(),
            max_file_size: 2,
            ..Default::default()
        };
        let parsed = parse_discovered_files_for_index(
            vec![DiscoveredFile {
                path: root.join("a.txt"),
                logical_path: "a.txt".to_string(),
            }],
            &table,
            Some(&cache),
            &config,
        );
        assert!(
            parsed.is_err(),
            "an over-cap file must be refused, not truncated"
        );
        assert!(
            !cache.wrote.load(Ordering::Relaxed),
            "a refused read must not write a cache entry"
        );
    }

    #[test]
    fn vanilla_auxiliary_discovery_caps_scripts_and_loc_but_not_resources() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("vanilla");
        let aux = |max_files| {
            let budget = ScanBudget {
                max_files,
                ..ScanBudget::default()
            };
            build_vanilla_cache_aux_with_budget(&root, &TypeIndex::new(), None, None, budget)
        };
        std::fs::create_dir_all(root.join("gfx")).unwrap();
        for name in ["a.dds", "b.dds", "c.dds"] {
            std::fs::write(root.join("gfx").join(name), "").unwrap();
        }
        assert_eq!(
            aux(1).unwrap().file_paths.len(),
            3,
            "resources are listed past the cap"
        );

        std::fs::create_dir_all(root.join("common")).unwrap();
        for name in ["a.txt", "b.txt"] {
            std::fs::write(root.join("common").join(name), "x").unwrap();
        }
        let cache = tmp.path().join("existing.cwv");
        std::fs::write(&cache, b"old cache").unwrap();
        assert!(
            write_vanilla_cache_checked(&TypeIndex::new(), "hoi4", "fp", &cache, aux(1)).is_err()
        );
        assert_eq!(std::fs::read(&cache).unwrap(), b"old cache");

        std::fs::remove_file(root.join("common/b.txt")).unwrap();
        assert!(aux(1).is_ok(), "an exact cap is complete");
        std::fs::create_dir_all(root.join("localisation")).unwrap();
        std::fs::write(
            root.join("localisation/a_l_english.yml"),
            "l_english:\n key:0 \"hi\"\n",
        )
        .unwrap();
        assert!(aux(1).is_err(), "script and loc files share one file cap");
        assert!(aux(2).is_ok());
    }

    #[test]
    fn vanilla_cache_write_replaces_the_cache_and_keeps_the_old_one_on_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let name = vanilla_cache::cache_file_name("hoi4", "fp");
        let cache = tmp.path().join(&name);
        let write = |fingerprint, aux| {
            write_vanilla_cache_checked(&TypeIndex::new(), "hoi4", fingerprint, &cache, aux)
        };
        let stored = || vanilla_cache::load(&cache).unwrap().1;

        write("v1", Ok(Default::default())).unwrap();
        assert_eq!(stored(), "v1");
        write("v2", Ok(Default::default())).unwrap();
        assert_eq!(stored(), "v2", "a second write replaces the first");
        let missing = FileError::MissingRoot(tmp.path().join("gone"));
        write("v3", Err(missing)).unwrap_err();
        assert_eq!(stored(), "v2", "a failed write keeps the previous cache");

        let files: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files, [name], "no temp file may outlive a write");
    }

    #[test]
    fn file_index_cap_counts_scripts_and_loc_but_lists_every_resource() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("common")).unwrap();
        std::fs::create_dir_all(root.join("gfx")).unwrap();
        std::fs::write(root.join("common/a.txt"), "x").unwrap();
        for name in ["a.dds", "b.dds", "c.dds"] {
            std::fs::write(root.join("gfx").join(name), "").unwrap();
        }
        let paths = |max_files| {
            let budget = ScanBudget {
                max_files,
                ..ScanBudget::default()
            };
            discover_file_index_paths_with_budget(
                root,
                &[],
                &[],
                DiscoveryPolicy::Workspace,
                budget,
            )
        };
        let mut found = paths(1).expect("resources must not count toward the cap");
        found.sort();
        assert_eq!(
            found,
            ["common/a.txt", "gfx/a.dds", "gfx/b.dds", "gfx/c.dds"]
        );

        std::fs::write(root.join("common/b.txt"), "x").unwrap();
        assert!(matches!(paths(1), Err(FileError::FileCountBudget(_))));
        assert_eq!(paths(2).unwrap().len(), 5);
    }

    #[test]
    fn workspace_discovery_shares_the_file_budget_across_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let roots = [tmp.path().join("a"), tmp.path().join("b")];
        for root in &roots {
            std::fs::create_dir_all(root.join("common")).unwrap();
            std::fs::write(root.join("common/one.txt"), "x").unwrap();
        }
        let config = FileManagerConfig {
            root: roots[0].clone(),
            include_dirs: vec!["common".into()],
            scan_budget: ScanBudget {
                max_files: 1,
                ..ScanBudget::default()
            },
            ..Default::default()
        };
        let run = || {
            discover_workspace(WorkspaceDiscoveryRequest {
                roots: roots.to_vec(),
                kinds: vec![FileKind::Script],
                config: config.clone(),
                policy: DiscoveryPolicy::Workspace,
            })
            .unwrap()
        };
        let report = run();
        assert_eq!(report.files.len(), 1);
        assert!(
            report
                .failures
                .iter()
                .any(|failure| failure.is_file_count_budget())
        );

        std::fs::remove_file(roots[1].join("common/one.txt")).unwrap();
        std::fs::write(roots[1].join("common/README.txt"), "ignored").unwrap();
        let report = run();
        assert_eq!(report.files.len(), 1);
        assert!(
            report.failures.is_empty(),
            "an excluded file after the exact cap is not exhaustion"
        );

        std::fs::create_dir_all(roots[1].join("gfx")).unwrap();
        std::fs::write(roots[1].join("gfx/icon.dds"), "").unwrap();
        let mixed = discover_workspace(WorkspaceDiscoveryRequest {
            roots: roots.to_vec(),
            kinds: vec![FileKind::Script, FileKind::Resource],
            config,
            policy: DiscoveryPolicy::Workspace,
        })
        .unwrap();
        assert_eq!(mixed.files.len(), 1);
        assert!(
            mixed
                .failures
                .iter()
                .any(|failure| failure.is_file_count_budget())
        );
    }

    #[test]
    fn cli_script_budget_applies_to_cold_and_cached_sources() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("mod");
        let cache_dir = tmp.path().join("cache");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        let paths = [root.join("a.txt"), root.join("b.txt")];
        for path in &paths {
            std::fs::write(path, "x = 1\n").unwrap();
        }
        let files: Vec<_> = paths
            .iter()
            .map(|path| DiscoveredFile {
                path: path.clone(),
                logical_path: path.file_name().unwrap().to_string_lossy().into_owned(),
            })
            .collect();
        let table = StringTable::new();
        let cache = open_parse_cache(&cache_dir, "hoi4", &root).unwrap();
        let run = |limit: u64, use_cache: bool| {
            let bytes = ScanBytes::new();
            let incomplete = AtomicBool::new(false);
            let budget = ParseReadBudget {
                max_file_size: u64::MAX,
                max_scan_bytes: limit,
                bytes: &bytes,
                incomplete: &incomplete,
            };
            let parsed =
                parse_discovered_files(files.clone(), &table, use_cache.then_some(&cache), &budget);
            (parsed.len(), incomplete.load(Ordering::Relaxed))
        };
        assert_eq!(
            run(6, false),
            (1, true),
            "cold source reads share one budget"
        );
        assert_eq!(run(12, false), (2, false), "an exact cap is complete");
        assert_eq!(run(0, true), (2, false), "prime both cache entries");
        cache.wrote.store(false, Ordering::Relaxed);
        assert_eq!(
            run(6, true),
            (1, true),
            "cache hits still consume the budget"
        );
        assert!(
            !cache.wrote.load(Ordering::Relaxed),
            "the accepted parse reused its cache"
        );
    }

    #[test]
    fn base_game_budget_rejects_partial_cold_and_cached_acquisition() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("vanilla");
        let cache_dir = tmp.path().join("cache");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        let files: Vec<_> = ["a.txt", "b.txt"]
            .into_iter()
            .map(|name| {
                let path = root.join(name);
                std::fs::write(&path, "x = 1\n").unwrap();
                DiscoveredFile {
                    path,
                    logical_path: name.into(),
                }
            })
            .collect();
        let table = StringTable::new();
        let cache = open_parse_cache(&cache_dir, "hoi4", &root).unwrap();
        let config = |max_bytes| FileManagerConfig {
            root: root.clone(),
            scan_budget: ScanBudget {
                max_bytes,
                ..ScanBudget::default()
            },
            ..Default::default()
        };
        assert!(parse_discovered_files_for_index(files.clone(), &table, None, &config(6)).is_err());
        assert_eq!(
            parse_discovered_files_for_index(files.clone(), &table, Some(&cache), &config(0))
                .unwrap()
                .len(),
            2
        );
        cache.wrote.store(false, Ordering::Relaxed);
        assert!(parse_discovered_files_for_index(files, &table, Some(&cache), &config(6)).is_err());
        assert!(
            !cache.wrote.load(Ordering::Relaxed),
            "the accepted source came from cache"
        );
    }

    #[test]
    fn inline_registry_retains_only_successfully_indexed_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("inline.txt");
        std::fs::write(&path, "one = yes\n").unwrap();
        let table = StringTable::new();
        let bytes = ScanBytes::new();
        let incomplete = AtomicBool::new(false);
        let budget = ParseReadBudget {
            max_file_size: 1024,
            max_scan_bytes: 1024,
            bytes: &bytes,
            incomplete: &incomplete,
        };
        let loaded = load_or_parse(
            &path,
            &table,
            None,
            ParseCacheUse::Full,
            Some(&budget),
            None,
        )
        .unwrap()
        .unwrap();
        let (sources, registry, incomplete) = take_indexed_inline_scripts(vec![ParsedFileSource {
            path,
            logical_path: "common/inline_scripts/test.txt".into(),
            parsed: loaded.parsed,
            fingerprint: loaded.fingerprint,
        }]);
        assert!(!incomplete);
        assert_eq!(sources.len(), 1);
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn validation_and_inline_rereads_reject_a_grown_source() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("script.txt");
        std::fs::write(&path, "x = 1\n").unwrap();
        let table = StringTable::new();
        let bytes = ScanBytes::new();
        let incomplete = AtomicBool::new(false);
        let budget = ParseReadBudget {
            max_file_size: 6,
            max_scan_bytes: 6,
            bytes: &bytes,
            incomplete: &incomplete,
        };
        let loaded = load_or_parse(
            &path,
            &table,
            None,
            ParseCacheUse::Full,
            Some(&budget),
            None,
        )
        .unwrap()
        .unwrap();
        let file = SourceFile {
            path: path.clone(),
            logical_path: "common/inline_scripts/test.txt".into(),
            fingerprint: loaded.fingerprint,
        };
        std::fs::write(&path, "x".repeat(64 * 1024)).unwrap();
        assert!(
            load_or_parse(
                &path,
                &table,
                None,
                ParseCacheUse::Full,
                None,
                Some(file.fingerprint.source_size)
            )
            .is_err()
        );
        let (_, _, inline_incomplete) = take_indexed_inline_scripts(vec![ParsedFileSource {
            path: file.path,
            logical_path: file.logical_path,
            fingerprint: file.fingerprint,
            parsed: loaded.parsed,
        }]);
        assert!(
            inline_incomplete,
            "a changed inline script makes the run incomplete"
        );
    }

    /// The filename must survive both halves of the fingerprint verbatim where
    /// it can, so a cache stays findable across runs (and shared with the LSP).
    #[test]
    fn vanilla_cache_path_is_sanitized_and_stable() {
        let path = vanilla_cache_path(Path::new("/cache"), "hoi4", "v1.19.2.0|rs:493876ece638460f");
        assert_eq!(
            path,
            Path::new("/cache/vanilla-hoi4-v1.19.2.0_rs_493876ece638460f.cwv")
        );
    }

    #[test]
    fn load_rules_returns_directory_read_errors_as_coded_diagnostics() {
        let file = tempfile::NamedTempFile::new().expect("temp file");
        let table = StringTable::new();

        let (ruleset, errors) = load_rules(&RulesInput::Dir(file.path().to_path_buf()), &table)
            .expect("directory load remains non-fatal");

        assert!(ruleset.types.is_empty());
        assert_eq!(errors.len(), 1, "errors: {errors:?}");
        assert_eq!(errors[0].code, "CW600");
        assert_eq!(errors[0].severity, ErrorSeverity::Error);
        assert!(
            errors[0].to_string().starts_with(&format!(
                "{}:1:0: CW600: read directory error:",
                file.path().display()
            )),
            "error: {}",
            errors[0]
        );
    }

    #[test]
    fn vanilla_gated_checks_are_silent_once_the_index_is_loaded() {
        for game in [Game::Hoi4, Game::Stellaris, Game::Ck3] {
            assert!(vanilla_gated_checks(game, true).is_empty(), "{game}");
        }
    }

    #[test]
    fn vanilla_gated_checks_name_the_families_that_go_quiet() {
        assert_eq!(
            vanilla_gated_checks(Game::Hoi4, false),
            [
                "CW113", "CW222", "CW292", "CW296", "CW297", "CW298", "CW299", "CW500", "CW504"
            ]
        );
        assert_eq!(
            vanilla_gated_checks(Game::Stellaris, false),
            ["CW113", "CW222", "CW227", "CW229", "CW250", "CW500"]
        );
    }

    #[test]
    fn default_cache_dir_is_absolute_and_honors_env() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Must be absolute on both Unix and Windows; a relative XDG/LAPPDATA
        // override would break the cache-key canonicalization.
        let dir = default_cache_dir().expect("cache dir");
        assert!(
            dir.is_absolute(),
            "{dir:?} must be absolute on {}",
            std::env::consts::OS
        );
        // XDG_CACHE_HOME wins over HOME on every platform.
        let tmp = tempfile::tempdir().unwrap();
        let xdg = tmp.path().join("xdg");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&xdg).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let prev_xdg = std::env::var("XDG_CACHE_HOME").ok();
        let prev_home = std::env::var("HOME").ok();
        let prev_la = std::env::var("LOCALAPPDATA").ok();
        struct EnvGuard {
            key: &'static str,
            prev: Option<String>,
        }
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                // SAFETY: test-only; serialized by ENV_LOCK
                unsafe {
                    if let Some(v) = self.prev.take() {
                        std::env::set_var(self.key, v);
                    } else {
                        std::env::remove_var(self.key);
                    }
                }
            }
        }
        let _g1 = EnvGuard {
            key: "XDG_CACHE_HOME",
            prev: prev_xdg,
        };
        let _g2 = EnvGuard {
            key: "HOME",
            prev: prev_home,
        };
        let _g3 = EnvGuard {
            key: "LOCALAPPDATA",
            prev: prev_la,
        };
        // SAFETY: test-only; serialized by ENV_LOCK
        unsafe {
            std::env::set_var("XDG_CACHE_HOME", &xdg);
            std::env::set_var("HOME", &home);
            std::env::set_var("LOCALAPPDATA", "");
        }
        let resolved = default_cache_dir().unwrap();
        assert_eq!(resolved, xdg.join("cwtools"));
    }

    #[test]
    fn default_cache_dir_falls_back_to_temp_when_no_home() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev_xdg = std::env::var("XDG_CACHE_HOME").ok();
        let prev_home = std::env::var("HOME").ok();
        let prev_la = std::env::var("LOCALAPPDATA").ok();
        struct EnvGuard {
            key: &'static str,
            prev: Option<String>,
        }
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                // SAFETY: test-only; serialized by ENV_LOCK
                unsafe {
                    if let Some(v) = self.prev.take() {
                        std::env::set_var(self.key, v);
                    } else {
                        std::env::remove_var(self.key);
                    }
                }
            }
        }
        let _g1 = EnvGuard {
            key: "XDG_CACHE_HOME",
            prev: prev_xdg,
        };
        let _g2 = EnvGuard {
            key: "HOME",
            prev: prev_home,
        };
        let _g3 = EnvGuard {
            key: "LOCALAPPDATA",
            prev: prev_la,
        };
        // SAFETY: test-only; serialized by ENV_LOCK
        unsafe {
            std::env::remove_var("XDG_CACHE_HOME");
            std::env::remove_var("HOME");
            std::env::remove_var("LOCALAPPDATA");
        }
        let dir = default_cache_dir().expect("fallback");
        assert!(dir.to_string_lossy().contains("cwtools"));
        assert!(dir.is_absolute());
    }

    #[test]
    fn load_loc_service_scopes_to_requested_languages() {
        let tmp = tempfile::tempdir().unwrap();
        let loc = tmp.path().join("localisation");
        std::fs::create_dir_all(&loc).unwrap();
        std::fs::write(loc.join("en_l_english.yml"), "l_english:\n k1:0 \"hi\"\n").unwrap();
        std::fs::write(
            loc.join("fr_l_french.yml"),
            "l_french:\n k2:0 \"bonjour\"\n",
        )
        .unwrap();
        let all = load_loc_service(&[tmp.path()], None, &[], &[], None).unwrap();
        assert_eq!(all.files().len(), 2);
        let scoped =
            load_loc_service(&[tmp.path()], Some(&[Lang::English]), &[], &[], None).unwrap();
        assert_eq!(scoped.files().len(), 1);
        assert_eq!(scoped.files()[0].lang, Some(Lang::English));
        std::fs::write(loc.join("names.csv"), "key;english;french\nfoo;Foo;Bar\n").unwrap();
        let scoped_with_csv =
            load_loc_service(&[tmp.path()], Some(&[Lang::English]), &[], &[], None).unwrap();
        assert!(
            scoped_with_csv
                .files()
                .iter()
                .any(|f| f.csv_dialect.is_some())
        );
    }

    #[test]
    fn load_loc_service_respects_ignore_globs() {
        let tmp = tempfile::tempdir().unwrap();
        let loc = tmp.path().join("localisation");
        std::fs::create_dir_all(&loc).unwrap();
        std::fs::write(loc.join("keep_l_english.yml"), "l_english:\n k:0 \"hi\"\n").unwrap();
        std::fs::write(
            loc.join("skip_me_l_english.yml"),
            "l_english:\n k2:0 \"hi\"\n",
        )
        .unwrap();
        let filtered =
            load_loc_service(&[tmp.path()], None, &["skip_*".to_string()], &[], None).unwrap();
        assert_eq!(filtered.files().len(), 1);
        assert!(filtered.files()[0].path.contains("keep"));
    }

    #[test]
    fn localisation_discovery_layers_multi_mod_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for (name, path, replace_path) in
            [("a", "mods/a", None), ("b", "mods/b", Some("localisation"))]
        {
            let descriptor = root.join("mod").join(format!("{name}.mod"));
            std::fs::create_dir_all(descriptor.parent().unwrap()).unwrap();
            let replace_path = replace_path
                .map(|path| format!("replace_path = \"{path}\"\n"))
                .unwrap_or_default();
            std::fs::write(
                descriptor,
                format!("name = \"{name}\"\npath = \"{path}\"\n{replace_path}"),
            )
            .unwrap();
        }
        for path in [
            "mods/a/localisation/shared_l_english.yml",
            "mods/a/localisation/nested/kept_l_english.yml",
            "mods/b/localisation/shared_l_english.yml",
        ] {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }

        let discovery = discover_localisation_files(
            &[root.to_path_buf()],
            &[],
            &[],
            DiscoveryPolicy::Workspace,
        )
        .unwrap();

        assert_eq!(discovery.files.len(), 2);
        assert!(discovery.files.iter().any(|file| {
            file.path.starts_with(root.join("mods/b"))
                && file.root_relative_path == "localisation/shared_l_english.yml"
        }));
        assert!(discovery.files.iter().any(|file| {
            file.path.starts_with(root.join("mods/a"))
                && file.root_relative_path == "localisation/nested/kept_l_english.yml"
        }));
    }

    #[test]
    fn discovery_policy_keeps_workspace_ignores_out_of_vanilla() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("localisation/skip_l_english.yml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "l_english:\n k:0 \"hi\"\n").unwrap();
        let mut config = FileManagerConfig {
            root: tmp.path().to_path_buf(),
            ..Default::default()
        };
        config.exclude_patterns.push("skip_*".to_string());
        let roots = vec![tmp.path().to_path_buf()];

        let workspace = discover_workspace(WorkspaceDiscoveryRequest {
            roots: roots.clone(),
            kinds: vec![FileKind::Localisation],
            config: config.clone(),
            policy: DiscoveryPolicy::Workspace,
        })
        .unwrap();
        let vanilla = discover_workspace(WorkspaceDiscoveryRequest {
            roots,
            kinds: vec![FileKind::Localisation],
            config,
            policy: DiscoveryPolicy::Vanilla,
        })
        .unwrap();

        assert!(workspace.files.is_empty());
        assert_eq!(vanilla.files.len(), 1);
    }

    // A cold load walks the base game and reads its localisation once, with or without
    // a cache to write (#1369).

    const COLD_RULES: &str = "types = { type[thing] = { path = \"game/common/things\" } }\n";

    /// Paths and whether the case-sensitive file index resolves each one.
    const COLD_FILE_PROBES: [(&str, bool); 8] = [
        ("gfx/Plain.DDS", true),
        ("gfx/plain.dds", false),
        ("gfx/replaced/old.dds", false),
        ("integrated_dlc/pack/gfx/models/Unit.mesh", true),
        ("gfx/models/Unit.mesh", true),
        ("gfx/models/unit.mesh", false),
        ("localisation/a_l_english.yml", true),
        ("localisation/replaced/r_l_english.yml", false),
    ];

    fn cold_workspace() -> tempfile::TempDir {
        let tmp = cwtools_test_support::write_tree(&[
            ("rules/things.cwt", COLD_RULES),
            (
                "mod/descriptor.mod",
                "replace_path = \"gfx/replaced\"\nreplace_path = \"localisation/replaced\"\n",
            ),
            ("mod/common/things/m.txt", "mod_thing = { }\n"),
            (
                "mod/localisation/m_l_english.yml",
                "l_english:\n mod_key:0 \"m\"\n",
            ),
            ("vanilla/common/things/v.txt", "vanilla_thing = { }\n"),
            ("vanilla/gfx/Plain.DDS", ""),
            ("vanilla/gfx/replaced/old.dds", ""),
            ("vanilla/integrated_dlc/pack/gfx/models/Unit.mesh", ""),
            (
                "vanilla/localisation/a_l_english.yml",
                "l_english:\n vanilla_en:0 \"e\"\n",
            ),
            (
                "vanilla/localisation/b_l_french.yml",
                "l_french:\n vanilla_fr:0 \"f\"\n",
            ),
            (
                "vanilla/localisation/c_l_klingon.yml",
                "l_klingon:\n vanilla_other:0 \"k\"\n",
            ),
            (
                "vanilla/localisation/names.csv",
                "key;english;french\nvanilla_csv;Name;Nom\n",
            ),
            (
                "vanilla/localisation/replaced/r_l_english.yml",
                "l_english:\n replaced_key:0 \"r\"\n",
            ),
        ]);
        std::fs::create_dir_all(tmp.path().join("cache")).unwrap();
        tmp
    }

    /// What a load makes of the base game, in a form two loads compare on.
    #[derive(Debug, PartialEq)]
    struct BaseGameView {
        files: Vec<(&'static str, bool)>,
        loc_keys: Vec<String>,
        languages: Vec<String>,
        failed: bool,
        incomplete: bool,
        complete: bool,
        loc_diagnostics: Vec<String>,
    }

    fn base_game_view(session: &SessionWithFiles) -> BaseGameView {
        let mut loc_keys: Vec<String> = session
            .loc_index()
            .union()
            .iter()
            .map(|key| key.to_string())
            .collect();
        loc_keys.sort();
        let mut languages: Vec<String> = session
            .loc_index()
            .languages_with_data()
            .iter()
            .map(|lang| lang.to_string())
            .collect();
        languages.sort();
        let mut loc_diagnostics: Vec<String> = session
            .loc_project_diagnostics()
            .iter()
            .map(|d| {
                let name = Path::new(&d.file).file_name().unwrap_or_default();
                let name = name.to_string_lossy();
                format!("{name} {}:{} {} {}", d.line, d.col, d.code, d.message)
            })
            .collect();
        loc_diagnostics.sort();
        BaseGameView {
            files: COLD_FILE_PROBES
                .iter()
                .map(|&(path, _)| (path, session.type_index().file_index.contains(path)))
                .collect(),
            loc_keys,
            languages,
            failed: session.discovery_failed,
            incomplete: session.discovery_incomplete,
            complete: session.type_index().complete,
            loc_diagnostics,
        }
    }

    /// Load `ws` and count the discovery passes over its base game and the base-game
    /// localisation files handed to a read. With `cache`, the load writes the base-game
    /// cache, or reads it when an earlier load wrote one.
    fn load_counted(
        ws: &Path,
        cache: bool,
        langs: Option<Vec<Lang>>,
    ) -> (SessionWithFiles, usize, usize) {
        let vanilla = ws.join("vanilla");
        let config = SessionConfig {
            game: Game::Hoi4,
            rules: RulesInput::Dir(ws.join("rules")),
            directory: ws.join("mod"),
            parent_roots: Vec::new(),
            vanilla: Some(vanilla.clone()),
            vanilla_cache: None,
            vanilla_cache_auto: cache.then(|| VanillaCacheAuto {
                dir: ws.join("cache"),
                refresh: false,
            }),
            ignore_files: &[],
            ignore_dirs: &[],
            loc_languages: langs,
            case_sensitive_files: true,
            on_rules_diagnostic: None,
        };
        probe::WALKS.with_borrow_mut(Vec::clear);
        probe::LOC_READS.with_borrow_mut(Vec::clear);
        let session = Session::load(config);
        let walks =
            probe::WALKS.with_borrow(|walks| walks.iter().filter(|root| **root == vanilla).count());
        let reads = probe::LOC_READS.with_borrow(Vec::len);
        (session, walks, reads)
    }

    #[test]
    fn cold_load_walks_and_reads_the_base_game_once() {
        for langs in [None, Some(vec![Lang::English])] {
            let ws = cold_workspace();
            let root = ws.path();
            // One walk is two passes: scripts, then localisation and resources. Four
            // localisation files: a fifth sits under a `replace_path`.
            let (plain, walks, reads) = load_counted(root, false, langs.clone());
            assert_eq!((walks, reads), (2, 4), "no cache, {langs:?}");
            let (written, walks, reads) = load_counted(root, true, langs.clone());
            assert_eq!((walks, reads), (2, 4), "cache write, {langs:?}");
            let (warm, walks, reads) = load_counted(root, true, langs.clone());
            assert_eq!((walks, reads), (0, 0), "warm cache, {langs:?}");
            let (all, _, _) = load_counted(root, true, None);

            let plain = base_game_view(&plain);
            assert_eq!(plain, base_game_view(&written), "cache write, {langs:?}");
            assert_eq!(plain.files, COLD_FILE_PROBES, "{langs:?}");
            assert_eq!(
                (plain.failed, plain.incomplete, plain.complete),
                (false, false, true),
                "{langs:?}"
            );
            let warm = base_game_view(&warm);
            assert_eq!(
                warm.loc_diagnostics, plain.loc_diagnostics,
                "warm cache, {langs:?}"
            );
            assert_eq!(warm.files, plain.files, "warm cache, {langs:?}");
            assert_eq!(warm.loc_keys, plain.loc_keys, "warm cache, {langs:?}");
            assert_eq!(warm.languages, plain.languages, "warm cache, {langs:?}");
            assert_eq!(
                (warm.failed, warm.incomplete, warm.complete),
                (false, false, true),
                "warm cache, {langs:?}"
            );

            let has_key = |key: &str| plain.loc_keys.iter().any(|k| k == key);
            assert!(has_key("mod_key") && has_key("vanilla_en") && has_key("vanilla_csv"));
            assert!(
                !has_key("replaced_key"),
                "replace_path hides base-game localisation"
            );
            assert_eq!(has_key("vanilla_fr"), langs.is_none(), "{langs:?}");
            // No file here has a BOM, so any linted file shows up.
            assert_eq!(
                plain.loc_diagnostics,
                [
                    "m_l_english.yml 1:1 CW254 Localisation files must be UTF-8 BOM, this file is not"
                ],
                "base-game files are not linted, {langs:?}"
            );
            assert!(
                base_game_view(&all)
                    .loc_keys
                    .iter()
                    .any(|k| k == "vanilla_fr"),
                "the cache keeps every language, {langs:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn failed_base_game_walk_fails_the_load_and_writes_no_cache() {
        use std::os::unix::fs::PermissionsExt;
        let ws = cold_workspace();
        // Outside the script folders, so only the whole-install walk reaches it.
        let locked = ws.path().join("vanilla/assets/locked");
        std::fs::create_dir_all(&locked).unwrap();
        let original = std::fs::metadata(&locked).unwrap().permissions();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_dir(&locked).is_ok() {
            std::fs::set_permissions(&locked, original).unwrap();
            return;
        }
        let (session, _, reads) = load_counted(ws.path(), true, None);
        std::fs::set_permissions(&locked, original).unwrap();

        assert!(
            session.type_index().contains("thing", "vanilla_thing"),
            "the script index still loads, so the walk is what failed"
        );
        assert!(session.discovery_failed);
        assert!(session.discovery_incomplete);
        assert!(!session.type_index().complete);
        assert_eq!(reads, 0);
        let cache = std::fs::read_dir(ws.path().join("cache")).unwrap();
        assert_eq!(cache.count(), 0, "an incomplete walk writes no cache");
    }
}
