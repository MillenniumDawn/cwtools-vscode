//! Rename for the names that script sets, in the scripts and in the texts of every language.

use cwtools_info::TypeIndex;
use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;

use super::uses::{Finder, PlaceKind, SetName, in_word};
use crate::Backend;
use crate::lines::DocLines;
use crate::navigation::goto::is_no_name;
use crate::navigation::rename::{RenameRequestSnapshot, rename_error};

/// Whether script may complete `pattern`, such as `my_[TYPE]_flag`, to `name`.
fn may_become(pattern: &str, name: &str) -> bool {
    let before = pattern
        .split_once(['[', '$'])
        .map_or("", |(start, _)| start);
    let after = pattern.rsplit_once([']', '$']).map_or("", |(_, end)| end);
    let fits = |part: Option<&str>, expected: &str| {
        part.is_some_and(|part| part.eq_ignore_ascii_case(expected))
    };
    !(before.is_empty() && after.is_empty())
        && name.len() >= before.len() + after.len()
        && fits(name.get(..before.len()), before)
        && fits(name.get(name.len() - after.len()..), after)
}

impl SetName {
    /// The word that the cursor at `pos` is on, or the next one: in `global.my_name` it can
    /// be on `global`.
    pub(in crate::navigation) fn range_at(&self, lines: &DocLines, pos: Position) -> Option<Range> {
        let line = lines.line(pos.line);
        let ranges = self.words(line).map(|at| {
            let col = line[..at].chars().count() as u32;
            lines.token_range(pos.line, col, &self.name)
        });
        ranges.into_iter().find(|range| pos <= range.end)
    }

    /// `my_flag_` for `my_flag_GER`, which the game makes of `my_flag_@ROOT`.
    fn before_tag(&self, index: &TypeIndex) -> Option<&str> {
        let at = self.name.len().checked_sub(3)?;
        let (stem, tag) = self.name.split_at_checked(at)?;
        let has_tag = index.complex_enum_values.contains("country_tags", tag);
        (has_tag && !stem.is_empty()).then_some(stem)
    }

    /// Another name that the game or the script may turn into this one.
    fn made_from<'a>(&self, index: &'a TypeIndex) -> Option<&'a str> {
        // `my_flag_@ROOT` is indexed as `my_flag_` or `my_flag_@`.
        let without_tag = self.before_tag(index);
        let makes_it = |known: &&str| {
            may_become(known, &self.name)
                || without_tag
                    .is_some_and(|stem| known.eq_ignore_ascii_case(stem) || may_become(known, stem))
        };
        if self.is_variable() {
            let mut names = index.var_index.names().map(String::as_str);
            return names.find(makes_it);
        }
        let names = (self.sets.iter()).flat_map(|set| index.value_set_values.values(set));
        names
            .map(|known| known.trim_end_matches('@'))
            .find(makes_it)
    }
}

impl Backend {
    /// The name under the cursor if Rename can change it: script has to set it, and nothing
    /// may use it that a rename does not reach.
    pub(in crate::navigation) async fn set_name_to_rename(
        &self,
        uri: &str,
        pos: Position,
        logical_path: &str,
    ) -> Result<Option<SetName>> {
        let Some((name, true)) = self.set_name_target(uri, pos, logical_path).await else {
            return Ok(None);
        };
        if self.game_uses(&name) {
            let message = format!("the game uses '{}' as well", name.name);
            return Err(rename_error(message));
        }
        let info = self.state.info_service.read();
        if let Some(source) = name.made_from(&info.type_index) {
            let message = format!("script also makes '{}' from '{source}'", name.name);
            return Err(rename_error(message));
        }
        Ok(Some(name))
    }

    /// Whether the rules or the files of the base game have the name, or a text for it.
    fn game_uses(&self, name: &SetName) -> bool {
        let key = name.name.to_lowercase();
        if self.state.loc_locations.read().has_fallback(&key) {
            return true;
        }
        let Some(ruleset) = self.state.rules.read().ruleset.clone() else {
            return false;
        };
        let info = self.state.info_service.read();
        let index = &info.type_index;
        if name.is_variable() {
            return ruleset.is_builtin_variable_base(&name.name)
                || index.var_index.is_vanilla(&name.name);
        }
        name.sets.iter().any(|set| {
            let files = index.value_set_values.files_with(set, &name.name);
            ruleset.value_set_lookup(set, &name.name) == Some(true)
                || files.iter().any(|file| file.starts_with('<'))
        })
    }

    pub(in crate::navigation) async fn rename_set_name(
        &self,
        uri: &str,
        name: SetName,
        new_name: &str,
        snapshot: &RenameRequestSnapshot,
    ) -> Result<Option<WorkspaceEdit>> {
        self.check_new_set_name(&name, new_name)?;
        let old = name.name.clone();
        let stem = {
            let info = self.state.info_service.read();
            name.before_tag(&info.type_index).map(str::to_string)
        };
        let stem_finder = stem.clone().and_then(|stem| {
            let sets = name.sets.clone();
            Finder::new(self, SetName { name: stem, sets })
        });
        let Some(finder) = Finder::new(self, name) else {
            return Ok(None);
        };
        let mut uris = self.script_uris();
        uris.extend(self.loc_file_uris().await);
        let files = self
            .scan_workspace_texts(uris, move |uri, text| {
                let mut places = finder.places(uri, text);
                let stems = stem_finder.iter().flat_map(|stem| stem.places(uri, text));
                let completed = stems.filter(|(_, kind)| *kind == PlaceKind::Completed);
                places.extend(completed.map(|(range, _)| (range, PlaceKind::Stem)));
                vec![(uri.to_string(), places)]
            })
            .await?;
        let has = |wanted| {
            let mut kinds = files.iter().flat_map(|(_, places)| places);
            kinds.any(|(_, kind)| *kind == wanted)
        };
        if let Some(stem) = stem.filter(|_| has(PlaceKind::Stem)) {
            return Err(rename_error(format!(
                "script also reads '{old}' as '{stem}@...'"
            )));
        }
        if let Some((uri, line)) = files.iter().find_map(|(uri, places)| {
            let place = places.iter().find(|(_, kind)| *kind == PlaceKind::Unknown);
            place.map(|(range, _)| (uri, range.start.line + 1))
        }) {
            let prefix = self.state.config.read().workspace_prefix.clone();
            let path = crate::paths::logical_path_from_uri(uri, &prefix);
            return Err(rename_error(format!(
                "'{old}' is in line {line} of {path} too, and no rule says what it is there"
            )));
        }
        if has(PlaceKind::Completed) {
            return Err(rename_error(format!(
                "the game completes '{old}' with what follows its '@', and that name may be used \
                 elsewhere"
            )));
        }
        if has(PlaceKind::Text) {
            if has(PlaceKind::Other) {
                return Err(rename_error(format!(
                    "something else is called '{old}' too, and both show the same text"
                )));
            }
            if !old.eq_ignore_ascii_case(new_name)
                && self.is_known_loc_key(&new_name.to_lowercase())
            {
                return Err(rename_error(format!(
                    "localisation key '{new_name}' already exists"
                )));
            }
        }
        let edits = |places: Vec<(Range, PlaceKind)>| -> Vec<TextEdit> {
            (places.into_iter())
                .filter(|(_, kind)| kind.is_the_name())
                .map(|(range, _)| TextEdit::new(range, new_name.to_string()))
                .collect()
        };
        let by_uri: Vec<_> = (files.into_iter())
            .map(|(uri, places)| (uri, edits(places)))
            .filter(|(_, edits)| !edits.is_empty())
            .collect();
        if by_uri.is_empty() {
            return Ok(None);
        }
        if let Some(refused) = self.first_refused_edit_target(&by_uri, uri) {
            return Err(refused);
        }
        Ok(Some(self.build_workspace_edit(by_uri, snapshot)?))
    }

    /// Whether `word` is a scope of its own, such as `owner` or a country tag.
    fn leads_to_a_scope(&self, word: &str) -> bool {
        let rules = self.state.rules.read();
        let links = rules.ruleset.as_ref().map(|ruleset| &ruleset.scope_links);
        let info = self.state.info_service.read();
        let tags = &info.type_index.complex_enum_values;
        word.eq_ignore_ascii_case("global")
            || links.is_some_and(|links| links.contains(&word.to_lowercase()))
            || tags.contains("country_tags", word)
    }

    fn check_new_set_name(&self, name: &SetName, new_name: &str) -> Result<()> {
        // A dot leads to another scope, but it can be part of a flag.
        let is_flag = name.sets.iter().any(|set| set.ends_with("_flag"));
        let may_hold = |c: char| in_word(c) || (is_flag && c == '.');
        if new_name.bytes().all(|byte| byte.is_ascii_digit()) || !new_name.chars().all(may_hold) {
            return Err(rename_error(
                "replacement name must be letters, digits and underscores",
            ));
        }
        if new_name.eq_ignore_ascii_case(&name.name) {
            return Ok(());
        }
        if is_no_name(new_name) || self.leads_to_a_scope(new_name) {
            return Err(rename_error(format!(
                "'{new_name}' means something else in script"
            )));
        }
        let new = SetName {
            name: new_name.to_string(),
            sets: name.sets.clone(),
        };
        if self.game_uses(&new) || new.is_set(&self.state.info_service.read()) {
            return Err(rename_error(format!("'{new_name}' already exists")));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::may_become;

    #[test]
    fn a_pattern_becomes_the_names_with_its_fixed_ends() {
        for (pattern, name, expected) in [
            ("[TYPE]_talks", "peace_talks", true),
            ("[TYPE]_talks", "peace_talks_2", false),
            ("met_[TAG]", "MET_GER", true),
            ("met_[TAG]", "me", false),
            ("a_[TAG]_and_$OTHER$_b", "a_GER_and_FRA_b", true),
            ("a_[TAG]_b", "a_b", false),
            ("[TYPE]", "peace_talks", false),
            ("peace_talks", "peace_talks", false),
        ] {
            assert_eq!(may_become(pattern, name), expected, "{pattern} to {name}");
        }
    }
}
