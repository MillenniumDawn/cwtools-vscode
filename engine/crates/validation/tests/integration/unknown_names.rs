//! HOI4 country tags, states, characters and ideas that nothing defines (#1821). The rules also
//! allow scopes and variables in most of these places, which used to accept any name. So did
//! some plain lists (#1823).

use std::collections::HashMap;

use cwtools_index::{SourceLocation, TypeIndex, TypeInstance};
use cwtools_validation::Game;

use super::common::{Opts, validate};

const RULES: &str = r#"
types = {
    type[state] = { path = "game/history/states" }
    type[character] = { path = "game/common/characters" }
    type[idea] = { path = "game/common/ideas" }
    type[scripted_effect] = { path = "game/common/scripted_effects" }
}
enums = {
    complex_enum[country_tags] = {
        path = "game/common/country_tags"
        name = { enum_name = scalar }
    }
    enum[listed_category] = { cat_listed }
}
scopes = {
    Country = { aliases = { country } }
    State = { aliases = { state } }
}
alias[effect:scope_field] = { alias_name[effect] = alias_match_left[effect] }
alias[effect:set_owner] = scope[country]
alias[effect:set_owner] = enum[country_tags]
alias[effect:transfer_state] = <state>
alias[effect:transfer_state] = scope[state]
alias[effect:transfer_state] = value[variable]
alias[effect:set_capital] = { state = scope[state] }
alias[effect:recruit_character] = value[event_target]
alias[effect:recruit_character] = <character>
alias[effect:recruit_character] = value[uncollected]
alias[effect:add_ideas] = <idea>
alias[effect:add_ideas] = value[advisor_token]
alias[effect:add_ideas] = {
    ## cardinality = 0..inf
    <idea>
    ## cardinality = 0..inf
    value[advisor_token]
}
alias[effect:categories] = {
    ## cardinality = 0..inf
    enum[tech_category]
}
alias[effect:either_category] = {
    ## cardinality = 0..inf
    enum[tech_category]
    ## cardinality = 0..inf
    enum[unit_category]
}
alias[effect:category_or_idea] = {
    ## cardinality = 0..inf
    enum[tech_category]
    ## cardinality = 0..inf
    <idea>
}
alias[effect:other_lists] = {
    ## cardinality = 0..inf
    enum[never_collected]
}
alias[effect:tag_list] = {
    ## cardinality = 0..inf
    enum[country_tags]
}
alias[effect:province_list] = {
    ## cardinality = 0..inf
    enum[provinces]
}
alias[effect:listed_list] = {
    ## cardinality = 0..inf
    enum[listed_category]
}
alias[effect:clr_country_flag] = value[country_flag]
alias[effect:clr_state_flag] = value[state_flag]
alias[effect:modify_country_flag] = { flag = value[country_flag] value = int }
alias[effect:clear_array] = value[array]
alias[effect:is_in_array] = { value[array] = scalar }
alias[effect:is_in_array] = { array = value[array] value = scalar }
alias[effect:declare_war_on] = {
    target = enum[country_tags]
    target = scope[country]
    ## cardinality = 0..1
    state = <state>
    ## cardinality = 0..1
    state = value[variable]
}
alias[effect:one_category] = { category = enum[tech_category] }
alias[effect:category_or_folder] = {
    category = enum[tech_category]
    category = <idea>_doctrine
}
alias[effect:research_bonus] = {
    ## cardinality = 0..inf
    enum[tech_category] = float
}
alias[effect:stats] = {
    ## cardinality = 0..inf
    enum[never_collected] = float
    ## cardinality = 0..inf
    enum[listed_category] = float
    ## cardinality = 0..inf
    enum[unit_category] = { x = float }
}
values = { value[array] = { enemies } }
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
"#;

fn index() -> TypeIndex {
    let named = |name: &str| TypeInstance {
        name: name.to_string(),
        location: SourceLocation {
            line: 1,
            col: 0,
            end: (1, 0),
        },
        primary_loc_key: None,
        required_loc_keys: Vec::new(),
    };
    let names = |set: &str, name: &str| HashMap::from([(set.to_string(), vec![name.to_string()])]);
    let mut idx = TypeIndex::new();
    idx.merge(
        "file://defs.txt",
        HashMap::from([
            ("state".to_string(), vec![named("5")]),
            ("character".to_string(), vec![named("GER_someone")]),
            ("idea".to_string(), vec![named("my_idea")]),
            ("equipment".to_string(), vec![named("known_equipment")]),
            (
                "duplicate_archetypes".to_string(),
                vec![named("known_archetype")],
            ),
        ]),
    );
    idx.complex_enum_values
        .merge_file("file://tags.txt", names("country_tags", "GER"));
    for (set, name) in [
        ("tech_category", "cat_air"),
        ("unit_category", "cat_infantry"),
        ("provinces", "1"),
        ("listed_category", "cat_found"),
    ] {
        idx.complex_enum_values
            .merge_file(&format!("file://{set}.txt"), names(set, name));
    }
    idx.value_set_values
        .merge_file("file://targets.txt", names("event_target", "my_target"));
    let flags = ["my_flag", "against_@", "tech_[TYPE]"].map(String::from);
    idx.value_set_values.merge_file(
        "file://flags.txt",
        HashMap::from([("country_flag".to_string(), flags.to_vec())]),
    );
    let arrays = ["my_array", "global.members", "targets_", "list_[TYPE]"].map(String::from);
    idx.value_set_values.merge_file(
        "file://arrays.txt",
        HashMap::from([("array".to_string(), arrays.to_vec())]),
    );
    idx.value_set_values
        .merge_file("file://tokens.txt", names("advisor_token", "my_advisor"));
    for name in ["my_state", "my_array"] {
        idx.var_index.add_name(name);
    }
    idx.complete = true;
    idx
}

/// `line code` of every finding for `body` inside a scripted effect.
fn findings(body: &str, game: Game, idx: &TypeIndex) -> Vec<String> {
    findings_in(RULES, "common/scripted_effects/a.txt", "e", body, game, idx)
}

/// `line code` of every finding for `body` inside the block `root` of a file at `path`.
fn findings_in(
    rules: &str,
    path: &str,
    root: &str,
    body: &str,
    game: Game,
    idx: &TypeIndex,
) -> Vec<String> {
    let opts = Opts {
        path,
        game: Some(game),
        type_index: Some(idx),
        ..Opts::DEFAULT
    };
    let mut found: Vec<_> = validate(rules, &format!("{root} = {{\n{body}\n}}\n"), &opts)
        .iter()
        .map(|e| format!("{} {}", e.line - 1, e.code.unwrap_or("-")))
        .collect();
    found.sort();
    found
}

const UNKNOWN: &str = "set_owner = ZZZ
ZZZ = { set_owner = GER }
declare_war_on = { target = ZZZ }
transfer_state = 999
transfer_state = no_such_variable
declare_war_on = { target = GER state = 999 }";

#[test]
fn unknown_tags_and_states_are_reported() {
    assert_eq!(
        findings(UNKNOWN, Game::Hoi4, &index()),
        [
            "1 CW292", "2 CW292", "3 CW292", "4 CW500", "5 CW500", "6 CW500"
        ]
    );
}

const UNKNOWN_STATES: &str = "999 = { set_owner = GER }
set_capital = { state = 999 }
set_capital = { state = PERV }
set_capital = { state = nobody }";

#[test]
fn a_state_that_nothing_defines_is_reported_wherever_a_state_can_go() {
    assert_eq!(
        findings(UNKNOWN_STATES, Game::Hoi4, &index()),
        ["1 CW500", "2 CW500", "3 CW244", "4 CW244"]
    );
    let known = "5 = { set_owner = GER }
set_capital = { state = 5 }
set_capital = { state = PREV }
set_capital = { state = my_state }
set_capital = { state = var:my_state }
set_capital = { state = $STATE$ }";
    assert_eq!(findings(known, Game::Hoi4, &index()), Vec::<String>::new());
}

#[test]
fn an_unknown_state_is_underlined_in_the_name_of_its_block() {
    let idx = index();
    let opts = Opts {
        path: "common/scripted_effects/a.txt",
        game: Some(Game::Hoi4),
        type_index: Some(&idx),
        ..Opts::DEFAULT
    };
    let found = validate(RULES, "e = { 999 = { set_owner = GER } }", &opts);
    let [error] = &found[..] else {
        panic!("{found:?}")
    };
    assert_eq!(
        error.message,
        "Block references '999' which is not a known instance of type 'state'"
    );
    assert_eq!((error.line, error.col, error.end), (1, 6, Some((1, 9))));
}

#[test]
fn known_names_scopes_and_variables_pass() {
    let known = "set_owner = GER
GER = { set_owner = ROOT }
set_owner = $TAG$
transfer_state = 5
transfer_state = my_state
transfer_state = var:my_state
declare_war_on = { target = GER state = my_state }
recruit_character = GER_someone
recruit_character = my_target";
    assert_eq!(findings(known, Game::Hoi4, &index()), Vec::<String>::new());
}

const MISSPELLED_COUNTRIES: &str = "set_owner = GERM
set_owner = ROOTT
set_owner = nobody
declare_war_on = { target = GER_east }
GERM = { set_owner = GER }
set_owner = NOR";

#[test]
fn words_that_name_no_country_are_reported() {
    let found = findings(MISSPELLED_COUNTRIES, Game::Hoi4, &index());
    let lines: Vec<_> = found.iter().map(|f| &f[..1]).collect();
    assert_eq!(lines, ["1", "2", "3", "4", "5", "6"], "{found:?}");
}

#[test]
fn words_that_may_name_a_country_pass() {
    let body = r#"set_owner = "GER"
set_owner = FROM
set_owner = my_state
set_owner = prev
set_owner = PREV.OWNER
set_owner = GER.my_state
set_owner = var:my_state
set_owner = event_target:my_target
set_owner = nobody@GER
set_owner = $TAG$
set_owner = [Root.GetTag]"#;
    assert_eq!(findings(body, Game::Hoi4, &index()), Vec::<String>::new());
}

#[test]
fn words_are_not_looked_up_as_countries_without_the_base_game_or_in_other_games() {
    let mut idx = index();
    idx.complete = false;
    assert!(findings(MISSPELLED_COUNTRIES, Game::Hoi4, &idx).is_empty());
    assert!(findings(MISSPELLED_COUNTRIES, Game::Eu4, &index()).is_empty());
}

const NEVER_SET: &str = "clr_country_flag = my_flagg
clr_country_flag = other_@FROM
modify_country_flag = { flag = nope value = 1 }
clear_array = my_arrray
clear_array = ROOT.others_@FROM
is_in_array = { global.memberz = 1 }
is_in_array = { array = global.memberz value = 1 }";

#[test]
fn flags_that_nothing_sets_and_arrays_that_nothing_fills_are_reported() {
    assert_eq!(
        findings(NEVER_SET, Game::Hoi4, &index()),
        [
            "1 CW296", "2 CW296", "3 CW296", "4 CW298", "5 CW298", "6 CW298", "7 CW298"
        ]
    );
}

#[test]
fn flags_that_something_may_set_pass() {
    let body = r#"clr_country_flag = my_flag
clr_country_flag = "MY_FLAG"
clr_country_flag = against_@PREV
clr_country_flag = against_GER
clr_country_flag = tech_armor
clr_country_flag = [Root.GetTag]_flag
clr_country_flag = $FLAG$
clr_country_flag = { flag = my_flag }
clr_state_flag = no_state_flag_is_indexed"#;
    let found = findings(body, Game::Hoi4, &index());
    assert!(!found.iter().any(|f| f.ends_with("CW296")), "{found:?}");
}

#[test]
fn arrays_that_something_may_fill_pass() {
    let body = r#"clear_array = my_array
clear_array = "MY_ARRAY"
clear_array = ROOT.my_array
clear_array = var:my_state.my_array@FROM
clear_array = my_array^ROOT.my_index
clear_array = my_arrayGER
clear_array = global.members
clear_array = members
clear_array = targets_@PREV
clear_array = targets_GER
clear_array = PREV.enemies
clear_array = my_state
clear_array = list_armor
clear_array = [Root.GetTag]_array
clear_array = $ARRAY$
is_in_array = { my_array = 1 }
is_in_array = { ROOT.my_array@FROM = 1 }
is_in_array = { array = global.members value = 1 }"#;
    assert_eq!(findings(body, Game::Hoi4, &index()), Vec::<String>::new());

    let mut idx = index();
    idx.value_set_values.remove_file("file://arrays.txt");
    assert_eq!(
        findings("clear_array = nope", Game::Hoi4, &idx),
        Vec::<String>::new(),
        "no arrays are known"
    );
}

#[test]
fn flags_and_arrays_are_not_checked_without_the_base_game_or_in_other_games() {
    let mut idx = index();
    idx.complete = false;
    assert!(findings(NEVER_SET, Game::Hoi4, &idx).is_empty());
    assert!(findings(NEVER_SET, Game::Eu4, &index()).is_empty());
}

#[test]
fn ideas_are_looked_up_as_ideas_and_advisors() {
    let body = "add_ideas = my_idea
add_ideas = my_advisor
add_ideas = nobody
add_ideas = { my_idea my_advisor }
add_ideas = { my_idea nobody $IDEA$ }";
    assert_eq!(findings(body, Game::Hoi4, &index()), ["3 CW500", "5 CW500"]);
    assert!(findings(body, Game::Eu4, &index()).is_empty());

    let mut idx = index();
    idx.value_set_values.remove_file("file://tokens.txt");
    assert!(
        findings(body, Game::Hoi4, &idx).is_empty(),
        "no advisors are known"
    );
}

#[test]
fn a_set_the_index_has_no_members_of_keeps_accepting_any_name() {
    assert!(findings("recruit_character = nobody", Game::Hoi4, &index()).is_empty());
}

#[test]
fn nothing_is_reported_without_the_base_game_or_the_tag_list() {
    let mut idx = index();
    idx.complete = false;
    assert!(findings(UNKNOWN, Game::Hoi4, &idx).is_empty());
    assert_eq!(findings(UNKNOWN_STATES, Game::Hoi4, &idx), ["4 CW244"]);
    let mut idx = index();
    idx.complex_enum_values.remove_file("file://tags.txt");
    assert!(
        findings("set_owner = ZZZ", Game::Hoi4, &idx).is_empty(),
        "no tags are known"
    );
}

#[test]
fn other_games_keep_their_behaviour() {
    let unknown = "set_owner = ZZZ
ZZZ = { set_owner = GER }
transfer_state = 999
999 = { set_owner = GER }
set_capital = { state = 999 }
set_capital = { state = PERV }";
    assert!(findings(unknown, Game::Eu4, &index()).is_empty());
}

const UNKNOWN_IN_LISTS: &str = "categories = { missing_category }
either_category = { missing_category }
category_or_idea = { nobody }";

#[test]
fn names_a_collected_enum_lacks_are_reported_in_plain_lists() {
    assert_eq!(
        findings(UNKNOWN_IN_LISTS, Game::Hoi4, &index()),
        ["1 CW264", "2 CW264", "3 CW500"]
    );
}

#[test]
fn plain_lists_keep_accepting_names_that_cannot_be_disproved() {
    let body = r#"categories = { cat_air CAT_AIR "cat_air" }
categories = { $CATEGORY$ @category "[Category]" var:my_state }
either_category = { cat_air cat_infantry }
category_or_idea = { cat_air my_idea }
other_lists = { anything }
tag_list = { ZZZ }
province_list = { 999 "999" }
listed_list = { cat_listed }
@category = cat_air"#;
    assert_eq!(findings(body, Game::Hoi4, &index()), Vec::<String>::new());
}

#[test]
fn plain_lists_are_not_checked_without_the_base_game_or_in_other_games() {
    let mut idx = index();
    idx.complete = false;
    assert!(findings(UNKNOWN_IN_LISTS, Game::Hoi4, &idx).is_empty());
    assert!(findings(UNKNOWN_IN_LISTS, Game::Eu4, &index()).is_empty());
}

const UNKNOWN_IN_FIELDS: &str = "one_category = { category = missing_category }
category_or_folder = { category = missing_category }
research_bonus = { cat_air = 0.1 missing_category = 0.1 }";

#[test]
fn names_a_collected_enum_lacks_are_reported_as_values_and_keys() {
    assert_eq!(
        findings(UNKNOWN_IN_FIELDS, Game::Hoi4, &index()),
        ["1 CW240", "2 CW240", "3 CW263"]
    );
}

#[test]
fn values_and_keys_that_cannot_be_disproved_pass() {
    let body = r#"one_category = { category = CAT_AIR }
one_category = { category = $CATEGORY$ }
one_category = { category = var:my_state }
category_or_folder = { category = my_idea_doctrine }
research_bonus = { "cat_air" = 0.1 $CATEGORY$ = 0.1 @category = 0.1 }
stats = { anything = 0.1 cat_listed = 0.1 cat_infantry = { x = 1 } }"#;
    assert_eq!(findings(body, Game::Hoi4, &index()), Vec::<String>::new());
}

#[test]
fn values_and_keys_are_not_checked_without_the_base_game_or_in_other_games() {
    let mut idx = index();
    idx.complete = false;
    assert!(findings(UNKNOWN_IN_FIELDS, Game::Hoi4, &idx).is_empty());
    assert!(findings(UNKNOWN_IN_FIELDS, Game::Eu4, &index()).is_empty());
}

const TECH_RULES: &str = r#"
types = {
    type[equipment] = { path = "game/common/units/equipment" }
    type[duplicate_archetypes] = { path = "game/common/units/equipment" }
    type[technology] = {
        path = "game/common/technologies"
        skip_root_key = technologies
        subtype[doctrine] = { doctrine = yes }
        subtype[nsb_armor_tech] = { folder = { name = nsb_armour_folder } }
    }
}
technology = {
    subtype[doctrine] = {
        ## cardinality = 0..1
        xp_research_type = scalar
    }
    ## cardinality = 0..inf
    folder = { name = scalar }
    ## cardinality = 0..inf
    enable_equipments = {
        ## cardinality = 0..inf
        <equipment>
        ## cardinality = 0..inf
        <duplicate_archetypes>
        ## cardinality = 0..inf
        subtype[nsb_armor_tech] = {
            ## cardinality = ~1..inf
            value_set[nsb_armor_variants]
        }
    }
    ## cardinality = 0..inf
    negated = {
        ## cardinality = 0..inf
        <equipment>
        ## cardinality = 0..inf
        subtype[!nsb_armor_tech] = { value_set[other_variants] }
    }
    ## cardinality = 0..inf
    undeclared = {
        ## cardinality = 0..inf
        <equipment>
        ## cardinality = 0..inf
        subtype[no_such_subtype] = { value_set[other_variants] }
    }
}
"#;

/// `line code` of every finding for `body` inside a technology file.
fn tech_findings(body: &str, game: Game) -> Vec<String> {
    findings_in(
        TECH_RULES,
        "common/technologies/a.txt",
        "technologies",
        body,
        game,
        &index(),
    )
}

#[test]
fn a_value_set_of_a_subtype_the_technology_lacks_does_not_define_names() {
    let plain = "plain = {
enable_equipments = { missing_equipment }
enable_equipments = { known_equipment known_archetype }
negated = { new_variant }
}";
    assert_eq!(tech_findings(plain, Game::Hoi4), ["2 CW500"]);
}

/// Such a body takes another path through the subtype merge.
#[test]
fn nested_value_sets_are_gated_in_a_body_with_no_subtype_block_of_its_own() {
    let rules = TECH_RULES.replace(
        "subtype[doctrine] = {\n",
        "## cardinality = 0..1\n    doctrine_block = {\n",
    );
    let body = "plain = { enable_equipments = { missing_equipment } }";
    let found = findings_in(
        &rules,
        "common/technologies/a.txt",
        "technologies",
        body,
        Game::Hoi4,
        &index(),
    );
    assert_eq!(found, ["1 CW500"]);
}

#[test]
fn a_value_set_of_a_matching_subtype_defines_names() {
    let armor = "armor = {
folder = { name = nsb_armour_folder }
enable_equipments = { new_variant known_equipment }
negated = { missing_equipment }
}";
    assert_eq!(tech_findings(armor, Game::Hoi4), ["4 CW500"]);
}

#[test]
fn a_value_set_of_an_undeclared_subtype_still_defines_names() {
    let body = "plain = { undeclared = { new_variant } }";
    assert!(tech_findings(body, Game::Hoi4).is_empty());
}

#[test]
fn names_in_such_a_list_are_not_checked_in_other_games() {
    let body = "plain = { enable_equipments = { missing_equipment } }";
    assert!(tech_findings(body, Game::Eu4).is_empty());
}
