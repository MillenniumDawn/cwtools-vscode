//! Helpers the engine's tests and benches share, so no crate keeps its own copy.
//! A dev-dependency only, on no engine crate.
//!
//! - `rules`: pinned upstream game rules, fetched on first use.
//! - `paths`: the Windows-safe absolute path, the `testfiles` fixture root, and
//!   the sibling checkouts the benches read.
//! - `scratch`: the environment that keeps a spawned binary out of the
//!   developer's home.
//! - `fixtures`: `write_tree`, `write_zip` and the CW239 and alias branch-limit workspaces.

mod cross_game;
mod fixtures;
mod paths;
mod rules;
mod scratch;

pub use cross_game::{CrossGameProfile, cross_game_profiles};
pub use fixtures::{
    ALIAS_BRANCH_LIMIT_RULES, CAPPED_UNUSED_RULES, UNUSED_THINGS, UNUSED_USERS, capped_alias_file,
    capped_alias_workspace, unused_rules, unused_workspace, write_tree, write_zip, zip_bytes,
};
pub use paths::{abs, abs_path, checkout, projects_dir, rules_dir, testfiles};
pub use rules::{ck3_config, eu5_config, hoi4_config, stellaris_config, vic3_config};
pub use scratch::scratch_home_env;
