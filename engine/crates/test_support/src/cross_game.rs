use std::path::Path;

const EU4_VALID: &str = include_str!("../../../tests/standalone_fixture/cross_game/eu4-valid.txt");
const EU4_INVALID: &str =
    include_str!("../../../tests/standalone_fixture/cross_game/eu4-invalid.txt");
const HOI4_VALID: &str =
    include_str!("../../../tests/standalone_fixture/cross_game/hoi4-valid.txt");
const HOI4_INVALID: &str =
    include_str!("../../../tests/standalone_fixture/cross_game/hoi4-invalid.txt");
const STELLARIS_VALID: &str =
    include_str!("../../../tests/standalone_fixture/cross_game/stellaris-valid.txt");
const STELLARIS_INVALID: &str =
    include_str!("../../../tests/standalone_fixture/cross_game/stellaris-invalid.txt");

pub struct CrossGameProfile {
    pub game: &'static str,
    pub config: &'static Path,
    pub path: &'static str,
    pub valid: &'static str,
    pub invalid: &'static str,
}

/// One opinion modifier per supported game, against that game's pinned rules.
pub fn cross_game_profiles() -> [CrossGameProfile; 3] {
    [
        CrossGameProfile {
            game: "eu4",
            config: crate::eu4_config(),
            path: "common/opinion_modifiers",
            valid: EU4_VALID,
            invalid: EU4_INVALID,
        },
        CrossGameProfile {
            game: "hoi4",
            config: crate::hoi4_config(),
            path: "common/opinion_modifiers",
            valid: HOI4_VALID,
            invalid: HOI4_INVALID,
        },
        CrossGameProfile {
            game: "stellaris",
            config: crate::stellaris_config(),
            path: "common/opinion_modifiers",
            valid: STELLARIS_VALID,
            invalid: STELLARIS_INVALID,
        },
    ]
}
