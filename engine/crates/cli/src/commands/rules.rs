//! `rules`: parse a `.cwt` file or directory, print a summary, and report what
//! is wrong with the ruleset itself. Owns the rules loader and the summary
//! printer, which `parse` and `cache` reuse.

use cwtools_driver::RulesInput;
use cwtools_rules::rules_types::RuleSet;
use cwtools_rules::ruleset_loader::RuleParseError;
use cwtools_string_table::string_table::StringTable;
use std::path::{Path, PathBuf};

use crate::diag::{Diag, SourceLines, rule_error_to_diag};
use crate::report::{self, ReportType};
use crate::run::{EXIT_DISCOVERY_FAILED, FailOn, color_enabled, exit_code, exit_if_empty, status};

pub(super) fn run(
    file: PathBuf,
    report_type: Option<ReportType>,
    fail_on: Option<FailOn>,
    allow_empty: bool,
) {
    let report_type = report_type.unwrap_or(ReportType::Cli);
    let fail_on = fail_on.unwrap_or_default();
    let table = StringTable::new();
    let (ruleset, errors) = load_rules_reporting(&file, &table);

    // The summary is the human half of this command, so it gives way to stderr
    // whenever a machine-readable report is the thing being consumed.
    let divert = report_type != ReportType::Cli;
    let label = if file.is_dir() {
        format!("rule directory: {}", file.display())
    } else {
        format!("rules file: {}", file.display())
    };
    status(format!("Parsed {}", label), divert);
    print_ruleset_summary(&ruleset, divert);

    let mut sources = SourceLines::default();
    let diags: Vec<Diag> = errors
        .into_iter()
        .filter_map(|err| {
            let path = err.file.to_string_lossy().into_owned();
            if sources.inline_suppressed(&path, err.line, err.code) {
                return None;
            }
            let line_text = sources.trimmed(&path, err.line).to_string();
            Some(rule_error_to_diag(&file, err, &line_text, false))
        })
        .collect();

    print!(
        "{}",
        report::render(
            report_type,
            &diags,
            &report::ReportTotals::new(&diags, 0),
            "Rules check complete",
            color_enabled(true),
            None,
            report::report_root,
        )
    );

    let code = exit_code(
        fail_on.failing(diags.iter().map(|d| d.severity)),
        false,
        false,
    );
    if code != 0 {
        std::process::exit(code);
    }
    // One file can hold only aliases or enums, but a directory without a type
    // is a wrong path: `validate` would check nothing with it.
    if file.is_dir() {
        exit_if_empty(
            ruleset.types.len(),
            allow_empty,
            "the rules directory loaded 0 types",
            &file,
        );
    }
}

/// Load a RuleSet and hand back the ruleset's own problems for the caller to
/// report. A rules path that can't be read at all is fatal: there is no ruleset
/// left to say anything about.
fn load_rules_reporting(rules_path: &Path, table: &StringTable) -> (RuleSet, Vec<RuleParseError>) {
    cwtools_driver::load_rules(&RulesInput::from_path(rules_path.to_path_buf()), table)
        .unwrap_or_else(|e| {
            eprintln!("Error loading rules: {}", e);
            std::process::exit(EXIT_DISCOVERY_FAILED);
        })
}

/// Load a RuleSet, printing any rules problems on stderr. For the subcommands
/// whose output is a ruleset rather than a report; `rules` reports them instead.
pub(super) fn load_rules(rules_path: &Path, table: &StringTable) -> RuleSet {
    let (ruleset, errors) = load_rules_reporting(rules_path, table);
    for err in &errors {
        eprintln!("warn: {}", err);
    }
    ruleset
}

/// Print a compact summary of a loaded RuleSet. Shared by the Parse-on-directory
/// and Rules subcommands (previously copy-pasted between them). `to_stderr`
/// keeps it out of a report that owns stdout.
pub(super) fn print_ruleset_summary(ruleset: &RuleSet, to_stderr: bool) {
    let mut out = format!("  Types:         {}\n", ruleset.types.len());
    for t in &ruleset.types {
        out.push_str(&format!(
            "    - {} (path: {:?}, subtypes: {})\n",
            t.name,
            t.path_options.paths,
            t.subtypes.len()
        ));
    }
    out.push_str(&format!("  Enums:         {}\n", ruleset.enums.len()));
    for e in &ruleset.enums {
        out.push_str(&format!("    - {} ({} values)\n", e.key, e.values.len()));
    }
    out.push_str(&format!("  Aliases:       {}\n", ruleset.aliases.len()));
    out.push_str(&format!(
        "  SingleAliases: {}\n",
        ruleset.single_aliases.len()
    ));
    out.push_str(&format!(
        "  ComplexEnums:  {}\n",
        ruleset.complex_enums.len()
    ));
    if to_stderr {
        eprint!("{out}");
    } else {
        print!("{out}");
    }
}
