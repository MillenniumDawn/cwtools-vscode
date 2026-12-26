use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::{
    Hover, HoverContents, HoverParams, MarkupContent, MarkupKind, Position, Range,
};

use cwtools_info::{PositionElement, ReferenceHint};

use crate::RuleCursorInfo;
use crate::paths::{lang_display_name, logical_path_from_uri};
use crate::{Backend, LocText};

impl Backend {
    pub(crate) async fn hover_impl(&self, params: HoverParams) -> Result<Option<Hover>> {
        let uri = params
            .text_document_position_params
            .text_document
            .uri
            .to_string();
        let pos = params.text_document_position_params.position;

        if crate::paths::is_loc_file(&uri) {
            return Ok(tokio::task::block_in_place(|| {
                self.loc_ref_hover(&uri, pos)
            }));
        }

        if crate::paths::is_cwt_file(&uri) {
            return Ok(self.cwt_hover(&uri, pos).await);
        }

        let ws_prefix = self.state.config.read().workspace_prefix.clone();
        let logical_path = logical_path_from_uri(&uri, &ws_prefix);

        let hover = tokio::task::block_in_place(|| {
            if let Some(RuleCursorInfo {
                element,
                hint,
                category,
                description: desc,
                required_scopes: scopes,
                current_scope,
                root_scope,
                prev_scope,
                from_scopes,
                resolved_scope,
            }) = self.rule_info_at_cursor(&uri, pos, &logical_path)
            {
                let debug = self
                    .state
                    .hover_debug
                    .load(std::sync::atomic::Ordering::Relaxed);
                let mut md = build_hover_markdown(
                    &element,
                    &hint,
                    category.as_deref(),
                    desc.as_deref(),
                    &scopes,
                    ScopeTable {
                        current: current_scope.as_deref(),
                        root: root_scope.as_deref(),
                        prev: prev_scope.as_deref(),
                        from: &from_scopes,
                        resolved: resolved_scope.as_deref(),
                    },
                    debug,
                    self.state.rules.read().ruleset.as_deref(),
                );
                if let ReferenceHint::Variable { name, .. } = &hint {
                    let info_guard = self.state.info_service.read();
                    let (values, more) = info_guard.variable_values(name, 5);
                    append_indexed_variable_values(&mut md, &values, more);
                }
                let type_ref = match &hint {
                    ReferenceHint::TypeRef { type_name, value } => {
                        Some((type_name.as_str(), value.as_str()))
                    }
                    _ => None,
                };
                self.append_hover_localisation(&mut md, &uri, pos, &element, type_ref);
                self.append_constant_value(&mut md, &uri, &element);
                let documented = match (&element, category.as_deref()) {
                    (PositionElement::Leaf { key, .. }, Some("effect" | "trigger")) => {
                        self.scripted_definition(key)
                    }
                    _ => None,
                };
                return Ok(Some((md, documented)));
            }

            if let Some(element) = self.element_at_cursor(&uri, pos) {
                let debug = self
                    .state
                    .hover_debug
                    .load(std::sync::atomic::Ordering::Relaxed);
                let mut contents = if debug {
                    match &element {
                        PositionElement::Leaf { key, value } => {
                            format!("**Field**: `{} = {}`", key, value)
                        }
                        PositionElement::LeafValue { value } => {
                            format!("**Value**: `{}`", value)
                        }
                    }
                } else {
                    String::new()
                };
                self.append_hover_localisation(&mut contents, &uri, pos, &element, None);
                self.append_constant_value(&mut contents, &uri, &element);
                if !contents.trim().is_empty() {
                    return Ok(Some((contents, None)));
                }
            }
            Ok(None)
        })?;
        let Some((mut md, documented)) = hover else {
            return Ok(None);
        };
        if let Some((name, def_uri, line)) = documented
            && let Some(text) = self.file_text_for(&def_uri).await
        {
            append_doc_comment(&mut md, &doc_comment_above(&text, line, &name));
        }
        Ok(Some(Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: md,
            }),
            range: None,
        }))
    }

    /// The scripted effect or trigger a call key names: its name, file and
    /// 1-based line.
    fn scripted_definition(&self, key: &str) -> Option<(String, String, u32)> {
        let info = self.state.info_service.read();
        ["scripted_effect", "scripted_trigger"]
            .into_iter()
            .find_map(|type_name| {
                info.type_index
                    .instances_named(type_name, key)
                    .into_iter()
                    .find(|(_, instance)| instance.name == key)
                    .map(|(uri, instance)| {
                        (
                            instance.name.clone(),
                            uri.to_string(),
                            instance.location.line,
                        )
                    })
            })
    }

    async fn cwt_hover(&self, uri: &str, pos: Position) -> Option<Hover> {
        use cwtools_rules::rules_types::CwtDefKind;
        // Keep asynchronous CWT document lookup outside the blocking section.
        let (kind, name) = self.cwt_ref_at_cursor(uri, pos).await?;
        tokio::task::block_in_place(|| {
            let rules = self.state.rules.read();
            let rs = rules.ruleset.as_ref()?;
            let mut md = match kind {
                CwtDefKind::Type => {
                    let mut s = format!("**type** `{}`", name);
                    if let Some(&idx) = rs.type_by_name().get(&name) {
                        let paths = rs.types[idx].path_options.paths.join(", ");
                        if !paths.is_empty() {
                            s.push_str(&format!("\n\npath: {}", paths));
                        }
                    }
                    s
                }
                CwtDefKind::Enum => {
                    let mut s = format!("**enum** `{}`", name);
                    if let Some(&idx) = rs.enum_by_name().get(&name) {
                        append_cwt_enum_samples(&mut s, &rs.enums[idx].values);
                    }
                    s
                }
                CwtDefKind::SingleAlias => format!(
                    "**single_alias** `{name}`\n\nReusable CWT rule referenced by `single_alias_right[{name}]`."
                ),
            };
            let mut definitions = rs
                .def_positions
                .iter()
                .filter(|d| d.kind == kind && d.name == name);
            if let Some(def) = definitions.next()
                && (kind != CwtDefKind::SingleAlias || definitions.next().is_none())
            {
                if kind == CwtDefKind::SingleAlias {
                    md.push_str(&format!(
                        "\n\ndefined in `{}`:{}",
                        def.file.display(),
                        def.line
                    ));
                } else {
                    md.push_str(&format!("\n\ndefined in `{}`", def.file.display()));
                }
            }
            Some(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value: md,
                }),
                range: None,
            })
        })
    }

    fn loc_ref_hover(&self, uri: &str, pos: Position) -> Option<Hover> {
        let (key, start, end) = self.loc_ref_at_cursor_doc(uri, pos)?;
        let loc_text = self.state.loc_text.read();
        let translations = if key.bytes().any(|b| b.is_ascii_uppercase()) {
            let lower = key.to_lowercase();
            loc_text.get_with_origin(lower.as_str())?
        } else {
            loc_text.get_with_origin(key.as_str())?
        };
        let mut md = format!("**Localisation key** `{}`", key);
        push_hover_translations(&mut md, translations);
        Some(Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: md,
            }),
            range: Some(Range {
                start: Position {
                    line: pos.line,
                    character: start,
                },
                end: Position {
                    line: pos.line,
                    character: end,
                },
            }),
        })
    }

    /// A type reference, or the key of a definition, is titled by the type's loc
    /// binding instead of the `{key}` guess, so a definition named by an explicit
    /// field (`name = …`) still shows its title.
    fn append_hover_localisation(
        &self,
        md: &mut String,
        uri: &str,
        pos: Position,
        element: &PositionElement,
        type_ref: Option<(&str, &str)>,
    ) {
        let definition = match element {
            PositionElement::Leaf { key, value } if type_ref.is_none() && value.is_empty() => {
                self.definition_at_cursor(uri, pos, key)
            }
            _ => None,
        };
        let typed = type_ref.or(definition.as_ref().map(|(t, n)| (t.as_str(), n.as_str())));
        // Lock order: rules -> info_service -> loc_text.
        let rules = self.state.rules.read();
        let info = self.state.info_service.read();
        let loc_text = self.state.loc_text.read();
        let titled = match (typed, rules.ruleset.as_deref()) {
            (Some((type_name, name)), Some(ruleset)) => {
                append_type_localisation(md, type_name, name, &info.type_index, ruleset, &loc_text)
            }
            _ => false,
        };
        append_localisation(md, element, &loc_text, titled);
    }

    /// Adds the value of the `@` constant that `element` uses.
    fn append_constant_value(&self, md: &mut String, uri: &str, element: &PositionElement) {
        let (PositionElement::Leaf { value, .. } | PositionElement::LeafValue { value }) = element;
        if !value.starts_with('@') {
            return;
        }
        let Some(ast) = self.ast_for(uri) else {
            return;
        };
        let language = self.state.config.read().language.clone();
        let info = self.state.info_service.read();
        let table = &self.state.string_table;
        let constant = crate::constants::usable_constants(&ast, table, &info, &language)
            .find(|(name, _)| name.eq_ignore_ascii_case(value));
        if let Some((name, Some(value))) = constant {
            md.push_str(&format!("\n\n`{name}` = `{value}`"));
        }
    }

    /// The type and name of the definition whose `key` is under the cursor.
    fn definition_at_cursor(
        &self,
        uri: &str,
        pos: Position,
        key: &str,
    ) -> Option<(String, String)> {
        let text = self
            .state
            .documents
            .lock()
            .get(uri)
            .map(|doc| std::sync::Arc::clone(&doc.text))?;
        let encoding = self.state.config.read().position_encoding.clone();
        let (line, col) = crate::paths::lsp_pos_to_source_in_text(&text, pos, &encoding);
        let width = u16::try_from(key.chars().count()).unwrap_or(u16::MAX);
        let info = self.state.info_service.read();
        info.type_index
            .instances_in_file(uri)
            .into_iter()
            .find(|(_, instance)| {
                let start = instance.location.col;
                instance.location.line == line
                    && (start..=start.saturating_add(width)).contains(&col)
            })
            .map(|(type_name, instance)| (type_name.to_string(), instance.name.clone()))
    }
}

fn append_cwt_enum_samples(md: &mut String, values: &[String]) {
    use std::fmt::Write as _;

    const MAX_SAMPLES: usize = 5;
    const MAX_SAMPLE_BYTES: usize = 256;

    if values.is_empty() {
        md.push_str("\n\nNo values.");
        return;
    }

    let mut sample = String::new();
    let mut shown = 0;
    for value in values.iter().take(MAX_SAMPLES) {
        let separator = if shown == 0 { "" } else { ", " };
        let Some(remaining) = MAX_SAMPLE_BYTES.checked_sub(sample.len() + separator.len()) else {
            break;
        };
        if value.len() > remaining {
            break;
        }
        let escaped = escape_markdown(value);
        if escaped.len() > remaining {
            break;
        }
        sample.push_str(separator);
        sample.push_str(&escaped);
        shown += 1;
    }

    let suffix = if values.len() == 1 { "" } else { "s" };
    let _ = write!(md, "\n\nShowing {shown} of {} value{suffix}", values.len());
    if shown == 0 {
        md.push_str(" (no complete value fits the preview).");
    } else {
        md.push_str(": ");
        md.push_str(&sample);
    }
}

/// Values are collected from static script assignments, not evaluated game state.
fn append_indexed_variable_values(md: &mut String, values: &[String], more: bool) {
    if values.is_empty() {
        return;
    }
    let joined = values
        .iter()
        .map(|value| format!("`{}`", value))
        .collect::<Vec<_>>()
        .join(", ");
    let count = values.len();
    let detail = if more {
        format!("{count} shown; more indexed values exist")
    } else {
        format!("{count} indexed")
    };
    md.push_str(&format!(
        "\n\nIndexed assignment values ({detail}): {joined}"
    ));
}

/// One line per language: the first translation, which is the mod's own over the
/// fallback text it replaces.
fn push_hover_translations<'a>(
    md: &mut String,
    translations: impl Iterator<Item = (cwtools_localization::Lang, &'a str, bool)>,
) {
    let mut grouped: Vec<(cwtools_localization::Lang, &'a str, bool, usize)> = Vec::new();
    for (lang, text, fallback) in translations {
        if let Some((_, _, _, competitors)) =
            grouped.iter_mut().find(|(shown, _, _, _)| *shown == lang)
        {
            *competitors += 1;
        } else {
            grouped.push((lang, text, fallback, 0));
        }
    }
    for (lang, winner, fallback, competitors) in grouped {
        let origin = if fallback { "Fallback" } else { "Workspace" };
        let definition = if competitors == 1 {
            "other known definition"
        } else {
            "other known definitions"
        };
        md.push_str(&format!(
            "\n- {}: {} ({origin}; {competitors} {definition})",
            lang_display_name(lang),
            escape_markdown(&plain_loc_text(winner)),
        ));
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct ScopeTable<'a> {
    pub current: Option<&'a str>,
    pub root: Option<&'a str>,
    pub prev: Option<&'a str>,
    pub from: &'a [String],
    /// Shown as a `Resolves to` line when set and different from `current`. (#37)
    pub resolved: Option<&'a str>,
}

fn display_type_name(
    ruleset: Option<&cwtools_rules::rules_types::RuleSet>,
    type_name: &str,
) -> String {
    let Some((base, sub)) = type_name.split_once('.') else {
        return type_name.to_string();
    };
    let display = ruleset.and_then(|rs| {
        let &i = rs.type_by_name().get(base)?;
        rs.types[i]
            .subtypes
            .iter()
            .find(|st| st.name == sub)?
            .display_name
            .as_deref()
    });
    match display {
        Some(d) => format!("{}.{}", base, d),
        None => type_name.to_string(),
    }
}

/// Most comment lines shown from above a definition.
const DOC_COMMENT_LINES: usize = 20;

/// The comment block that ends on the line above 1-based `line`, without its
/// `#` marks. A line that only repeats `name` (also as `Effect: name`), and
/// rules made of `#`, `-` or `=`, are left out.
fn doc_comment_above(text: &str, line: u32, name: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let end = (line as usize).saturating_sub(1).min(lines.len());
    let block: Vec<&str> = lines[..end]
        .iter()
        .rev()
        .map(|line| line.trim())
        .take_while(|line| line.starts_with('#'))
        .collect();
    let mut doc: Vec<String> = block
        .into_iter()
        .rev()
        .map(|line| line.trim_start_matches('#').trim().to_string())
        .filter(|line| {
            !line.is_empty()
                && line != name
                && line
                    .split_once(':')
                    .is_none_or(|(_, rest)| rest.trim() != name)
                && !line.chars().all(|ch| matches!(ch, '#' | '-' | '=' | '*'))
        })
        .collect();
    doc.truncate(DOC_COMMENT_LINES);
    doc
}

fn append_doc_comment(md: &mut String, doc: &[String]) {
    if doc.is_empty() {
        return;
    }
    let lines: Vec<String> = doc.iter().map(|line| escape_markdown(line)).collect();
    // Under the title, where a rule's own description goes.
    let at = md.find("\n\n---\n\n").unwrap_or(md.len());
    md.insert_str(at, &format!("\n\n{}", lines.join("  \n")));
}

/// Localisation text as the game shows it on one line: colour codes (`§G`,
/// `§!`) dropped and each `\n` escape read as a space.
fn plain_loc_text(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '§' => {
                chars.next();
            }
            '\\' if chars.peek() == Some(&'n') => {
                chars.next();
                if !plain.ends_with(' ') {
                    plain.push(' ');
                }
            }
            _ => plain.push(ch),
        }
    }
    plain.trim().to_string()
}

fn escape_markdown(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_ascii_punctuation() {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_hover_markdown(
    element: &PositionElement,
    hint: &ReferenceHint,
    category: Option<&str>,
    rule_desc: Option<&str>,
    rule_scopes: &[String],
    scopes: ScopeTable<'_>,
    debug: bool,
    ruleset: Option<&cwtools_rules::rules_types::RuleSet>,
) -> String {
    let mut info: Vec<String> = Vec::new();
    if let (Some(cat), PositionElement::Leaf { key, .. }) = (category, element) {
        let label = match cat {
            "trigger" => "Trigger",
            "effect" => "Effect",
            "modifier" => "Modifier",
            other => other,
        };
        info.push(format!("**{}** `{}`", label, key));
    }
    if debug {
        let line = match hint {
            ReferenceHint::TypeRef { type_name, value } => {
                format!(
                    "**Type reference** — `{}` (`{}`)",
                    value,
                    display_type_name(ruleset, type_name)
                )
            }
            ReferenceHint::EnumRef { enum_name, value } => {
                format!("**Enum value** — `{}` (member of `{}`)", value, enum_name)
            }
            ReferenceHint::LocRef { key } => format!("**Localisation key** — `{}`", key),
            ReferenceHint::FileRef { path } => format!("**File path** — `{}`", path),
            ReferenceHint::ScopeName { name } => format!("**Scope** — `{}`", name),
            ReferenceHint::Variable { name, namespace } => {
                format!("**Variable** — `{}` (namespace `{}`)", name, namespace)
            }
            ReferenceHint::Unknown => match element {
                PositionElement::Leaf { key, value } => {
                    format!("**Field** — `{} = {}`", key, value)
                }
                PositionElement::LeafValue { value } => format!("**Value** — `{}`", value),
            },
        };
        info.push(line);
    }
    if let Some(desc) = rule_desc {
        info.push(desc.to_string());
    }

    let required = (!rule_scopes.is_empty()).then(|| {
        format!(
            "**{}**: {}",
            cwtools_i18n::t(cwtools_i18n::Key::HoverRequiredScopes),
            rule_scopes.join(", ")
        )
    });

    let scope_table = scopes.current.map(|scope| {
        let mut scope_lines = vec![format!(
            "**{}**: {}",
            cwtools_i18n::t(cwtools_i18n::Key::HoverScope),
            scope
        )];
        // The scope the hovered link/keyword resolves to, when the setting asks for it and
        // it actually differs from the ambient scope (#37).
        if let Some(resolved) = scopes.resolved.filter(|r| Some(*r) != scopes.current) {
            scope_lines.push(format!(
                "**{}**: {}",
                cwtools_i18n::t(cwtools_i18n::Key::HoverResolvesTo),
                resolved
            ));
        }
        // ROOT and PREV identify script roles, not unique type names. Two country
        // scopes can refer to different countries.
        if let Some(root) = scopes.root {
            scope_lines.push(format!("**Root**: {}", root));
        }
        if let Some(prev) = scopes.prev {
            scope_lines.push(format!("**Prev**: {}", prev));
        }
        if let Some(from) = scopes.from.first() {
            scope_lines.push(format!("**From**: {}", from));
        }
        if let Some(fromfrom) = scopes.from.get(1) {
            scope_lines.push(format!("**From.From**: {}", fromfrom));
        }
        scope_lines.join("  \n")
    });

    // Join the logical sections with a horizontal rule so documentation, required scope,
    // and current scope read as distinct blocks, not one run-on paragraph (#38).
    let mut sections: Vec<String> = Vec::new();
    if !info.is_empty() {
        sections.push(info.join("\n\n"));
    }
    sections.extend(required);
    sections.extend(scope_table);
    sections.join("\n\n---\n\n")
}

/// `yes`, `no` and numbers are values, never localisation keys, even though a
/// mod may define `YES` for a button.
fn is_literal_value(value: &str) -> bool {
    let value = value.trim();
    value.eq_ignore_ascii_case("yes") || value.eq_ignore_ascii_case("no") || {
        let digits = value.strip_prefix(['-', '+']).unwrap_or(value);
        digits.bytes().any(|b| b.is_ascii_digit())
            && digits.bytes().filter(|&b| b == b'.').count() <= 1
            && digits.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    }
}

/// `"my_war_flag"` is not a key in the loc map (#317). `titled` skips the name
/// lookup when the type's title was already shown.
pub(crate) fn append_localisation(
    md: &mut String,
    element: &PositionElement,
    loc_text: &LocText,
    titled: bool,
) {
    let loc_key = |s: &str| {
        let s = s.trim();
        if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
            s[1..s.len() - 1].trim().to_lowercase()
        } else {
            s.to_lowercase()
        }
    };
    let (name_key, desc_key): (Option<String>, Option<String>) = match element {
        PositionElement::Leaf { key, value } if value.is_empty() => {
            let k = loc_key(key);
            (Some(k.clone()), Some(format!("{k}_desc")))
        }
        PositionElement::Leaf { value, .. } | PositionElement::LeafValue { value }
            if is_literal_value(value) =>
        {
            (None, None)
        }
        PositionElement::Leaf { value, .. } => (Some(loc_key(value)), None),
        PositionElement::LeafValue { value } => (Some(loc_key(value)), None),
    };
    let mut emit = |loc_key: &str, label: &str| {
        if let Some(translations) = loc_text.get_with_origin(loc_key) {
            md.push_str(label);
            push_hover_translations(md, translations);
        }
    };
    if let Some(nk) = name_key.filter(|_| !titled) {
        emit(
            &nk,
            &format!(
                "\n\n---\n\n**{}**:",
                cwtools_i18n::t(cwtools_i18n::Key::HoverLocalisation)
            ),
        );
    }
    if let Some(dk) = desc_key {
        emit(
            &dk,
            &format!(
                "\n\n**{}**:",
                cwtools_i18n::t(cwtools_i18n::Key::HoverDescription)
            ),
        );
    }
}

/// Append the localized primary text (e.g. an event's title) for a reference to a type with
/// a primary loc key. An explicit-field binding uses the key captured at index time; a
/// name-derived one builds `prefix + id + suffix`. The first key with loc text wins (#40).
/// Returns whether a title was found.
pub(crate) fn append_type_localisation(
    md: &mut String,
    type_name: &str,
    value: &str,
    type_index: &cwtools_info::TypeIndex,
    ruleset: &cwtools_rules::rules_types::RuleSet,
    loc_text: &LocText,
) -> bool {
    let value = value.trim_matches('"');
    let mut keys: Vec<String> = Vec::new();
    if let Some(k) = type_index.primary_loc_key(type_name, value) {
        keys.push(k.to_ascii_lowercase());
    }
    if let Some(&i) = ruleset.type_by_name().get(type_name) {
        for loc in &ruleset.types[i].localisation {
            if loc.explicit_field.is_none() && (loc.primary || loc.required) {
                keys.push(loc.derived_key(value).to_ascii_lowercase());
            }
        }
    }
    for key in keys {
        if let Some(translations) = loc_text.get_with_origin(key.as_str()) {
            md.push_str(&format!(
                "\n\n---\n\n**{}**:",
                cwtools_i18n::t(cwtools_i18n::Key::HoverLocalisation)
            ));
            push_hover_translations(md, translations);
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn script_hover_does_not_hold_the_async_worker() {
        use std::sync::Arc;
        use std::sync::atomic::Ordering;
        use std::sync::mpsc;
        use std::time::Duration;

        use tower_lsp::lsp_types::{TextDocumentIdentifier, TextDocumentPositionParams, Url};

        let backend = crate::testing::test_backend();
        backend.state.hover_debug.store(true, Ordering::Relaxed);
        let text = "spriteType = { texturefile = \"thing.dds\" }\n";
        let uri = Url::from_file_path(cwtools_test_support::abs("mod/gfx/hover.gfx"))
            .expect("document uri");
        let ast = cwtools_parser::parser::parse_string(text, &backend.state.string_table);
        backend
            .state
            .documents
            .lock()
            .open(
                uri.to_string(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: Arc::from(text),
                    ast: Some(Arc::new(ast)),
                    ast_version: Some(1),
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();

        let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let state = Arc::clone(&backend.state);
        let holder = std::thread::spawn(move || {
            let _guard = state.loc_text.write();
            locked_tx.send(()).expect("lock-ready receiver");
            // The timeout releases a broken request without relying on its blocked runtime.
            release_rx.recv_timeout(Duration::from_secs(5))
        });
        locked_rx.await.expect("localisation lock held");

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let hover = tokio::spawn(async move {
            started_tx.send(()).expect("request-start receiver");
            backend
                .hover_impl(HoverParams {
                    text_document_position_params: TextDocumentPositionParams {
                        text_document: TextDocumentIdentifier { uri },
                        position: Position::new(0, 34),
                    },
                    work_done_progress_params: Default::default(),
                })
                .await
        });
        started_rx.await.expect("hover started");
        let progress = tokio::spawn(async move { release_tx.send(()) });
        let result = hover.await.expect("hover task");
        assert!(
            holder.join().expect("lock holder").is_ok(),
            "the async worker could not release the lock while hover was running"
        );
        progress
            .await
            .expect("progress task")
            .expect("lock release");

        let hover = result
            .expect("hover request")
            .expect("a hover on a script leaf");
        let HoverContents::Markup(content) = hover.contents else {
            panic!("expected Markdown hover");
        };
        assert!(
            content.value.contains("thing.dds"),
            "resolved hover markdown: {}",
            content.value
        );
    }

    #[test]
    fn localisation_hover_text_drops_colour_codes_and_line_escapes() {
        assert_eq!(
            plain_loc_text(r"§GCrimea§! falls.\n\n§YHint:§! hold it"),
            "Crimea falls. Hint: hold it"
        );
        assert_eq!(
            plain_loc_text(r"[669.GetName] \\ path"),
            r"[669.GetName] \\ path"
        );
    }

    #[test]
    fn test_hover_type_ref() {
        let md = build_hover_markdown(
            &PositionElement::Leaf {
                key: "ethos".to_string(),
                value: "my_ethos".to_string(),
            },
            &ReferenceHint::TypeRef {
                type_name: "ethoses".to_string(),
                value: "my_ethos".to_string(),
            },
            None,
            None,
            &[],
            ScopeTable::default(),
            true,
            None,
        );
        assert!(md.contains("Type reference"), "got: {}", md);
        assert!(md.contains("my_ethos"), "got: {}", md);
        assert!(md.contains("ethoses"), "got: {}", md);
    }

    #[test]
    fn test_hover_type_ref_prefers_subtype_display_name() {
        let rs = crate::testing::ruleset_with_subtype("event", "country", Some("Country Event"));
        let md = build_hover_markdown(
            &PositionElement::Leaf {
                key: "add_ideas".to_string(),
                value: "my_event".to_string(),
            },
            &ReferenceHint::TypeRef {
                type_name: "event.country".to_string(),
                value: "my_event".to_string(),
            },
            None,
            None,
            &[],
            ScopeTable::default(),
            true,
            Some(&rs),
        );
        assert!(md.contains("event.Country Event"), "got: {}", md);
        assert!(!md.contains("`event.country`"), "got: {}", md);
    }

    #[test]
    fn test_hover_type_ref_unchanged_without_display_name() {
        let rs = crate::testing::ruleset_with_subtype("event", "country", None);
        let md = build_hover_markdown(
            &PositionElement::Leaf {
                key: "add_ideas".to_string(),
                value: "my_event".to_string(),
            },
            &ReferenceHint::TypeRef {
                type_name: "event.country".to_string(),
                value: "my_event".to_string(),
            },
            None,
            None,
            &[],
            ScopeTable::default(),
            true,
            Some(&rs),
        );
        assert!(md.contains("`event.country`"), "got: {}", md);
    }

    #[test]
    fn test_hover_default_hides_classification() {
        let md = build_hover_markdown(
            &PositionElement::Leaf {
                key: "ethos".to_string(),
                value: "my_ethos".to_string(),
            },
            &ReferenceHint::TypeRef {
                type_name: "ethoses".to_string(),
                value: "my_ethos".to_string(),
            },
            None,
            Some("Pick an ethos"),
            &["country".to_string()],
            ScopeTable::default(),
            false,
            None,
        );
        assert!(!md.contains("Type reference"), "should hide debug: {}", md);
        assert!(md.contains("Pick an ethos"), "got: {}", md);
        assert!(md.contains("Required scopes"), "got: {}", md);
    }

    #[test]
    fn test_hover_enum_ref() {
        let md = build_hover_markdown(
            &PositionElement::Leaf {
                key: "kind".to_string(),
                value: "alpha".to_string(),
            },
            &ReferenceHint::EnumRef {
                enum_name: "my_enum".to_string(),
                value: "alpha".to_string(),
            },
            None,
            None,
            &[],
            ScopeTable::default(),
            true,
            None,
        );
        assert!(md.contains("Enum value"), "got: {}", md);
        assert!(md.contains("alpha"), "got: {}", md);
        assert!(md.contains("my_enum"), "got: {}", md);
    }

    #[test]
    fn test_hover_unknown_falls_back_to_raw() {
        let md = build_hover_markdown(
            &PositionElement::Leaf {
                key: "foo".to_string(),
                value: "bar".to_string(),
            },
            &ReferenceHint::Unknown,
            None,
            None,
            &[],
            ScopeTable::default(),
            true,
            None,
        );
        assert!(md.contains("foo") && md.contains("bar"), "got: {}", md);
    }

    #[test]
    fn test_hover_with_rule_description() {
        let md = build_hover_markdown(
            &PositionElement::Leaf {
                key: "kind".to_string(),
                value: "alpha".to_string(),
            },
            &ReferenceHint::EnumRef {
                enum_name: "my_enum".to_string(),
                value: "alpha".to_string(),
            },
            None,
            Some("The kind of this thing"),
            &["country".to_string()],
            ScopeTable::default(),
            false,
            None,
        );
        assert!(md.contains("The kind of this thing"), "got: {}", md);
        assert!(md.contains("Required scopes"), "got: {}", md);
    }

    #[test]
    fn test_hover_shows_current_scope() {
        let md = build_hover_markdown(
            &PositionElement::Leaf {
                key: "set_country_flag".to_string(),
                value: "my_flag".to_string(),
            },
            &ReferenceHint::Unknown,
            Some("effect"),
            None,
            &[],
            ScopeTable {
                current: Some("country"),
                ..Default::default()
            },
            false,
            None,
        );
        assert!(md.contains("**Scope**: country"), "got: {}", md);
        assert!(!md.contains("**Root**"), "got: {}", md);
        assert!(!md.contains("**Prev**"), "got: {}", md);
        assert!(!md.contains("**From**"), "got: {}", md);
    }

    #[test]
    fn test_hover_shows_related_scopes() {
        let md = build_hover_markdown(
            &PositionElement::Leaf {
                key: "set_country_flag".to_string(),
                value: "my_flag".to_string(),
            },
            &ReferenceHint::Unknown,
            Some("effect"),
            None,
            &[],
            ScopeTable {
                current: Some("state"),
                root: Some("country"),
                prev: Some("unit_leader"),
                from: &["combat".to_string(), "operation".to_string()],
                resolved: None,
            },
            false,
            None,
        );
        assert!(md.contains("**Scope**: state"), "got: {}", md);
        assert!(md.contains("**Root**: country"), "got: {}", md);
        assert!(md.contains("**Prev**: unit_leader"), "got: {}", md);
        assert!(md.contains("**From**: combat"), "got: {}", md);
        assert!(md.contains("**From.From**: operation"), "got: {}", md);
    }

    #[test]
    fn doc_comment_above_takes_the_block_that_touches_the_definition() {
        let text = "# Unrelated\n\n# my_effect\n#####\n# Effect: my_effect\n# Purpose: does it\n#\tParameters:\nmy_effect = {\n";
        assert_eq!(
            doc_comment_above(text, 8, "my_effect"),
            ["Purpose: does it", "Parameters:"]
        );
        assert!(doc_comment_above("# note\n\nx = {\n", 3, "x").is_empty());
        assert!(doc_comment_above("my_effect = {\n", 1, "my_effect").is_empty());
        let long = "# line\n".repeat(40) + "big = {\n";
        assert_eq!(doc_comment_above(&long, 41, "big").len(), DOC_COMMENT_LINES);
    }

    #[test]
    fn yes_no_and_numbers_are_not_looked_up_as_localisation() {
        for value in ["yes", "no", "YES", "50", "-4", "0.5"] {
            assert!(is_literal_value(value), "{value}");
            let mut md = String::new();
            append_localisation(
                &mut md,
                &PositionElement::Leaf {
                    key: "my_effect".to_string(),
                    value: value.to_string(),
                },
                &loc_map_with(&[
                    ("yes", "Yes"),
                    ("no", "No"),
                    ("50", "Fifty"),
                    ("-4", "x"),
                    ("0.5", "y"),
                ]),
                false,
            );
            assert!(md.is_empty(), "{value}: {md}");
        }
        for value in ["yes_please", "my_flag", "1936.1.1.12", "-", ""] {
            assert!(!is_literal_value(value), "{value}");
        }
    }

    #[test]
    fn test_hover_separates_sections() {
        // #38: a horizontal rule divides description, required scope, and the
        // current-scope table so they don't read as one run-on block.
        let md = build_hover_markdown(
            &PositionElement::Leaf {
                key: "set_country_flag".to_string(),
                value: "my_flag".to_string(),
            },
            &ReferenceHint::Unknown,
            Some("effect"),
            Some("Sets a flag"),
            &["country".to_string()],
            ScopeTable {
                current: Some("country"),
                root: None,
                prev: None,
                from: &[],
                resolved: None,
            },
            false,
            None,
        );
        assert!(
            md.contains("---"),
            "expected a section separator, got: {}",
            md
        );
    }

    #[test]
    fn test_hover_resolved_scope_line() {
        // #37: when a resolved/target scope is supplied and differs from the
        // current scope, a `Resolves to` line is shown.
        let md = build_hover_markdown(
            &PositionElement::Leaf {
                key: "owner".to_string(),
                value: String::new(),
            },
            &ReferenceHint::Unknown,
            None,
            None,
            &[],
            ScopeTable {
                current: Some("state"),
                root: None,
                prev: None,
                from: &[],
                resolved: Some("country"),
            },
            false,
            None,
        );
        assert!(md.contains("**Resolves to**: country"), "got: {}", md);
    }

    #[test]
    fn test_hover_keeps_equal_type_scope_roles_and_omits_unavailable_roles() {
        let md = build_hover_markdown(
            &PositionElement::Leaf {
                key: "set_country_flag".to_string(),
                value: "my_flag".to_string(),
            },
            &ReferenceHint::Unknown,
            Some("effect"),
            None,
            &[],
            ScopeTable {
                current: Some("country"),
                root: Some("country"),
                prev: Some("country"),
                from: &["country".to_string()],
                resolved: None,
            },
            false,
            None,
        );
        assert!(md.contains("**Scope**: country"), "got: {}", md);
        assert!(md.contains("**Root**: country"), "got: {}", md);
        assert!(md.contains("**Prev**: country"), "got: {}", md);
        assert!(md.contains("**From**: country"), "got: {}", md);
        assert!(!md.contains("**From.From**"), "got: {}", md);
    }

    fn loc_map_with(pairs: &[(&str, &str)]) -> LocText {
        let mut m = LocText::default();
        for (k, v) in pairs {
            m.insert(
                std::sync::Arc::<str>::from(*k),
                "file:///test_l_english.yml",
                cwtools_localization::Lang::English,
                (*v).to_string(),
            );
        }
        m
    }

    const MARKDOWN_LOCALISATION: &str = r#"[Get the DLC](https://evil.tld) ![image](img.png) `code` \ <b>html</b> &lt;tag&gt;
# heading
- item
1. ordered
```fenced```
https://evil.tld www.evil.tld user@evil.tld <https://evil.tld>"#;

    fn assert_escaped_localisation(md: &str) {
        let escaped = escape_markdown(MARKDOWN_LOCALISATION);
        assert!(md.contains(&escaped), "escaped localisation missing: {md}");
        assert!(
            !md.contains(MARKDOWN_LOCALISATION),
            "raw localisation leaked: {md}"
        );
    }

    #[test]
    fn test_escape_markdown_preserves_plain_text_and_neutralises_syntax() {
        assert_eq!(escape_markdown("Plain text."), "Plain text\\.");
        assert_eq!(
            escape_markdown(MARKDOWN_LOCALISATION),
            r#"\[Get the DLC\]\(https\:\/\/evil\.tld\) \!\[image\]\(img\.png\) \`code\` \\ \<b\>html\<\/b\> \&lt\;tag\&gt\;
\# heading
\- item
1\. ordered
\`\`\`fenced\`\`\`
https\:\/\/evil\.tld www\.evil\.tld user\@evil\.tld \<https\:\/\/evil\.tld\>"#
        );
    }

    #[test]
    fn test_append_localisation_escapes_markdown() {
        let mut md = String::new();
        append_localisation(
            &mut md,
            &PositionElement::Leaf {
                key: "name".to_string(),
                value: "my_idea".to_string(),
            },
            &loc_map_with(&[("my_idea", MARKDOWN_LOCALISATION)]),
            false,
        );
        assert_escaped_localisation(&md);
    }

    #[test]
    fn test_append_type_localisation_escapes_markdown() {
        use cwtools_info::{SourceLocation, TypeIndex, TypeInstance};
        use cwtools_rules::rules_types::RuleSet;

        let mut type_index = TypeIndex::new();
        type_index.merge(
            "file:///ideas/test.txt",
            std::collections::HashMap::from([(
                "idea".to_string(),
                vec![TypeInstance {
                    name: "my_idea".to_string(),
                    location: SourceLocation {
                        line: 0,
                        col: 0,
                        end: (0, 0),
                    },
                    primary_loc_key: Some("my_idea".to_string()),
                    required_loc_keys: Vec::new(),
                }],
            )]),
        );

        let mut md = String::new();
        append_type_localisation(
            &mut md,
            "idea",
            "my_idea",
            &type_index,
            &RuleSet::new(),
            &loc_map_with(&[("my_idea", MARKDOWN_LOCALISATION)]),
        );
        assert_escaped_localisation(&md);
    }

    #[test]
    fn test_loc_ref_hover_escapes_markdown() {
        let state = std::sync::Arc::new(crate::state::DocumentState::new());
        let server_state = state.clone();
        let (service, _socket) = tower_lsp::LspService::build(move |client| Backend {
            client,
            state: server_state.clone(),
        })
        .finish();
        let uri = "file:///localisation/test_l_english.yml";
        state
            .documents
            .lock()
            .open(
                uri.to_string(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: std::sync::Arc::from("$my_idea$\n"),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
        state.loc_text.write().insert(
            std::sync::Arc::from("my_idea"),
            "file:///test_l_english.yml",
            cwtools_localization::Lang::English,
            MARKDOWN_LOCALISATION.to_string(),
        );

        let hover = service
            .inner()
            .loc_ref_hover(uri, Position::new(0, 1))
            .expect("localisation reference hover");
        let HoverContents::Markup(content) = hover.contents else {
            panic!("expected Markdown hover");
        };
        assert_escaped_localisation(&content.value);
        assert_eq!(
            state
                .loc_text
                .read()
                .get("my_idea")
                .unwrap()
                .next()
                .unwrap()
                .1,
            MARKDOWN_LOCALISATION
        );
    }

    #[test]
    fn loc_ref_hover_shows_live_winners_and_known_competitors() {
        let state = std::sync::Arc::new(crate::state::DocumentState::new());
        let server_state = state.clone();
        let (service, _socket) = tower_lsp::LspService::build(move |client| Backend {
            client,
            state: server_state.clone(),
        })
        .finish();
        let uri = "file:///localisation/test_l_english.yml";
        state
            .documents
            .lock()
            .open(
                uri.to_string(),
                crate::state::ParsedDoc {
                    version: 1,
                    text: std::sync::Arc::from("$sample_key$\n"),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
        let key: std::sync::Arc<str> = std::sync::Arc::from("sample_key");
        {
            let mut loc = state.loc_text.write();
            loc.insert(
                key.clone(),
                "file:///mod/first.yml",
                cwtools_localization::Lang::English,
                "Winner".into(),
            );
            loc.insert(
                key.clone(),
                "file:///mod/second.yml",
                cwtools_localization::Lang::English,
                "Winner".into(),
            );
            loc.insert(
                key.clone(),
                "file:///mod/third.yml",
                cwtools_localization::Lang::English,
                "Other text".into(),
            );
            loc.insert(
                key.clone(),
                "file:///mod/fourth.yml",
                cwtools_localization::Lang::English,
                "Another text".into(),
            );
            loc.insert(
                key.clone(),
                "file:///mod/french.yml",
                cwtools_localization::Lang::French,
                "Texte français".into(),
            );
            loc.remove_file("file:///mod/third.yml");
            loc.insert_fallback(&key, cwtools_localization::Lang::English, "Fallback text");
            loc.insert_fallback(&key, cwtools_localization::Lang::German, "Nur Fallback");
            loc.insert_fallback(&key, cwtools_localization::Lang::German, "Nur Fallback");
        }

        let hover = service
            .inner()
            .loc_ref_hover(uri, Position::new(0, 1))
            .expect("localisation hover");
        let HoverContents::Markup(content) = hover.contents else {
            panic!("expected Markdown hover");
        };
        let markdown = content.value;
        assert!(
            markdown.contains("English: Winner (Workspace; 3 other known definitions)"),
            "{markdown}"
        );
        assert!(
            !markdown.contains("Another text") && !markdown.contains("Fallback text"),
            "competing text leaked into count-only hover: {markdown}"
        );
        assert!(
            !markdown.contains("Other text"),
            "tombstoned translation leaked: {markdown}"
        );
        assert!(
            markdown.contains("French: Texte français (Workspace; 0 other known definitions)"),
            "{markdown}"
        );
        assert!(
            markdown.contains("German: Nur Fallback (Fallback; 1 other known definition)"),
            "{markdown}"
        );
        assert!(
            markdown.find("English: Winner").unwrap()
                < markdown.find("French: Texte français").unwrap()
        );
        assert!(
            markdown.find("French: Texte français").unwrap()
                < markdown.find("German: Nur Fallback").unwrap()
        );
    }

    #[test]
    fn test_append_localisation_strips_quoted_value() {
        // #317: a quoted leaf value (`"my_war_flag"`) carries the surrounding quotes
        // through `leaf_value_to_string`. The loc index stores bare keys, so the lookup
        // must strip them; otherwise `has_country_flag = "my_war_flag"` never previews its loc.
        let mut md = String::new();
        append_localisation(
            &mut md,
            &PositionElement::Leaf {
                key: "has_country_flag".to_string(),
                value: "\"my_war_flag\"".to_string(),
            },
            &loc_map_with(&[("my_war_flag", "War Flag")]),
            false,
        );
        assert!(md.contains("War Flag"), "got: {}", md);
        assert!(md.contains("**Localisation**"), "got: {}", md);
    }

    #[test]
    fn test_append_localisation_unquoted_still_works() {
        let mut md = String::new();
        append_localisation(
            &mut md,
            &PositionElement::Leaf {
                key: "name".to_string(),
                value: "my_idea".to_string(),
            },
            &loc_map_with(&[("my_idea", "My Idea")]),
            false,
        );
        assert!(md.contains("My Idea"), "got: {}", md);
    }

    #[test]
    fn test_append_localisation_strips_quoted_definition_key() {
        let mut md = String::new();
        append_localisation(
            &mut md,
            &PositionElement::Leaf {
                key: "\"my_great_idea\"".to_string(),
                value: String::new(),
            },
            &loc_map_with(&[
                ("my_great_idea", "Great Idea"),
                ("my_great_idea_desc", "It is great."),
            ]),
            false,
        );
        assert!(md.contains("Great Idea"), "got: {}", md);
        assert!(md.contains(r#"It is great\."#), "got: {}", md);
    }

    #[test]
    fn test_append_localisation_strips_quoted_leaf_value_variant() {
        let mut md = String::new();
        append_localisation(
            &mut md,
            &PositionElement::LeafValue {
                value: "\"my_war_flag\"".to_string(),
            },
            &loc_map_with(&[("my_war_flag", "War Flag")]),
            false,
        );
        assert!(md.contains("War Flag"), "got: {}", md);
    }

    #[test]
    fn test_append_localisation_quoted_case_insensitive() {
        let mut md = String::new();
        append_localisation(
            &mut md,
            &PositionElement::Leaf {
                key: "has_country_flag".to_string(),
                value: "\"MY_WAR_FLAG\"".to_string(),
            },
            &loc_map_with(&[("my_war_flag", "War Flag")]),
            false,
        );
        assert!(md.contains("War Flag"), "got: {}", md);
    }

    #[test]
    fn test_append_localisation_outer_whitespace_with_quotes() {
        let mut md = String::new();
        append_localisation(
            &mut md,
            &PositionElement::Leaf {
                key: "has_country_flag".to_string(),
                value: " \"my_war_flag\" ".to_string(),
            },
            &loc_map_with(&[("my_war_flag", "War Flag")]),
            false,
        );
        assert!(md.contains("War Flag"), "got: {}", md);
    }

    #[test]
    fn test_append_localisation_inner_whitespace_with_quotes() {
        let mut md = String::new();
        append_localisation(
            &mut md,
            &PositionElement::Leaf {
                key: "has_country_flag".to_string(),
                value: "\" my_war_flag \"".to_string(),
            },
            &loc_map_with(&[("my_war_flag", "War Flag")]),
            false,
        );
        assert!(md.contains("War Flag"), "got: {}", md);
    }

    #[test]
    fn test_append_localisation_mismatched_quote_not_stripped() {
        // Only a balanced pair of surrounding double-quotes is stripped. A single leading
        // or trailing quote stays verbatim and must not spuriously match the bare loc key.
        let loc = loc_map_with(&[("my_war_flag", "War Flag")]);
        for bad in [
            "\"my_war_flag",
            "my_war_flag\"",
            "\"my_war_flag'",
            "'my_war_flag\"",
        ] {
            let mut md = String::new();
            append_localisation(
                &mut md,
                &PositionElement::Leaf {
                    key: "has_country_flag".to_string(),
                    value: bad.to_string(),
                },
                &loc,
                false,
            );
            assert!(
                !md.contains("War Flag"),
                "mismatched quotes {bad:?} should not match, got: {}",
                md
            );
        }
    }

    #[test]
    fn test_append_localisation_empty_quoted_no_panic() {
        let mut md = String::new();
        append_localisation(
            &mut md,
            &PositionElement::Leaf {
                key: "has_country_flag".to_string(),
                value: "\"\"".to_string(),
            },
            &loc_map_with(&[("my_war_flag", "War Flag")]),
            false,
        );
        assert!(!md.contains("War Flag"), "got: {}", md);
        assert!(!md.contains("**Localisation**"), "got: {}", md);
    }

    #[test]
    fn test_append_localisation_missing_key_no_section() {
        let mut md = String::from("prefix");
        append_localisation(
            &mut md,
            &PositionElement::Leaf {
                key: "has_country_flag".to_string(),
                value: "\"unknown_flag\"".to_string(),
            },
            &loc_map_with(&[("my_war_flag", "War Flag")]),
            false,
        );
        assert_eq!(md, "prefix", "got: {}", md);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn definition_hover_shows_its_title_and_one_line_per_language() {
        use std::sync::Arc;

        use cwtools_localization::Lang;
        use tower_lsp::lsp_types::{TextDocumentIdentifier, TextDocumentPositionParams, Url};

        use crate::paths::{path_to_uri, workspace_prefix_of};

        const RULES: &str = r#"types = {
    type[goal] = {
        path = "game/common/goals"
        localisation = {
            ## primary
            name = name
        }
    }
}
goal = {
    name = localisation
    description = localisation
}
"#;
        const GOAL: &str =
            "my_goal = {\n    name = my_goal_name\n    description = my_goal_desc\n}\n";

        let workspace = tempfile::tempdir().expect("tempdir");
        let backend = crate::testing::test_backend();
        {
            let mut config = backend.state.config.write();
            config.workspace_roots = vec![workspace.path().to_path_buf()];
            config.refresh_roots();
            config.workspace_prefix = Some(workspace_prefix_of(&path_to_uri(workspace.path())));
        }
        let table = cwtools_string_table::string_table::StringTable::new();
        let rules = cwtools_parser::parser::parse_string(RULES, &table);
        backend.state.rules.write().ruleset = Some(Arc::new(
            cwtools_rules::rules_converter::ast_to_ruleset(&rules, &table),
        ));
        let uri = path_to_uri(&workspace.path().join("common/goals/goals.txt"));
        let parsed = cwtools_parser::parser::parse_string(GOAL, &backend.state.string_table);
        crate::testing::open_document(&backend, &uri, GOAL);
        backend.index_parsed_file(&uri, &parsed, Some(1));
        {
            let mut loc = backend.state.loc_text.write();
            let en = "file:///mod/localisation/english/replace/goals_l_english.yml";
            loc.insert(
                Arc::from("my_goal_name"),
                en,
                Lang::English,
                "Goal Title".into(),
            );
            loc.insert(
                Arc::from("my_goal_desc"),
                en,
                Lang::English,
                "Mod text".into(),
            );
            loc.insert_fallback(&Arc::from("my_goal_desc"), Lang::English, "Base text");
            let fr = "file:///mod/localisation/french/goals_l_french.yml";
            loc.insert(Arc::from("my_goal_desc"), fr, Lang::French, "Texte".into());
        }

        let hover = backend
            .hover_impl(HoverParams {
                text_document_position_params: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier {
                        uri: Url::parse(&uri).expect("document uri"),
                    },
                    position: Position::new(0, 2),
                },
                work_done_progress_params: Default::default(),
            })
            .await
            .expect("hover request")
            .expect("a hover on the definition key");
        let HoverContents::Markup(content) = hover.contents else {
            panic!("expected Markdown hover");
        };
        let md = content.value;
        assert!(md.contains("Goal Title"), "title missing: {md}");
        assert_eq!(md.matches("Mod text").count(), 1, "got: {md}");
        assert!(!md.contains("Base text"), "base game text shown: {md}");
        assert!(md.contains("Texte"), "French line missing: {md}");
    }

    #[test]
    fn type_reference_titled_by_its_own_name_shows_it_once() {
        let backend = crate::testing::test_backend();
        let table = cwtools_string_table::string_table::StringTable::new();
        let rules = cwtools_parser::parser::parse_string(
            "types = { type[building] = { path = \"game/common/buildings\" \
             localisation = { ## required\n name = \"$\" } } }",
            &table,
        );
        backend.state.rules.write().ruleset = Some(std::sync::Arc::new(
            cwtools_rules::rules_converter::ast_to_ruleset(&rules, &table),
        ));
        *backend.state.loc_text.write() = loc_map_with(&[("arms_factory", "Military Factory")]);

        let mut md = String::new();
        backend.append_hover_localisation(
            &mut md,
            "file:///unused.txt",
            Position::new(0, 0),
            &PositionElement::Leaf {
                key: "type".to_string(),
                value: "arms_factory".to_string(),
            },
            Some(("building", "arms_factory")),
        );
        assert_eq!(md.matches("Military Factory").count(), 1, "got: {md}");
    }
}

#[cfg(test)]
mod indexed_assignment_hover_tests {
    use super::*;

    #[test]
    fn labels_multiple_assignments_as_indexed_candidates() {
        let mut md = String::from("Variable");
        append_indexed_variable_values(&mut md, &["1".into(), "2".into()], false);
        assert_eq!(
            md,
            "Variable\n\nIndexed assignment values (2 indexed): `1`, `2`"
        );
        assert!(!md.contains("Set to:"));
    }

    #[test]
    fn empty_values_do_not_add_a_section() {
        let mut md = String::from("Variable");
        append_indexed_variable_values(&mut md, &[], false);
        assert_eq!(md, "Variable");
    }

    /// Hover reads the values back from the index the scan builds, so a sixth
    /// distinct assignment is what makes the truncation note appear.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn hover_lists_five_indexed_assignments_and_notes_the_rest() {
        use std::sync::Arc;

        use tower_lsp::lsp_types::{TextDocumentIdentifier, TextDocumentPositionParams, Url};

        use crate::paths::{path_to_uri, workspace_prefix_of};

        const RULES: &str = r#"types = { type[foo] = { path = "game/common/foo" } }
foo = { alias_name[effect] = alias_match_left[effect] }
alias[effect:set_variable] = {
    var = value_set[variable]
    value = int_variable_field
}
alias[effect:check_var] = value[variable]
"#;
        const SCRIPT: &str = concat!(
            "my_foo = {\n",
            "    set_variable = { var = my_var value = 1 }\n",
            "    set_variable = { var = my_var value = 2 }\n",
            "    set_variable = { var = my_var value = 3 }\n",
            "    set_variable = { var = my_var value = 4 }\n",
            "    set_variable = { var = my_var value = 5 }\n",
            "    set_variable = { var = my_var value = 6 }\n",
            "    check_var = my_var\n",
            "}\n",
        );

        let workspace = tempfile::tempdir().expect("tempdir");
        let backend = crate::testing::test_backend();
        {
            let mut config = backend.state.config.write();
            config.workspace_roots = vec![workspace.path().to_path_buf()];
            config.refresh_roots();
            config.workspace_prefix = Some(workspace_prefix_of(&path_to_uri(workspace.path())));
        }
        let table = cwtools_string_table::string_table::StringTable::new();
        let rules = cwtools_parser::parser::parse_string(RULES, &table);
        let ruleset = cwtools_rules::rules_converter::ast_to_ruleset(&rules, &table);
        let var_effects = cwtools_info::variable_defining_effects(&ruleset);
        backend
            .state
            .info_service
            .write()
            .update_ruleset_data(var_effects);
        backend.state.rules.write().ruleset = Some(Arc::new(ruleset));
        let uri = path_to_uri(&workspace.path().join("common/foo/foo.txt"));
        let parsed = cwtools_parser::parser::parse_string(SCRIPT, &backend.state.string_table);
        crate::testing::open_document(&backend, &uri, SCRIPT);
        backend.index_parsed_file(&uri, &parsed, Some(1));

        let hover = backend
            .hover_impl(HoverParams {
                text_document_position_params: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier {
                        uri: Url::parse(&uri).expect("document uri"),
                    },
                    position: Position::new(7, 17),
                },
                work_done_progress_params: Default::default(),
            })
            .await
            .expect("hover request")
            .expect("a hover on the variable reference");
        let HoverContents::Markup(content) = hover.contents else {
            panic!("expected Markdown hover");
        };
        let md = content.value;
        assert!(
            md.contains(
                "Indexed assignment values (5 shown; more indexed values exist): \
                 `1`, `2`, `3`, `4`, `5`"
            ),
            "got: {md}"
        );
        assert!(!md.contains("`6`"), "a dropped value is still listed: {md}");
        assert!(!md.contains("Set to:"), "got: {md}");
    }
}

#[cfg(test)]
mod cwt_enum_hover_tests {
    use super::*;

    #[test]
    fn enum_samples_account_for_utf8_and_markdown_escape_bytes() {
        for second in ["é".repeat(128), "*".repeat(129)] {
            let mut md = String::new();
            append_cwt_enum_samples(&mut md, &["first".into(), second]);
            assert_eq!(md, "\n\nShowing 1 of 2 values: first");
        }
        let mut md = String::new();
        append_cwt_enum_samples(&mut md, &["é".repeat(129)]);
        assert_eq!(
            md,
            "\n\nShowing 0 of 1 value (no complete value fits the preview)."
        );

        let mut md = String::new();
        let exact = "é".repeat(128);
        append_cwt_enum_samples(&mut md, &[exact.clone(), "extra".into()]);
        assert_eq!(md, format!("\n\nShowing 1 of 2 values: {exact}"));
    }
}
