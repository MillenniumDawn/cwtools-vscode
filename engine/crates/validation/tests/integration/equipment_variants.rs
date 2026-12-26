//! CW505: HOI4 equipment that is asked for as a variant of another type than the one
//! `create_equipment_variant` made it for.

use cwtools_index::{FileSymbols, TypeIndex, collect_type_instances_with_subtypes};
use cwtools_parser::parser::parse_string;
use cwtools_validation::{Game, ValidationError, subtype_membership_for_instance};

use super::common::{Opts, error_codes, pos_of, ruleset, validate_with};

const RULES: &str = r#"
types = {
    type[equipment] = {
        skip_root_key = equipments
        skip_root_key = duplicate_archetypes
        path = "game/common/units/equipment"
        subtype[regular_equip] = {
            ## cardinality = 0..1
            is_archetype = no
        }
    }
    type[scripted_effect] = { path = "game/common/scripted_effects" }
    type[oob] = { path = "game/history/units" }
}
enums = { enum[country_tags] = { USA GER } }
equipment = {
    ## cardinality = 0..1
    is_archetype = bool
    ## cardinality = 0..1
    archetype = <equipment>
}
alias[effect:create_equipment_variant] = { name = scalar type = scalar }
alias[effect:add_equipment_to_stockpile] = {
    type = scalar
    ## cardinality = 0..1
    variant_name = scalar
    ## cardinality = 0..1
    producer = enum[country_tags]
}
alias[effect:add_equipment_production] = { equipment = { type = scalar version_name = scalar } }
alias[effect:create_ship] = { type = scalar equipment_variant = scalar }
alias[effect:force_equipment_variants] = {
    ## cardinality = 1..inf
    <equipment> = { version_name = scalar }
}
scripted_effect = { alias_name[effect] = alias_match_left[effect] }
oob = { ## cardinality = 0..inf
    <equipment> = { version_name = scalar } }
"#;

const EQUIPMENT: &str = r#"
equipments = {
    tank_chassis = { is_archetype = yes }
    tank_chassis_1 = { archetype = tank_chassis }
    tank_chassis_2 = { archetype = tank_chassis }
    MBT_1 = { }
    frigate_hull_3 = { }
    frigate_hull_4 = { }
}
duplicate_archetypes = { amphibious_chassis = { archetype = tank_chassis } }
"#;

const VARIANTS: &str = r#"
make = {
    create_equipment_variant = { name = "Abrams X" type = tank_chassis_2 }
    create_equipment_variant = { name = "BTR-3U Guardian" type = amphibious_chassis_2 }
    create_equipment_variant = { name = Leopard type = MBT_1 }
    create_equipment_variant = { name = Leopard type = tank_chassis_1 }
    create_equipment_variant = { name = 2040 type = frigate_hull_3 }
    meta_effect = {
        text = { create_equipment_variant = { name = "Built" type = tank_chassis_[KIND] } }
        KIND = "1"
    }
}
"#;

const EFFECTS_PATH: &str = "common/scripted_effects/buy.txt";

/// What is reported for `script` at `path` in a mod with the equipment and the variants above.
fn check(path: &str, script: &str, base_game: bool) -> Vec<ValidationError> {
    let (table, ruleset) = ruleset(RULES);
    let mut index = TypeIndex::new();
    for (path, script) in [
        ("common/units/equipment/tanks.txt", EQUIPMENT),
        ("common/scripted_effects/variants.txt", VARIANTS),
        (path, script),
    ] {
        let ast = parse_string(script, &table);
        let types = collect_type_instances_with_subtypes(
            &ruleset,
            &ast,
            path,
            &table,
            subtype_membership_for_instance,
        );
        let symbols = FileSymbols::collect(&ruleset, &ast, path, &table, None, types);
        index.merge_file_symbols(path, symbols, false);
    }
    index.complete = base_game;
    let opts = Opts {
        path,
        game: Some(Game::Hoi4),
        type_index: Some(&index),
        ..Opts::DEFAULT
    };
    validate_with(&table, &ruleset, script, &opts)
}

/// The messages for the effects in `script`, all of them CW505.
fn messages(script: &str) -> Vec<String> {
    let errors = check(EFFECTS_PATH, &format!("buy = {{\n{script}\n}}"), true);
    assert!(error_codes(&errors).iter().all(|code| code == "CW505"));
    errors.into_iter().map(|error| error.message).collect()
}

/// The messages for a use of the variant `name` with the type `equipment`.
fn messages_for(equipment: &str, name: &str) -> Vec<String> {
    let fields = format!(r#"type = {equipment} equipment_variant = "{name}""#);
    messages(&format!("create_ship = {{ {fields} }}"))
}

#[test]
fn a_variant_of_another_type_is_reported_on_its_name() {
    let script = r#"buy = {
    add_equipment_to_stockpile = {
        type = tank_chassis_1
        variant_name = "Abrams X"
        producer = USA
    }
}"#;
    let errors = check(EFFECTS_PATH, script, true);
    assert_eq!(error_codes(&errors), ["CW505"]);
    let message = "'Abrams X' is a variant of tank_chassis_2, not of tank_chassis_1";
    assert_eq!(errors[0].message, message);
    let (line, col) = pos_of(script, "\"Abrams X\"");
    assert_eq!((errors[0].line, errors[0].col), (line, col));
    assert_eq!(errors[0].end, Some((line, col + 10)));
}

#[test]
fn every_place_that_names_a_variant_is_checked() {
    let effects = [
        r#"add_equipment_to_stockpile = { type = tank_chassis_1 variant_name = "Abrams X" }"#,
        r#"add_equipment_production = {
            equipment = { type = tank_chassis_1 version_name = "Abrams X" }
        }"#,
        r#"create_ship = { type = tank_chassis_1 equipment_variant = "Abrams X" }"#,
        r#"force_equipment_variants = { tank_chassis_1 = { version_name = "Abrams X" } }"#,
    ];
    for effect in effects {
        let expected = "'Abrams X' is a variant of tank_chassis_2, not of tank_chassis_1";
        assert_eq!(messages(effect), [expected], "{effect}");
    }
    let wing = "air_wings = { tank_chassis_1 = { version_name = 2040 } }";
    let errors = check("history/units/GER_2000.txt", wing, true);
    assert_eq!(error_codes(&errors), ["CW505"]);
}

#[test]
fn a_copied_type_has_its_own_variants() {
    let name = "BTR-3U Guardian";
    assert_eq!(messages_for("amphibious_chassis_2", name), [""; 0]);
    for other in ["amphibious_chassis_1", "tank_chassis_2"] {
        let expected = format!("'{name}' is a variant of amphibious_chassis_2, not of {other}");
        assert_eq!(messages_for(other, name), [expected]);
    }
}

#[test]
fn a_name_can_belong_to_several_types() {
    for known in ["MBT_1", "mbt_1", "tank_chassis_1"] {
        assert_eq!(messages_for(known, "Leopard"), [""; 0], "{known}");
    }
    let expected = "'Leopard' is a variant of MBT_1 and tank_chassis_1, not of frigate_hull_3";
    assert_eq!(messages_for("frigate_hull_3", "Leopard"), [expected]);
}

#[test]
fn what_is_not_sure_is_not_reported() {
    let uses = [
        ("tank_chassis_1", "Abrams Y", "a name that nothing creates"),
        ("tank_chassis_1", "abrams x", "a name in another case"),
        ("tank_chassis", "Abrams X", "an archetype"),
        ("tank_chasis_1", "Abrams X", "a misspelled type"),
        ("tank_[KIND]", "Abrams X", "a type built at run time"),
        ("tank_chassis_2", "Built", "a variant of such a type"),
    ];
    for (equipment, name, what) in uses {
        assert_eq!(messages_for(equipment, name), [""; 0], "{what}");
    }
    let without_name = "add_equipment_to_stockpile = { type = tank_chassis_1 }";
    assert_eq!(messages(without_name), [""; 0]);
}

#[test]
fn nothing_is_said_without_the_base_game() {
    let script = r#"buy = {
    create_ship = { type = tank_chassis_1 equipment_variant = "Abrams X" }
}"#;
    assert_eq!(error_codes(&check(EFFECTS_PATH, script, true)), ["CW505"]);
    assert_eq!(error_codes(&check(EFFECTS_PATH, script, false)), [""; 0]);
}
