//! Which `map/definition.csv` is in effect, and reading it. The file is not merged: the
//! highest layer that has one supplies the whole map.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use cwtools_file_manager::file_manager::{
    DirectoryType, LayerShadow, ScanBudget, classify_directory, expand_multiple_mods,
    is_ignored_path, read_root_descriptor, read_text_capped,
};
use cwtools_game::constants::Game;
use cwtools_index::{PROVINCES_ENUM, ProvinceTable};
use cwtools_rules::rules_types::RuleSet;

const LOGICAL_PATH: &str = "map/definition.csv";

/// Whether the province map supplies `enum[provinces]`: a HOI4 ruleset that collects it from
/// the game files.
pub fn uses_province_map(game: Game, ruleset: &RuleSet) -> bool {
    game == Game::Hoi4
        && ruleset
            .complex_enums
            .iter()
            .any(|def| def.name == PROVINCES_ENUM)
}

/// The `map/definition.csv` the game would load: the workspace's, else that of the last-loaded
/// parent with one, else the base game's. A layer's `replace_path` over `map` hides the
/// layers below it. `None` when the ignore settings match the file in effect: a lower layer's
/// map would lack the provinces this one adds.
pub fn province_map_file(
    workspace: &Path,
    parent_roots: &[PathBuf],
    vanilla: Option<&Path>,
    ignore_files: &[String],
    ignore_dirs: &[String],
) -> Option<PathBuf> {
    let replace_paths = |root: &Path| {
        read_root_descriptor(root)
            .map(|descriptor| descriptor.replace_paths)
            .unwrap_or_default()
    };
    // Each mod layer with its `replace_path`s, highest priority first.
    let mut layers: Vec<(PathBuf, Vec<String>)> =
        if classify_directory(workspace) == DirectoryType::MultipleMod {
            expand_multiple_mods(workspace)
                .into_iter()
                .rev()
                .map(|layer| (layer.root, layer.descriptor.replace_paths))
                .collect()
        } else {
            vec![(workspace.to_path_buf(), replace_paths(workspace))]
        };
    layers.extend(
        parent_roots
            .iter()
            .rev()
            .map(|root| (root.clone(), replace_paths(root))),
    );

    for (root, replaced) in layers {
        if let Some((file, logical)) = layer_file(&root) {
            return (!is_ignored_path(&logical, ignore_files, ignore_dirs)).then_some(file);
        }
        let mut shadow = LayerShadow::default();
        shadow.claim(std::iter::empty::<&str>(), &replaced);
        if shadow.hides(LOGICAL_PATH) {
            return None;
        }
    }
    layer_file(vanilla?).map(|(file, _)| file)
}

/// Read the province map at `path`. `None` when it cannot be read or is not a province map, in
/// which case no province is checked against it.
pub fn read_province_map(path: &Path) -> Option<Arc<ProvinceTable>> {
    let text = match read_text_capped(path, ScanBudget::default().read_cap()) {
        Ok((text, _)) => text,
        Err(error) => {
            eprintln!("warn: cannot read province map {}: {error}", path.display());
            return None;
        }
    };
    let table = ProvinceTable::parse(&text);
    if table.is_none() {
        eprintln!(
            "warn: not checking provinces: most rows of {} are malformed",
            path.display()
        );
    }
    table.map(Arc::new)
}

/// `root`'s own province map and its root-relative path as spelled on disk.
fn layer_file(root: &Path) -> Option<(PathBuf, String)> {
    let (map, map_name) = entry_ignoring_case(root, "map", std::fs::FileType::is_dir)?;
    let (file, file_name) =
        entry_ignoring_case(&map, "definition.csv", std::fs::FileType::is_file)?;
    Some((file, format!("{map_name}/{file_name}")))
}

/// The child of `dir` called `name` in any case, as the game resolves it. A link is neither a
/// file nor a directory here, as discovery skips links.
fn entry_ignoring_case(
    dir: &Path,
    name: &str,
    wanted: fn(&std::fs::FileType) -> bool,
) -> Option<(PathBuf, String)> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
        let actual = entry.file_name().into_string().ok()?;
        (actual.eq_ignore_ascii_case(name) && entry.file_type().is_ok_and(|kind| wanted(&kind)))
            .then(|| (entry.path(), actual))
    })
}
