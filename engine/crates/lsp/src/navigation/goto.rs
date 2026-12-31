use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;

use cwtools_parser::unquote;

use cwtools_info::{PositionElement, ReferenceHint};

use crate::cursor::scope_link_key_hint;
use crate::lines::DocLines;
use crate::paths::{logical_path_from_uri, parse_uri};
use crate::{Backend, RuleCursorInfo};

use super::rename::definition_span;
use super::{cwt_ref_at, dedup_locations, locations_at, member_pos_in_block, resolve_file_ref};

impl Backend {
    pub(crate) fn type_ref_at_cursor(
        &self,
        uri: &str,
        pos: tower_lsp::lsp_types::Position,
        logical_path: &str,
    ) -> Option<(String, String)> {
        match self.rule_info_at_cursor(uri, pos, logical_path) {
            Some(RuleCursorInfo {
                hint: ReferenceHint::TypeRef { type_name, value },
                ..
            }) => Some((
                cwtools_info::base_type_name(&type_name).to_string(),
                unquote(&value).to_string(),
            )),
            _ => self.defined_name_at_cursor(uri, pos),
        }
    }

    /// The instance whose definition gives its name under the cursor: as the key, as
    /// `my_effect = { ... }` in `common/scripted_effects` does, or in a field, as
    /// `id = my.1` of an event does. Its rule names the type or takes any word, not a
    /// reference, so the rules give no type hint there.
    fn defined_name_at_cursor(
        &self,
        uri: &str,
        pos: tower_lsp::lsp_types::Position,
    ) -> Option<(String, String)> {
        let (ast, line, col) = self.ast_at_cursor(uri, pos)?;
        let (leaf, parent) = cwtools_info::leaf_at_position(&ast, line, col)?;
        let value = leaf.value_pos;
        let on_key = (line, col) < (value.start.line, value.start.col);
        let node = if on_key { leaf } else { parent? };
        let ruleset = self.state.rules.read().ruleset.clone()?;
        let info = self.state.info_service.read();
        info.type_index
            .instances_in_file(uri)
            .into_iter()
            .filter(|(_, instance)| {
                (instance.location.line, instance.location.col)
                    == (node.pos.start.line, node.pos.start.col)
            })
            .find_map(|(type_name, instance)| {
                let td = &ruleset.types[*ruleset.type_by_name().get(type_name)?];
                let name =
                    definition_span(&ast, Some(node), &self.state.string_table, td, instance)?;
                let is_here = if on_key {
                    td.name_field.is_none()
                } else {
                    name.end == value.end
                };
                is_here.then(|| (type_name.to_string(), instance.name.clone()))
            })
    }

    async fn loc_ref_goto(
        &self,
        uri: &str,
        pos: Position,
        fallback: &Url,
    ) -> Option<GotoDefinitionResponse> {
        let (key, _, _) = self.loc_ref_at_cursor_doc(uri, pos)?;
        let locations = self.loc_key_locations(&key.to_lowercase(), fallback).await;
        (!locations.is_empty()).then_some(GotoDefinitionResponse::Array(locations))
    }

    async fn loc_key_locations(&self, key: &str, fallback: &Url) -> Vec<Location> {
        let target = {
            let map = self.state.loc_locations.read();
            map.get(key)
                .map(|(uri, line)| (std::sync::Arc::clone(uri), line))
        };
        let Some((file_uri, line)) = target else {
            return Vec::new();
        };
        let text = self.file_text_for(file_uri.as_ref()).await;
        tokio::task::block_in_place(|| {
            let lines = text
                .as_deref()
                .map(|text| DocLines::new(text, self.position_encoding()));
            vec![self.source_location_with_lines(
                file_uri.as_ref(),
                line,
                0,
                key,
                fallback,
                lines.as_ref(),
            )]
        })
    }

    pub(crate) async fn goto_definition_impl(
        &self,
        params: GotoDefinitionParams,
    ) -> Result<Option<GotoDefinitionResponse>> {
        let pos = params.text_document_position_params.position;
        let uri = params
            .text_document_position_params
            .text_document
            .uri
            .to_string();

        let ws_prefix = self.state.config.read().workspace_prefix.clone();
        let logical_path = logical_path_from_uri(&uri, &ws_prefix);
        let fallback = &params.text_document_position_params.text_document.uri;

        if crate::paths::is_loc_file(&uri) {
            if let Some(response) = self.loc_ref_goto(&uri, pos, fallback).await {
                return Ok(Some(response));
            }
            let named = self.named_locations(&uri, pos, None, fallback).await;
            return Ok(goto_response(named));
        }

        if let Some(name) = tokio::task::block_in_place(|| self.meta_name_at(&uri, pos)) {
            let location = |(range, _): &_| Location::new(fallback.clone(), *range);
            return Ok(goto_response(name.fields.iter().map(location).collect()));
        }

        if crate::paths::is_cwt_file(&uri) {
            return Ok(self.cwt_goto(&uri, pos, fallback).await);
        }

        let elements = tokio::task::block_in_place(|| {
            self.gui_element_locations(&uri, pos, &logical_path, fallback)
        });
        if let Some(elements) = elements {
            return Ok(goto_response(elements));
        }

        let (info, on_key) = tokio::task::block_in_place(|| {
            #[cfg(test)]
            self.hold(crate::state::HoldPoint::GotoWalk);
            (
                self.rule_info_at_cursor(&uri, pos, &logical_path),
                self.cursor_on_key(&uri, pos).unwrap_or(false),
            )
        });
        // The hint on a key is about its value, so there the name itself goes first:
        // `my_var` in `set_variable = { my_var = some_idea }`.
        let named = || self.named_locations(&uri, pos, info.as_ref(), fallback);
        let mut locations = if on_key { named().await } else { Vec::new() };
        if locations.is_empty()
            && let Some(info) = &info
        {
            locations = self.hint_locations(&info.hint, fallback).await;
        }
        if locations.is_empty() && !on_key {
            locations = named().await;
        }
        if !locations.is_empty() {
            return Ok(goto_response(locations));
        }

        // Fallback: try the token under the cursor first, then the other one. On the
        // value, an event reference like `id = some.1` resolves by its dotted id; on
        // the key, a definition node (e.g. `decision = { … }`) resolves (#39).
        let element = tokio::task::block_in_place(|| self.element_at_cursor(&uri, pos));
        if let Some(element) = element {
            // HOI4 scripted loc files are often untyped (#725).
            if let PositionElement::Leaf { key, value } = &element
                && is_localization_key_field(key)
                && !value.is_empty()
            {
                let locations = self
                    .loc_key_locations(&unquote(value).to_lowercase(), fallback)
                    .await;
                if !locations.is_empty() {
                    return Ok(Some(GotoDefinitionResponse::Array(locations)));
                }
            }
            // Numbers are left out: they name states, strategic regions and
            // supply areas, so `cost = 1` would open map files (#1812). A real
            // state reference resolves through the rules above. So are `yes`,
            // `no` and the scope words: a mod that defines scripted effects
            // called `yes` and `from` would otherwise open them from every
            // `= yes` and `FROM = {`.
            let candidates: Vec<String> = match &element {
                PositionElement::Leaf { key, value } if on_key => {
                    vec![key.clone(), unquote(value).to_string()]
                }
                PositionElement::Leaf { key, value } => {
                    vec![unquote(value).to_string(), key.clone()]
                }
                PositionElement::LeafValue { value } => vec![unquote(value).to_string()],
            }
            .into_iter()
            .filter(|symbol| !symbol.is_empty() && !is_plain_number(symbol) && !is_no_name(symbol))
            .collect();
            let response = tokio::task::block_in_place(|| {
                candidates.iter().find_map(|symbol| {
                    let instances: Vec<_> = {
                        let info = self.state.info_service.read();
                        info.type_index
                            .instance_locations(symbol)
                            .into_iter()
                            .map(|(uri, loc)| (uri.to_string(), loc))
                            .collect()
                    };
                    goto_response(locations_at(self, instances, symbol, fallback))
                })
            });
            return Ok(response);
        }
        Ok(None)
    }

    /// What a hint from the rules points at.
    async fn hint_locations(&self, hint: &ReferenceHint, fallback: &Url) -> Vec<Location> {
        if let Some(indexed) =
            tokio::task::block_in_place(|| self.indexed_hint_locations(hint, fallback))
        {
            return indexed;
        }
        match hint {
            ReferenceHint::LocRef { key } => {
                self.loc_key_locations(&key.to_lowercase(), fallback).await
            }
            ReferenceHint::FileRef { path } => self.file_ref_locations(path, fallback).await,
            ReferenceHint::EnumRef { enum_name, value } => {
                let value = unquote(value);
                let collected = self
                    .collected_enum_value_locations(enum_name, value, fallback)
                    .await;
                if !collected.is_empty() {
                    return collected;
                }
                let kind = cwtools_rules::rules_types::CwtDefKind::Enum;
                self.cwt_def_location(kind, enum_name, Some(value), fallback)
                    .await
                    .into_iter()
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    /// Where a name is defined that the rules give no type: one that script
    /// sets, a scripted localisation in `[...]`, or a scope such as `GER`.
    async fn named_locations(
        &self,
        uri: &str,
        pos: Position,
        info: Option<&RuleCursorInfo>,
        fallback: &Url,
    ) -> Vec<Location> {
        let Some(name) = self.set_name_at_cursor(uri, pos, info).await else {
            return Vec::new();
        };
        let locations = self.set_name_locations(&name, uri, pos, fallback).await;
        if !locations.is_empty() {
            return locations;
        }
        let (texts, scope) = {
            let ruleset = self.state.rules.read().ruleset.clone();
            let index = &self.state.info_service.read().type_index;
            let texts: Vec<_> = if name.in_command {
                index
                    .instance_locations(&name.word)
                    .into_iter()
                    .filter(|(uri, _)| crate::paths::is_scripted_loc_file(uri))
                    .map(|(uri, location)| (uri.to_string(), location))
                    .collect()
            } else {
                Vec::new()
            };
            let scope = ruleset
                .as_deref()
                .and_then(|ruleset| scope_link_key_hint(ruleset, index, &name.word));
            (texts, scope)
        };
        if !texts.is_empty() {
            return locations_at(self, texts, &name.word, fallback);
        }
        match scope {
            Some(scope) => self.hint_locations(&scope, fallback).await,
            None => Vec::new(),
        }
    }

    /// Definitions of a type reference, which the index answers without an
    /// await. `None` for the other hints. Call inside `block_in_place`.
    fn indexed_hint_locations(
        &self,
        hint: &ReferenceHint,
        fallback: &Url,
    ) -> Option<Vec<Location>> {
        match hint {
            ReferenceHint::TypeRef { type_name, value } => {
                let value = unquote(value);
                let (defs, copied_from) = {
                    let svc = self.state.info_service.read();
                    let named = svc.type_index.instances_named(type_name, value);
                    let is_exact = named.iter().any(|(_, inst)| inst.name == value);
                    let defs: Vec<_> = named
                        .into_iter()
                        .filter(|(_, inst)| !is_exact || inst.name == value)
                        .map(|(file_uri, inst)| (file_uri.to_string(), inst.location))
                        .collect();
                    let copied_from = if defs.is_empty() {
                        svc.type_index.copied_from(type_name, value)
                    } else {
                        Vec::new()
                    };
                    (defs, copied_from)
                };
                let mut locations = locations_at(self, defs, value, fallback);
                for origin in copied_from {
                    let place = [(origin.uri.to_string(), origin.location)];
                    locations.extend(locations_at(self, place, &origin.name, fallback));
                }
                Some(locations)
            }
            _ => None,
        }
    }

    /// Where the workspace defines a complex enum's value, such as `UKR` in
    /// `common/country_tags`: the first line of each defining file that starts
    /// with it, else its first whole-word use there.
    async fn collected_enum_value_locations(
        &self,
        enum_name: &str,
        value: &str,
        fallback: &Url,
    ) -> Vec<Location> {
        let files: Vec<String> = {
            let info = self.state.info_service.read();
            info.type_index
                .complex_enum_values
                .files_with(enum_name, value)
                .into_iter()
                .filter(|file| !file.starts_with('<'))
                .map(str::to_string)
                .collect()
        };
        let mut locations = Vec::new();
        for file in files {
            let Some(text) = self.file_text_for(&file).await else {
                continue;
            };
            let Some((line, col)) = enum_value_position(&text, value) else {
                continue;
            };
            let lines = DocLines::new(&text, self.position_encoding());
            locations.push(self.source_location_with_lines(
                &file,
                line,
                col,
                value,
                fallback,
                Some(&lines),
            ));
        }
        locations
    }

    async fn file_ref_locations(&self, path: &str, fallback: &Url) -> Vec<Location> {
        resolve_file_ref(&self.search_roots(), path)
            .await
            .map(|candidate| Location {
                uri: parse_uri(crate::paths::path_to_uri(&candidate), fallback),
                range: Range::default(),
            })
            .into_iter()
            .collect()
    }

    pub(crate) async fn cwt_ref_at_cursor(
        &self,
        uri: &str,
        pos: Position,
    ) -> Option<(cwtools_rules::rules_types::CwtDefKind, String)> {
        let text = self.file_text_for(uri).await?;
        tokio::task::block_in_place(|| {
            #[cfg(test)]
            self.hold(crate::state::HoldPoint::CwtCursorWalk);
            let encoding = self.state.config.read().position_encoding.clone();
            // One scan for the line, then the column off that line.
            // `lsp_pos_to_source_in_text` would walk the document to find the same
            // line a second time (#471).
            let line = text.lines().nth(pos.line as usize)?;
            let byte = crate::paths::position_byte_index(line, pos.character, &encoding);
            let col = line[..byte].chars().count().min(u16::MAX as usize) as u32;
            cwt_ref_at(line, col)
        })
    }

    async fn cwt_goto(
        &self,
        uri: &str,
        pos: Position,
        fallback: &Url,
    ) -> Option<GotoDefinitionResponse> {
        let (kind, name) = self.cwt_ref_at_cursor(uri, pos).await?;
        let loc = self.cwt_def_location(kind, &name, None, fallback).await?;
        Some(GotoDefinitionResponse::Array(vec![loc]))
    }

    async fn cwt_def_location(
        &self,
        kind: cwtools_rules::rules_types::CwtDefKind,
        name: &str,
        member: Option<&str>,
        fallback: &Url,
    ) -> Option<Location> {
        let def = tokio::task::block_in_place(|| {
            let rules = self.state.rules.read();
            let rs = rules.ruleset.as_ref()?;
            rs.def_positions
                .iter()
                .find(|d| d.kind == kind && d.name == name)
                .cloned()
        })?;
        let target_uri = crate::paths::path_to_uri(&def.file);
        let text = self.file_text_for(&target_uri).await;
        tokio::task::block_in_place(|| {
            let line0 = def.line.saturating_sub(1);
            let (line0, col, token) = member
                .zip(text.as_deref())
                .and_then(|(m, text)| {
                    let (line, col) = member_pos_in_block(text, line0, def.col as u32, m)?;
                    Some((line, col, m))
                })
                .unwrap_or((line0, def.col as u32, name));
            let lines = text
                .as_deref()
                .map(|text| DocLines::new(text, self.position_encoding()));
            Some(self.source_location_with_lines(
                &target_uri,
                line0,
                col,
                token,
                fallback,
                lines.as_ref(),
            ))
        })
    }

    pub(crate) fn search_roots(&self) -> Vec<std::path::PathBuf> {
        let (ws_uri, vanilla_dir) = {
            let cfg = self.state.config.read();
            (cfg.workspace_uri.clone(), cfg.vanilla_dir.clone())
        };
        let mut roots: Vec<std::path::PathBuf> = Vec::new();
        if let Some(ws) = ws_uri
            && let Ok(url) = Url::parse(&ws)
            && url.scheme() == "file"
            && let Ok(path) = url.to_file_path()
        {
            roots.push(path);
        }
        if let Some(v) = vanilla_dir {
            roots.push(v);
        }
        roots
    }
}

fn goto_response(locations: Vec<Location>) -> Option<GotoDefinitionResponse> {
    let locations = dedup_locations(locations);
    (!locations.is_empty()).then_some(GotoDefinitionResponse::Array(locations))
}

/// 0-based line and char column of `value` in `text`: a line that starts with
/// it as a key first, else its first whole-word occurrence outside a comment. `None` if absent.
fn enum_value_position(text: &str, value: &str) -> Option<(u32, u32)> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '.' || c == ':';
    let whole_word_at = |line: &str, byte: usize| {
        let before = line[..byte].chars().next_back();
        let after = line[byte + value.len()..].chars().next();
        !before.is_some_and(is_word) && !after.is_some_and(is_word)
    };
    let char_col = |line: &str, byte: usize| line[..byte].chars().count() as u32;
    for (n, line) in text.lines().enumerate() {
        let start = line.len() - line.trim_start().len();
        if line[start..].starts_with(value) && whole_word_at(line, start) {
            return Some((n as u32, char_col(line, start)));
        }
    }
    text.lines().enumerate().find_map(|(n, line)| {
        let code = line.split('#').next().unwrap_or(line);
        code.match_indices(value)
            .find(|(byte, _)| whole_word_at(line, *byte))
            .map(|(byte, _)| (n as u32, char_col(line, byte)))
    })
}

/// `50`, `-4`, `0.5`: a number as script writes one.
fn is_plain_number(token: &str) -> bool {
    let digits = token.strip_prefix(['-', '+']).unwrap_or(token);
    let mut parts = digits.splitn(2, '.');
    let whole = parts.next().unwrap_or("");
    let fraction = parts.next();
    let all_digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
    (!whole.is_empty() || fraction.is_some_and(|part| !part.is_empty()))
        && all_digits(whole)
        && fraction.is_none_or(all_digits)
}

/// Whether every script knows `word`, so it names nothing that a script defines.
pub(super) fn is_no_name(word: &str) -> bool {
    ["yes", "no", "this", "root", "prev", "from"]
        .iter()
        .any(|known| word.eq_ignore_ascii_case(known))
}

pub(super) fn is_localization_key_field(key: &str) -> bool {
    key.eq_ignore_ascii_case("localization_key") || key.eq_ignore_ascii_case("localisation_key")
}

#[cfg(test)]
mod tests {
    use cwtools_info::SourceLocation;

    use super::*;
    use crate::access::{MAX_URI_READ_BYTES, read_authorized_text, recorded_reads_under};
    use crate::paths::path_to_uri;
    use crate::testing::{open_document, workspace_backend};

    #[test]
    fn an_enum_value_is_found_as_a_key_first_and_never_in_a_comment() {
        let listed = "# GER\nall = { GER }\n";
        assert_eq!(enum_value_position(listed, "GER"), Some((1, 8)));
        let keyed = format!("{listed}GER = {{ }}\n");
        assert_eq!(enum_value_position(&keyed, "GER"), Some((2, 0)));
        assert_eq!(enum_value_position("# GER\n", "GER"), None);
    }

    fn at(line: u32, col: u16) -> SourceLocation {
        SourceLocation {
            line,
            col,
            end: (line, col),
        }
    }

    fn range(start: u32, end: u32) -> Range {
        Range::new(Position::new(0, start), Position::new(0, end))
    }

    fn fallback() -> Url {
        Url::parse("file:///unknown").expect("static URI")
    }

    #[test]
    fn plain_numbers_are_told_from_names() {
        for number in ["1", "50", "-4", "+3", "0.5", ".5", "2."] {
            assert!(super::is_plain_number(number), "{number}");
        }
        for name in [
            "",
            "-",
            ".",
            "subject_rus.35",
            "1936.1.1",
            "1-Home",
            "inf",
            "e1",
            "a1",
        ] {
            assert!(!super::is_plain_number(name), "{name}");
        }
    }

    #[test]
    fn type_ref_goto_matches_exact_case_across_files_and_follows_edits() {
        use std::sync::Arc;

        use cwtools_info::TypeInstance;
        let (backend, _workspace) = workspace_backend();
        let inst = |name: &str, line: u32| TypeInstance {
            name: name.to_string(),
            location: at(line, 0),
            primary_loc_key: None,
            required_loc_keys: Vec::new(),
        };
        let merge = |uri: &str, name: &str, line: u32| {
            let mut svc = backend.state.info_service.write();
            Arc::make_mut(&mut svc.type_index).merge(
                uri,
                std::collections::HashMap::from([("event".to_string(), vec![inst(name, line)])]),
            );
        };
        merge("file:///a.txt", "My_Event", 1);
        merge("file:///b.txt", "my_event", 2);
        merge("file:///c.txt", "My_Event", 3);
        let hint = ReferenceHint::TypeRef {
            type_name: "event".to_string(),
            value: "My_Event".to_string(),
        };
        let lines = |backend: &Backend| -> Vec<u32> {
            backend
                .indexed_hint_locations(&hint, &fallback())
                .expect("type refs resolve from the index")
                .iter()
                .map(|location| location.range.start.line)
                .collect()
        };
        assert_eq!(
            lines(&backend).len(),
            2,
            "the lowercase spelling is excluded"
        );

        let mut svc = backend.state.info_service.write();
        Arc::make_mut(&mut svc.type_index).remove_file("file:///a.txt");
        drop(svc);
        assert_eq!(lines(&backend).len(), 1);
        merge("file:///b.txt", "My_Event", 2);
        assert_eq!(lines(&backend).len(), 2);
    }

    #[test]
    fn goto_on_a_copied_equipment_name_opens_the_variant_and_the_entry_that_copies_it() {
        use std::sync::Arc;

        use cwtools_info::{DerivedNames, DuplicateArchetype, TypeInstance};
        let (backend, _workspace) = workspace_backend();
        {
            let mut svc = backend.state.info_service.write();
            let index = Arc::make_mut(&mut svc.type_index);
            let variant = TypeInstance {
                name: "tank_chassis_1".to_string(),
                location: at(5, 1),
                primary_loc_key: None,
                required_loc_keys: Vec::new(),
            };
            index.merge(
                "file:///tanks.txt",
                std::collections::HashMap::from([("equipment".to_string(), vec![variant])]),
            );
            let entry = DuplicateArchetype {
                type_name: "equipment".to_string(),
                name: "flame_tank_chassis".to_string(),
                source: "tank_chassis".to_string(),
                location: at(2, 1),
            };
            index.merge_derived(
                "file:///copies.txt",
                DerivedNames {
                    duplicates: vec![entry],
                    ..DerivedNames::default()
                },
            );
        }
        let places = |value: &str| -> Vec<(String, u32, u32)> {
            let hint = ReferenceHint::TypeRef {
                type_name: "equipment".to_string(),
                value: value.to_string(),
            };
            backend
                .indexed_hint_locations(&hint, &fallback())
                .expect("type refs resolve from the index")
                .into_iter()
                .map(|l| {
                    let width = l.range.end.character - l.range.start.character;
                    (l.uri.path().to_string(), l.range.start.line, width)
                })
                .collect()
        };
        assert_eq!(
            places("flame_tank_chassis_1"),
            [
                ("/tanks.txt".to_string(), 4, "tank_chassis_1".len() as u32),
                (
                    "/copies.txt".to_string(),
                    1,
                    "flame_tank_chassis".len() as u32
                ),
            ]
        );
        assert_eq!(places("flame_tank_chassis_2"), []);
    }

    #[test]
    fn closed_files_get_their_ranges_without_a_read() {
        let (backend, workspace) = workspace_backend();
        let write = |name: &str, text: &str| {
            let path = workspace.path().join(name);
            std::fs::write(&path, text).expect("write fixture");
            path_to_uri(&path)
        };
        let ascii = write("ascii.txt", "my_name = 1\n");
        // Accented and CJK text is one UTF-16 unit per char, so the index
        // column is already exact after it.
        let bmp = write("bmp.txt", "caf\u{e9}\u{4e16} my_name = 1\n");
        let open = path_to_uri(&workspace.path().join("open.txt"));
        open_document(&backend, &open, "\u{1f600} my_name = 1\n");
        let before = recorded_reads_under(workspace.path());

        let pairs = vec![(ascii.clone(), at(1, 0)), (bmp, at(1, 6)), (open, at(1, 2))];
        let locations = locations_at(&backend, pairs, "my_name", &fallback());

        let ranges: Vec<Range> = locations.iter().map(|l| l.range).collect();
        assert_eq!(ranges, vec![range(0, 7), range(6, 13), range(3, 10)]);
        assert_eq!(
            recorded_reads_under(workspace.path()),
            before,
            "go-to-definition must answer from the index, not the disk"
        );

        // A read of the closed file is recorded, so the equality above cannot
        // hold because the instrumentation went quiet.
        let roots = backend.state.config.read().authorized_roots.clone();
        assert!(read_authorized_text(&ascii, &roots, MAX_URI_READ_BYTES).is_some());
        assert_eq!(recorded_reads_under(workspace.path()), before + 1);
    }

    /// A closed file is not read, so a column after astral text is the char
    /// column. UTF-16 counts that text twice, which makes the exact answer one
    /// unit to the right (an open document gets it). UTF-32 counts chars.
    #[test]
    fn a_closed_file_keeps_the_char_column_after_astral_text() {
        let (backend, workspace) = workspace_backend();
        let path = workspace.path().join("closed.txt");
        std::fs::write(&path, "\u{1f600} my_name = 1\n").expect("write fixture");
        let uri = path_to_uri(&path);

        let utf16 = locations_at(&backend, [(uri.clone(), at(1, 2))], "my_name", &fallback());
        assert_eq!(utf16[0].range, range(2, 9));

        backend.state.config.write().position_encoding = PositionEncodingKind::UTF32;
        let utf32 = locations_at(&backend, [(uri, at(1, 2))], "my_name", &fallback());
        assert_eq!(utf32[0].range, range(2, 9));
    }
}
