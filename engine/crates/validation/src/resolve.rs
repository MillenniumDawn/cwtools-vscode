use cwtools_index::{dir_matches_pattern, type_key_matches};
use cwtools_rules::rules_types::*;

use crate::rule_core::best_suggestion;

/// Lowercased, forward-slashed copy of `file_path` for type-path lookup. Logical paths
/// are `/`-separated, so a Windows backslash path would make `rsplit('/')` treat the
/// whole path as the basename and match no type.
fn lookup_path(file_path: &str) -> String {
    file_path.to_lowercase().replace('\\', "/")
}

pub(crate) fn should_skip_root_key(key: &str, type_def: &TypeDefinition) -> bool {
    type_def
        .skip_root_key
        .first()
        .is_some_and(|sk| cwtools_index::skip_root_key_matches(sk, key))
}

pub(crate) fn skip_root_key_tail(
    type_def: &TypeDefinition,
) -> &[cwtools_rules::rules_types::SkipRootKey] {
    type_def.skip_root_key.get(1..).unwrap_or(&[])
}

/// The type named like `root_key`, unless this file's folder belongs to other types:
/// EU4 has a `luck` static modifier and a `luck` type for a file elsewhere.
fn type_named_by_root_key<'a>(
    input: &DispatchInput<'a>,
    root_key: &str,
) -> Option<&'a TypeDefinition> {
    let &index = input.ruleset.type_by_name().get(root_key)?;
    let type_def = &input.ruleset.types[index];
    let applies = if input.path_candidates.is_empty() {
        type_extension_matches(input.file_path, type_def)
    } else {
        input
            .path_candidates
            .iter()
            .any(|candidate| std::ptr::eq(candidate.type_def, type_def))
    };
    applies.then_some(type_def)
}

fn type_extension_matches(file_path: &str, t: &TypeDefinition) -> bool {
    match &t.path_options.path_ext_lower {
        None => true,
        Some(ext) => {
            if ext.is_empty() {
                return true;
            }
            let path_lower = lookup_path(file_path);
            let basename = path_lower.rsplit('/').next().unwrap_or(&path_lower);
            basename
                .rsplit('.')
                .next()
                .is_some_and(|e| e == ext.as_str())
        }
    }
}

pub(crate) fn find_rules_by_name<'a>(
    name: &str,
    ruleset: &'a RuleSet,
) -> &'a [(RuleType, Options)] {
    if let Some(&i) = ruleset.type_rules_idx().get(name)
        && let RootRule::TypeRule(_, (rule, _)) = &ruleset.root_rules[i]
        && let RuleType::NodeRule { rules, .. } = rule
    {
        return rules.as_ref();
    }
    &[]
}

pub(crate) fn find_type_rule_opts<'a>(name: &str, ruleset: &'a RuleSet) -> Option<&'a Options> {
    let i = *ruleset.type_rules_idx().get(name)?;
    if let RootRule::TypeRule(_, (_, opts)) = &ruleset.root_rules[i] {
        Some(opts)
    } else {
        None
    }
}

pub(crate) struct PathCandidate<'a> {
    pub type_def: &'a TypeDefinition,
    pub base_weight: usize,
}

pub(crate) fn path_candidates_for_file<'a>(
    file_path_lower: &str,
    ruleset: &'a RuleSet,
) -> Vec<PathCandidate<'a>> {
    // A backslash path (Windows, if a caller didn't normalize) would make `rsplit('/')`
    // treat the whole path as the basename and match no type, silently breaking hover/goto.
    let normalized = file_path_lower.replace('\\', "/");
    let file_path_lower = normalized.as_str();
    let basename = file_path_lower
        .rsplit('/')
        .next()
        .unwrap_or(file_path_lower);
    let dir = file_path_lower
        .strip_suffix(basename)
        .unwrap_or(file_path_lower)
        .trim_end_matches('/');
    let ext = basename.rsplit('.').next();

    let mut out = Vec::new();
    for t in &ruleset.types {
        if let Some(pf) = &t.path_options.path_file_lower
            && basename != pf.as_str()
        {
            continue;
        }
        if let Some(req_ext) = &t.path_options.path_ext_lower
            && ext.is_none_or(|e| e != req_ext.as_str())
        {
            continue;
        }
        let path_file_bonus = if t.path_options.path_file.is_some() {
            1000
        } else {
            0
        };
        let mut best_weight = 0usize;
        for p_lower in &t.path_options.paths_lower {
            if dir_matches_pattern(dir, p_lower, t.path_options.path_strict) {
                let w = p_lower.len() + path_file_bonus;
                if w > best_weight {
                    best_weight = w;
                }
            }
        }
        if best_weight > 0 {
            out.push(PathCandidate {
                type_def: t,
                base_weight: best_weight,
            });
        }
    }
    out
}

pub(crate) fn find_type_from_candidates<'a>(
    candidates: &[PathCandidate<'a>],
    root_key: Option<&str>,
) -> Option<&'a TypeDefinition> {
    let mut best: Option<&TypeDefinition> = None;
    let mut best_len = 0usize;

    for c in candidates {
        let t = c.type_def;
        if let Some(rk) = root_key
            && t.skip_root_key.is_empty()
            && !type_key_matches(t, rk)
        {
            continue;
        }
        // The predicate above has already checked the filter for an ordinary
        // root. Wrapper types deliberately bypass it until the child is seen.
        let tkf_bonus = match (root_key, t.skip_root_key.is_empty(), &t.type_key_filter) {
            (Some(_), true, Some(_)) => 5_000,
            _ => 0,
        };
        let skip_key_bonus = match root_key {
            Some(rk) if should_skip_root_key(rk, t) => 10_000,
            _ => 0,
        };
        let weight = c.base_weight + skip_key_bonus + tkf_bonus;
        if weight > best_len {
            best = Some(t);
            best_len = weight;
        }
    }
    best
}

pub(crate) fn grandchild_candidates_for_wrapper<'a>(
    path_candidates: &[PathCandidate<'a>],
    wrapper_root_key: &str,
) -> Vec<&'a TypeDefinition> {
    path_candidates
        .iter()
        .filter_map(|candidate| {
            should_skip_root_key(wrapper_root_key, candidate.type_def).then_some(candidate.type_def)
        })
        .collect()
}

pub(crate) fn find_grandchild_type<'a>(
    candidates: &[&'a TypeDefinition],
    gc_key: &str,
) -> Option<&'a TypeDefinition> {
    let mut generic: Option<&TypeDefinition> = None;
    for &t in candidates {
        if !type_key_matches(t, gc_key) {
            continue;
        }
        match &t.type_key_filter {
            Some(_) => return Some(t),
            None => {
                if generic.is_none() {
                    generic = Some(t);
                }
            }
        }
    }
    generic
}

pub(crate) fn refine_grandchild_type<'a>(
    candidates: &[&'a TypeDefinition],
    gc_key: &str,
    type_def: &'a TypeDefinition,
    inner_rules: &'a [(RuleType, Options)],
    ruleset: &'a RuleSet,
) -> Option<(&'a TypeDefinition, &'a [(RuleType, Options)])> {
    match find_grandchild_type(candidates, gc_key) {
        Some(t) => {
            let r = find_rules_by_name(&t.name, ruleset);
            if r.is_empty() {
                return None;
            }
            Some((t, r))
        }
        None => type_key_matches(type_def, gc_key).then_some((type_def, inner_rules)),
    }
}

pub(crate) fn best_content_type<'a>(
    candidates: &[PathCandidate<'a>],
    root_key: &str,
    ruleset: &'a RuleSet,
) -> Option<&'a TypeDefinition> {
    let filtered: Vec<PathCandidate<'a>> = candidates
        .iter()
        .filter(|c| !find_rules_by_name(&c.type_def.name, ruleset).is_empty())
        .map(|c| PathCandidate {
            type_def: c.type_def,
            base_weight: c.base_weight,
        })
        .collect();
    find_type_from_candidates(&filtered, Some(root_key))
}

pub(crate) enum ResolvedType<'a> {
    Entity {
        type_def: &'a TypeDefinition,
        inner_rules: &'a [(RuleType, Options)],
    },
    Wrapper {
        type_def: &'a TypeDefinition,
        inner_rules: &'a [(RuleType, Options)],
        skip_tail: &'a [SkipRootKey],
    },
    None,
}

/// The block key that `key` was probably meant to be, when nothing here takes it by name
/// and it is a near miss for one that is taken. Only a near miss counts: the rules do not
/// list every key the game reads, such as the `windowType` templates next to
/// `containerWindowType`. `at_root` says whether the block is at the root of the file, where
/// a `skip_root_key` wrapper is expected, or already inside that wrapper.
pub(crate) fn misspelled_block_key<'a>(
    types: impl Iterator<Item = &'a TypeDefinition>,
    key: &str,
    at_root: bool,
) -> Option<&'a str> {
    let mut known: Vec<&'a str> = Vec::new();
    for t in types {
        match (t.skip_root_key.first(), &t.type_key_filter) {
            (Some(SkipRootKey::SpecificKey(wrapper)), _) if at_root => known.push(wrapper),
            (Some(SkipRootKey::MultipleKeys(wrappers, MatchKind::Equals)), _) if at_root => {
                known.extend(wrappers.iter().map(String::as_str));
            }
            (Some(_), _) if at_root => return None,
            (_, Some((keys, false))) => known.extend(keys.iter().map(String::as_str)),
            // The key is the definition's own name, so any key is fine.
            _ if t.name_field.is_none() => return None,
            _ => known.extend(
                t.subtypes
                    .iter()
                    .flat_map(|s| s.type_key_filter.iter().map(String::as_str)),
            ),
        }
    }
    if known.iter().any(|k| k.eq_ignore_ascii_case(key)) {
        return None;
    }
    best_suggestion(key, known)
}

pub(crate) struct DispatchInput<'a> {
    pub ruleset: &'a RuleSet,
    pub file_path: &'a str,
    pub path_candidates: &'a [PathCandidate<'a>],
}

pub(crate) fn resolve_root_child<'a>(
    input: &DispatchInput<'a>,
    root_key: &str,
) -> ResolvedType<'a> {
    let ruleset = input.ruleset;

    if let Some(td) = type_named_by_root_key(input, root_key) {
        let inner_rules = find_rules_by_name(&td.name, ruleset);
        let skips = should_skip_root_key(root_key, td);
        let skip_gate_ok = td.skip_root_key.is_empty() || skips;
        let key_gate_ok = !td.skip_root_key.is_empty() || type_key_matches(td, root_key);
        if !inner_rules.is_empty() && skip_gate_ok && key_gate_ok {
            return if skips {
                ResolvedType::Wrapper {
                    type_def: td,
                    inner_rules,
                    skip_tail: skip_root_key_tail(td),
                }
            } else {
                ResolvedType::Entity {
                    type_def: td,
                    inner_rules,
                }
            };
        }
    }

    let Some(mut td) = find_type_from_candidates(input.path_candidates, Some(root_key)) else {
        return ResolvedType::None;
    };
    let mut inner_rules = find_rules_by_name(&td.name, ruleset);
    if inner_rules.is_empty() {
        // A type with no rules of its own only names instances, so it must not hide a
        // type on the same path that has them (#1816).
        let Some(better) = best_content_type(input.path_candidates, root_key, ruleset) else {
            return ResolvedType::None;
        };
        td = better;
        inner_rules = find_rules_by_name(&td.name, ruleset);
    }
    if should_skip_root_key(root_key, td) {
        return ResolvedType::Wrapper {
            type_def: td,
            inner_rules,
            skip_tail: skip_root_key_tail(td),
        };
    }
    if !td.skip_root_key.is_empty() {
        return ResolvedType::None;
    }
    ResolvedType::Entity {
        type_def: td,
        inner_rules,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cwtools_parser::parser::parse_string;
    use cwtools_rules::rules_converter::ast_to_ruleset;
    use cwtools_string_table::string_table::StringTable;

    fn sample_type(name: &str) -> TypeDefinition {
        let table = StringTable::new();
        let parsed = parse_string("types = { type[foo] = { path = \"common/foo\" } }", &table);
        let mut td = ast_to_ruleset(&parsed, &table).types.remove(0);
        td.name = name.to_string();
        td
    }

    #[test]
    fn filtered_candidates_keep_root_and_grandchild_precedence() {
        let generic = sample_type("generic");
        let mut positive = sample_type("positive");
        positive.type_key_filter = Some((vec!["allowed".into()], false));
        let mut tied = positive.clone();
        tied.name = "tied".into();
        let mut negative = sample_type("negative");
        negative.type_key_filter = Some((vec!["blocked".into()], true));
        negative.starts_with = Some("allow".into());
        negative.key_prefix = Some("allow_".into());
        let candidates = [
            PathCandidate {
                type_def: &generic,
                base_weight: 10,
            },
            PathCandidate {
                type_def: &positive,
                base_weight: 10,
            },
            PathCandidate {
                type_def: &tied,
                base_weight: 10,
            },
            PathCandidate {
                type_def: &negative,
                base_weight: 10,
            },
        ];
        // Positive/negative filters are case-insensitive; ties keep the first.
        assert_eq!(
            find_type_from_candidates(&candidates, Some("ALLOWED"))
                .unwrap()
                .name,
            "positive"
        );
        assert_eq!(
            find_type_from_candidates(&candidates, Some("blocked"))
                .unwrap()
                .name,
            "generic"
        );
        assert_eq!(
            find_grandchild_type(&[&generic, &positive, &tied, &negative], "ALLOWED")
                .unwrap()
                .name,
            "positive"
        );
        assert_eq!(
            find_grandchild_type(&[&generic, &positive, &negative], "blocked")
                .unwrap()
                .name,
            "generic"
        );
        assert_eq!(
            find_grandchild_type(&[&generic, &negative], "allow_other")
                .unwrap()
                .name,
            "negative"
        );
        assert_eq!(
            find_grandchild_type(&[&generic, &negative], "allowed")
                .unwrap()
                .name,
            "generic"
        );
        assert_eq!(
            find_grandchild_type(&[&generic, &negative], "other")
                .unwrap()
                .name,
            "generic"
        );

        let mut wrapper = sample_type("wrapper");
        wrapper.skip_root_key = vec![SkipRootKey::SpecificKey("wrapper".into())];
        wrapper.type_key_filter = Some((vec!["child".into()], false));
        let wrappers = [
            PathCandidate {
                type_def: &generic,
                base_weight: 10,
            },
            PathCandidate {
                type_def: &wrapper,
                base_weight: 10,
            },
        ];
        // A wrapper root must not be excluded by its child-only filter.
        assert_eq!(
            find_type_from_candidates(&wrappers, Some("wrapper"))
                .unwrap()
                .name,
            "wrapper"
        );
        assert_eq!(
            find_grandchild_type(&[&generic, &wrapper], "child")
                .unwrap()
                .name,
            "wrapper"
        );
        assert_eq!(
            find_grandchild_type(&[&generic, &wrapper], "other")
                .unwrap()
                .name,
            "generic"
        );
    }

    #[test]
    fn path_candidates_handle_backslash_paths() {
        let table = StringTable::new();
        let cwt = "types = { type[foo] = { path = \"common/foo\" } }";
        let parsed = parse_string(cwt, &table);
        let rs = ast_to_ruleset(&parsed, &table);

        assert!(
            !path_candidates_for_file("common/foo/x.txt", &rs).is_empty(),
            "forward-slash path should resolve type foo"
        );
        // A Windows backslash path must resolve the same type, not silently fail
        // (which would break hover/goto/validation for the file).
        assert!(
            !path_candidates_for_file("common\\foo\\x.txt", &rs).is_empty(),
            "backslash path should resolve type foo too"
        );
    }

    #[test]
    fn grandchild_candidates_handle_backslash_paths() {
        let table = StringTable::new();
        let cwt = "types = { type[foo] = { path = \"common/foo\" skip_root_key = wrapper } }";
        let parsed = parse_string(cwt, &table);
        let rs = ast_to_ruleset(&parsed, &table);
        for path in ["common/foo/x.txt", "common\\foo\\x.txt"] {
            let candidates = path_candidates_for_file(path, &rs);
            let grandchild_candidates = grandchild_candidates_for_wrapper(&candidates, "wrapper");
            assert_eq!(
                grandchild_candidates.len(),
                1,
                "{path} should resolve the wrapper type"
            );
        }
    }
}
