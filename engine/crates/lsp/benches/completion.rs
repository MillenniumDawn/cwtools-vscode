//! Completion list building over synthetic fixtures sized like Millennium Dawn.
//!
//! `completion_synthetic` times `completions_from_rules` and `value_completions`
//! plus the `prepare_context_items` cap that follows them, over a ruleset with
//! thousands of aliases, modifiers and type instances. It needs no checkout.
//! `modifier_data/build` is the modifier key and scope build that
//! `rebuild_modifier_keys` runs after each scan and rules reload.
//!
//! `completion_value_set` times a `has_country_flag = …` request over a value set:
//! `value_completions` then `prepare_context_items`. The sizes are a set far past
//! the cap with and without a typed prefix, one just past the cap and a small one.
//! `completion_alias_keys` times effect keys just past the cap, scope links
//! included. Both print how many items were built and returned.
//!
//! `completion_candidate_filtering` isolates typed filepath, icon, and enum
//! completions over 20k synthetic candidates. It measures candidate construction
//! and filtering only; it is not representative of any one game's full corpus.
//!
//! `loc_completion_keys` times picking the top localisation keys for a token
//! out of ~400k keys. `before` is the original ordered-set scan, `linear` is
//! `select_loc_keys`, and `indexed` is `LocKeyIndex::select`. The bench asserts
//! all three return the same set before timing them. `index_build` is the
//! once-per-workspace-scan cost of building the index.
//!
//! `completion_cursor_context` times what a request works out about the cursor
//! before it reads any rules (source position, replace range, token, value key)
//! on a 50,000 line CRLF file, at its first, middle and last line. `text_walk`
//! is the original path, which finds the line by walking `text.lines()` once per
//! helper; `indexed` finds it once through the open document's `LineIndex`,
//! which is built on each edit and not per request, so `index_build` times it
//! on its own. The bench asserts both paths agree before timing them.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use criterion::{Criterion, criterion_group, criterion_main};
use cwtools_game::constants::Game;
use cwtools_game::scope_registry::{LinkInput, ScopeInput, ScopeRegistry};
use cwtools_lsp::bench_support::{
    CONTEXT_CAP, CONTEXT_COMPLETE_THRESHOLD, LineIndex, LocKeyIndex, ValueCompletionSets,
    completion_cursor_context, completions_from_rules, expanded_modifier_scopes,
    prepare_context_items, select_loc_keys, value_completions,
};
use cwtools_rules::rules_types::{
    EnumDefinition, NewField, NewRule, Options, RuleSet, RuleType, TypeType, ValueType,
};
use tower_lsp::lsp_types::{Position, PositionEncodingKind};

const EXACT_EFFECTS: usize = 600;
const SCRIPTED_EFFECTS: usize = 8_000;
const PLAIN_MODIFIERS: usize = 5_000;
const TEMPLATED_BUILDINGS: usize = 3_000;
const STATES: usize = 2_000;

const LOC_KEYS: usize = 399_781;
const OWNERS: [&str; 14] = [
    "mds",
    "politics",
    "focus",
    "hol",
    "eng",
    "usa",
    "ger",
    "sov",
    "generic",
    "decision",
    "idea",
    "event",
    "state",
    "equipment",
];
const STEMS: [&str; 8] = [
    "title", "desc", "tooltip", "effect", "flavor", "name", "option", "log",
];

fn alias_usage(cat: &str) -> Vec<NewRule> {
    vec![(
        RuleType::LeafRule {
            left: NewField::AliasField(cat.to_string()),
            right: NewField::AliasField(cat.to_string()),
        },
        Options::default(),
    )]
}

fn synthetic_ruleset() -> RuleSet {
    let mut rs = RuleSet::new();
    for i in 0..EXACT_EFFECTS {
        let scopes = if i % 2 == 0 {
            vec!["country".to_string()]
        } else {
            Vec::new()
        };
        rs.aliases.push((
            format!("effect:eff_{:04}", i),
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField(format!("alias[effect:eff_{:04}]", i)),
                    right: NewField::ScalarField,
                },
                Options {
                    required_scopes: scopes,
                    ..Options::default()
                },
            ),
        ));
    }
    // Other categories make a single-category request pay for unrelated aliases
    // unless completion uses the per-category alias index.
    for i in 0..10_000 {
        rs.aliases.push((
            format!("unused:noise_{i:05}"),
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField(format!("noise_{i:05}")),
                    right: NewField::ScalarField,
                },
                Options::default(),
            ),
        ));
    }
    for name in ["if", "else_if", "else"] {
        rs.aliases.push((
            format!("effect:{}", name),
            (
                RuleType::NodeRule {
                    left: NewField::SpecificField(format!("alias[effect:{}]", name)),
                    rules: alias_usage("effect").into(),
                },
                Options::default(),
            ),
        ));
    }
    rs.aliases.push((
        "effect:<scripted_effect>".to_string(),
        (
            RuleType::LeafRule {
                left: NewField::SpecificField("alias[effect:<scripted_effect>]".to_string()),
                right: NewField::ValueField(ValueType::Bool),
            },
            Options::default(),
        ),
    ));
    for i in 0..PLAIN_MODIFIERS {
        rs.modifiers
            .push((format!("mod_{:04}", i), "country".to_string()));
    }
    rs.modifiers.push((
        "production_speed_<building>_factor".to_string(),
        "state".to_string(),
    ));
    rs.modifier_categories
        .insert("country".to_string(), vec!["country".to_string()]);
    rs.modifier_categories
        .insert("state".to_string(), vec!["state".to_string()]);
    rs.reindex();
    rs
}

fn inst(name: String) -> cwtools_info::TypeInstance {
    cwtools_info::TypeInstance {
        name,
        location: cwtools_info::SourceLocation {
            line: 1,
            col: 0,
            end: (1, 0),
        },
        primary_loc_key: None,
        required_loc_keys: Vec::new(),
    }
}

fn synthetic_info() -> cwtools_info::InfoService {
    let mut info = cwtools_info::InfoService::new();
    let mut per_type: HashMap<String, Vec<cwtools_info::TypeInstance>> = HashMap::new();
    per_type.insert(
        "scripted_effect".to_string(),
        (0..SCRIPTED_EFFECTS)
            .map(|i| inst(format!("se_do_things_{:05}", i)))
            .collect(),
    );
    per_type.insert(
        "building".to_string(),
        (0..TEMPLATED_BUILDINGS)
            .map(|i| inst(format!("building_{:04}", i)))
            .collect(),
    );
    per_type.insert(
        "state".to_string(),
        (0..STATES).map(|i| inst(format!("{}", i + 1))).collect(),
    );
    Arc::make_mut(&mut info.type_index).merge("file:///bench/defs.txt", per_type);
    info
}

fn country_registry() -> ScopeRegistry {
    ScopeRegistry::from_config(
        &[ScopeInput {
            name: "Country".to_string(),
            aliases: vec!["country".to_string()],
            is_subscope_of: Vec::new(),
        }],
        &[],
        Game::Stellaris,
    )
}

fn bench_completion_synthetic(c: &mut Criterion) {
    let rs = synthetic_ruleset();
    let info = synthetic_info();
    let reg = country_registry();
    let country = reg.id_of("country").expect("country scope");
    let modifier_keys = cwtools_validation::build_modifier_keys(&rs, &info.type_index);
    eprintln!(
        "completion_synthetic: {} aliases, {} modifier keys, {SCRIPTED_EFFECTS} scripted \
         effects, {STATES} states",
        rs.aliases.len(),
        modifier_keys.len(),
    );

    let modifier_scopes = expanded_modifier_scopes(&rs, &info.type_index);
    let effect_rules = alias_usage("effect");
    let modifier_rules = alias_usage("modifier");
    let effect_rules_dup: Vec<NewRule> = effect_rules
        .iter()
        .cloned()
        .chain(effect_rules.iter().cloned())
        .collect();
    let state_value_rules: Vec<NewRule> = vec![(
        RuleType::LeafRule {
            left: NewField::SpecificField("add_state_core".to_string()),
            right: NewField::TypeField(TypeType::Simple("state".to_string())),
        },
        Options::default(),
    )];

    let key_items = |rules: &[NewRule], token: &str| {
        let (items, dropped) = completions_from_rules(
            rules,
            &rs,
            &info,
            "stellaris",
            &modifier_keys,
            &modifier_scopes,
            Some(&reg),
            Some(country),
            token,
        );
        prepare_context_items(
            items,
            dropped,
            token,
            true,
            true,
            CONTEXT_COMPLETE_THRESHOLD,
            CONTEXT_CAP,
        )
        .0
        .len()
    };

    let mut group = c.benchmark_group("completion_synthetic");
    group.sample_size(30);
    group.bench_function("effect_key/no_token", |b| {
        b.iter(|| key_items(&effect_rules, ""))
    });
    group.bench_function("effect_key/token_if", |b| {
        b.iter(|| key_items(&effect_rules, "if"))
    });
    group.bench_function("effect_key/token_add_p", |b| {
        b.iter(|| key_items(&effect_rules, "add_p"))
    });
    group.bench_function("effect_key/dup_arm", |b| {
        b.iter(|| key_items(&effect_rules_dup, ""))
    });
    group.bench_function("modifier_key/scoped", |b| {
        b.iter(|| key_items(&modifier_rules, ""))
    });
    group.bench_function("modifier_data/build", |b| {
        b.iter(|| {
            (
                cwtools_validation::build_modifier_keys(&rs, &info.type_index),
                expanded_modifier_scopes(&rs, &info.type_index),
            )
        })
    });
    group.bench_function("state_value/token_28", |b| {
        b.iter(|| {
            let (items, dropped) = value_completions(
                &state_value_rules,
                &rs,
                &info,
                Some(&reg),
                "stellaris",
                ValueCompletionSets {
                    modifier_keys: &modifier_keys,
                    modifier_scopes: &modifier_scopes,
                    loc_keys: &HashSet::new(),
                    constants: &[],
                },
                Some(country),
                "28",
            );
            prepare_context_items(
                items,
                dropped,
                "28",
                true,
                true,
                CONTEXT_COMPLETE_THRESHOLD,
                CONTEXT_CAP,
            )
            .0
            .len()
        })
    });
    group.finish();
}

fn bench_completion_value_set(c: &mut Criterion) {
    const TAGS: [&str; 5] = ["CRI", "ENG", "GER", "SOV", "USA"];
    let rs = RuleSet::new();
    let rules: Vec<NewRule> = vec![(
        RuleType::LeafRule {
            left: NewField::SpecificField("has_country_flag".to_string()),
            right: NewField::VariableGetField("country_flag".to_string()),
        },
        Options::default(),
    )];
    let modifier_keys = HashSet::new();
    let modifier_scopes = HashMap::new();
    let loc_keys = HashSet::new();
    let sets = ValueCompletionSets {
        modifier_keys: &modifier_keys,
        modifier_scopes: &modifier_scopes,
        loc_keys: &loc_keys,
        constants: &[],
    };

    let mut group = c.benchmark_group("completion_value_set");
    group.sample_size(30);
    for (name, count, token) in [
        ("13k/prefix", 13_000, "CR"),
        ("13k/no_token", 13_000, ""),
        ("13k/scope_prefix", 13_000, "ROOT.CR"),
        ("just_past_cap", 1_050, ""),
        ("small", 100, ""),
    ] {
        let flags = (0..count)
            .map(|i| format!("{}_flag_{i:05}", TAGS[i % TAGS.len()]))
            .collect();
        let mut info = cwtools_info::InfoService::new();
        Arc::make_mut(&mut info.type_index)
            .value_set_values
            .merge_file(
                "file:///bench/flags.txt",
                HashMap::from([("country_flag".to_string(), flags)]),
            );
        let build = || value_completions(&rules, &rs, &info, None, "hoi4", sets, None, token);
        let request = || {
            let (items, dropped) = build();
            prepare_context_items(
                items,
                dropped,
                token,
                true,
                true,
                CONTEXT_COMPLETE_THRESHOLD,
                CONTEXT_CAP,
            )
            .0
        };
        eprintln!(
            "completion_value_set/{name}: {} items built, {} returned",
            build().0.len(),
            request().len(),
        );
        group.bench_function(name, |b| b.iter(|| request().len()));
    }
    group.finish();
}

/// Effect keys just past the cap in a block that also takes scope links, where building
/// everything wastes little.
fn bench_completion_alias_keys(c: &mut Criterion) {
    let mut rs = RuleSet::new();
    let plain = (0..900).map(|i| format!("effect:eff_{i:04}"));
    let dynamic = ["effect:<scripted_effect>", "effect:scope_field"].map(str::to_string);
    for name in plain.chain(dynamic) {
        rs.aliases.push((
            name.clone(),
            (
                RuleType::LeafRule {
                    left: NewField::SpecificField(format!("alias[{name}]")),
                    right: NewField::ScalarField,
                },
                Options::default(),
            ),
        ));
    }
    rs.link_inputs.push(LinkInput {
        name: "state".to_string(),
        output_scope: None,
        input_scopes: Vec::new(),
        prefix: Some("token:".to_string()),
        from_data: true,
        data_source: vec!["<state>".to_string()],
    });
    rs.reindex();

    let mut info = cwtools_info::InfoService::new();
    let per_type = [("scripted_effect", 150), ("state", 50)]
        .map(|(name, count)| {
            let instances = (0..count).map(|i| inst(format!("{name}_{i:04}"))).collect();
            (name.to_string(), instances)
        })
        .into();
    Arc::make_mut(&mut info.type_index).merge("file:///bench/defs.txt", per_type);

    let rules = alias_usage("effect");
    let modifier_keys = HashSet::new();
    let modifier_scopes = HashMap::new();
    let build = || {
        completions_from_rules(
            &rules,
            &rs,
            &info,
            "hoi4",
            &modifier_keys,
            &modifier_scopes,
            None,
            None,
            "",
        )
    };
    let request = || {
        let (items, dropped) = build();
        prepare_context_items(
            items,
            dropped,
            "",
            true,
            true,
            CONTEXT_COMPLETE_THRESHOLD,
            CONTEXT_CAP,
        )
        .0
    };
    eprintln!(
        "completion_alias_keys/just_past_cap: {} items built, {} returned",
        build().0.len(),
        request().len(),
    );

    let mut group = c.benchmark_group("completion_alias_keys");
    group.sample_size(30);
    group.bench_function("just_past_cap", |b| b.iter(|| request().len()));
    group.finish();
}

fn bench_completion_candidate_filtering(c: &mut Criterion) {
    const CANDIDATES: usize = 20_000;
    let mut info = cwtools_info::InfoService::new();
    let paths = (0..CANDIDATES)
        .map(|i| format!("common/ships/candidate_{i:05}.txt"))
        .chain((0..CANDIDATES).map(|i| format!("gfx/interface/icons/candidate_{i:05}.dds")));
    Arc::make_mut(&mut info.type_index)
        .file_index
        .add_paths(paths);

    let mut ruleset = RuleSet::new();
    ruleset.enums.push(EnumDefinition {
        key: "bench_enum".to_string(),
        description: String::new(),
        values: (0..CANDIDATES)
            .map(|i| format!("candidate_{i:05}"))
            .collect(),
    });
    ruleset.reindex();

    let rule = |right| vec![(RuleType::LeafValueRule { right }, Options::default())];
    let file_rules = rule(NewField::FilepathField {
        prefix: Some("common/ships/".to_string()),
        extension: Some("txt".to_string()),
    });
    let icon_rules = rule(NewField::IconField("gfx/interface/icons".to_string()));
    let enum_rules = rule(NewField::ValueField(ValueType::Enum(
        "bench_enum".to_string(),
    )));
    let modifier_keys = HashSet::new();
    let modifier_scopes = HashMap::new();
    let loc_keys = HashSet::new();
    let sets = ValueCompletionSets {
        modifier_keys: &modifier_keys,
        modifier_scopes: &modifier_scopes,
        loc_keys: &loc_keys,
        constants: &[],
    };
    let mut group = c.benchmark_group("completion_candidate_filtering");
    group.sample_size(30);
    for (name, rules) in [
        ("filepath_token", &file_rules),
        ("icon_token", &icon_rules),
        ("enum_token", &enum_rules),
    ] {
        group.bench_function(name, |b| {
            b.iter(|| {
                value_completions(
                    rules,
                    &ruleset,
                    &info,
                    None,
                    "hoi4",
                    sets,
                    None,
                    "candidate_0199",
                )
                .0
                .len()
            })
        });
    }
    group.finish();
}

fn bench_loc_completion_keys(c: &mut Criterion) {
    let keys: HashSet<String> = (0..LOC_KEYS)
        .map(|i| {
            format!(
                "{}_{}_{:06}",
                OWNERS[i % OWNERS.len()],
                STEMS[(i / OWNERS.len()) % STEMS.len()],
                i
            )
        })
        .collect();
    let overlay: HashSet<String> = (0..400)
        .map(|i| format!("unsaved_open_yml_key_{:04}", i))
        .collect();
    let bytes: usize = keys.iter().map(|k| k.len()).sum();
    eprintln!(
        "loc_completion_keys: {} keys ({} KiB of key text), {} overlay keys, cap {CONTEXT_CAP}",
        keys.len(),
        bytes / 1024,
        overlay.len(),
    );
    let candidates = || {
        keys.iter()
            .map(String::as_str)
            .chain(overlay.iter().map(String::as_str))
    };

    let mut group = c.benchmark_group("loc_completion_keys");
    group.sample_size(10);
    group.bench_function("index_build", |b| {
        b.iter(|| LocKeyIndex::build(keys.iter().map(String::as_str)))
    });
    let index = LocKeyIndex::build(keys.iter().map(String::as_str));

    for token in ["", "f", "mds_f", "mdsfoc", "zqxv", "lltt"] {
        let linear = select_loc_keys(candidates(), token, CONTEXT_CAP);
        let indexed = index.select(token, overlay.iter().map(String::as_str), CONTEXT_CAP);
        let baseline = reference::select(candidates(), token, CONTEXT_CAP);
        assert_eq!(baseline, linear, "token {token:?} diverged (linear)");
        assert_eq!(baseline, indexed, "token {token:?} diverged (indexed)");

        let label = if token.is_empty() { "empty" } else { token };
        group.bench_function(format!("before/{label}"), |b| {
            b.iter(|| reference::select(candidates(), token, CONTEXT_CAP).len())
        });
        group.bench_function(format!("linear/{label}"), |b| {
            b.iter(|| select_loc_keys(candidates(), token, CONTEXT_CAP).len())
        });
        group.bench_function(format!("indexed/{label}"), |b| {
            b.iter(|| {
                index
                    .select(token, overlay.iter().map(String::as_str), CONTEXT_CAP)
                    .len()
            })
        });
    }
    group.finish();
}

fn bench_completion_cursor_context(c: &mut Criterion) {
    const LINES: u32 = 50_000;
    // Each line ends at an operator, so the value key has something to find, and the
    // cursor sits right after it.
    let line_prefix = |i: u32| format!("\thas_country_flag_{i:05} = ");
    let text: String = (0..LINES)
        .map(|i| format!("{}flag_{i:05}\r\n", line_prefix(i)))
        .collect();
    eprintln!(
        "completion_cursor_context: {LINES} CRLF lines, {} KiB",
        text.len() / 1024
    );
    let index = LineIndex::new(&text);
    let encoding = PositionEncodingKind::UTF16;

    let mut group = c.benchmark_group("completion_cursor_context");
    group.sample_size(30);
    group.bench_function("index_build", |b| b.iter(|| LineIndex::new(&text)));
    for (label, line) in [("first", 0), ("middle", LINES / 2), ("last", LINES - 1)] {
        let pos = Position::new(line, line_prefix(line).chars().count() as u32);
        let walked = text_walk::cursor_context(&text, pos, &encoding);
        let indexed = completion_cursor_context(&text, &index, pos, &encoding);
        assert_eq!(walked.source, indexed.source, "{label} source");
        assert_eq!(walked.range, indexed.range, "{label} range");
        assert_eq!(walked.token, indexed.token, "{label} token");
        assert_eq!(walked.value_key, indexed.value_key, "{label} value key");
        assert_eq!(
            indexed.value_key.as_deref(),
            Some(format!("has_country_flag_{line:05}").as_str()),
            "{label} must hit the value key path"
        );

        group.bench_function(format!("text_walk/{label}"), |b| {
            b.iter(|| text_walk::cursor_context(&text, pos, &encoding))
        });
        group.bench_function(format!("indexed/{label}"), |b| {
            b.iter(|| completion_cursor_context(&text, &index, pos, &encoding))
        });
    }
    group.finish();
}

/// The cursor helpers as they were before the line was resolved once, kept as the baseline:
/// each one walks `text.lines()` to find the line, and the value key walks twice.
mod text_walk {
    use cwtools_lsp::bench_support::CursorContext;
    use tower_lsp::lsp_types::{Position, PositionEncodingKind, Range};

    fn utf16_byte_index(text: &str, column: u32) -> usize {
        let mut utf16 = 0_u32;
        for (byte, ch) in text.char_indices() {
            let next = utf16 + ch.len_utf16() as u32;
            if next > column {
                return byte;
            }
            utf16 = next;
        }
        text.len()
    }

    fn utf32_byte_index(text: &str, column: u32) -> usize {
        text.char_indices()
            .nth(column as usize)
            .map_or(text.len(), |(byte, _)| byte)
    }

    fn position_byte_index(text: &str, column: u32, encoding: &PositionEncodingKind) -> usize {
        if encoding == &PositionEncodingKind::UTF32 {
            utf32_byte_index(text, column)
        } else {
            utf16_byte_index(text, column)
        }
    }

    fn encoded_position_len(text: &str, encoding: &PositionEncodingKind) -> u32 {
        if encoding == &PositionEncodingKind::UTF32 {
            text.chars().count() as u32
        } else {
            text.encode_utf16().count() as u32
        }
    }

    fn line_prefix<'a>(
        text: &'a str,
        line0: u32,
        char0: u32,
        encoding: &PositionEncodingKind,
    ) -> &'a str {
        let line = text.lines().nth(line0 as usize).unwrap_or("");
        let byte = position_byte_index(line, char0, encoding);
        &line[..byte]
    }

    fn lsp_pos_to_source(text: &str, pos: Position, encoding: &PositionEncodingKind) -> (u32, u16) {
        let column = line_prefix(text, pos.line, pos.character, encoding)
            .chars()
            .count();
        (pos.line + 1, column.min(u16::MAX as usize) as u16)
    }

    fn value_key(
        text: &str,
        line0: u32,
        char0: u32,
        encoding: &PositionEncodingKind,
    ) -> Option<String> {
        text.lines().nth(line0 as usize)?;
        let upto = line_prefix(text, line0, char0, encoding);
        let trimmed = upto.trim_end();
        if !trimmed.ends_with(['=', '<', '>', '!', '?']) {
            return None;
        }
        let op_pos = trimmed.find(['=', '<', '>', '!', '?'])?;
        let key_part = &trimmed[..op_pos];
        let key = key_part
            .rsplit(|c: char| c.is_whitespace() || c == '{')
            .find(|s| !s.is_empty())?;
        if key.is_empty() || key.contains('}') || key.contains('"') {
            return None;
        }
        Some(key.to_string())
    }

    fn token_range(text: &str, line0: u32, char0: u32, encoding: &PositionEncodingKind) -> Range {
        let prefix = line_prefix(text, line0, char0, encoding);
        let start_byte = prefix
            .char_indices()
            .rev()
            .find_map(|(byte, c)| {
                (!(c.is_alphanumeric() || c == '_')).then_some(byte + c.len_utf8())
            })
            .unwrap_or(0);
        Range {
            start: Position {
                line: line0,
                character: encoded_position_len(&prefix[..start_byte], encoding),
            },
            end: Position {
                line: line0,
                character: encoded_position_len(prefix, encoding),
            },
        }
    }

    fn token_text(
        text: &str,
        line0: u32,
        char0: u32,
        start_char: u32,
        encoding: &PositionEncodingKind,
    ) -> String {
        let line = text.lines().nth(line0 as usize).unwrap_or("");
        let index = |column| position_byte_index(line, column, encoding);
        let start = index(start_char);
        let end = index(char0);
        line.get(start..end).unwrap_or("").to_string()
    }

    pub fn cursor_context(
        text: &str,
        pos: Position,
        encoding: &PositionEncodingKind,
    ) -> CursorContext {
        let source = lsp_pos_to_source(text, pos, encoding);
        let range = token_range(text, pos.line, pos.character, encoding);
        let token = token_text(
            text,
            pos.line,
            pos.character,
            range.start.character,
            encoding,
        );
        let value_key = value_key(text, pos.line, pos.character, encoding);
        CursorContext {
            source,
            range,
            token,
            value_key,
        }
    }
}

/// The selection as it was before `select_loc_keys`, kept as the baseline.
mod reference {
    use std::collections::{BTreeSet, HashSet};

    fn subsequence_match(haystack: &str, needle: &str) -> bool {
        if needle.is_empty() {
            return true;
        }
        let mut needle_it = needle.chars().flat_map(char::to_lowercase).peekable();
        for c in haystack.chars().flat_map(char::to_lowercase) {
            if needle_it.peek() == Some(&c) {
                needle_it.next();
            }
        }
        needle_it.peek().is_none()
    }

    pub fn select<'a>(
        keys: impl Iterator<Item = &'a str>,
        token: &str,
        cap: usize,
    ) -> HashSet<String> {
        let mut selected = BTreeSet::new();
        for key in keys.filter(|key| subsequence_match(key, token)) {
            let ranked = (
                !key.get(..token.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(token)),
                key,
            );
            if selected.len() < cap {
                selected.insert(ranked);
            } else if selected.last().is_some_and(|largest| ranked < *largest)
                && selected.insert(ranked)
            {
                selected.pop_last();
            }
        }
        selected
            .into_iter()
            .map(|(_, key)| key.to_owned())
            .collect()
    }
}

criterion_group!(
    benches,
    bench_completion_synthetic,
    bench_completion_value_set,
    bench_completion_alias_keys,
    bench_completion_candidate_filtering,
    bench_loc_completion_keys,
    bench_completion_cursor_context
);
criterion_main!(benches);
