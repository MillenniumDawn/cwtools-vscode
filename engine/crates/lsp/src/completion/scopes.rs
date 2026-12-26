//! Scopes as completions: the words that name one, such as `ROOT` and `owner`, and the names that
//! links find in the data, such as `GER` and `mio:ORG`.

use std::borrow::Cow;
use std::sync::LazyLock;

use tower_lsp::lsp_types::{CompletionItem, CompletionItemKind, InsertTextFormat};

use cwtools_game::scope_engine::{SCOPE_ANY, SCOPE_INVALID, ScopeId};
use cwtools_game::scope_registry::{DataSource, ScopeRegistry};
use cwtools_info::InfoService;
use cwtools_rules::rules_types::{LinkInput, NewField, RuleSet};
use cwtools_validation::scope_matches_required;

use super::builders::{BuildFilter, Candidate, enum_values_for, instance_names, value_set_names};
use super::filter::kind_prefix;
use super::scope_names::scope_prelude;

/// Stellaris reads `event_target:my_target` as well, but its rules have no link that says so.
static EVENT_TARGET: LazyLock<LinkInput> = LazyLock::new(|| LinkInput {
    name: "event_target".to_string(),
    input_scopes: Vec::new(),
    output_scope: None,
    prefix: Some("event_target:".to_string()),
    from_data: true,
    data_source: ["value[event_target]", "value[global_event_target]"]
        .map(String::from)
        .to_vec(),
    is_value: false,
});

/// The links whose names come from the data.
pub(super) fn data_links(ruleset: &RuleSet) -> impl Iterator<Item = &LinkInput> {
    let links = ruleset.link_inputs.iter().filter(|link| link.from_data);
    let is_known = links
        .clone()
        .any(|link| link.data_source.contains(&EVENT_TARGET.data_source[0]));
    links.chain((!is_known).then(|| &*EVENT_TARGET))
}

/// The links whose names stand behind `prefix`, as those of `mio:` do.
pub(super) fn links_with<'a>(
    ruleset: &'a RuleSet,
    prefix: &'a str,
) -> impl Iterator<Item = &'a LinkInput> {
    let is_typed = |known: &str| known.eq_ignore_ascii_case(prefix);
    data_links(ruleset).filter(move |link| link.prefix.as_deref().is_some_and(is_typed))
}

/// Whether the names of `link` are variables, as those of `var:` are.
pub(super) fn finds_variables(link: &LinkInput) -> bool {
    link.data_source
        .iter()
        .any(|source| source == "value[variable]")
}

/// What the scopes at the cursor are looked up in.
#[derive(Clone, Copy)]
pub(super) struct Scopes<'a, 'r> {
    pub(super) ruleset: &'a RuleSet,
    pub(super) info: &'a InfoService,
    pub(super) language: &'r str,
    pub(super) registry: Option<&'r ScopeRegistry>,
    /// The scope at the cursor.
    pub(super) current: Option<ScopeId>,
}

/// What can stand at the cursor.
#[derive(Clone, Copy)]
struct Place<'f> {
    opens_block: bool,
    /// Whether a scope stands in front, as in `ROOT.owner`.
    follows_scope: bool,
    /// Whether a name from the data fits, or only a word in front of a variable: `ROOT.treasury`.
    takes_names: bool,
    /// The scopes that the field takes, none of them for any.
    required: &'f [String],
}

impl<'a> Scopes<'a, '_> {
    /// Offer the scopes that `field` takes, or without a field the ones that open a block.
    pub(super) fn push(
        &self,
        items: &mut Vec<CompletionItem>,
        field: Option<&NewField>,
        flt: &mut BuildFilter<'a>,
    ) {
        // What can follow a scope or a prefix only shows once that is typed.
        flt.skip();
        let required = match field {
            Some(NewField::ScopeField(scopes)) => scopes,
            Some(NewField::ScopeGroupField(group)) => {
                // A group that the rules do not define leaves nothing to offer.
                let Some(scopes) = self.ruleset.scope_group_members(group) else {
                    return;
                };
                scopes
            }
            _ => &[],
        };
        let place = Place {
            opens_block: field.is_none(),
            follows_scope: flt.follows_scope(),
            // The game looks up a scope behind an `@`, and leaves a tag there as written.
            takes_names: !flt.is_behind_at()
                && matches!(
                    field,
                    None | Some(NewField::ScopeField(_) | NewField::ScopeGroupField(_))
                ),
            required,
        };
        if flt.typed_prefix().is_empty() {
            self.push_words(items, place);
        }
        self.push_names(items, place, flt);
    }

    fn push_words(&self, items: &mut Vec<CompletionItem>, place: Place) {
        // They are few and close at hand, so ahead of the many names that can stand there too.
        let rank = if place.opens_block {
            "0_"
        } else if place.takes_names {
            kind_prefix(CompletionItemKind::VALUE)
        } else {
            // In front of the variables, but behind the things that a field is really for.
            "7_ "
        };
        let prelude = scope_prelude(self.language).iter();
        let mut words: Vec<_> = prelude.map(|word| (word.to_string(), rank)).collect();
        for link in &self.ruleset.link_inputs {
            if !link.from_data && link.prefix.is_none() && self.fits(link, place) {
                // After a scope, the one at the cursor does not matter.
                let is_usable = place.follows_scope || self.leads_on(link);
                let rank = if is_usable { rank } else { "z_" };
                words.push((link.name.to_ascii_lowercase(), rank));
            }
        }
        items.extend(words.into_iter().map(|(word, rank)| CompletionItem {
            kind: Some(CompletionItemKind::VALUE),
            detail: Some("scope".to_string()),
            ..scope_item(&word, rank, place.opens_block)
        }));
    }

    /// The names that links find in the data.
    fn push_names(&self, items: &mut Vec<CompletionItem>, place: Place, flt: &mut BuildFilter<'a>) {
        let mut names = Vec::new();
        for link in data_links(self.ruleset).filter(|link| self.fits(link, place)) {
            // A character passes for a country, but nobody looks for one where a country goes.
            if self.is_meant(link, place) == Some(false) {
                continue;
            }
            let Some(prefix) = self.shown_prefix(link, place, flt) else {
                continue;
            };
            // A block can open with any of too many to list before one is started.
            if prefix.is_empty() && place.opens_block && flt.has_nothing_typed() {
                continue;
            }
            for source in link.data_source.iter().filter_map(|s| DataSource::parse(s)) {
                let rank = self.name_rank(link, &source, place);
                for name in self.names_in(&source) {
                    if !flt.admit_parts(&[prefix, &name]) {
                        continue;
                    }
                    names.push(Candidate {
                        prefix: rank,
                        label: match prefix {
                            "" => name,
                            _ => format!("{prefix}{name}").into(),
                        },
                        source: link.name.as_str(),
                    });
                }
            }
        }
        flt.keep_best(&mut names, items);
        items.extend(names.into_iter().map(|name| CompletionItem {
            kind: Some(CompletionItemKind::REFERENCE),
            detail: Some(format!("{} scope", name.source)),
            ..scope_item(&name.label, name.prefix, place.opens_block)
        }));
    }

    fn names_in<'n>(&self, source: &'n DataSource) -> Box<dyn Iterator<Item = Cow<'a, str>> + 'n>
    where
        'a: 'n,
    {
        match source {
            DataSource::Type(t) => Box::new(instance_names(self.info, t)),
            DataSource::Enum(e) => {
                let listed = enum_values_for(self.ruleset, e).iter().map(String::as_str);
                let collected = self.info.type_index.complex_enum_members(e);
                Box::new(listed.chain(collected).map(Cow::Borrowed))
            }
            DataSource::ValueSet(set) => value_set_names(self.ruleset, self.info, set, false),
        }
    }

    /// The sort prefix for the names that `link` finds in `source`.
    fn name_rank(&self, link: &LinkInput, source: &DataSource, place: Place) -> &'static str {
        if !self.leads_on(link) {
            return "z_";
        }
        let is_meant = self.is_meant(link, place).is_some();
        match source {
            // A country tag goes in front of the effects and triggers that start with it.
            DataSource::Enum(_) if place.opens_block => kind_prefix(CompletionItemKind::KEYWORD),
            DataSource::Enum(_) if is_meant => kind_prefix(CompletionItemKind::ENUM_MEMBER),
            _ if is_meant => kind_prefix(CompletionItemKind::REFERENCE),
            // Behind the variables, which are meant far more often where both can stand.
            _ => "8_",
        }
    }

    /// The scope that `link` leads to, if the rules know it.
    fn output(&self, link: &LinkInput) -> Option<ScopeId> {
        let output = self.registry?.id_of(link.output_scope.as_deref()?)?;
        (output != SCOPE_ANY).then_some(output)
    }

    /// Whether `place` names the scope that `link` leads to. `None` if either can be any scope.
    fn is_meant(&self, link: &LinkInput, place: Place) -> Option<bool> {
        let (registry, output) = self.registry.zip(self.output(link))?;
        let required = place.required.iter();
        let mut named = required.filter_map(|scope| registry.id_of(scope));
        let takes_any = place.required.is_empty() || named.clone().any(|scope| scope == SCOPE_ANY);
        (!takes_any).then(|| named.any(|scope| scope == output))
    }

    /// Whether `link` can be followed from the scope at the cursor.
    fn leads_on(&self, link: &LinkInput) -> bool {
        self.registry
            .zip(self.current)
            .is_none_or(|(registry, current)| {
                scope_matches_required(current, registry, &link.input_scopes)
            })
    }

    /// Whether what `link` leads to can stand at `place`.
    fn fits(&self, link: &LinkInput, place: Place) -> bool {
        if place.takes_names && link.is_value {
            return false;
        }
        // `global` only starts the name of a variable.
        let starts_a_variable = self.output(link) == Some(SCOPE_INVALID);
        if starts_a_variable && (place.opens_block || place.follows_scope) {
            return false;
        }
        self.registry
            .zip(self.output(link))
            .is_none_or(|(registry, output)| {
                scope_matches_required(output, registry, place.required)
            })
    }

    /// What to show in front of the names of `link`. `None` where they do not complete what is
    /// typed.
    fn shown_prefix<'l>(
        &self,
        link: &'l LinkInput,
        place: Place,
        flt: &BuildFilter,
    ) -> Option<&'l str> {
        let prefix = link.prefix.as_deref().unwrap_or("");
        let typed = flt.typed_prefix();
        if !typed.is_empty() {
            return typed.eq_ignore_ascii_case(prefix).then_some(prefix);
        }
        if place.follows_scope {
            // `var:ROOT.target` is a variable of ROOT.
            return (finds_variables(link) && flt.agrees_with(prefix)).then_some("");
        }
        // Scripts make up a great many names, and names that lead anywhere can stand everywhere, so
        // both wait for their prefix.
        let mut sources = link.data_source.iter();
        let is_made_up = sources.any(|source| source.starts_with("value["));
        let waits = is_made_up || self.output(link).is_none();
        (place.takes_names && (!waits || flt.agrees_with(prefix))).then_some(prefix)
    }
}

fn scope_item(label: &str, rank: &str, opens_block: bool) -> CompletionItem {
    // `queue^`, `opinion@` and `sabotaged_` are only the start of a name.
    let opens_block = opens_block && !label.ends_with(['^', '@', '_']);
    CompletionItem {
        label: label.to_string(),
        insert_text: opens_block.then(|| format!("{label} = {{\n\t$0\n}}")),
        insert_text_format: opens_block.then_some(InsertTextFormat::SNIPPET),
        sort_text: Some(format!("{rank}{label}")),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;

    use cwtools_game::constants::Game;
    use cwtools_parser::parser::parse_string;
    use cwtools_rules::rules_converter::ast_to_ruleset;
    use cwtools_rules::rules_types::{NewRule, RootRule, RuleType};
    use cwtools_string_table::string_table::StringTable;

    use super::*;
    use crate::completion::{
        CONTEXT_CAP, CONTEXT_COMPLETE_THRESHOLD, ValueCompletionSets, completions_from_rules,
        prepare_context_items, value_completions,
    };

    const HOI4: &str = "
        scopes = {
            country = { aliases = { country } }
            character = { aliases = { character } is_subscope_of = { country } }
            state = { aliases = { state } }
            organization = { aliases = { organization } }
        }
        links = {
            owner = { output_scope = country input_scopes = state }
            capital_scope = { output_scope = state input_scopes = country }
            global = { output_scope = invalid }
            country = { output_scope = country from_data = yes data_source = enum[tag] }
            character = { output_scope = character from_data = yes data_source = enum[person] }
            state = { output_scope = state from_data = yes data_source = enum[state_id] }
            mio = {
                output_scope = organization
                input_scopes = country
                prefix = mio:
                from_data = yes
                data_source = enum[mio_name]
            }
            var = { prefix = var: from_data = yes data_source = value[variable] }
            event_target = {
                prefix = event_target:
                from_data = yes
                data_source = value[event_target]
            }
            token = { prefix = token: from_data = yes data_source = enum[size] }
        }
        enums = {
            enum[tag] = { FRA GER }
            enum[person] = { FRA_anne }
            enum[state_id] = { 1 12 }
            enum[mio_name] = { FRA_motors }
            enum[size] = { fair good }
        }
        block = { alias_name[effect] = alias_match_left[effect] }
        fields = {
            country = scope[country]
            character = scope[character]
            state = scope[state]
            organization = scope[organization]
            any = scope_field
            amount = variable_field
            amount = enum[size]
        }
        alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }
        alias[effect:FRA_reform] = yes
        alias[effect:add_power] = int";

    struct Fixture {
        language: &'static str,
        ruleset: RuleSet,
        registry: ScopeRegistry,
        info: InfoService,
    }

    impl Fixture {
        fn new(language: &'static str, rules: &str, variables: &[&str], targets: &[&str]) -> Self {
            let table = StringTable::new();
            let parsed = parse_string(rules, &table);
            assert!(parsed.errors.is_empty(), "rules fixture must parse");
            let ruleset = ast_to_ruleset(&parsed, &table);
            let registry =
                ScopeRegistry::from_config(&ruleset.scope_inputs, &ruleset.link_inputs, Game::Hoi4);
            let mut info = InfoService::new();
            let counted = |names: &[&str]| names.iter().map(|name| (name.to_string(), 1)).collect();
            info.variable_counts = counted(variables);
            info.event_target_counts = counted(targets);
            Self {
                language,
                ruleset,
                registry,
                info,
            }
        }

        fn rules_of(&self, block: &str) -> &[NewRule] {
            let rules = self.ruleset.root_rules.iter().find_map(|root| match root {
                RootRule::TypeRule(name, (RuleType::NodeRule { rules, .. }, _))
                    if name == block =>
                {
                    Some(rules)
                }
                _ => None,
            });
            rules.expect("a block")
        }

        /// What a block in the scope of a country offers for the `typed` key, best first.
        fn in_block(&self, typed: &str) -> Vec<CompletionItem> {
            respond(
                completions_from_rules(
                    self.rules_of("block"),
                    &self.ruleset,
                    &self.info,
                    self.language,
                    &HashSet::new(),
                    &Default::default(),
                    Some(&self.registry),
                    self.registry.id_of("country"),
                    typed,
                ),
                typed,
            )
        }

        /// What the field `key` offers for the `typed` value, best first.
        fn as_value(&self, key: &str, typed: &str) -> Vec<CompletionItem> {
            let is_field = |rule: &&NewRule| {
                let RuleType::LeafRule { left, .. } = &rule.0 else {
                    return false;
                };
                matches!(left, NewField::SpecificField(name) if name == key)
            };
            let rules: Vec<_> = self.rules_of("fields").iter().filter(is_field).collect();
            let rules: Vec<_> = rules.into_iter().cloned().collect();
            assert!(!rules.is_empty(), "a rule for {key}");
            let sets = ValueCompletionSets {
                modifier_keys: &HashSet::new(),
                modifier_scopes: &Default::default(),
                loc_keys: &HashSet::new(),
                constants: &[],
            };
            let scope = self.registry.id_of("country");
            respond(
                value_completions(
                    &rules,
                    &self.ruleset,
                    &self.info,
                    Some(&self.registry),
                    self.language,
                    sets,
                    scope,
                    typed,
                ),
                typed,
            )
        }
    }

    fn respond(built: (Vec<CompletionItem>, usize), typed: &str) -> Vec<CompletionItem> {
        let (items, dropped) = built;
        let (threshold, cap) = (CONTEXT_COMPLETE_THRESHOLD, CONTEXT_CAP);
        // One more, so that the list is always filtered and in order.
        prepare_context_items(items, dropped + 1, typed, true, threshold, cap).0
    }

    fn labels(items: &[CompletionItem]) -> Vec<&str> {
        items.iter().map(|item| item.label.as_str()).collect()
    }

    #[test]
    fn a_scope_opens_a_block() {
        let hoi4 = Fixture::new("hoi4", HOI4, &["global.host", "host"], &["guest"]);
        let words = ["FROM", "PREV", "ROOT", "THIS", "capital_scope"];
        let effects = ["FRA_reform", "add_power"];
        let names = [
            "mio:FRA_motors",
            "token:fair",
            "token:good",
            "event_target:guest",
            "var:global.host",
            "var:host",
        ];
        // Tags and states are too many to list before one is started. `owner` starts from a state.
        let all = [&words[..], &effects, &names, &["owner"]].concat();
        assert_eq!(labels(&hoi4.in_block("")), all);

        for (typed, want) in [
            (
                "FR",
                &["FROM", "FRA", "FRA_anne", "FRA_reform", "mio:FRA_motors"][..],
            ),
            ("FRA", &["FRA", "FRA_anne", "FRA_reform", "mio:FRA_motors"]),
            ("1", &["1", "12"]),
            ("own", &["owner"]),
            // Names that can lead to any scope wait for their prefix.
            ("goo", &[]),
            ("tok", &["token:fair", "token:good"]),
        ] {
            assert_eq!(labels(&hoi4.in_block(typed)), want, "{typed:?}");
        }
        for item in hoi4.in_block("FRA") {
            let opened = format!("{} = {{\n\t$0\n}}", item.label);
            let is_effect = item.label == "FRA_reform";
            assert_eq!(item.insert_text == Some(opened), !is_effect, "{item:?}");
        }
    }

    #[test]
    fn a_field_offers_the_scopes_it_takes() {
        let hoi4 = Fixture::new("hoi4", HOI4, &["host"], &["guest"]);
        let words = ["FROM", "PREV", "ROOT", "THIS"];
        let anything = ["event_target:guest", "token:fair", "token:good", "var:host"];
        for (field, first, last) in [
            // `FRA_anne` passes for a country, but is not what the field asks for.
            ("country", &["FRA", "GER"][..], &["owner"][..]),
            ("character", &["FRA_anne"], &[]),
            ("state", &["1", "12"], &[]),
            ("organization", &["mio:FRA_motors"], &[]),
        ] {
            let mut want = [first, &words, &anything, last].concat();
            if field == "state" {
                want.insert(6, "capital_scope");
            }
            assert_eq!(labels(&hoi4.as_value(field, "")), want, "{field}");
        }
        let items = hoi4.as_value("country", "FRA");
        assert_eq!(labels(&items), ["FRA"]);
        assert_eq!(items[0].insert_text, None);

        // In front of the variables, but behind what the field is for.
        let with_scope = ["fair", "good", "FROM", "PREV", "ROOT", "THIS"];
        let offered = hoi4.as_value("amount", "");
        assert!(labels(&offered).starts_with(&with_scope), "{offered:?}");
    }

    #[test]
    fn only_a_scope_or_a_variable_follows_a_scope() {
        let hoi4 = Fixture::new("hoi4", HOI4, &["host"], &["guest"]);
        let words = ["FROM", "PREV", "ROOT", "THIS", "capital_scope", "owner"];
        assert_eq!(labels(&hoi4.in_block("ROOT.")), words);
        assert_eq!(labels(&hoi4.in_block("PREV.cap")), ["capital_scope"]);
        assert!(hoi4.in_block("ROOT.add").is_empty());
        assert_eq!(labels(&hoi4.in_block("var:ROOT.ho")), ["host"]);
        assert_eq!(labels(&hoi4.as_value("country", "var:ROOT.ho")), ["host"]);
        assert!(hoi4.as_value("country", "ROOT.ho").is_empty());
        // Nor `fair`, which is for the field alone.
        let with_variable = [&words[..], &["host"]].concat();
        assert_eq!(labels(&hoi4.as_value("amount", "ROOT.")), with_variable);
    }

    #[test]
    fn only_the_names_of_a_link_follow_its_prefix() {
        let hoi4 = Fixture::new("hoi4", HOI4, &["global.host", "host"], &["guest"]);
        for (typed, want) in [
            ("mio:", &["mio:FRA_motors"][..]),
            ("MIO:fra", &["mio:FRA_motors"]),
            ("var:", &["var:global.host", "var:host"]),
            ("var:global.h", &["var:global.host"]),
            ("ROOT.var:h", &["var:host"]),
            ("event_target:g", &["event_target:guest"]),
        ] {
            assert_eq!(labels(&hoi4.in_block(typed)), want, "{typed:?}");
            // Nor do the variables that a field for a number takes.
            for field in ["any", "amount"] {
                let offered = hoi4.as_value(field, typed);
                assert_eq!(labels(&offered), want, "{field} = {typed:?}");
            }
        }
        // An organization is no country.
        assert!(hoi4.as_value("country", "mio:").is_empty());
    }

    #[test]
    fn an_index_follows_an_array() {
        let variables = ["fund", "global.host", "holders^0", "holders^fund"];
        let mut hoi4 = Fixture::new("hoi4", HOI4, &variables, &[]);
        let filled = ["ROOT.queue", "global.orgs"].map(String::from).to_vec();
        let filled = [("array".to_string(), filled)].into();
        let index = Arc::make_mut(&mut hoi4.info.type_index);
        index.value_set_values.merge_file("effects.txt", filled);

        // One name for all entries, whichever scope the array was filled in.
        let entries = ["global.orgs^", "holders^", "queue^"];
        for entry in entries {
            let typed = &entry[..entry.len() - 2];
            assert_eq!(labels(&hoi4.as_value("amount", typed)), [entry]);
            let items = hoi4.in_block(&format!("var:{typed}"));
            assert_eq!(labels(&items), [format!("var:{entry}")]);
            // The index comes before the block.
            assert_eq!(items[0].insert_text, None);
        }

        let words = ["FROM", "PREV", "ROOT", "THIS", "capital_scope"];
        let numbers = ["global", "fund", "global.host"];
        let index = [&["num"][..], &words, &numbers, &["owner"]].concat();
        for array in ["queue^", "ROOT.queue^", "var:queue^", "PREV.var:queue^"] {
            assert_eq!(labels(&hoi4.as_value("amount", array)), index, "{array}");
        }
        assert_eq!(labels(&hoi4.in_block("var:queue^")), index);
        assert_eq!(labels(&hoi4.as_value("country", "var:queue^fu")), ["fund"]);
        assert_eq!(labels(&hoi4.as_value("amount", "queue^PREV.fu")), ["fund"]);
    }

    #[test]
    fn a_trigger_can_follow_a_scope_where_the_rules_say_so() {
        let rules = "
            scopes = {
                character = { aliases = { character } }
                value = { aliases = { value } }
            }
            links = {
                liege = { output_scope = character }
                age = { output_scope = value type = value }
                scope = { prefix = scope: from_data = yes data_source = value[event_target] }
            }
            block = { alias_name[trigger] = alias_match_left[trigger] }
            alias[trigger:scope_field] = { alias_name[trigger] = alias_match_left[trigger] }
            alias[trigger:scope_field] = value_field
            alias[trigger:gold] = value_field";
        let mut fixture = Fixture::new("stellaris", rules, &[], &[]);
        // Saved with another effect than `save_event_target_as`.
        let saved = [("event_target".to_string(), vec!["guest".to_string()])].into();
        let index = Arc::make_mut(&mut fixture.info.type_index);
        index.value_set_values.merge_file("events.txt", saved);
        // `age` is a number, which opens no block.
        let words = ["from", "liege", "prev", "root", "this"];
        let after_dot = [&words[..], &["gold"]].concat();
        assert_eq!(labels(&fixture.in_block("scope:guest.")), after_dot);
        assert_eq!(labels(&fixture.in_block("scope:guest.go")), ["gold"]);
        assert_eq!(labels(&fixture.in_block("scope:g")), ["scope:guest"]);
        assert!(fixture.in_block("event_tar").is_empty());
    }

    #[test]
    fn stellaris_rules_have_no_link_for_event_targets() {
        let stellaris = "
            scopes = { country = { aliases = { country } } }
            links = { owner = { output_scope = country } }
            block = {
                name = localisation
                alias_name[effect] = alias_match_left[effect]
            }
            fields = {
                target = scope[country]
                target = bool
                target = nothing
            }
            alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }";
        let stellaris = Fixture::new("stellaris", stellaris, &[], &["guest"]);
        let guest = ["event_target:guest"];
        assert_eq!(labels(&stellaris.in_block("event_target:")), guest);
        assert_eq!(
            labels(&stellaris.as_value("target", "event_target:")),
            guest
        );
        // Neither `name`, `yes` nor `nothing` can follow a scope.
        let words = ["from", "owner", "prev", "root", "this"];
        assert_eq!(labels(&stellaris.in_block("root.")), words);
        assert_eq!(labels(&stellaris.as_value("target", "root.")), words);
    }
}
