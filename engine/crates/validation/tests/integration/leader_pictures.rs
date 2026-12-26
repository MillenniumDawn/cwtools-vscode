//! HOI4 leaders that an effect creates with a picture that does not exist (CW113, CW500).

use std::collections::HashMap;

use cwtools_index::{SourceLocation, TypeIndex, TypeInstance};
use cwtools_validation::{Game, ValidationError};

use super::common::{Opts, validate};

const RULES: &str = r#"
types = { type[effect_file] = { path = "game/common/scripted_effects" } }
effect_file = { }
"#;

const FILES: [&str; 7] = [
    "gfx/leaders/GER/Merkel.dds",
    "gfx/leaders/GER/K.Adenauer.dds",
    "gfx/leaders/GER/Old/Kohl.dds",
    "gfx/leaders/POR/Costa.dds",
    "gfx/leaders/POR/Soares.tga",
    "gfx/leaders/generic/Somebody.dds",
    "gfx/interface/Flag.dds",
];

/// The base game and a mod with these files, two countries and one sprite.
fn index(case_sensitive: bool) -> TypeIndex {
    let mut idx = TypeIndex::new();
    idx.file_index.set_case_sensitive(case_sensitive);
    idx.file_index.add_paths(FILES);
    let tags = ["GER", "POR"].map(String::from).into_iter().collect();
    idx.complex_enum_values.merge_file(
        "file:///common/country_tags/a.txt",
        HashMap::from([("country_tags".to_string(), tags)]),
    );
    let sprite = TypeInstance {
        name: "GFX_merkel".to_string(),
        location: SourceLocation {
            line: 1,
            col: 0,
            end: (1, 0),
        },
        primary_loc_key: None,
        required_loc_keys: Vec::new(),
    };
    idx.merge(
        "file:///interface/a.gfx",
        HashMap::from([("spriteType".to_string(), vec![sprite])]),
    );
    idx.complete = true;
    idx
}

fn errors(script: &str, game: Game, idx: &TypeIndex) -> Vec<ValidationError> {
    let opts = Opts {
        game: Some(game),
        type_index: Some(idx),
        ..Opts::DEFAULT
    };
    let mut errors = validate(RULES, script, &opts);
    errors.retain(|e| matches!(e.code, Some("CW113" | "CW500")));
    errors
}

/// The line and message of every missing picture among `pictures`, one leader per line.
fn missing(pictures: &[&str], idx: &TypeIndex) -> Vec<String> {
    let script: String = pictures
        .iter()
        .map(|picture| format!("create_country_leader = {{ picture = \"{picture}\" }}\n"))
        .collect();
    errors(&script, Game::Hoi4, idx)
        .iter()
        .map(|e| format!("{} {}", e.line, e.message))
        .collect()
}

const NONE: [&str; 0] = [];

#[test]
fn a_plain_name_is_a_file_in_the_folder_of_a_country() {
    let pictures = [
        "Merkel.dds",
        "Costa.dds",
        "Merkle.dds",
        "Merkel.dds",
        "Kohl.dds",
        "Somebody.dds",
        "Flag.dds",
    ];
    assert_eq!(
        missing(&pictures, &index(true)),
        [
            "3 File gfx/leaders/<TAG>/Merkle.dds not found, this is case sensitive",
            "5 File gfx/leaders/<TAG>/Kohl.dds not found, this is case sensitive",
            "6 File gfx/leaders/<TAG>/Somebody.dds not found, this is case sensitive",
            "7 File gfx/leaders/<TAG>/Flag.dds not found, this is case sensitive",
        ]
    );
}

#[test]
fn a_path_may_lead_to_any_folder() {
    let pictures = [
        "gfx/leaders/GER/Old/Kohl.dds",
        "gfx/leaders/generic/Somebody.dds",
        "gfx/interface/Flag.dds",
        "Old/Kohl.dds",
        "gfx/leaders/GER/Kohl.dds",
        "Older/Kohl.dds",
    ];
    assert_eq!(
        missing(&pictures, &index(true)),
        [
            "5 File gfx/leaders/GER/Kohl.dds not found, this is case sensitive",
            "6 File Older/Kohl.dds not found, this is case sensitive",
        ]
    );
}

#[test]
fn the_extension_may_be_missing_or_another_one() {
    let pictures = [
        "Merkel",
        "Merkel.tga",
        "Soares.dds",
        "K.Adenauer",
        "Merkle",
        "Merkle.tga",
        "K.Adenaur",
    ];
    assert_eq!(
        missing(&pictures, &index(true)),
        [
            "5 File gfx/leaders/<TAG>/Merkle.dds not found, this is case sensitive",
            "6 File gfx/leaders/<TAG>/Merkle.tga not found, this is case sensitive",
            "7 File gfx/leaders/<TAG>/K.Adenaur.dds not found, this is case sensitive",
        ]
    );
}

#[test]
fn a_name_in_another_case_says_what_the_file_is_called() {
    let pictures = ["merkel.dds", "gfx/leaders/POR/costa.dds"];
    assert_eq!(missing(&pictures, &index(false)), NONE);

    let script = "create_country_leader = { picture = \"merkel.dds\" picture = \"gfx/leaders/POR/costa.dds\" }";
    let related: Vec<String> = errors(script, Game::Hoi4, &index(true))
        .into_iter()
        .flat_map(|e| e.related)
        .map(|r| r.message)
        .collect();
    assert_eq!(
        related,
        [
            "indexed as gfx/leaders/GER/Merkel.dds",
            "indexed as gfx/leaders/POR/Costa.dds",
        ]
    );
}

#[test]
fn a_sprite_must_exist() {
    assert_eq!(
        missing(&["GFX_merkel", "gfx_MERKEL", "GFX_merkle"], &index(true)),
        [
            "3 Field 'picture' references 'GFX_merkle' which is not a known instance of type 'spriteType'"
        ]
    );
}

#[test]
fn names_that_script_completes_are_left_alone() {
    let pictures = ["", " ", "[LEADER].dds", "$PICTURE$.dds", "@picture"];
    assert_eq!(missing(&pictures, &index(true)), NONE);
}

#[test]
fn every_effect_that_creates_a_leader_is_checked() {
    let script = "
create_corps_commander = { picture = \"a.dds\" }
create_field_marshal = { portrait_path = \"gfx/leaders/GER/b.dds\" }
if = { create_navy_leader = { PICTURE = c.dds } }
Create_Operative_Leader = { name = \"d.dds\" picture = d.dds }
country_event = { picture = e.dds }
create_country_leader = { traits = { picture = f.dds } }
create_country_leader = yes
";
    let lines: Vec<u32> = errors(script, Game::Hoi4, &index(true))
        .iter()
        .map(|e| e.line)
        .collect();
    assert_eq!(lines, [2, 3, 4, 5]);
}

#[test]
fn nothing_is_reported_without_the_base_game_its_files_or_the_countries() {
    let picture = ["Merkle.dds"];
    assert_eq!(missing(&picture, &index(true)).len(), 1);

    let mut idx = index(true);
    idx.complete = false;
    assert_eq!(missing(&picture, &idx), NONE);

    let mut idx = index(true);
    idx.file_index = Default::default();
    assert_eq!(missing(&picture, &idx), NONE);

    let mut idx = index(true);
    idx.complex_enum_values = Default::default();
    assert_eq!(missing(&picture, &idx), NONE);
}

#[test]
fn only_hoi4_is_checked() {
    let script = "create_country_leader = { picture = \"Merkle.dds\" }";
    assert_eq!(errors(script, Game::Stellaris, &index(true)).len(), 0);
}
