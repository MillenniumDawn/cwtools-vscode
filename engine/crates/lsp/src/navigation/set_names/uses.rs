//! The places of a name that script sets, for Find All References and Rename. A place is a
//! use when Go to Definition there would look for the same name, so they all read a word the
//! same way.

use std::sync::Arc;

use cwtools_info::{InfoService, PositionElement, ReferenceHint, TypeIndex};
use cwtools_parser::unquote;
use cwtools_rules::rules_types::{NewField, NewRule, RuleSet, RuleType};
use cwtools_validation::position::{FilePositionResolver, RuleContext, rules_at_pos_with_resolver};
use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;

use super::{Links, NameAtCursor, name_at};
use crate::cursor::value_sets_at;
use crate::lines::DocLines;
use crate::navigation::goto::is_localization_key_field;
use crate::navigation::references::has_ascii_case_insensitive_substring;
use crate::paths::{is_loc_file, logical_path_from_uri, parse_uri};
use crate::state::DocumentState;
use crate::{Backend, RuleCursorInfo};

/// The value sets that a place can't tell apart: an array is a variable too, and
/// `event_target:x` finds local and global targets.
const ALIKE: [[&str; 2]; 2] = [
    ["variable", "array"],
    ["event_target", "global_event_target"],
];

/// A name to look for.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::navigation) struct SetName {
    /// Without scope, array index and `@`, as every use has it.
    pub(super) name: String,
    /// The value sets it can be in.
    pub(super) sets: Vec<String>,
}

/// What a word that looks like a [`SetName`] is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PlaceKind {
    Use,
    /// A use that the game completes, such as `my_flag_@ROOT` with a country tag.
    Completed,
    /// `my_flag_@ROOT` when the name is `my_flag_GER`.
    Stem,
    /// The text that the game shows for the name: its key, or a place that uses the key.
    Text,
    /// The name of something else, such as an idea.
    Other,
    /// No rule says what it is.
    Unknown,
}

impl PlaceKind {
    pub(super) fn is_the_name(self) -> bool {
        matches!(self, Self::Use | Self::Completed | Self::Text)
    }
}

/// What a name has in common with all of its uses: `my_array` of `my_array^2`, and
/// `my_flag` of `my_flag@GER`.
fn stem(name: &str) -> &str {
    name.split(['^', '@']).next().unwrap_or(name)
}

pub(super) fn in_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl SetName {
    fn new(set: &str, name: &str) -> Self {
        let sets = match ALIKE.iter().find(|sets| sets.contains(&set)) {
            Some(sets) => sets.map(str::to_string).to_vec(),
            None => vec![set.to_string()],
        };
        let name = stem(name).to_string();
        Self { name, sets }
    }

    /// The first name at the cursor that script sets. A flag that nothing sets has uses too,
    /// but any other word could be a variable, and in `[...]` an event target.
    fn pick(at_cursor: &NameAtCursor, info: &InfoService) -> Option<Self> {
        let mut names: Vec<Self> = (at_cursor.names.iter())
            .map(|(set, name)| Self::new(set, name))
            .filter(|name| !name.name.is_empty())
            .collect();
        let is_read = |name: &Self| !at_cursor.in_command && !name.is_variable();
        let found = (names.iter().position(|name| name.is_set(info)))
            .or_else(|| names.iter().position(is_read))?;
        Some(names.swap_remove(found))
    }

    pub(super) fn is_variable(&self) -> bool {
        self.sets.iter().any(|set| set == "variable")
    }

    /// Whether the workspace or the base game sets it.
    pub(super) fn is_set(&self, info: &InfoService) -> bool {
        if self.is_variable() {
            return !info.variable_definitions(&self.name).is_empty();
        }
        let index = &info.type_index.value_set_values;
        (self.sets.iter()).any(|set| !index.files_with(set, &self.name).is_empty())
    }

    /// Whether only script knows names of this kind. A cosmetic tag, for example, has texts
    /// and pictures as well.
    fn is_only_for_script(&self) -> bool {
        (self.sets.iter()).any(|set| {
            matches!(set.as_str(), "variable" | "event_target") || set.ends_with("_flag")
        })
    }

    fn is_one_of(&self, names: &[(String, String)]) -> bool {
        (names.iter()).any(|(set, name)| {
            self.sets.contains(set) && stem(name).eq_ignore_ascii_case(&self.name)
        })
    }

    /// The bytes of `line` where the name is a word of its own, outside of a comment.
    pub(super) fn words<'a>(&'a self, line: &'a str) -> impl Iterator<Item = usize> + 'a {
        let mut quoted = false;
        let code = line.bytes().position(|byte| {
            quoted ^= byte == b'"';
            byte == b'#' && !quoted
        });
        let len = self.name.len();
        (0..code.unwrap_or(line.len()).saturating_sub(len - 1)).filter(move |&at| {
            (line.get(at..at + len)).is_some_and(|text| text.eq_ignore_ascii_case(&self.name))
                && !line[..at].ends_with(in_word)
                && !line[at + len..].starts_with(in_word)
        })
    }
}

/// Whether the rules take any text for the value of a key that they spell out, such as
/// `break = scalar`. The text can be the name of a variable, or anything else.
fn takes_any_text(context: &RuleContext) -> bool {
    let is_any_text = |(rule, _): &NewRule| {
        matches!(
            rule,
            RuleType::LeafRule {
                left: NewField::SpecificField(_),
                right: NewField::ScalarField,
            }
        )
    };
    context.leaf.as_ref().is_some_and(|leaf| leaf.in_value)
        && context.value_rules.iter().all(is_any_text)
}

/// Whether the rules say what a name there is. A `name` or an `id` is always one of its own.
fn say_what_it_is(context: &RuleContext) -> bool {
    let names_itself = |key: &str| {
        ["name", "id"]
            .iter()
            .any(|own| key.eq_ignore_ascii_case(own))
    };
    !context.value_rules.is_empty()
        && (!takes_any_text(context)
            || (context.leaf.as_ref()).is_some_and(|leaf| names_itself(&leaf.key)))
}

impl RuleCursorInfo {
    /// The part of it that [`name_at`] reads.
    fn of_name(element: PositionElement, context: Option<&RuleContext>) -> Self {
        let value_sets = context
            .filter(|context| !takes_any_text(context))
            .map(|context| {
                let in_value = context.leaf.as_ref().is_some_and(|leaf| leaf.in_value);
                value_sets_at(&context.value_rules, in_value)
            });
        Self {
            element,
            hint: ReferenceHint::Unknown,
            value_sets: value_sets.unwrap_or_default(),
            category: None,
            description: None,
            required_scopes: Vec::new(),
            current_scope: None,
            root_scope: None,
            prev_scope: None,
            from_scopes: Vec::new(),
            resolved_scope: None,
        }
    }
}

/// Finds a name in one file after the other.
pub(super) struct Finder {
    name: SetName,
    /// Whether the localisation has a text with the name as its key.
    has_text: bool,
    /// Whether something else that script defines, such as a focus, has the name too.
    is_shared: bool,
    ruleset: Arc<RuleSet>,
    state: Arc<DocumentState>,
    encoding: PositionEncodingKind,
}

impl Finder {
    pub(super) fn new(backend: &Backend, name: SetName) -> Option<Self> {
        let ruleset = backend.state.rules.read().ruleset.clone()?;
        let index = Arc::clone(&backend.state.info_service.read().type_index);
        Some(Self {
            has_text: backend.is_known_loc_key(&name.name.to_lowercase()),
            is_shared: index.is_any_instance(&name.name),
            name,
            ruleset,
            state: Arc::clone(&backend.state),
            encoding: backend.position_encoding(),
        })
    }

    /// What each word that looks like the name is, except for words in the middle of a text.
    pub(super) fn places(&self, uri: &str, text: &str) -> Vec<(Range, PlaceKind)> {
        if !has_ascii_case_insensitive_substring(text, &self.name.name) {
            return Vec::new();
        }
        let in_texts = is_loc_file(uri);
        let index = Arc::clone(&self.state.info_service.read().type_index);
        let lines = DocLines::new(text, self.encoding.clone());
        let mut words: Vec<(u32, &str, usize)> = Vec::new();
        for (line0, line) in lines.iter() {
            words.extend(self.name.words(line).map(|at| (line0, line, at)));
        }
        let col = |line: &str, at: usize| line[..at].chars().count() as u32;
        let range = |line0, col| lines.token_range(line0, col, &self.name.name);
        if words.is_empty() || in_texts {
            let place = |(line0, line, at)| {
                let kind = if self.has_text && self.is_text_key(line, at) {
                    PlaceKind::Text
                } else {
                    self.kind_at(line, at, &index, None, true)?
                };
                Some((range(line0, col(line, at)), kind))
            };
            return words.into_iter().filter_map(place).collect();
        }

        let table = self.state.string_table.with_overlay();
        let file = cwtools_parser::parser::parse_string(text, &table);
        let (prefix, game) = {
            let config = self.state.config.read();
            (config.workspace_prefix.clone(), config.game())
        };
        let (modifier_keys, registry) = {
            let rules = self.state.rules.read();
            (rules.modifier_keys.clone(), rules.scope_registry.clone())
        };
        let prepared = crate::validate::make_prepared(
            &self.ruleset,
            &table,
            game,
            &index,
            &modifier_keys,
            None,
            None,
            None,
            registry.as_ref(),
            false,
            false,
        );
        let resolver = FilePositionResolver::new(&logical_path_from_uri(uri, &prefix), &prepared);
        // The rules say nothing about a key that defines something else with the name, or about
        // the fields of script constants.
        let definitions: Vec<(u32, u16)> = (index.instance_locations(&self.name.name).iter())
            .filter(|(file, _)| **file == *uri)
            .map(|(_, at)| (at.line, at.col))
            .collect();
        let has_constants =
            (index.instances("script_constant").iter()).any(|(file, _)| **file == *uri);
        words
            .into_iter()
            .filter_map(|(line0, line, at)| {
                let col = col(line, at);
                let place = (line0 + 1, col.min(u32::from(u16::MAX)) as u16);
                if has_constants || definitions.contains(&place) {
                    return Some((range(line0, col), PlaceKind::Other));
                }
                let context = rules_at_pos_with_resolver(
                    &file, &resolver, &prepared, place.0, place.1, false,
                );
                let kind = if self.has_text
                    && !self.is_shared
                    && context
                        .as_ref()
                        .is_some_and(|context| self.is_text_of(context))
                {
                    PlaceKind::Text
                } else {
                    let info = cwtools_info::element_at_position(&file, place.0, place.1, &table)
                        .map(|element| RuleCursorInfo::of_name(element, context.as_ref()));
                    let is_known = context.as_ref().is_some_and(say_what_it_is);
                    self.kind_at(line, at, &index, info.as_ref(), is_known)?
                };
                Some((range(line0, col), kind))
            })
            .collect()
    }

    /// Whether the name at `at` of a line of localisation is a key: `my_flag: "Text"`, or
    /// `$my_flag$` inside another text.
    fn is_text_key(&self, line: &str, at: usize) -> bool {
        let (before, after) = (&line[..at], &line[at + self.name.name.len()..]);
        before.trim_start().is_empty() && after.starts_with(':')
            || before.ends_with('$') && after.starts_with(['$', '|'])
    }

    /// Whether script shows the text with the name as its key: `tooltip = my_flag`.
    fn is_text_of(&self, context: &RuleContext) -> bool {
        let takes_a_text = |(rule, _): &NewRule| match rule {
            RuleType::LeafRule { right, .. } | RuleType::LeafValueRule { right } => {
                matches!(right, NewField::LocalisationField { .. })
            }
            _ => false,
        };
        context.leaf.as_ref().is_some_and(|leaf| {
            leaf.in_value
                && unquote(&leaf.value).eq_ignore_ascii_case(&self.name.name)
                && (is_localization_key_field(&leaf.key)
                    || context.value_rules.iter().any(takes_a_text))
        })
    }

    /// `info` is what the rules say about the word. It `is_known` when they say what it is.
    fn kind_at(
        &self,
        line: &str,
        at: usize,
        index: &TypeIndex,
        info: Option<&RuleCursorInfo>,
        is_known: bool,
    ) -> Option<PlaceKind> {
        let after = &line[at + self.name.name.len()..];
        let links = Links {
            inputs: &self.ruleset.link_inputs,
            index,
        };
        let found = name_at(line, at, &links, info)?;
        if self.name.is_one_of(&found.names) {
            return Some(if after.starts_with('@') {
                PlaceKind::Completed
            } else {
                PlaceKind::Use
            });
        }
        if found.word.contains(' ') {
            // One word of a text or of a longer name.
            return None;
        }
        Some(if is_known || found.in_command {
            PlaceKind::Other
        } else {
            PlaceKind::Unknown
        })
    }
}

impl Backend {
    /// The name under the cursor if script sets it, and whether that goes before what else
    /// the rules or the localisation know by this word.
    pub(in crate::navigation) async fn set_name_target(
        &self,
        uri: &str,
        pos: Position,
        logical_path: &str,
    ) -> Option<(SetName, bool)> {
        let (info, on_key) = tokio::task::block_in_place(|| {
            if is_loc_file(uri) {
                return (None, true);
            }
            let info = self.rule_info_at_cursor(uri, pos, logical_path);
            (info, self.cursor_on_key(uri, pos).unwrap_or(false))
        });
        let at_cursor = self.set_name_at_cursor(uri, pos, info.as_ref()).await?;
        let name = SetName::pick(&at_cursor, &self.state.info_service.read())?;
        let elsewhere = info.is_some_and(|info| {
            matches!(
                info.hint,
                ReferenceHint::TypeRef { .. }
                    | ReferenceHint::LocRef { .. }
                    | ReferenceHint::EnumRef { .. }
                    | ReferenceHint::FileRef { .. }
            )
        });
        let first = name.is_only_for_script() && (on_key || !elsewhere);
        Some((name, first))
    }

    /// Every place in the workspace that sets, reads or shows `name`, in the scripts and in
    /// the localisation of the languages that are loaded. None of them is its declaration.
    pub(in crate::navigation) async fn set_name_uses(
        &self,
        name: SetName,
        fallback: &Url,
    ) -> Result<Vec<Location>> {
        let keys: Arc<[String]> = Arc::from([name.name.clone()]);
        let Some(finder) = Finder::new(self, name) else {
            return Ok(Vec::new());
        };
        let fallback = fallback.clone();
        let scan = Arc::new(move |uri: &str, text: &str| {
            let places = finder.places(uri, text).into_iter();
            let uri = parse_uri(uri, &fallback);
            places
                .filter(|(_, kind)| kind.is_the_name())
                .map(|(range, _)| Location::new(uri.clone(), range))
                .collect()
        });
        let texts = {
            let files = self.state.loc_locations.read();
            files.workspace_files().map(ToString::to_string).collect()
        };
        let in_script = Arc::clone(&scan);
        let (mut found, _) = self
            .scan_workspace_filtered(self.script_uris(), Some(keys), move |uri, text| {
                in_script(uri, text)
            })
            .await?;
        found.extend(
            self.scan_workspace_texts(texts, move |uri, text| scan(uri, text))
                .await?,
        );
        found.sort_by(|a, b| (a.uri.as_str(), a.range.start).cmp(&(b.uri.as_str(), b.range.start)));
        Ok(found)
    }
}
