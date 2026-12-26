//! The DLC archives of a game install: finding them, listing them and reading a file in them.

use std::io::Write;
use std::path::{Path, PathBuf};

use cwtools_file_manager::{
    FileError, FileKind, FileManagerConfig, ScanBudget, discover_packed_paths, dlc_archives,
    read_text_capped, split_packed_path,
};
use cwtools_test_support::{write_tree, write_zip};

const KINDS: [FileKind; 3] = [FileKind::Script, FileKind::Localisation, FileKind::Resource];

fn config(root: &Path) -> FileManagerConfig {
    FileManagerConfig {
        root: root.to_path_buf(),
        include_dirs: vec![".".into()],
        file_patterns: vec!["*.txt".into(), "*.gfx".into()],
        ..Default::default()
    }
}

fn names(root: &Path, config: &FileManagerConfig, kinds: &[FileKind]) -> Vec<String> {
    let report = discover_packed_paths(config, kinds);
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    for file in &report.files {
        assert!(file.path.starts_with(root));
    }
    let names = report.files.into_iter().map(|file| file.root_relative_path);
    names.collect()
}

#[test]
fn archives_come_from_both_pack_folders_in_order() {
    let install = write_tree(&[
        ("dlc/dlc001/dlc001.dlc", ""),
        ("dlc/loose.zip", ""),
        ("other/dlc001/dlc001.zip", ""),
        ("integrated_dlc/dlc003/a.ZIP", ""),
        ("dlc/dlc002/b.zip", ""),
        ("dlc/dlc001/dlc001.zip", ""),
    ]);
    std::fs::create_dir_all(install.path().join("dlc/dlc004/folder.zip")).unwrap();
    let archives = dlc_archives(install.path());
    let found: Vec<&Path> = archives
        .iter()
        .map(|path| path.strip_prefix(install.path()).unwrap())
        .collect();
    assert_eq!(
        found,
        [
            Path::new("dlc/dlc001/dlc001.zip"),
            Path::new("dlc/dlc002/b.zip"),
            Path::new("integrated_dlc/dlc003/a.ZIP"),
        ]
    );
}

#[test]
fn packed_files_go_by_the_path_the_game_mounts_them_at() {
    let install = tempfile::tempdir().unwrap();
    let archive = install.path().join("dlc/dlc001/dlc001.zip");
    write_zip(
        &archive,
        &[
            ("common/ideas/a.txt", "ideas = { }\n"),
            ("interface/a.gfx", "spriteTypes = { }\n"),
            ("gfx/a.dds", ""),
            ("localisation/english/a_l_english.yml", "l_english:\n"),
            // Not in a localisation folder.
            ("common/a.yml", ""),
            ("thumbnail.png", ""),
        ],
    );
    let root = install.path();
    let config = config(root);
    assert_eq!(
        names(root, &config, &[FileKind::Script]),
        ["common/ideas/a.txt", "interface/a.gfx"]
    );
    assert_eq!(
        names(root, &config, &[FileKind::Localisation]),
        ["localisation/english/a_l_english.yml"]
    );
    assert_eq!(
        names(root, &config, &[FileKind::Resource]),
        ["gfx/a.dds", "thumbnail.png"]
    );
    let script = &discover_packed_paths(&config, &[FileKind::Script]).files[0];
    assert_eq!(script.path, archive.join("common/ideas/a.txt"));
    let (text, bytes) = read_text_capped(&script.path, u64::MAX).unwrap();
    assert_eq!((text.as_str(), bytes), ("ideas = { }\n", 12));
}

#[test]
fn a_packed_file_obeys_the_size_cap() {
    let install = tempfile::tempdir().unwrap();
    let archive = install.path().join("dlc/dlc001/dlc001.zip");
    write_zip(
        &archive,
        &[("common/a.txt", "123456"), ("common/b.txt", "1234567")],
    );
    let read = |name: &str| read_text_capped(&archive.join(name), 6);
    assert_eq!(read("common/a.txt").unwrap().0, "123456");
    assert!(matches!(
        read("common/b.txt"),
        Err(FileError::OverLimit { .. })
    ));
    let mut config = config(install.path());
    config.max_file_size = 6;
    assert_eq!(names(install.path(), &config, &KINDS), ["common/a.txt"]);
}

#[test]
fn stored_and_folder_entries_and_odd_names_are_handled() {
    let install = tempfile::tempdir().unwrap();
    let archive = install.path().join("dlc/dlc001/dlc001.zip");
    std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
    let mut zip = rawzip::ZipArchiveWriter::new(std::fs::File::create(&archive).unwrap());
    zip.new_dir("common/").create().unwrap();
    for (name, text) in [
        (b"common/a.txt".as_slice(), "a = b\n"),
        (b"../../common/up.txt", "c = d\n"),
        (b"common\\back.txt", "e = f\n"),
        (b"common/not_utf8_\xff.txt", "g = h\n"),
    ] {
        let name = rawzip::path::EntryPath::verbatim(name);
        let (mut entry, config) = zip.new_file(name).start().unwrap();
        let mut writer = config.wrap(&mut entry);
        writer.write_all(text.as_bytes()).unwrap();
        let (_, descriptor) = writer.finish().unwrap();
        entry.finish(descriptor).unwrap();
    }
    zip.finish().unwrap();
    let root = install.path();
    let files = names(root, &config(root), &KINDS);
    assert_eq!(files, ["common/a.txt", "common/up.txt", "common/back.txt"]);
    let texts = files.iter().map(|name| {
        let (text, _) = read_text_capped(&archive.join(name), u64::MAX).unwrap();
        text
    });
    assert_eq!(texts.collect::<Vec<_>>(), ["a = b\n", "c = d\n", "e = f\n"]);
}

#[test]
fn a_broken_archive_does_not_hide_the_others() {
    let install = write_tree(&[("dlc/dlc001/dlc001.zip", "not an archive")]);
    let whole = install.path().join("dlc/dlc002/dlc002.zip");
    write_zip(&whole, &[("common/a.txt", "a = b\n")]);
    let report = discover_packed_paths(&config(install.path()), &KINDS);
    let broken: Vec<PathBuf> = report.failures.into_iter().map(|f| f.path).collect();
    assert_eq!(broken, [install.path().join("dlc/dlc001/dlc001.zip")]);
    let found: Vec<PathBuf> = report.files.into_iter().map(|f| f.path).collect();
    assert_eq!(found, [whole.join("common/a.txt")]);
}

#[test]
fn a_damaged_file_is_an_error_and_not_half_a_script() {
    let install = tempfile::tempdir().unwrap();
    let archive = install.path().join("dlc/dlc001/dlc001.zip");
    write_zip(&archive, &[("common/a.txt", "a = b\n")]);
    let mut bytes = std::fs::read(&archive).unwrap();
    // The data follows the 30-byte local header and the name.
    bytes[30 + "common/a.txt".len()] ^= 0x10;
    std::fs::write(&archive, bytes).unwrap();
    assert!(matches!(
        read_text_capped(&archive.join("common/a.txt"), u64::MAX),
        Err(FileError::Io(_))
    ));
}

#[test]
fn the_file_limit_covers_packed_files() {
    let install = tempfile::tempdir().unwrap();
    write_zip(
        &install.path().join("dlc/dlc001/dlc001.zip"),
        &[("common/a.txt", ""), ("common/b.txt", "")],
    );
    let limited = |max_files| {
        let mut config = config(install.path());
        config.scan_budget = ScanBudget {
            max_files,
            ..Default::default()
        };
        let report = discover_packed_paths(&config, &KINDS);
        (
            report.files.len(),
            report.failures.iter().any(|f| f.is_file_count_budget()),
        )
    };
    assert_eq!(limited(1), (1, true));
    assert_eq!(limited(2), (2, false));
    assert_eq!(limited(0), (2, false));
}

#[test]
fn only_a_pack_folder_holds_archives() {
    let split = |path: &str| {
        split_packed_path(Path::new(path))
            .map(|(archive, name)| (archive.to_str().unwrap().to_string(), name))
    };
    for archive in ["game/dlc/dlc001/dlc001.zip", "game/Integrated_DLC/x/x.ZIP"] {
        assert_eq!(
            split(&format!("{archive}/common/a.txt")),
            Some((archive.to_string(), "common/a.txt".to_string()))
        );
        assert_eq!(split(archive), None);
    }
    assert_eq!(split("mods/old.zip/common/a.txt"), None);
    assert_eq!(split("game/dlc/dlc001/common/a.txt"), None);
}
