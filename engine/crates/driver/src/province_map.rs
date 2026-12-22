//! Which `map/definition.csv` is in effect, and reading it. The file is not merged: the
//! highest layer that has one supplies the whole map. Also which strategic region and state
//! files each layer has, which are merged.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cwtools_file_manager::file_manager::{
    DirectoryType, LayerShadow, ScanBudget, classify_directory, expand_multiple_mods,
    is_ignored_path, read_root_descriptor, read_text_capped,
};
use cwtools_game::constants::Game;
use cwtools_index::{LowerList, PROVINCES_ENUM, ProvinceGroup, ProvinceSnapshot, ProvinceTable};
use cwtools_parser::parser::parse_string_without_comments;
use cwtools_rules::rules_types::RuleSet;
use cwtools_string_table::string_table::StringTable;
use cwtools_validation::per_game::hoi4::collect_province_list;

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

/// What the strategic region and state folders hold in every layer, for judging the
/// per-file lists of the workspace against `map_file`, the province map in effect. `None`
/// for a folder of several mods, whose lists are not indexed by folder.
pub fn province_snapshot(
    workspace: &Path,
    parent_roots: &[PathBuf],
    vanilla: Option<&Path>,
    map_file: &Path,
    table: &StringTable,
) -> Option<ProvinceSnapshot> {
    let workspace_type = classify_directory(workspace);
    if workspace_type == DirectoryType::MultipleMod {
        return None;
    }
    let is_game = workspace_type == DirectoryType::Vanilla
        || workspace.join("launcher-settings.json").is_file();
    // The mods, highest priority first, then the base game.
    let mods = std::iter::once(workspace).chain(parent_roots.iter().rev().map(PathBuf::as_path));
    let layers: Vec<&Path> = mods.chain(vanilla).collect();

    let mut snapshot = ProvinceSnapshot {
        workspace_map: map_file
            .starts_with(workspace)
            .then(|| map_file.to_path_buf()),
        ..ProvinceSnapshot::default()
    };
    let mut lower = BTreeMap::new();
    for group in ProvinceGroup::ALL {
        let mut found = true;
        let mut replaced = LayerShadow::default();
        let mut own_files = false;
        let mut base_game_read = false;
        for (depth, &root) in layers.iter().enumerate() {
            let is_vanilla = vanilla.is_some() && depth + 1 == layers.len();
            // A mod that ships neither the map nor these files has nothing to report,
            // so the layers below it are not read.
            if depth > 0 && snapshot.workspace_map.is_none() && !own_files {
                found = false;
                break;
            }
            let files = match group_files(root, group) {
                Ok(files) => files,
                Err(error) => {
                    eprintln!(
                        "warn: not checking for unlisted provinces: {}: {error}",
                        root.display()
                    );
                    found = false;
                    continue;
                }
            };
            base_game_read |= is_vanilla && !files.is_empty();
            for (name, file) in files {
                let path = name.to_ascii_lowercase();
                if depth == 0 {
                    own_files = true;
                    snapshot.workspace_files.insert(path);
                    continue;
                }
                let hidden = replaced.hides(&path);
                // A hidden file only matters for what an override of it dropped.
                if lower.contains_key(&path) || (hidden && snapshot.workspace_map.is_some()) {
                    continue;
                }
                match read_list(&file, &name, table) {
                    Some(list) => {
                        lower.insert(path, LowerList { list, hidden });
                    }
                    None => found = false,
                }
            }
            if !is_vanilla && let Some(descriptor) = read_root_descriptor(root) {
                replaced.claim(std::iter::empty::<&str>(), &descriptor.replace_paths);
            }
        }
        let [parent, folder] = group.folder();
        let base_game_hidden = replaced.hides(&format!("{parent}/{folder}/any.txt"));
        snapshot.set_found(
            group,
            found && (base_game_read || base_game_hidden || is_game),
        );
    }
    snapshot.lower = lower.into_values().collect();
    Some(snapshot)
}

/// The script files the game reads for `group` under `root`, each with its root-relative
/// path. An error when it may read some this cannot see: through a link or a subfolder, or
/// from a folder that cannot be listed.
fn group_files(root: &Path, group: ProvinceGroup) -> std::io::Result<Vec<(String, PathBuf)>> {
    let unseen = || std::io::Error::other("a link or subfolder may hold more files");
    let mut folder = root.to_path_buf();
    for wanted in group.folder() {
        let mut found = None;
        for entry in std::fs::read_dir(&folder)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
            {
                if !entry.file_type()?.is_dir() {
                    return Err(unseen());
                }
                found = Some(entry.path());
            }
        }
        let Some(found) = found else {
            return Ok(Vec::new());
        };
        folder = found;
    }
    let [parent, child] = group.folder();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&folder)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            return Err(unseen());
        }
        let file_name = entry.file_name().into_string().map_err(|_| unseen())?;
        let name = format!("{parent}/{child}/{file_name}");
        if ProvinceGroup::of(&name) == Some(group) && !is_ignored_path(&name, &[], &[]) {
            files.push((name, entry.path()));
        }
    }
    Ok(files)
}

/// The list a parent mod's or the base game's `file` gives, `None` when it cannot be read.
fn read_list(file: &Path, name: &str, table: &StringTable) -> Option<cwtools_index::ProvinceList> {
    let (text, _) = read_text_capped(file, ScanBudget::default().read_cap())
        .inspect_err(|error| eprintln!("warn: cannot read {}: {error}", file.display()))
        .ok()?;
    // Only numbers are kept, so nothing it interns needs to outlive the parse.
    let table = table.with_overlay();
    let parsed = parse_string_without_comments(&text, &table);
    collect_province_list(&parsed, &table, name)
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
