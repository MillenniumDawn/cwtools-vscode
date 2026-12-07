use std::path::Path;

const CK3_VALID: &str = include_str!("../../../tests/standalone_fixture/cross_game/ck3-valid.txt");
const CK3_INVALID: &str =
    include_str!("../../../tests/standalone_fixture/cross_game/ck3-invalid.txt");
const EU5_VALID: &str = include_str!("../../../tests/standalone_fixture/cross_game/eu5-valid.txt");
const EU5_INVALID: &str =
    include_str!("../../../tests/standalone_fixture/cross_game/eu5-invalid.txt");
const VIC3_VALID: &str =
    include_str!("../../../tests/standalone_fixture/cross_game/vic3-valid.txt");
const VIC3_INVALID: &str =
    include_str!("../../../tests/standalone_fixture/cross_game/vic3-invalid.txt");

pub struct CrossGameProfile {
    pub game: &'static str,
    pub config: &'static Path,
    pub path: &'static str,
    pub valid: &'static str,
    pub invalid: &'static str,
}

pub fn cross_game_profiles() -> [CrossGameProfile; 3] {
    [
        CrossGameProfile {
            game: "ck3",
            config: crate::ck3_config(),
            path: "common/opinion_modifiers",
            valid: CK3_VALID,
            invalid: CK3_INVALID,
        },
        CrossGameProfile {
            game: "eu5",
            config: crate::eu5_config(),
            path: "common/goods",
            valid: EU5_VALID,
            invalid: EU5_INVALID,
        },
        CrossGameProfile {
            game: "vic3",
            config: crate::vic3_config(),
            path: "common/goods",
            valid: VIC3_VALID,
            invalid: VIC3_INVALID,
        },
    ]
}
