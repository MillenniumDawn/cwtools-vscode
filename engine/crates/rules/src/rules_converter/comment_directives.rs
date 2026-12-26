use super::*;
use crate::ruleset_loader::RuleParseError;
use cwtools_error_codes::CW603_RULES_INVALID_DIRECTIVE;
use std::path::Path;

pub(crate) fn extract_description_from_comments(comments: &[String]) -> Option<String> {
    let mut in_code = false;
    let lines: Vec<&str> = comments
        .iter()
        .filter(|s| s.starts_with("###"))
        .map(|s| {
            let line = s.trim_start_matches('#').trim_end();
            let is_fence = line.matches("```").count() % 2 == 1;
            // Only a code block keeps its indentation. Elsewhere Markdown would
            // read an indented line as a code block of its own.
            let line = if in_code && !is_fence {
                line.strip_prefix(' ').unwrap_or(line)
            } else {
                line.trim_start()
            };
            in_code ^= is_fence;
            line
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn directive_bodies(comments: &[String]) -> impl Iterator<Item = &str> {
    comments.iter().rev().filter_map(|c| {
        let rest = c.strip_prefix("##")?;
        if rest.starts_with('#') {
            return None;
        }
        Some(rest.trim_start())
    })
}

pub(crate) fn directive_value(value: &str) -> &str {
    let mut quoted = false;
    let mut escaped = false;
    let mut previous_was_whitespace = false;
    for (index, ch) in value.char_indices() {
        if ch == '#' && !quoted && previous_was_whitespace {
            return value[..index].trim_end();
        }
        if ch == '"' && !escaped {
            quoted = !quoted;
        }
        if ch == '\\' && quoted {
            escaped = !escaped;
        } else {
            escaped = false;
        }
        previous_was_whitespace = ch.is_whitespace();
    }
    value.trim()
}

pub(crate) fn has_directive(comments: &[String], key: &str) -> bool {
    directive_bodies(comments).any(|rest| {
        rest.strip_prefix(key).is_some_and(|after| {
            after.is_empty()
                || after.starts_with('=')
                || after.starts_with(|c: char| c.is_whitespace())
        })
    })
}

pub(crate) fn find_directive<'a>(comments: &'a [String], key: &str) -> Option<&'a str> {
    directive_bodies(comments).find_map(|rest| {
        let after_key = rest.strip_prefix(key)?.trim_start();
        let rhs = after_key.strip_prefix('=')?;
        Some(unquote(directive_value(rhs.trim())))
    })
}

/// Every `## key = value` directive by key, parsed once. A repeated key keeps
/// its last value, the same one [`find_directive`] returns for it.
fn collect_directives(comments: &[String]) -> std::collections::HashMap<&str, &str> {
    let mut map = std::collections::HashMap::new();
    for c in comments {
        let Some(rest) = c.strip_prefix("##") else {
            continue;
        };
        if rest.starts_with('#') {
            continue;
        }
        let rest = rest.trim_start();
        let Some((key, rhs)) = rest.split_once('=') else {
            continue;
        };
        map.insert(key.trim_end(), unquote(directive_value(rhs.trim())));
    }
    map
}

pub(crate) fn options_from_comments(comments: &[String], is_comparison: bool) -> Options {
    let directives = collect_directives(comments);

    let (min, max, strict_min) = if let Some(spec) = directives.get("cardinality").copied() {
        if let Some((min_s, max_s)) = spec.split_once("..") {
            let min_s = min_s.trim();
            let (min_s, strict) = match min_s.strip_prefix('~') {
                Some(rest) => (rest, false),
                None => (min_s, true),
            };
            let min = min_s.parse::<i32>().unwrap_or(1);
            let max = if max_s.trim() == "inf" {
                i32::MAX
            } else {
                max_s.trim().parse::<i32>().unwrap_or(1)
            };
            (min, max, strict)
        } else {
            (1, 1, true)
        }
    } else {
        (1, 1, true)
    };

    let description = extract_description_from_comments(comments);

    let push_scope = directives
        .get("push_scope")
        .copied()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());

    let replace_scopes = directives
        .get("replace_scopes")
        .or_else(|| directives.get("replace_scope"))
        .and_then(|rhs| parse_replace_scopes(rhs));

    let severity = directives
        .get("severity")
        .copied()
        .and_then(|sev| match sev {
            "error" => Some(Severity::Error),
            "warning" => Some(Severity::Warning),
            "info" | "information" => Some(Severity::Information),
            "hint" => Some(Severity::Hint),
            _ => None,
        });

    let required_scopes = directives
        .get("scope")
        .map_or_else(Vec::new, |rhs| parse_scope_list(rhs));

    let reference_details = directives
        .get("outgoingReferenceLabel")
        .map(|v| ReferenceDetail::Outgoing(v.to_string()))
        .or_else(|| {
            directives
                .get("incomingReferenceLabel")
                .map(|v| ReferenceDetail::Incoming(v.to_string()))
        });

    let error_if_only_match = directives
        .get("error_if_only_match")
        .copied()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());

    let default_bool = directives.get("default_bool").copied().and_then(|v| {
        match v.to_ascii_lowercase().as_str() {
            "yes" | "true" => Some(true),
            "no" | "false" => Some(false),
            _ => None,
        }
    });

    let required_instances = REQUIRED_INSTANCE_DIRECTIVES
        .iter()
        .filter_map(|name| parse_required_instances(name, directives.get(name)?))
        .flatten()
        .collect();

    Options {
        min,
        max,
        strict_min,
        explicit_cardinality: directives.contains_key("cardinality"),
        leafvalue: false,
        value_required_quotes: false,
        description,
        push_scope,
        replace_scopes: replace_scopes.map(Box::new),
        severity,
        required_scopes,
        comparison: is_comparison,
        reference_details: reference_details.map(Box::new),
        error_if_only_match,
        default_bool,
        required_instances,
        meta_text: false,
    }
}

fn set_scope_at(scopes: &mut Vec<String>, index: usize, value: &str) {
    while scopes.len() <= index {
        scopes.push(String::new());
    }
    value.clone_into(&mut scopes[index]);
}

pub(crate) fn parse_replace_scopes_from_comments(comments: &[String]) -> Option<ReplaceScopes> {
    find_directive(comments, "replace_scopes")
        .or_else(|| find_directive(comments, "replace_scope"))
        .and_then(parse_replace_scopes)
}

/// The value of a `replace_scopes` (or `replace_scope`) directive.
fn parse_replace_scopes(rhs: &str) -> Option<ReplaceScopes> {
    let pairs_str = if rhs.starts_with('{') {
        let close = rhs.find('}')?;
        &rhs[1..close]
    } else {
        rhs
    };

    let mut root = None;
    let mut this = None;
    let mut froms = Vec::new();
    let mut prevs = Vec::new();

    let mut tokens = pairs_str.split_whitespace().peekable();
    while let Some(key) = tokens.next() {
        if tokens.peek() != Some(&"=") {
            continue;
        }
        tokens.next(); // consume "="
        let Some(value) = tokens.next() else {
            break;
        };
        let value = unquote(value);
        match key.to_ascii_lowercase().as_str() {
            "this" => this = Some(value.to_string()),
            "root" => root = Some(value.to_string()),
            "from" => set_scope_at(&mut froms, 0, value),
            "fromfrom" => set_scope_at(&mut froms, 1, value),
            "fromfromfrom" => set_scope_at(&mut froms, 2, value),
            "fromfromfromfrom" => set_scope_at(&mut froms, 3, value),
            "prev" => set_scope_at(&mut prevs, 0, value),
            "prevprev" => set_scope_at(&mut prevs, 1, value),
            "prevprevprev" => set_scope_at(&mut prevs, 2, value),
            "prevprevprevprev" => set_scope_at(&mut prevs, 3, value),
            _ => {}
        }
    }

    if root.is_none() && this.is_none() && froms.is_empty() && prevs.is_empty() {
        return None;
    }

    Some(ReplaceScopes {
        root,
        this,
        froms,
        prevs,
    })
}

const REQUIRED_ANY_INSTANCE: &str = "required_any_instance";

/// The directives that list instances the game looks up by a name it builds.
pub(crate) const REQUIRED_INSTANCE_DIRECTIVES: [&str; 2] =
    ["required_instances", REQUIRED_ANY_INSTANCE];

/// The value of one of [`REQUIRED_INSTANCE_DIRECTIVES`]: `{ type = prefix$suffix ... }`,
/// where `$` stands for the field's value. `None` when any entry is malformed.
pub(crate) fn parse_required_instances(
    directive: &str,
    rhs: &str,
) -> Option<Vec<RequiredInstance>> {
    let pairs = rhs.strip_prefix('{')?.strip_suffix('}')?;
    let tokens: Vec<&str> = pairs.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }
    tokens
        .chunks(3)
        .map(|entry| {
            let &[type_name, "=", name] = entry else {
                return None;
            };
            let (prefix, suffix) = unquote(name).split_once('$')?;
            Some(RequiredInstance {
                type_name: type_name.to_string(),
                prefix: prefix.to_string(),
                suffix: suffix.to_string(),
                any: directive == REQUIRED_ANY_INSTANCE,
            })
        })
        .collect()
}

/// The value of a `scope` directive: one scope, or `{ a b }`.
fn parse_scope_list(rhs: &str) -> Vec<String> {
    if rhs.starts_with('{') && rhs.ends_with('}') {
        rhs[1..rhs.len() - 1]
            .split_whitespace()
            .map(|s| unquote(s).to_string())
            .collect()
    } else if !rhs.is_empty() {
        vec![rhs.to_string()]
    } else {
        Vec::new()
    }
}

fn cardinality_spec_is_malformed(spec: &str) -> bool {
    let Some((min_s, max_s)) = spec.split_once("..") else {
        return true;
    };
    let min_s = min_s.trim().strip_prefix('~').unwrap_or(min_s.trim());
    let max_s = max_s.trim();
    min_s.parse::<i32>().is_err() || (max_s != "inf" && max_s.parse::<i32>().is_err())
}

fn severity_value_is_unrecognized(value: &str) -> bool {
    !matches!(value, "error" | "warning" | "info" | "information" | "hint")
}

/// Whether `body` is a directive that was written without its `=`, such as
/// `cardinality 0..1`. Returns its name. Prose also starts with `##`, so the text after the
/// name has to look like a value of that directive.
fn directive_without_equals(body: &str) -> Option<&str> {
    let (name, rest) = body.split_once(char::is_whitespace)?;
    let value = directive_value(rest.trim_start());
    // `<>` is the other operator of `type_key_filter`.
    if value.is_empty() || value.starts_with('=') || value.starts_with("<>") {
        return None;
    }
    let bare = unquote(value);
    let one_value =
        bare.len() < value.len() || bare.starts_with('{') || !bare.contains(char::is_whitespace);
    let looks_like_value = match name {
        "cardinality" => one_value && bare.starts_with(|c: char| c == '~' || c.is_ascii_digit()),
        "severity" => !severity_value_is_unrecognized(bare),
        "default_bool" | "path_strict" | "should_be_used" | "type_per_file" | "unique" => {
            matches!(bare, "yes" | "no")
        }
        // Their values are free text.
        "display_name" | "error_if_only_match" => true,
        "abbreviation"
        | "graph_related_types"
        | "incomingReferenceLabel"
        | "only_if_not"
        | "outgoingReferenceLabel"
        | "push_scope"
        | "replace_scope"
        | "replace_scopes"
        | "scope"
        | "starts_with"
        | "type_key_filter" => one_value,
        _ => one_value && REQUIRED_INSTANCE_DIRECTIVES.contains(&name),
    };
    looks_like_value.then_some(name)
}

/// What is wrong with the value of a `key = value` directive, if anything.
fn malformed_directive(body: &str) -> Option<String> {
    let (key, rhs) = body.split_once('=')?;
    let key = key.trim_end();
    let rhs = unquote(directive_value(rhs.trim()));
    match key {
        "cardinality" if cardinality_spec_is_malformed(rhs) => {
            Some(format!("malformed `cardinality` bound `{rhs}`"))
        }
        "severity" if severity_value_is_unrecognized(rhs) => {
            Some(format!("unrecognized `severity` value `{rhs}`"))
        }
        _ if REQUIRED_INSTANCE_DIRECTIVES.contains(&key)
            && parse_required_instances(key, rhs).is_none() =>
        {
            Some(format!(
                "malformed `{key}` value `{rhs}`, expected `{{ type = prefix$suffix }}`"
            ))
        }
        _ => None,
    }
}

pub(crate) fn validate_comment_directives(ast: &ParsedFile, path: &Path) -> Vec<RuleParseError> {
    let mut errors = Vec::new();
    for comment in &ast.arena.comments {
        let Some(text) = ast.arena.comment_text(comment) else {
            continue;
        };
        let text = text.trim();
        let Some(rest) = text.strip_prefix("##") else {
            continue;
        };
        if rest.starts_with('#') {
            continue; // ### documentation line
        }
        let rest = rest.trim_start();
        let message = match directive_without_equals(rest) {
            Some(name) => Some(format!(
                "missing `=` after `{name}`, so the directive is ignored"
            )),
            None => malformed_directive(rest),
        };
        if let Some(message) = message {
            errors.push(RuleParseError::new(
                &CW603_RULES_INVALID_DIRECTIVE,
                path.to_path_buf(),
                comment.pos.start.line,
                comment.pos.start.col,
                message,
            ));
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    fn required_scopes(comments: &[String]) -> Vec<String> {
        options_from_comments(comments, false).required_scopes
    }

    /// The per-directive scans `options_from_comments` used before it read
    /// these from the collected map, kept as the oracle.
    fn scopes_by_scanning(comments: &[String]) -> (Option<ReplaceScopes>, Vec<String>) {
        let required = find_directive(comments, "scope").map_or_else(Vec::new, parse_scope_list);
        (parse_replace_scopes_from_comments(comments), required)
    }

    #[test]
    fn collected_directives_match_scanning_each_one() {
        let cases: &[&[&str]] = &[
            &[],
            &["## scope = country", "## scope = state"],
            &["## scope = { country state }", "## cardinality = 0..1"],
            &["## scope = \"{ country state }\"", "### scope = doc line"],
            &["## scope = country # trailing comment"],
            &["## scope x = state", "## scope = country"],
            &["## scopes = country"],
            &["## scope =", "# scope = country"],
            &["## replace_scope = { this = country root = state }"],
            &[
                "## replace_scope = { this = country }",
                "## replace_scopes = { root = state from = planet }",
            ],
            &[
                "## replace_scopes = { this = country }",
                "## replace_scopes = { prev = state prevprev = planet }",
            ],
            &["## replace_scopes = { THIS = \"country\" fromfrom = state }"],
            &[
                "## replace_scopes = { bogus = x }",
                "## replace_scope = { this = y }",
            ],
            &["## replace_scopes = { this = country", "##scope=country"],
            &[
                "##   replace_scopes   =   { root = a }   # note",
                "## push_scope = x",
            ],
        ];
        for case in cases {
            let comments = s(case);
            let options = options_from_comments(&comments, false);
            let (replace, required) = scopes_by_scanning(&comments);
            assert_eq!(options.replace_scopes.map(|b| *b), replace, "{case:?}");
            assert_eq!(options.required_scopes, required, "{case:?}");
        }
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn find_directive_basic() {
        assert_eq!(
            find_directive(&s(&["## cardinality = 0..1"]), "cardinality"),
            Some("0..1")
        );
    }

    #[test]
    fn find_directive_ignores_single_hash() {
        assert_eq!(
            find_directive(&s(&["# cardinality = 0..1"]), "cardinality"),
            None
        );
    }

    #[test]
    fn find_directive_ignores_triple_hash() {
        assert_eq!(
            find_directive(&s(&["### cardinality = 0..1"]), "cardinality"),
            None
        );
    }

    #[test]
    fn find_directive_newest_wins() {
        let comments = s(&["## cardinality = 1..1", "## cardinality = 0..inf"]);
        assert_eq!(find_directive(&comments, "cardinality"), Some("0..inf"));
    }

    #[test]
    fn find_directive_scope_not_from_doc() {
        let comments = s(&["### scope = the owning country", "## scope = country"]);
        assert_eq!(find_directive(&comments, "scope"), Some("country"));
    }

    #[test]
    fn find_directive_plain_comment_cardinality_ignored() {
        let comments = s(&["# this has cardinality = 1..2 inside a sentence"]);
        assert_eq!(find_directive(&comments, "cardinality"), None);
    }

    #[test]
    fn replace_scope_keys_are_case_insensitive() {
        let comments = s(&["## replace_scope = { THIS = state ROOT = country PREV = state }"]);
        let rs = parse_replace_scopes_from_comments(&comments).expect("should parse");
        assert_eq!(rs.this.as_deref(), Some("state"));
        assert_eq!(rs.root.as_deref(), Some("country"));
        assert_eq!(rs.prevs.first().map(String::as_str), Some("state"));
    }

    #[test]
    fn replacement_depths_keep_gaps_and_later_assignments_win() {
        let comments = s(&[
            "## replace_scopes = { FROMFROMFROMFROM = fourth From = first fromfrom = old fromfrom = second PREVPREVPREV = third prev = previous unknown = ignored }",
        ]);
        let scopes = parse_replace_scopes_from_comments(&comments).expect("replacement scopes");
        assert_eq!(scopes.froms, ["first", "second", "", "fourth"]);
        assert_eq!(scopes.prevs, ["previous", "", "third"]);
        let unknown = s(&[
            "## replace_scope = { fromfromfromfromfrom = x prevprevprevprevprev = y fromprev = z }",
        ]);
        assert!(parse_replace_scopes_from_comments(&unknown).is_none());
    }

    #[test]
    fn required_scopes_single() {
        assert_eq!(
            required_scopes(&s(&["## scope = country"])),
            vec!["country"]
        );
    }

    #[test]
    fn required_scopes_block() {
        assert_eq!(
            required_scopes(&s(&["## scope = { country state }"])),
            vec!["country", "state"]
        );
    }

    #[test]
    fn required_scopes_single_hash_ignored() {
        assert!(required_scopes(&s(&["# scope = country"])).is_empty());
    }

    #[test]
    fn required_scopes_triple_hash_ignored() {
        assert!(required_scopes(&s(&["### scope = the owning country"])).is_empty());
    }

    #[test]
    fn extract_description_crlf_line_endings() {
        // Windows CRLF: the parser keeps the trailing `\r` in comment text, so `### doc\r`
        // must still extract as documentation (precompute_comments trims it in the real
        // pipeline; this guards the extractor directly).
        let comments_with_crlf = vec![
            "### First doc line\r".to_string(),
            "## cardinality = 0..1\r".to_string(),
            "### Second doc line\r".to_string(),
        ];
        let desc = extract_description_from_comments(&comments_with_crlf).unwrap();
        assert_eq!(
            desc, "First doc line\nSecond doc line",
            "CRLF comments should extract as documentation"
        );
    }

    #[test]
    fn default_bool_yes_parses() {
        let opts = options_from_comments(&s(&["## default_bool = yes"]), false);
        assert_eq!(opts.default_bool, Some(true));
    }

    #[test]
    fn default_bool_no_parses() {
        let opts = options_from_comments(&s(&["## default_bool = no"]), false);
        assert_eq!(opts.default_bool, Some(false));
    }

    #[test]
    fn default_bool_absent_is_none() {
        let opts = options_from_comments(&s(&["## cardinality = 0..1"]), false);
        assert_eq!(opts.default_bool, None);
    }

    #[test]
    fn find_directive_strips_surrounding_quotes() {
        assert_eq!(
            find_directive(&s(&[r#"## cardinality = "0..1""#]), "cardinality"),
            Some("0..1")
        );
    }

    #[test]
    fn directive_values_ignore_trailing_comments() {
        let comments = s(&[
            "## cardinality = 0..inf # no upper bound",
            "## severity = warning # keep the rule visible",
        ]);
        let opts = options_from_comments(&comments, false);

        assert_eq!((opts.min, opts.max), (0, i32::MAX));
        assert_eq!(opts.severity, Some(Severity::Warning));
    }

    #[test]
    fn quoted_directive_values_keep_hashes_before_trailing_comments() {
        assert_eq!(
            find_directive(
                &s(&[r#"## error_if_only_match = "effect # literal" # explanation"#]),
                "error_if_only_match"
            ),
            Some("effect # literal")
        );
    }

    #[test]
    fn required_instances_parse_every_entry() {
        let comments =
            s(&["## required_instances = { sprite = GFX_$_black sprite = GFX_$ } # two icons"]);
        let names: Vec<_> = options_from_comments(&comments, false)
            .required_instances
            .iter()
            .map(|required| (required.type_name.clone(), required.name_for("ship")))
            .collect();
        assert_eq!(
            names,
            [
                ("sprite".to_string(), "GFX_ship_black".to_string()),
                ("sprite".to_string(), "GFX_ship".to_string()),
            ]
        );
    }

    #[test]
    fn malformed_required_instances_are_reported() {
        for (value, valid) in [
            ("{ sprite = GFX_$ }", true),
            ("{ sprite = GFX_ship }", false),
            ("{ sprite GFX_$ }", false),
            ("{ sprite = GFX_$ sprite }", false),
            ("{ }", false),
            ("GFX_$", false),
        ] {
            let table = StringTable::new();
            for directive in REQUIRED_INSTANCE_DIRECTIVES {
                let source = format!("## {directive} = {value}\nr = scalar\n");
                let ast = cwtools_parser::parser::parse_string(&source, &table);
                let errors = validate_comment_directives(&ast, Path::new("r.cwt"));
                assert_eq!(errors.is_empty(), valid, "{directive} {value}");
            }
        }
    }

    #[test]
    fn directives_without_an_equals_sign_are_reported() {
        let reported = |comment: &str| {
            let ast = parse(&format!("{comment}\nr = scalar\n"));
            let errors = validate_comment_directives(&ast, Path::new("r.cwt"));
            assert!(errors.len() < 2, "{comment}: {errors:?}");
            errors.iter().any(|e| e.message.contains("missing `=`"))
        };
        for comment in [
            "## cardinality 0..1",
            "##cardinality\t~0..inf # many",
            "## cardinality 0..1 # min = 0",
            "## cardinality \"0..1\"",
            "## cardinality 3",
            "## severity warning",
            "## unique yes",
            "## scope country",
            "## scope { country state }",
            "## replace_scopes { this = country root = country }",
            "## type_key_filter \"ship\"",
            "## required_instances { sprite = GFX_$ }",
            "## required_any_instance { sprite = GFX_$ sprite = GFX_$_small }",
            "## error_if_only_match Use the other trigger",
        ] {
            assert!(reported(comment), "{comment}");
        }
        for comment in [
            "## cardinality = 0..1",
            "## cardinality= 0..1",
            "## cardinality",
            "## cardinality # 0..1",
            "## cardinality depends on the game version",
            "## severity matters here",
            "## unique names only",
            "## scope of the event",
            "## Scope country",
            "## scopes country",
            "## type_key_filter <> ship",
            "## required",
            "## optional value",
            "### cardinality 0..1",
            "# cardinality 0..1",
        ] {
            assert!(!reported(comment), "{comment}");
        }
    }

    #[test]
    fn quoted_cardinality_parses_like_unquoted() {
        let opts = options_from_comments(&s(&[r#"## cardinality = "~0..inf""#]), false);
        assert_eq!((opts.min, opts.max, opts.strict_min), (0, i32::MAX, false));
    }

    #[test]
    fn quoted_severity_parses_like_unquoted() {
        let opts = options_from_comments(&s(&[r#"## severity = "warning""#]), false);
        assert_eq!(opts.severity, Some(Severity::Warning));
    }

    #[test]
    fn quoted_push_scope_parses_like_unquoted() {
        let opts = options_from_comments(&s(&[r#"## push_scope = "country""#]), false);
        assert_eq!(opts.push_scope.as_deref(), Some("country"));
    }

    #[test]
    fn quoted_scope_parses_like_unquoted() {
        assert_eq!(
            required_scopes(&s(&[r#"## scope = "country""#])),
            vec!["country"]
        );
    }

    #[test]
    fn quoted_scope_list_is_unquoted_whole_or_per_member() {
        assert_eq!(
            required_scopes(&s(&[r#"## scope = "{ country state }""#])),
            vec!["country", "state"]
        );
        assert_eq!(
            required_scopes(&s(&[r#"## scope = { "country" "state" }"#])),
            vec!["country", "state"]
        );
    }

    #[test]
    fn quoted_replace_scope_values_are_unquoted() {
        let comments = s(&[r#"## replace_scope = { THIS = "state" ROOT = "country" }"#]);
        let rs = parse_replace_scopes_from_comments(&comments).expect("should parse");
        assert_eq!(rs.this.as_deref(), Some("state"));
        assert_eq!(rs.root.as_deref(), Some("country"));
    }

    #[test]
    fn quoted_replace_scopes_block_is_unquoted() {
        let comments = s(&[r#"## replace_scopes = "{ THIS = state }""#]);
        let rs = parse_replace_scopes_from_comments(&comments).expect("should parse");
        assert_eq!(rs.this.as_deref(), Some("state"));
    }

    #[test]
    fn quoted_remaining_options_parse_like_unquoted() {
        let comments = s(&[
            r#"## default_bool = "yes""#,
            r#"## error_if_only_match = "scripted_effect""#,
            r#"## outgoingReferenceLabel = "triggers""#,
        ]);
        let opts = options_from_comments(&comments, false);
        assert_eq!(opts.default_bool, Some(true));
        assert_eq!(opts.error_if_only_match.as_deref(), Some("scripted_effect"));
        assert_eq!(
            opts.reference_details.as_deref(),
            Some(&ReferenceDetail::Outgoing("triggers".to_string()))
        );
    }

    fn parse(src: &str) -> ParsedFile {
        let table = cwtools_string_table::string_table::StringTable::new();
        cwtools_parser::parser::parse_string(src, &table)
    }

    #[test]
    fn malformed_cardinality_bound_is_flagged() {
        let ast = parse("## cardinality = 0..n\nfoo = bar\n");
        let errors = validate_comment_directives(&ast, std::path::Path::new("t.cwt"));
        assert_eq!(errors.len(), 1, "got: {:?}", errors);
        assert!(errors[0].message.contains("cardinality"));
        assert!(errors[0].message.contains("0..n"));
    }

    #[test]
    fn valid_directives_with_trailing_comments_are_not_flagged() {
        let ast =
            parse("## cardinality = 1..1 # required\n## severity = warning # visible\nfoo = bar\n");
        let errors = validate_comment_directives(&ast, std::path::Path::new("t.cwt"));
        assert!(errors.is_empty(), "got: {:?}", errors);
    }

    #[test]
    fn malformed_cardinality_with_trailing_comment_is_still_flagged() {
        let ast = parse("## cardinality = 0..n # explain the bound\nfoo = bar\n");
        let errors = validate_comment_directives(&ast, std::path::Path::new("t.cwt"));
        assert_eq!(errors.len(), 1, "got: {:?}", errors);
        assert!(errors[0].message.contains("0..n"));
        assert!(!errors[0].message.contains("explain the bound"));
    }

    #[test]
    fn invalid_severity_value_is_flagged() {
        let ast = parse("## severity = warn\nfoo = bar\n");
        let errors = validate_comment_directives(&ast, std::path::Path::new("t.cwt"));
        assert_eq!(errors.len(), 1, "got: {:?}", errors);
        assert!(errors[0].message.contains("severity"));
        assert!(errors[0].message.contains("warn"));
    }

    #[test]
    fn well_formed_cardinality_and_severity_are_not_flagged() {
        let ast = parse(
            "## cardinality = 0..inf\n## severity = warning\nfoo = bar\n\
             ## cardinality = ~1..5\nbaz = qux\n",
        );
        let errors = validate_comment_directives(&ast, std::path::Path::new("t.cwt"));
        assert!(errors.is_empty(), "got: {:?}", errors);
    }

    #[test]
    fn quoted_well_formed_directives_are_not_flagged() {
        let ast = parse("## cardinality = \"0..inf\"\n## severity = \"warning\"\nfoo = bar\n");
        let errors = validate_comment_directives(&ast, std::path::Path::new("t.cwt"));
        assert!(errors.is_empty(), "got: {:?}", errors);
    }

    #[test]
    fn quoted_malformed_cardinality_is_still_flagged() {
        let ast = parse("## cardinality = \"0..n\"\nfoo = bar\n");
        let errors = validate_comment_directives(&ast, std::path::Path::new("t.cwt"));
        assert_eq!(errors.len(), 1, "got: {:?}", errors);
        assert!(errors[0].message.contains("0..n"));
    }

    #[test]
    fn cardinality_without_a_range_is_flagged() {
        for spec in ["1", "0.inf", "nope", ""] {
            let ast = parse(&format!("## cardinality = {spec}\nfoo = bar\n"));
            let errors = validate_comment_directives(&ast, std::path::Path::new("t.cwt"));
            assert_eq!(errors.len(), 1, "{spec:?} got: {errors:?}");
            assert_eq!(
                errors[0].message,
                format!("malformed `cardinality` bound `{spec}`")
            );
        }
    }

    #[test]
    fn malformed_cardinality_diagnostic_does_not_change_parsed_rule() {
        let opts = options_from_comments(&s(&["## cardinality = 0..n"]), false);
        assert_eq!((opts.min, opts.max, opts.strict_min), (0, 1, true));
    }

    #[test]
    fn invalid_severity_diagnostic_does_not_change_parsed_rule() {
        let opts = options_from_comments(&s(&["## severity = warn"]), false);
        assert_eq!(opts.severity, None);
    }
}
