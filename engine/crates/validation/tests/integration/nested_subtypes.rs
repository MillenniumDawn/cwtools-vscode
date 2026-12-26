//! A `subtype[...]` inside a block of a type's rules, such as the `option` of an HOI4 event, counts
//! only when the definition has that subtype (#1961).

use cwtools_localization::{LocIndex, LocService};
use cwtools_validation::Game;

use super::common::{Opts, validate};

const CWT: &str = r#"
types = {
    type[thing] = {
        path = "game/common/things"
        subtype[hidden] = { hidden = yes }
        ## only_if_not = hidden
        subtype[visible] = { }
    }
}
thing = {
    ## cardinality = 0..1
    hidden = bool
    ## cardinality = 0..inf
    option = {
        subtype[hidden] = { name = scalar }
        subtype[visible] = { name = localisation }
        ## cardinality = 0..1
        weights = {
            ## cardinality = 0..inf
            scalar = {
                subtype[visible] = {
                    ## cardinality = 0..1
                    shown = int
                }
                subtype[!visible] = {
                    ## cardinality = 0..1
                    ignored = int
                }
            }
        }
    }
    subtype[visible] = {
        ## cardinality = 0..inf
        after = {
            subtype[hidden] = { any = scalar }
            subtype[visible] = { any = int }
        }
        ## cardinality = 0..1
        list = {
            ## cardinality = 0..inf
            {
                subtype[visible] = {
                    ## cardinality = 1..1
                    shown = int
                }
                subtype[hidden] = {
                    ## cardinality = 1..1
                    ignored = int
                }
            }
        }
    }
}
"#;

/// `line code` of every finding for `body`.
fn findings(cwt: &str, body: &str, game: Game) -> Vec<String> {
    let files = [("a_l_english.yml", "l_english:\n known: \"Known\"\n")];
    let files = files.map(|(path, text)| (path.to_string(), text.to_string()));
    let loc_index = LocIndex::build(&LocService::from_files(files.to_vec()));
    let opts = Opts {
        path: "common/things/a.txt",
        game: Some(game),
        loc_index: Some(&loc_index),
        ..Opts::DEFAULT
    };
    let mut errors = validate(cwt, body, &opts);
    errors.sort_by_key(|e| e.line);
    let code = |e: &cwtools_validation::ValidationError| e.code.unwrap_or_default();
    errors
        .iter()
        .map(|e| format!("{} {}", e.line, code(e)))
        .collect()
}

/// The rules do not say that an option needs a name. Some do without, such as the options that only
/// the AI of Europa Universalis IV takes.
const THINGS: &str = "shown = {
option = { name = known }
option = { name = missing }
option = { }
}
not_shown = {
hidden = yes
option = { name = missing }
}";

#[test]
fn only_an_option_of_a_visible_definition_needs_a_text() {
    for game in [Game::Hoi4, Game::Stellaris] {
        assert_eq!(findings(CWT, THINGS, game), ["3 CW100"], "{game:?}");
    }
}

/// Such a body has a lookup table, which has to belong to the rules that are left.
#[test]
fn a_block_with_many_rules_is_checked_in_the_same_way() {
    let fields: String = (1..12)
        .map(|n| format!("## cardinality = 0..1\n field_{n} = int\n"))
        .collect();
    let wide = CWT.replace("option = {\n", &format!("option = {{\n{fields}"));
    let things = THINGS.replace("name = known", "name = known field_1 = 1 field_11 = no");
    assert_eq!(findings(&wide, &things, Game::Hoi4), ["2 CW240", "3 CW100"]);
}

/// The `ai_weights` of a scripted GUI have a block for each kind of context. A GUI with
/// `dynamic_lists` matches none of these kinds, but may have weights as well.
#[test]
fn a_block_without_a_rule_that_applies_takes_the_rules_of_all_subtypes() {
    let cwt = r#"
types = {
    type[gui] = {
        path = "game/common/things"
        subtype[any] = { lists = { } }
        ## only_if_not = { any }
        subtype[state] = { context = state }
        ## only_if_not = { any state }
        subtype[player] = { }
    }
}
gui = {
    ## cardinality = 0..1
    lists = { }
    ## cardinality = 0..1
    context = scalar
    ## cardinality = 0..inf
    weights = {
        subtype[player] = { player_weight = int }
        subtype[state] = { state_weight = int }
    }
}
"#;
    let body = "with_lists = {
lists = { }
weights = { player_weight = 1 state_weight = 1 }
weights = { player_wieght = 1 player_weight = 1 state_weight = 1 }
}
of_state = {
context = state
weights = { state_weight = 1 }
weights = { player_weight = 1 state_weight = 1 }
}";
    assert_eq!(findings(cwt, body, Game::Hoi4), ["4 CW263", "9 CW263"]);
}

#[test]
fn a_subtype_counts_at_any_depth() {
    let things = "shown = {
option = { name = known weights = { a = { shown = 1 } b = {
ignored = 1 } } }
after = { any = 1 }
after = { any = text }
list = { { shown = 1 } {
ignored = 1 } }
}
not_shown = {
hidden = yes
option = { name = known weights = { a = { ignored = 1 } b = {
shown = 1 } } }
}";
    assert_eq!(
        findings(CWT, things, Game::Hoi4),
        ["3 CW263", "5 CW240", "6 CW242", "7 CW263", "12 CW263"]
    );
}
