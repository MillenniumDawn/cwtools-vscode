//! Go to Definition for the names that script sets while it runs: variables,
//! `@` constants, flags, event targets and the members of other value sets.

use cwtools_info::dynamic_values::member_name;
use cwtools_info::{PositionElement, VariableDef};
use cwtools_parser::ast::{Child, ParsedFile, SourceRange, Value};
use cwtools_parser::unquote;
use cwtools_rules::rules_types::{LinkInput, RuleSet};
use cwtools_string_table::string_table::StringTable;
use tower_lsp::lsp_types::*;

use crate::lines::DocLines;
use crate::{Backend, RuleCursorInfo};

use super::helpers::{TokenCase, code_token_cols_in_line};
use super::locations_at;

mod rename;
mod uses;

/// The word under the cursor and the names it can be part of.
#[derive(Debug, PartialEq)]
pub(super) struct NameAtCursor {
    /// `GER` or `x` in `GER.x`.
    pub(super) word: String,
    /// Whether it is inside the `[...]` of a localisation command.
    pub(super) in_command: bool,
    /// Each name with the value set it would be in: `variable`, `country_flag`
    /// and so on. Constants count as variables and keep their `@`.
    names: Vec<(String, String)>,
}

/// What can stand in front of a name.
struct Links<'a> {
    /// The prefixes in the rules, such as `var:`.
    inputs: &'a [LinkInput],
    /// Knows the script constants.
    index: &'a cwtools_info::TypeIndex,
}

impl Links<'_> {
    /// The value sets that a name after `prefix` is in, or None for an unknown prefix.
    fn sets(&self, prefix: &str) -> Option<Vec<&str>> {
        let is_named = |link: &&LinkInput| link.prefix.as_deref() == Some(prefix);
        let mut links = self.inputs.iter().filter(is_named).peekable();
        if links.peek().is_none() {
            // The rules of Stellaris and EU4 do not describe it.
            let is_target = prefix.eq_ignore_ascii_case("event_target:");
            return is_target.then(|| vec!["event_target", "global_event_target"]);
        }
        let sources = links.flat_map(|link| &link.data_source);
        let sets = sources.filter_map(|source| source.strip_prefix("value[")?.strip_suffix(']'));
        Some(sets.collect())
    }
}

impl Backend {
    /// What script could set under the cursor. `info` is what the rules say there.
    pub(super) async fn set_name_at_cursor(
        &self,
        uri: &str,
        pos: Position,
        info: Option<&RuleCursorInfo>,
    ) -> Option<NameAtCursor> {
        let text = self.file_text_for(uri).await?;
        let line = text.lines().nth(pos.line as usize)?;
        let at = crate::paths::position_byte_index(line, pos.character, &self.position_encoding());
        let ruleset = self.state.rules.read().ruleset.clone()?;
        let index = std::sync::Arc::clone(&self.state.info_service.read().type_index);
        let links = Links {
            inputs: &ruleset.link_inputs,
            index: &index,
        };
        name_at(line, at, &links, info)
    }

    /// Where script sets the name under the cursor.
    pub(super) async fn set_name_locations(
        &self,
        name: &NameAtCursor,
        uri: &str,
        pos: Position,
        fallback: &Url,
    ) -> Vec<Location> {
        for (set, name) in &name.names {
            let locations = if matches!(set.as_str(), "variable" | "array") {
                tokio::task::block_in_place(|| self.variable_locations(name, uri, pos, fallback))
            } else {
                self.value_set_locations(set, name, fallback).await
            };
            if !locations.is_empty() {
                return locations;
            }
        }
        Vec::new()
    }

    fn variable_locations(
        &self,
        name: &str,
        uri: &str,
        pos: Position,
        fallback: &Url,
    ) -> Vec<Location> {
        let text = self.state.documents.lock().text_of(uri);
        let at = text.map_or((pos.line + 1, 0), |text| {
            crate::paths::lsp_pos_to_source_in_text(&text, pos, &self.position_encoding())
        });
        let ast = if crate::paths::is_loc_file(uri) {
            None
        } else {
            self.ast_for(uri)
        };
        let blocks = ast.map_or_else(Vec::new, |ast| blocks_around(&ast, at));
        let provided = (self.state.rules.read().ruleset.as_ref())
            .is_some_and(|rules| rules.is_builtin_variable_base(name));
        let found: Vec<_> = {
            let info = self.state.info_service.read();
            let mut definitions = info.variable_definitions(name);
            if provided {
                // The game sets `v` in a loop, not a script that this one runs in.
                definitions.retain(|d| !d.write.local || &*d.uri == uri);
            }
            closest_definitions(&definitions, uri, at, &blocks)
                .into_iter()
                .map(|definition| (definition.uri.to_string(), definition.location))
                .collect()
        };
        locations_at(self, found, name, fallback)
    }

    /// The index knows the files that add `name` to `set`, not where.
    async fn value_set_locations(&self, set: &str, name: &str, fallback: &Url) -> Vec<Location> {
        let files: Vec<String> = {
            let info = self.state.info_service.read();
            info.type_index
                .value_set_values
                .files_with(set, name)
                .into_iter()
                .filter(|file| !file.starts_with('<'))
                .map(str::to_string)
                .collect()
        };
        let Some(ruleset) = self.state.rules.read().ruleset.clone() else {
            return Vec::new();
        };
        let mut locations = Vec::new();
        for file in files {
            let Some(text) = self.file_text_for(&file).await else {
                continue;
            };
            tokio::task::block_in_place(|| {
                let table = self.state.string_table.with_overlay();
                let lines = DocLines::new(&text, self.position_encoding());
                for (line, col) in places_that_add(&text, &ruleset, &table, set, name) {
                    locations.push(self.source_location_with_lines(
                        &file,
                        line,
                        col,
                        name,
                        fallback,
                        Some(&lines),
                    ));
                }
            });
        }
        locations
    }
}

/// The word around byte `at` of `line`. What it can name follows from the text
/// next to it, as in `ROOT.x`, `var:x`, `event_target:x`, `[?x]`, `[x.GetName]`
/// and `@x`, or from the rules for a key or value of its own.
fn name_at(
    line: &str,
    at: usize,
    links: &Links,
    info: Option<&RuleCursorInfo>,
) -> Option<NameAtCursor> {
    let in_word = |c: char| c.is_alphanumeric() || c == '_';
    let in_token = |c: char| in_word(c) || matches!(c, '.' | ':' | '@' | '^');
    let at = at + usize::from(line[at..].starts_with('@'));
    let start = line[..at].trim_end_matches(in_word).len();
    let end = line.len() - line[at..].trim_start_matches(in_word).len();
    if line[..start].ends_with(']') || line[end..].starts_with('[') {
        // One half of `my_[TYPE]_flag`.
        return None;
    }
    let word = &line[start..end];
    // The index in `x^2` and the `global` in `global.x` belong to the name next to them.
    if word.bytes().all(|byte| byte.is_ascii_digit()) {
        return match line[..start].strip_suffix('^') {
            Some(array) => name_at(line, array.len(), links, info),
            None => quoted_name_at(line, at, info?),
        };
    }
    if word.eq_ignore_ascii_case("global") && line[end..].starts_with('.') {
        return name_at(line, end + 1, links, info);
    }
    let token_start = line[..start].trim_end_matches(in_token).len();
    let after = line[end..].trim_start_matches(|c| in_token(c) || matches!(c, '?' | '-'));
    let before = &line[token_start..start];
    let command = line[..token_start]
        .rfind(['[', ']'])
        .map(|open| &line[open..token_start])
        .filter(|command| command.starts_with('['));

    // A meta effect fills in the `[NAME]`s of `x^[SLOT]` and `[TAG].x`.
    let in_filled = |c: char| in_token(c) || matches!(c, '[' | ']');
    let from = line[..token_start].trim_end_matches(in_filled).len();
    let to = line.len() - after.trim_start_matches(in_filled).len();
    let token = &line[from..to];
    let alone = command.is_none()
        && info.is_some_and(|info| match &info.element {
            PositionElement::Leaf { key, value } => key == token || unquote(value) == token,
            PositionElement::LeafValue { value } => unquote(value) == token,
        });
    if !alone && command.is_none() {
        return quoted_name_at(line, at, info?);
    }

    // `x^2` is one entry of the array `x`.
    let entry = line[end..].strip_prefix('^').map_or(0, |entry| {
        entry.len() - entry.trim_start_matches(|c: char| c.is_ascii_digit()).len()
    });
    let variable = &line[start..if entry > 0 { end + 1 + entry } else { end }];

    // The dots of an ID, the key of a text or a script constant lead to no variable.
    let takes_chains = command.is_some()
        || info.is_some_and(|info| {
            matches!(&info.element, PositionElement::Leaf { key, .. } if key == token)
                || (info.value_sets.iter()).any(|set| matches!(set.as_str(), "variable" | "array"))
        });
    let head = before.split(['.', ':']).next().unwrap_or(before);
    let is_constant =
        head.eq_ignore_ascii_case("constant") || links.index.contains("script_constant", head);

    let mut names: Vec<(String, String)> = Vec::new();
    let mut add = |set: &str, name: &str| {
        // Only the game knows what `seen.1[TYPE]` becomes.
        if !name.contains('[') {
            names.push((set.to_string(), name.to_string()));
        }
    };
    match before.chars().next_back() {
        // How long ago script set a flag: `[?my_flag:days]` or `[?ROOT.my_flag:days_left]`.
        None | Some('.') if command == Some("[?") && line[end..].starts_with(":days") => {
            add("country_flag", word);
            add("state_flag", word);
        }
        Some('.' | ':') if is_constant => {}
        Some('.') if !takes_chains => {}
        Some('.' | '^') => add("variable", variable),
        Some('@') if before == "@" => add("variable", &line[token_start..end]),
        Some(':') => {
            let prefix = before.rsplit(['.', '^', '@']).next().unwrap_or(before);
            if let Some(sets) = links.sets(prefix) {
                sets.iter().for_each(|set| add(set, variable));
            } else if takes_chains && links.sets("var:").is_some() {
                // `my_country:x`, where the variable `my_country` holds a scope.
                add("variable", variable);
            }
        }
        None if command == Some("[?") => add("variable", variable),
        // `[my_target.GetName]` needs no `event_target:`.
        None if command == Some("[") => {
            let sets = links.sets("event_target:").unwrap_or_default();
            sets.iter().for_each(|set| add(set, word));
        }
        _ => {}
    }
    if alone && let Some(info) = info {
        for set in &info.value_sets {
            match set.as_str() {
                "variable" | "array" if before.is_empty() => add(set, variable),
                "variable" | "array" => {}
                _ => {
                    // A flag keeps its dots: `my_event.1_seen@ROOT`.
                    let name = token.split('@').next().unwrap_or(token);
                    add(set, member_name(set, token));
                    // Else `my_flag@ROOT` or `my_flag` may be the flag that is meant.
                    add(set, &format!("{name}@"));
                    add(set, name);
                }
            }
        }
    }
    Some(NameAtCursor {
        word: word.to_string(),
        in_command: command.is_some(),
        names,
    })
}

/// The name in quotes around byte `at` of `line`, which can hold spaces and
/// other characters: `has_template = "1st Division (Mot.)"`.
fn quoted_name_at(line: &str, at: usize, info: &RuleCursorInfo) -> Option<NameAtCursor> {
    let word = info.quoted_value(line, at)?;
    let sets = info.value_sets.iter();
    Some(NameAtCursor {
        word: word.to_string(),
        in_command: false,
        names: sets
            .map(|set| (set.clone(), member_name(set, word).to_string()))
            .collect(),
    })
}

/// The clauses around a position, innermost first.
fn blocks_around(ast: &ParsedFile, at: (u32, u16)) -> Vec<SourceRange> {
    let mut blocks = Vec::new();
    let mut children = &ast.root_children;
    while let Some((range, inner)) = children.iter().find_map(|child| {
        let (range, value) = match child {
            Child::Leaf(idx) => {
                let leaf = &ast.arena.leaves[*idx as usize];
                (leaf.pos, &leaf.value)
            }
            Child::LeafValue(idx) => {
                let leaf = &ast.arena.leaf_values[*idx as usize];
                (leaf.pos, &leaf.value)
            }
            _ => return None,
        };
        match value {
            Value::Clause(inner) if holds(&range, at) => Some((range, inner)),
            _ => None,
        }
    }) {
        blocks.push(range);
        children = inner;
    }
    blocks.reverse();
    blocks
}

fn holds(range: &SourceRange, at: (u32, u16)) -> bool {
    (range.start.line, range.start.col) <= at && at <= (range.end.line, range.end.col)
}

/// The definitions that a reader at `at` in `uri` would look for: what sets the
/// value there, else what changes it. A local value ends with the block around
/// it, so the innermost one of `blocks` that sets it decides. A local value from
/// elsewhere comes last, for scripted effects that read what their callers set.
fn closest_definitions<'a>(
    definitions: &[&'a VariableDef],
    uri: &str,
    at: (u32, u16),
    blocks: &[SourceRange],
) -> Vec<&'a VariableDef> {
    let pick = |wanted: &dyn Fn(&VariableDef) -> bool| {
        let found: Vec<_> = definitions.iter().copied().filter(|d| wanted(d)).collect();
        (!found.is_empty()).then_some(found)
    };
    let sets = |d: &VariableDef| !d.write.changes;
    let here = |d: &VariableDef| &*d.uri == uri;
    let reaches = |d: &VariableDef, block: &SourceRange| {
        let place = (d.location.line, d.location.col);
        d.write.local && here(d) && place <= at && holds(block, place)
    };
    blocks
        .iter()
        .find_map(|block| pick(&|d| sets(d) && reaches(d, block)))
        .or_else(|| pick(&|d| sets(d) && (!d.write.local || here(d))))
        .or_else(|| pick(&|d| !d.write.local))
        .or_else(|| pick(&sets))
        .or_else(|| pick(&|_| true))
        .unwrap_or_default()
}

/// The 0-based line and char column of each place in `text` that adds `name` to `set`.
fn places_that_add(
    text: &str,
    ruleset: &RuleSet,
    table: &StringTable,
    set: &str,
    name: &str,
) -> Vec<(u32, u32)> {
    let file = cwtools_parser::parser::parse_string(text, table);
    let lines: Vec<&str> = text.lines().collect();
    // `my_flag@` goes on in the text.
    let word = name.split('@').next().unwrap_or(name);
    cwtools_info::dynamic_values::value_set_sites(&file, ruleset, table, set, name)
        .into_iter()
        .filter_map(|site| {
            (site.start.line..=site.end.line).find_map(|line| {
                let text = lines.get(line as usize - 1)?;
                code_token_cols_in_line(text, word, TokenCase::AsciiInsensitive)
                    .into_iter()
                    .find(|col| line > site.start.line || *col >= u32::from(site.start.col))
                    .map(|col| (line - 1, col))
            })
        })
        .collect()
}
