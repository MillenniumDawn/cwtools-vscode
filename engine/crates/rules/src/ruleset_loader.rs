use crate::post_process::post_process;
#[cfg(test)]
use crate::rules_converter::ast_to_ruleset;
use crate::rules_converter::{
    ast_to_ruleset_raw, validate_comment_directives, validate_option_names,
    validate_root_alias_directives, validate_rule_fields,
};
use crate::rules_types::{CwtDefKind, CwtDefPosition, RuleSet};
use cwtools_error_codes::{
    CW600_RULES_FILE_UNREADABLE, CW602_RULES_UNEXPANDED_ALIAS, CW604_RULES_SYNTAX_ERROR, ErrorCode,
    ErrorSeverity,
};
use cwtools_file_manager::file_manager::{ScanBudget, ScanBytes, read_text_capped};
use cwtools_parser::ast::{ParseError, ParsedFile};
use cwtools_parser::parser::parse_string;
use cwtools_string_table::string_table::StringTable;
use std::collections::HashSet;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct RuleParseError {
    pub file: std::path::PathBuf,
    pub line: u32,
    pub col: u16,
    pub code: &'static str,
    pub severity: ErrorSeverity,
    pub message: String,
    /// An input could not be acquired due to an I/O error.
    pub retryable_io: bool,
}

impl RuleParseError {
    pub fn new(
        code: &ErrorCode,
        file: std::path::PathBuf,
        line: u32,
        col: u16,
        message: String,
    ) -> Self {
        Self {
            file,
            line,
            col,
            code: code.id,
            severity: code.severity,
            message,
            retryable_io: false,
        }
    }

    /// The error to report for a syntax error the parser recovered from in the
    /// rules file `file`, on the line and column the parser gave.
    pub fn syntax(file: &Path, error: &ParseError) -> Self {
        let ParseError::Pos(line, col, message) = error;
        Self::new(
            &CW604_RULES_SYNTAX_ERROR,
            file.to_path_buf(),
            *line,
            *col,
            message.clone(),
        )
    }
}

impl std::fmt::Display for RuleParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}:{}:{}: {}: {}",
            self.file.display(),
            self.line,
            self.col,
            self.code,
            self.message
        )
    }
}

fn directory_read_error(dir: &Path, error: std::io::Error) -> RuleParseError {
    let mut diagnostic = RuleParseError::new(
        &CW600_RULES_FILE_UNREADABLE,
        dir.to_path_buf(),
        1,
        0,
        format!("read directory error: {error}"),
    );
    diagnostic.retryable_io = true;
    diagnostic
}

fn alias_expansion_error(
    dir: &Path,
    ruleset: &RuleSet,
    error: crate::post_process::AliasExpansionError,
) -> RuleParseError {
    let position = ruleset
        .def_positions
        .iter()
        .find(|p| p.kind == CwtDefKind::SingleAlias && p.name == error.name);
    RuleParseError::new(
        &CW602_RULES_UNEXPANDED_ALIAS,
        position.map_or_else(|| dir.to_path_buf(), |p| p.file.clone()),
        position.map_or(1, |p| p.line),
        position.map_or(0, |p| p.col),
        error.message,
    )
}

fn collect_cwt_files(
    dir: &Path,
    out: &mut Vec<std::path::PathBuf>,
    errors: &mut Vec<RuleParseError>,
    remaining_files: &mut usize,
) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            errors.push(directory_read_error(dir, error));
            return;
        }
    };

    let mut kids: Vec<(std::ffi::OsString, std::path::PathBuf, std::fs::FileType)> = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                errors.push(directory_read_error(dir, error));
                continue;
            }
        };
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(error) => {
                errors.push(directory_read_error(&entry.path(), error));
                continue;
            }
        };
        kids.push((entry.file_name(), entry.path(), ft));
    }
    kids.sort_by(|a, b| a.0.cmp(&b.0));

    for (_name, path, ft) in kids {
        if *remaining_files == 0 {
            break;
        }
        if ft.is_symlink() || !(ft.is_dir() || ft.is_file()) {
            continue;
        }
        if ft.is_dir() {
            collect_cwt_files(&path, out, errors, remaining_files);
        } else if path
            .extension()
            .map(|e| e.eq_ignore_ascii_case("cwt"))
            .unwrap_or(false)
            || is_modifiers_log(&path)
        {
            *remaining_files -= 1;
            out.push(path);
        }
    }
}

/// The files [`load_ruleset_from_dir`] reads under `dir`, for a caller that
/// watches them. Unreadable directories are left out; the load reports them.
pub fn ruleset_input_files(dir: &Path, budget: ScanBudget) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    collect_cwt_files(
        dir,
        &mut files,
        &mut Vec::new(),
        &mut budget.files_remaining(),
    );
    files
}

/// The game-generated `logs/modifiers.log` some configs ship in place of a `modifiers` section.
fn is_modifiers_log(path: &Path) -> bool {
    let named = |name: Option<&std::ffi::OsStr>, want: &str| {
        name.is_some_and(|n| n.eq_ignore_ascii_case(want))
    };
    named(path.file_name(), "modifiers.log")
        && named(path.parent().and_then(Path::file_name), "logs")
}

/// Reads the `- name, Category: X` lines and skips everything else.
fn parse_modifiers_log(content: &str) -> Vec<(String, String)> {
    content
        .lines()
        .filter_map(|line| {
            let (name, category) = line.strip_prefix("- ")?.split_once(", Category: ")?;
            let name = name.trim();
            (!name.is_empty() && !name.contains(char::is_whitespace))
                .then(|| (name.to_string(), category.trim().to_string()))
        })
        .collect()
}

/// Appends the log's modifiers that the rules do not already define, so a config entry wins.
fn append_log_modifiers(dst: &mut Vec<(String, String)>, log: Vec<(String, String)>) {
    if log.is_empty() {
        return;
    }
    let mut seen: HashSet<String> = dst.iter().map(|(name, _)| name.to_lowercase()).collect();
    dst.extend(
        log.into_iter()
            .filter(|(name, _)| seen.insert(name.to_lowercase())),
    );
}

pub fn merge_ruleset(dst: &mut RuleSet, src: RuleSet) {
    dst.types.extend(src.types);
    dst.enums.extend(src.enums);
    dst.aliases.extend(src.aliases);
    dst.single_aliases.extend(src.single_aliases);
    dst.complex_enums.extend(src.complex_enums);
    dst.root_rules.extend(src.root_rules);
    for (name, vals) in src.values {
        dst.values.entry(name).or_default().extend(vals);
    }
    dst.modifiers.extend(src.modifiers);
    dst.modifier_categories.extend(src.modifier_categories);
    dst.scope_links.extend(src.scope_links);
    dst.scope_inputs.extend(src.scope_inputs);
    dst.scope_groups.extend(src.scope_groups);
    dst.link_inputs.extend(src.link_inputs);
    dst.folders.extend(src.folders);
    dst.localisation_commands.extend(src.localisation_commands);
}

fn parse_folders_list(content: &str) -> Vec<String> {
    content
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.to_string())
        .collect()
}

struct FileRules {
    ruleset: RuleSet,
    ref_candidates: Vec<crate::config_validation::RefCandidate>,
    def_positions: Vec<CwtDefPosition>,
    log_modifiers: Vec<(String, String)>,
    errors: Vec<RuleParseError>,
}

fn load_cwt_file(
    path: &Path,
    table: &StringTable,
    budget: ScanBudget,
    bytes: &ScanBytes,
) -> FileRules {
    let mut out = FileRules {
        ruleset: RuleSet::new(),
        ref_candidates: Vec::new(),
        def_positions: Vec::new(),
        log_modifiers: Vec::new(),
        errors: Vec::new(),
    };
    let unreadable = |message: String| {
        RuleParseError::new(
            &CW600_RULES_FILE_UNREADABLE,
            path.to_path_buf(),
            1,
            0,
            message,
        )
    };
    match read_text_capped(path, budget.read_cap()) {
        Ok((content, n)) => {
            if !bytes.try_reserve(n, budget.max_bytes) {
                out.errors
                    .push(unreadable("scan byte budget exceeded".to_string()));
                return out;
            }
            if path
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("folders.cwt"))
            {
                out.ruleset.folders = parse_folders_list(&content);
            } else if is_modifiers_log(path) {
                out.log_modifiers = parse_modifiers_log(&content);
            } else {
                let parsed = parse_string(&content, table);
                out.errors.extend(validate_rules_file(path, &parsed, table));
                out.ruleset = ast_to_ruleset_raw(&parsed, table);
                crate::config_validation::collect_reference_candidates(
                    path,
                    &parsed,
                    table,
                    &mut out.ref_candidates,
                );
                crate::config_validation::collect_definition_positions(
                    path,
                    &parsed,
                    table,
                    &mut out.def_positions,
                );
            }
        }
        Err(e) => {
            let mut diagnostic = unreadable(format!("read error: {}", e));
            diagnostic.retryable_io =
                matches!(e, cwtools_file_manager::file_manager::FileError::Io(_));
            out.errors.push(diagnostic);
        }
    }
    out
}

/// What a rules file gets wrong on its own, whatever the other files define: syntax, `##`
/// directives, alias keys, fields it cannot read and misspelled options. The names it refers to
/// need the merged ruleset, see
/// [`validate_ruleset_references`](crate::config_validation::validate_ruleset_references).
pub fn validate_rules_file(
    path: &Path,
    parsed: &ParsedFile,
    table: &StringTable,
) -> Vec<RuleParseError> {
    let mut errors: Vec<_> = parsed
        .errors
        .iter()
        .map(|error| RuleParseError::syntax(path, error))
        .collect();
    errors.extend(validate_comment_directives(parsed, path));
    errors.extend(validate_root_alias_directives(parsed, table, path));
    errors.extend(validate_rule_fields(parsed, table, path));
    errors.extend(validate_option_names(parsed, table, path));
    errors
}

/// Load a single rules file through the same parser and checks as a directory.
/// Unreadable input remains a fatal discovery failure for single-file callers.
pub fn load_ruleset_from_file(
    path: &Path,
    table: &StringTable,
    budget: ScanBudget,
) -> Result<(RuleSet, Vec<RuleParseError>), String> {
    load_ruleset_from_file_typed(path, table, budget).map_err(|e| e.to_string())
}

/// Like `load_ruleset_from_file`, retaining the acquisition error classification.
pub fn load_ruleset_from_file_typed(
    path: &Path,
    table: &StringTable,
    budget: ScanBudget,
) -> Result<(RuleSet, Vec<RuleParseError>), RuleParseError> {
    let file = load_cwt_file(path, table, budget, &ScanBytes::new());
    if let Some(error) = file
        .errors
        .iter()
        .find(|error| error.code == CW600_RULES_FILE_UNREADABLE.id)
    {
        return Err(error.clone());
    }
    Ok(combine_file_rules(path, vec![file], Vec::new()))
}

pub fn load_ruleset_from_dir(
    dir: &Path,
    table: &StringTable,
    budget: ScanBudget,
) -> (RuleSet, Vec<RuleParseError>) {
    use rayon::prelude::*;

    let mut cwt_files = Vec::new();
    let mut errors = Vec::new();
    let mut remaining = budget.files_remaining();
    collect_cwt_files(dir, &mut cwt_files, &mut errors, &mut remaining);

    let bytes = ScanBytes::new();
    let per_file: Vec<FileRules> = cwt_files
        .par_iter()
        .map(|path| load_cwt_file(path, table, budget, &bytes))
        .collect();

    combine_file_rules(dir, per_file, errors)
}

fn combine_file_rules(
    dir: &Path,
    per_file: Vec<FileRules>,
    mut errors: Vec<RuleParseError>,
) -> (RuleSet, Vec<RuleParseError>) {
    let mut combined = RuleSet::new();
    let mut ref_candidates: Vec<crate::config_validation::RefCandidate> = Vec::new();
    let mut log_modifiers: Vec<(String, String)> = Vec::new();
    for file in per_file {
        errors.extend(file.errors);
        merge_ruleset(&mut combined, file.ruleset);
        ref_candidates.extend(file.ref_candidates);
        combined.def_positions.extend(file.def_positions);
        log_modifiers.extend(file.log_modifiers);
    }
    append_log_modifiers(&mut combined.modifiers, log_modifiers);

    let refused = post_process(&mut combined);
    errors.extend(
        refused
            .into_iter()
            .map(|error| alias_expansion_error(dir, &combined, error)),
    );

    combined.reindex();

    combined.name_uses = crate::config_validation::name_uses(&ref_candidates);
    errors.extend(crate::config_validation::resolve_reference_candidates(
        &ref_candidates,
        &combined,
    ));

    (combined, errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_file_matches_directory_diagnostics_and_recovered_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("broken.cwt");
        std::fs::write(&file, "types = { type[kept] = { path = game/events } }\n## cardinality = 0..x\nr = { a = <missing> }\nbroken = {\n").unwrap();
        let table = StringTable::new();
        let (single, errors) =
            load_ruleset_from_file(&file, &table, ScanBudget::default()).unwrap();
        let (directory, dir_errors) =
            load_ruleset_from_dir(tmp.path(), &table, ScanBudget::default());
        assert_eq!(single.types.len(), 1);
        assert_eq!(single.types[0].name, "kept");
        assert_eq!(directory.types.len(), single.types.len());
        let describe = |errors: &[RuleParseError]| {
            errors
                .iter()
                .map(|e| {
                    (
                        e.file.clone(),
                        e.line,
                        e.col,
                        e.code,
                        e.severity,
                        e.message.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(describe(&errors), describe(&dir_errors));
        for code in ["CW601", "CW603", "CW604"] {
            assert!(errors.iter().any(|e| e.code == code), "missing {code}");
        }
    }

    #[test]
    fn single_folders_file_keeps_line_list_semantics() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("folders.cwt");
        std::fs::write(&file, "# folders\nevents\ncommon/ideas\n").unwrap();
        let (rules, errors) =
            load_ruleset_from_file(&file, &StringTable::new(), ScanBudget::default()).unwrap();
        assert!(errors.is_empty());
        assert_eq!(rules.folders, ["events", "common/ideas"]);
    }

    #[test]
    fn merge_preserves_scope_links() {
        let table = StringTable::new();
        let links = parse_string("links = { character = { from_data = yes } }", &table);
        let mut a = ast_to_ruleset(&links, &table);

        let other = parse_string("types = { type[evt] = { path = \"game/events\" } }", &table);
        let b = ast_to_ruleset(&other, &table);

        merge_ruleset(&mut a, b);
        assert!(
            a.scope_links.contains("character"),
            "scope_links lost during merge"
        );
    }

    #[test]
    fn duplicate_types_keep_the_first_definition_and_rule() {
        let table = StringTable::new();
        let parsed = parse_string(
            r#"types = {
    type[thing] = { path = "first" }
    type[thing] = { path = "second" }
}
thing = { first = any }
thing = { second = any }
"#,
            &table,
        );
        let ruleset = ast_to_ruleset(&parsed, &table);

        assert_eq!(ruleset.types.len(), 2);
        assert_eq!(ruleset.type_by_name().get("thing"), Some(&0));
        assert_eq!(ruleset.types[0].path_options.paths, vec!["first"]);
        assert_eq!(ruleset.type_rules_idx().get("thing"), Some(&0));
    }

    #[test]
    fn duplicate_enums_in_one_file_union_values_in_source_order() {
        let table = StringTable::new();
        let parsed = parse_string(
            r#"enums = {
    ### first description
    enum[shared] = { FIRST Shared }
    ### second description
    enum[shared] = { shared second }
}
"#,
            &table,
        );
        let ruleset = ast_to_ruleset(&parsed, &table);

        assert_eq!(ruleset.enums.len(), 1);
        assert_eq!(ruleset.enums[0].description, "first description");
        assert_eq!(ruleset.enums[0].values, ["FIRST", "Shared", "second"]);
        assert_eq!(ruleset.enum_by_name().get("shared"), Some(&0));
    }

    #[test]
    fn duplicate_enums_union_values_in_source_order() {
        use crate::rules_types::EnumDefinition;

        let mut dst = RuleSet::new();
        dst.enums.push(EnumDefinition {
            key: "shared".to_string(),
            description: "first description".to_string(),
            values: vec!["first".to_string(), "shared".to_string()],
        });
        let mut src = RuleSet::new();
        src.enums.push(EnumDefinition {
            key: "shared".to_string(),
            description: "second description".to_string(),
            values: vec!["SHARED".to_string(), "second".to_string()],
        });

        merge_ruleset(&mut dst, src);
        dst.reindex();

        assert_eq!(dst.enums.len(), 1);
        assert_eq!(dst.enums[0].description, "first description");
        assert_eq!(dst.enums[0].values, ["first", "shared", "second"]);
        assert_eq!(dst.enum_by_name().get("shared"), Some(&0));
    }

    #[test]
    fn modifiers_log_keeps_only_name_and_category_lines() {
        let log = "[15:44:08][modifier.cpp:2200]: \r\n == MODIFIER DOCUMENTATION ==\r\n\
                   -- Pop scope modifiers will generally work on planets.\r\n\
                   Printing Modifier Definitions:\r\n\
                   - blank_modifier, Category: Pops\r\n\
                   - pop_happiness, Category: Pops, AI Economy\r\n\
                   - no_category_here\r\n\
                   - , Category: Pops\r\n\
                   - two words, Category: Pops\r\n\
                   - pop_happiness, Category: Planets\r\n\
                   Category: Pops\r\n";
        assert_eq!(
            parse_modifiers_log(log),
            [
                ("blank_modifier".to_string(), "Pops".to_string()),
                ("pop_happiness".to_string(), "Pops, AI Economy".to_string()),
                ("pop_happiness".to_string(), "Planets".to_string()),
            ]
        );
    }

    #[test]
    fn modifiers_log_is_found_by_name_and_parent_directory() {
        for (path, expected) in [
            ("rules/logs/modifiers.log", true),
            ("logs/Modifiers.LOG", true),
            ("modifiers.log", false),
            ("rules/modifiers.log", false),
            ("rules/logs/scopes.log", false),
            ("rules/logs/modifiers.cwt", false),
        ] {
            assert_eq!(is_modifiers_log(Path::new(path)), expected, "{path}");
        }
    }

    #[test]
    fn load_ruleset_from_dir_reads_the_nested_modifiers_log_after_the_config() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("config");
        std::fs::create_dir_all(config.join("logs")).unwrap();
        std::fs::write(
            config.join("logs").join("modifiers.log"),
            "Printing Modifier Definitions:\n\
             - from_config, Category: Planets\n\
             - FROM_LOG, Category: Pops\n\
             - from_log, Category: Pops\n",
        )
        .unwrap();
        std::fs::write(
            config.join("modifiers.cwt"),
            "modifiers = {\n    from_config = Pops\n    from_cwt = Country\n}\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("modifiers.log"),
            "- stray, Category: Pops\n",
        )
        .unwrap();

        let (ruleset, errors) =
            load_ruleset_from_dir(tmp.path(), &StringTable::new(), ScanBudget::default());

        assert!(errors.is_empty(), "{errors:?}");
        let modifiers: Vec<(&str, &str)> = ruleset
            .modifiers
            .iter()
            .map(|(name, category)| (name.as_str(), category.as_str()))
            .collect();
        assert_eq!(
            modifiers,
            [
                ("from_config", "Pops"),
                ("from_cwt", "Country"),
                ("FROM_LOG", "Pops"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn collect_cwt_files_rejects_symlinks() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("real.cwt"), "types = { }\n").unwrap();
        symlink(tmp.path().join("real.cwt"), tmp.path().join("link.cwt")).unwrap();

        let mut files = Vec::new();
        let mut errors = Vec::new();
        let mut remaining = ScanBudget::default().max_files;
        collect_cwt_files(tmp.path(), &mut files, &mut errors, &mut remaining);
        assert!(errors.is_empty());
        let names: Vec<String> = files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert!(names.contains(&"real.cwt".to_string()));
        assert!(
            !names.contains(&"link.cwt".to_string()),
            "symlinked .cwt file must be rejected: {names:?}"
        );
    }

    #[test]
    fn ruleset_input_files_lists_what_the_directory_load_reads() {
        let tmp = tempfile::tempdir().unwrap();
        for relative in [
            "base.cwt",
            ".hidden/patch.CWT",
            "target/tool.cwt",
            "logs/modifiers.log",
            "modifiers.log",
            "README.md",
        ] {
            let path = tmp.path().join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "types = { }\n").unwrap();
        }

        let mut files: Vec<String> = ruleset_input_files(tmp.path(), ScanBudget::default())
            .iter()
            .map(|file| {
                file.strip_prefix(tmp.path())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        files.sort();

        assert_eq!(
            files,
            [
                ".hidden/patch.CWT",
                "base.cwt",
                "logs/modifiers.log",
                "target/tool.cwt"
            ]
        );
    }

    #[test]
    fn a_file_checked_alone_has_the_same_name_problems_as_in_the_load() {
        let tmp = tempfile::tempdir().unwrap();
        for (name, rules) in [
            (
                "definitions.cwt",
                "types = { type[focus] = { path = \"game/common\" subtype[joint] = { } } }\n\
                 scopes = { Country = { } }\nvalues = { value[day] = { monday } }\n",
            ),
            (
                "effects.cwt",
                "alias[effect:set_flag] = value_set[flag]\nalias[efect:set_day] = value[day]\n",
            ),
            (
                "focus.cwt",
                "focus = {\n\ta = <focus.joint>\n\t## push_scope = country\n\
                 \talias_name[effect] = value[flag]\n\tb = value[flga]\n}\n",
            ),
        ] {
            std::fs::write(tmp.path().join(name), rules).unwrap();
        }
        let table = StringTable::new();
        let (ruleset, errors) = load_ruleset_from_dir(tmp.path(), &table, ScanBudget::default());
        let messages: Vec<_> = errors.iter().map(|e| e.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "no rule uses aliases of the category `efect`. Did you mean `effect`?",
                "no rule fills the value set `flga`. Did you mean `flag`?",
            ]
        );

        for name in ["definitions.cwt", "effects.cwt", "focus.cwt"] {
            let path = tmp.path().join(name);
            let ast = parse_string(&std::fs::read_to_string(&path).unwrap(), &table);
            let alone = crate::config_validation::validate_ruleset_references(
                &[(path.clone(), ast)],
                &ruleset,
                &table,
            );
            let describe = |e: &RuleParseError| (e.line, e.col, e.message.clone());
            let loaded = errors.iter().filter(|e| e.file == path).map(describe);
            assert!(alone.iter().map(describe).eq(loaded), "{name}: {alone:?}");
        }
    }

    #[test]
    fn load_ruleset_from_dir_reports_unexpanded_single_alias() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("cycle.cwt"),
            "single_alias[loop_a] = {\n    x = single_alias_right[loop_b]\n}\n\
             single_alias[loop_b] = {\n    y = single_alias_right[loop_a]\n}\n",
        )
        .unwrap();

        let table = StringTable::new();
        let (_, errors) = load_ruleset_from_dir(tmp.path(), &table, ScanBudget::default());

        let cycle = errors
            .iter()
            .find(|e| e.message.contains("reference cycle"))
            .unwrap_or_else(|| panic!("no cycle diagnostic in {errors:?}"));
        assert!(cycle.file.ends_with("cycle.cwt"), "error: {cycle}");
        assert_eq!(cycle.line, 1, "error: {cycle}");
        assert_eq!(
            (cycle.code, cycle.severity),
            ("CW602", ErrorSeverity::Error)
        );
    }

    fn load_with_good_file(
        name: &str,
        text: &str,
    ) -> (tempfile::TempDir, RuleSet, Vec<RuleParseError>) {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("good.cwt"),
            "types = { type[ok] = { path = \"game/ok\" } }\n",
        )
        .unwrap();
        std::fs::write(tmp.path().join(name), text).unwrap();
        let table = StringTable::new();
        let (ruleset, errors) = load_ruleset_from_dir(tmp.path(), &table, ScanBudget::default());
        (tmp, ruleset, errors)
    }

    #[test]
    fn load_ruleset_from_dir_reports_an_unclosed_clause_and_keeps_the_recovered_rules() {
        let (_tmp, ruleset, errors) = load_with_good_file(
            "broken.cwt",
            "types = {\n    type[thing] = { path = \"game/thing\" }\n",
        );

        let [error] = errors.as_slice() else {
            panic!("expected one error, got {errors:?}");
        };
        assert!(error.file.ends_with("broken.cwt"), "error: {error}");
        assert_eq!((error.line, error.col), (3, 0), "error: {error}");
        assert_eq!(
            (error.code, error.severity),
            ("CW604", ErrorSeverity::Error)
        );
        assert!(error.message.contains("unclosed clause"), "error: {error}");
        let names: Vec<&str> = ruleset.types.iter().map(|t| t.name.as_str()).collect();
        assert!(names.contains(&"thing"), "recovered rules lost: {names:?}");
        assert!(names.contains(&"ok"), "good file lost: {names:?}");
    }

    #[test]
    fn load_ruleset_from_dir_reports_an_unclosed_quote_at_its_start() {
        let (_tmp, _, errors) = load_with_good_file(
            "broken.cwt",
            "types = {\n    type[thing] = { path = \"game/thing }\n}\n",
        );

        let quote = errors
            .iter()
            .find(|e| e.message.contains("unclosed quoted string"))
            .unwrap_or_else(|| panic!("no unclosed-quote diagnostic in {errors:?}"));
        assert!(quote.file.ends_with("broken.cwt"), "error: {quote}");
        assert_eq!((quote.line, quote.col), (2, 27), "error: {quote}");
        assert_eq!(
            (quote.code, quote.severity),
            ("CW604", ErrorSeverity::Error)
        );
        assert!(
            errors.iter().all(|e| e.file.ends_with("broken.cwt")),
            "good.cwt must stay clean: {errors:?}"
        );
    }

    #[test]
    fn load_ruleset_from_dir_skips_over_limit_file() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("ok.cwt"), "types = { }\n").unwrap();
        std::fs::write(tmp.path().join("huge.cwt"), "x".repeat(200)).unwrap();

        let table = StringTable::new();
        let budget = ScanBudget {
            max_file_size: 50,
            ..ScanBudget::default()
        };
        let (ruleset, errors) = load_ruleset_from_dir(tmp.path(), &table, budget);
        assert!(
            !errors.iter().any(|e| e.file.ends_with("ok.cwt")),
            "ok.cwt must parse clean: {errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.file.ends_with("huge.cwt")),
            "over-cap file must be reported as a read error: {errors:?}"
        );
        assert!(errors.iter().all(|e| !e.retryable_io));
        let _ = ruleset;
    }

    #[test]
    fn load_ruleset_from_dir_treats_a_zero_file_budget_as_unlimited() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("a.cwt"),
            "localisation_commands = { GetName = any }\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("b.cwt"),
            "localisation_commands = { GetTag = any }\n",
        )
        .unwrap();

        let budget = ScanBudget {
            max_files: 0,
            ..ScanBudget::default()
        };
        let (ruleset, errors) = load_ruleset_from_dir(tmp.path(), &StringTable::new(), budget);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(
            ruleset.localisation_commands.contains("getname"),
            "a.cwt must load under a zero file budget: {:?}",
            ruleset.localisation_commands
        );
        assert!(
            ruleset.localisation_commands.contains("gettag"),
            "b.cwt must load under a zero file budget: {:?}",
            ruleset.localisation_commands
        );
    }

    #[test]
    fn load_ruleset_from_dir_treats_a_zero_per_file_cap_as_unlimited() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("commands.cwt"),
            "localisation_commands = { GetName = any }\n",
        )
        .unwrap();

        let budget = ScanBudget {
            max_file_size: 0,
            ..ScanBudget::default()
        };
        let (ruleset, errors) = load_ruleset_from_dir(tmp.path(), &StringTable::new(), budget);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(
            ruleset.localisation_commands.contains("getname"),
            "a real rules file must load under a zero per-file cap: {:?}",
            ruleset.localisation_commands
        );
    }

    #[test]
    fn localisation_commands_are_parsed_and_merged() {
        let table = StringTable::new();
        let a = parse_string(
            "localisation_commands = { GetName = any GetTag = { any } <scripted_loc> = any }",
            &table,
        );
        let mut ra = ast_to_ruleset(&a, &table);
        assert!(ra.localisation_commands.contains("getname"));
        assert!(ra.localisation_commands.contains("gettag"));
        assert!(
            !ra.localisation_commands.contains("<scripted_loc>"),
            "placeholder must be skipped"
        );
        assert_eq!(ra.localisation_commands.len(), 2);

        let b = parse_string("localisation_commands = { GetLeader = any }", &table);
        let rb = ast_to_ruleset(&b, &table);
        merge_ruleset(&mut ra, rb);
        assert!(ra.localisation_commands.contains("getleader"));
        assert_eq!(ra.localisation_commands.len(), 3);
    }

    #[test]
    fn localisation_commands_case_folding_and_quoting() {
        let table = StringTable::new();
        let cwt = r#"localisation_commands = { "GetName" = any getname = any GETNAME = any }"#;
        let parsed = parse_string(cwt, &table);
        let rs = ast_to_ruleset(&parsed, &table);
        assert_eq!(
            rs.localisation_commands.len(),
            1,
            "duplicate case variants must dedupe lowercased: {:?}",
            rs.localisation_commands
        );
        assert!(rs.localisation_commands.contains("getname"));
    }

    #[test]
    fn localisation_commands_placeholder_quoting_and_malformed() {
        let table = StringTable::new();
        let cwt = r#"localisation_commands = { "<scripted_loc>" = any "<scripted_loc" = any "<scripted_loc> " = any GetFoo = any }"#;
        let parsed = parse_string(cwt, &table);
        let rs = ast_to_ruleset(&parsed, &table);
        assert!(
            !rs.localisation_commands.contains("<scripted_loc>"),
            "quoted placeholder must be skipped"
        );
        assert!(rs.localisation_commands.contains("<scripted_loc"));
        assert!(rs.localisation_commands.contains("getfoo"));
        assert_eq!(rs.localisation_commands.len(), 3);
    }
}

#[cfg(test)]
mod malformed_alias_tests {
    use super::*;

    #[test]
    fn malformed_reserved_alias_keys_report_their_file_and_line() {
        for key in [
            "alias[effect]",
            "alias[effect:]",
            "alias[:name]",
            "alias[effect:name",
            "alias[effect:name]suffix",
            "single_alias[",
            "single_alias[]",
            "single_alias[name",
            "single_alias[name]suffix",
            "alias",
            "single_alias",
            "alias]effect:name",
            "single_alias]name",
            "alias[effect:name]]",
            "alias[effect:enum[name]",
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let file = tmp.path().join("malformed.cwt");
            std::fs::write(&file, format!("# preceding comment\n{key} = {{ field = scalar }}\nvalid_type = {{ field = scalar }}\n")).unwrap();
            let (rules, errors) =
                load_ruleset_from_file(&file, &StringTable::new(), ScanBudget::default()).unwrap();
            let error = errors
                .iter()
                .find(|e| e.code == "CW605")
                .unwrap_or_else(|| {
                    panic!("missing malformed alias diagnostic for {key}: {errors:?}")
                });
            let (directory_rules, directory_errors) =
                load_ruleset_from_dir(tmp.path(), &StringTable::new(), ScanBudget::default());
            let directory_error = directory_errors
                .iter()
                .find(|e| e.code == "CW605")
                .expect("directory loader diagnostic");
            assert_eq!(directory_error.message, error.message);
            assert_eq!(directory_error.line, error.line);
            assert_eq!(directory_rules.root_rules.len(), rules.root_rules.len());
            assert_eq!(error.file, file);
            assert_eq!(error.line, 2);
            assert_eq!(error.severity, ErrorSeverity::Error);
            assert!(error.message.contains(key));
            assert_eq!(
                rules.root_rules.len(),
                1,
                "malformed reserved key is not a type rule: {key}"
            );
        }
    }

    #[test]
    fn ordinary_root_type_names_and_valid_aliases_still_load() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("valid.cwt");
        std::fs::write(&file, "ordinary_type = { alias_name[effect] = alias_match_left[effect] }\nalias_type = { field = scalar }\nsingle_alias_type = { field = scalar }\nenums = { enum[names] = { foo } }\nalias[effect:enum[names]] = scalar\nalias[effect:name] = scalar\nsingle_alias[name] = scalar\n").unwrap();
        let (rules, errors) =
            load_ruleset_from_file(&file, &StringTable::new(), ScanBudget::default()).unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(rules.root_rules.len(), 3);
        assert_eq!(rules.aliases.len(), 2);
        assert_eq!(rules.single_aliases.len(), 1);
    }
}
