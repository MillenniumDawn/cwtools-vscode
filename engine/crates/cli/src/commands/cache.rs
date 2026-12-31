//! The cache-writing subcommands: `serialize`/`deserialize` for a single-file
//! `.cwb` AST cache, and `cache-vanilla` for a base-game type index.

use cwtools_driver::index_base_game;
use cwtools_info::vanilla_cache;
use cwtools_parser::parser::parse_string;
use cwtools_string_table::string_table::StringTable;
use std::path::PathBuf;

use crate::run::{EXIT_DISCOVERY_FAILED, EXIT_USAGE, parse_game};

use super::rules::load_rules;

pub(super) fn serialize(input: PathBuf, output: PathBuf) {
    let input_str = std::fs::read_to_string(&input).unwrap_or_else(|e| {
        eprintln!("Error reading {}: {}", input.display(), e);
        std::process::exit(EXIT_DISCOVERY_FAILED);
    });
    let table = StringTable::new();
    let parsed = parse_string(&input_str, &table);
    let cached =
        cwtools_cache::convert::arena_to_cached(&parsed.arena, &parsed.root_children, &table);
    match cwtools_cache::io::serialize_to_file(&cached, &output) {
        Ok(_) => {
            println!("Serialized to {}", output.display());
        }
        Err(e) => {
            eprintln!("Error serializing: {}", e);
            std::process::exit(EXIT_USAGE);
        }
    }
}

pub(super) fn deserialize(input: PathBuf) {
    let table = StringTable::new();
    let result = cwtools_cache::io::with_archived_file(&input, |archived| {
        cwtools_cache::convert::archived_to_arena(archived, &table)
    });
    match result {
        Ok(Ok((arena, root))) => {
            println!("Deserialized from {}", input.display());
            println!("  Leaves:   {}", arena.leaves.len());
            println!("  Values:   {}", arena.leaf_values.len());
            println!("  Comments: {}", arena.comments.len());
            println!("  Root children: {}", root.len());
        }
        Ok(Err(e)) | Err(e) => {
            eprintln!("Error deserializing {}: {}", input.display(), e);
            std::process::exit(EXIT_DISCOVERY_FAILED);
        }
    }
}

pub(super) fn vanilla(
    game: String,
    vanilla: PathBuf,
    rules: PathBuf,
    directory: Option<PathBuf>,
    output: PathBuf,
) {
    parse_game(&game);
    if let Some(dir) = &directory
        && !dir.is_dir()
    {
        eprintln!("Error: --directory {} is not a directory", dir.display());
        std::process::exit(EXIT_DISCOVERY_FAILED);
    }
    let shadow = directory
        .map(|dir| cwtools_driver::vanilla_replacement_shadow(&dir, &[]))
        .unwrap_or_default();

    let rules_table = StringTable::new();
    let ruleset = load_rules(&rules, &rules_table);
    println!("  Loaded {} types from rules", ruleset.types.len());

    // Loc keys and file paths ride along, so a cache hit also skips the walks
    // over the install that find them.
    let base_game = index_base_game(&vanilla, &ruleset, &rules_table, None, &shadow)
        .unwrap_or_else(|e| {
            eprintln!("Error indexing vanilla {}: {}", vanilla.display(), e);
            std::process::exit(EXIT_DISCOVERY_FAILED);
        });
    // Combined fingerprint = game version + ruleset shape, so a cache
    // built against one rules set is treated as stale by another (the
    // cached instances are extracted by the rules; a rules change can
    // change which instances exist and under what name).
    let fingerprint =
        cwtools_driver::replacement_aware_vanilla_fingerprint(&vanilla, &ruleset, &shadow);
    println!("  Vanilla fingerprint: {}", fingerprint);
    match vanilla_cache::save(&base_game, &game, &fingerprint, &output) {
        Ok(n) => println!("Wrote {} base-game instances to {}", n, output.display()),
        Err(e) => {
            eprintln!("Error writing vanilla cache {}: {}", output.display(), e);
            std::process::exit(EXIT_USAGE);
        }
    }
}
