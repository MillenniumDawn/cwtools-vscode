use super::*;

#[test]
fn mod_descriptor_robust_values() {
    // #213: trailing comments, quoted '=', and unquoted values must parse.
    let d = parse_mod_descriptor_str(
        "name = \"Test = Mod\"\n\
             path = \"mod/root\"  # the root\n\
             replace_path = \"common/ideas\"\n\
             replace_path = \"common/foo=bar\"\n\
             replace_path = \"events\" # keep vanilla out\n\
             replace_path = common/units\n\
             replace_path = common/raids # bare with comment\n\
             # a comment line\n\
             dependencies = { \"ModA\" \"ModB\" }\n",
    );
    assert_eq!(d.name, "Test = Mod");
    assert_eq!(d.path.as_deref(), Some("mod/root"));
    assert_eq!(
        d.replace_paths,
        vec![
            "common/ideas",
            "common/foo=bar",
            "events",
            "common/units",
            "common/raids",
        ]
    );
}

#[test]
fn mod_descriptor_clean_lines_unchanged() {
    let d = parse_mod_descriptor_str(
        "name=\"Millennium Dawn\"\nreplace_path = \"common/ideas\"\nreplace_path = \"events\"\n",
    );
    assert_eq!(d.name, "Millennium Dawn");
    assert_eq!(d.replace_paths, vec!["common/ideas", "events"]);
}

#[test]
fn glob_matching() {
    assert!(glob_match("*.txt", "foo.txt"));
    assert!(!glob_match("*.txt", "foo.png"));
    assert!(glob_match("*.cwt", "rules.cwt"));
    assert!(glob_match("foo*", "foobar"));
    assert!(!glob_match("foo*", "barfoo"));
    assert!(glob_match("f?o.txt", "foo.txt"));
    assert!(!glob_match("f?o.txt", "fooo.txt"));
}

#[test]
fn glob_match_multi_wildcard() {
    assert!(glob_match("*foo*", "barfoobar"));
    assert!(glob_match("*foo*", "foo"));
    assert!(glob_match("*foo*", "xfoox"));
    assert!(!glob_match("*foo*", "bar"));
    assert!(glob_match("fo?*", "foobar"));
    assert!(!glob_match("fo?*", "fo")); // needs at least one char after "fo"
}

#[test]
fn path_globs_match_a_location_not_just_a_name() {
    // #244: the VS Code client rewrites every `errors.ignorefiles` entry to
    // `**/<name>`, which matched nothing while every ignore pattern was a name glob.
    assert!(ignore_glob_match("**/skip.txt", "skip.txt", "skip.txt"));
    assert!(ignore_glob_match(
        "**/skip.txt",
        "skip.txt",
        "common/units/skip.txt"
    ));
    assert!(!ignore_glob_match(
        "**/skip.txt",
        "keep.txt",
        "common/keep.txt"
    ));
    assert!(ignore_glob_match(
        "**/99_README**.txt",
        "99_README_units.txt",
        "common/99_README_units.txt"
    ));
    assert!(ignore_glob_match("*.md", "notes.md", "docs/notes.md"));
    assert!(ignore_glob_match("*.md", "notes.md", ""));
    assert!(!ignore_glob_match("*.md", "notes.txt", "docs/notes.txt"));
}

#[test]
fn path_globs_anchor_at_the_root_and_respect_segments() {
    assert!(ignore_glob_match(
        "common/foo.txt",
        "foo.txt",
        "common/foo.txt"
    ));
    assert!(!ignore_glob_match(
        "common/foo.txt",
        "foo.txt",
        "gfx/common/foo.txt"
    ));
    assert!(ignore_glob_match(
        "/common/foo.txt",
        "foo.txt",
        "common/foo.txt"
    ));
    assert!(!ignore_glob_match(
        "common/*.txt",
        "foo.txt",
        "common/units/foo.txt"
    ));
    assert!(ignore_glob_match(
        "common/**/*.txt",
        "foo.txt",
        "common/units/foo.txt"
    ));
    assert!(ignore_glob_match(
        "gfx/**/*.dds",
        "f.dds",
        "gfx/interface/goals/f.dds"
    ));
    assert!(ignore_glob_match(
        "common/**/foo.txt",
        "foo.txt",
        "common/foo.txt"
    ));
    assert!(ignore_glob_match("build/", "foo.txt", "build/a/foo.txt"));
    assert!(!ignore_glob_match("build/", "foo.txt", "src/foo.txt"));
    // The Windows spelling of a path pattern means the same thing.
    assert!(ignore_glob_match(
        "common\\foo.txt",
        "foo.txt",
        "common/foo.txt"
    ));
}

/// Dynamic-programming reference matcher used to check the greedy implementation.
fn glob_dp_reference(p: &[char], t: &[char]) -> bool {
    let m = p.len();
    let n = t.len();
    let mut dp = vec![false; n + 1];
    dp[0] = true;
    for i in 1..=m {
        let mut prev_diag = dp[0];
        dp[0] = dp[0] && p[i - 1] == '*';
        for j in 1..=n {
            let above = dp[j];
            if p[i - 1] == '*' {
                dp[j] = dp[j] || dp[j - 1];
            } else if p[i - 1] == '?' || p[i - 1] == t[j - 1] {
                dp[j] = prev_diag;
            } else {
                dp[j] = false;
            }
            prev_diag = above;
        }
    }
    dp[n]
}

fn reference_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_dp_reference(&p, &t)
}

#[test]
fn glob_greedy_agrees_with_reference_dp_exhaustive() {
    let alphabet = ['a', 'b', '*', '?'];
    let mut strings: Vec<String> = vec![String::new()];
    for _ in 1..=4 {
        let prev: Vec<String> = strings.clone();
        for s in &prev {
            for &c in &alphabet {
                let mut next = s.clone();
                next.push(c);
                strings.push(next);
            }
        }
    }
    for p in &strings {
        for t in &strings {
            assert_eq!(
                glob_match(p, t),
                reference_match(p, t),
                "mismatch for pattern {p:?} text {t:?}"
            );
        }
    }
}

#[test]
fn glob_greedy_agrees_with_reference_dp_randomized() {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let alphabet = ['a', 'b', 'c', 'x', 'y', '*', '?'];
    for _ in 0..5000 {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let plen = (state % 12) as usize;
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let tlen = (state % 20) as usize;
        let p: String = (0..plen)
            .map(|_| alphabet[((state >> 32) % 7) as usize])
            .collect();
        let t: String = (0..tlen)
            .map(|_| alphabet[((state >> 16) % 7) as usize])
            .collect();
        assert_eq!(
            glob_match(&p, &t),
            reference_match(&p, &t),
            "mismatch for pattern {p:?} text {t:?}"
        );
    }
}

#[test]
fn glob_worst_case_pattern_completes() {
    // #169 regression: a 1 MB `?`-heavy pattern used to force ~255M DP iterations
    // per maximum-length filename. The greedy matcher is linear here.
    let pat = "?".repeat(1024 * 1024);
    let text = "a".repeat(255);
    assert!(!glob_match(&pat, &text));
    // Star-segment worst case at the config length cap. The `?` keeps the pattern
    // off the `*.ext` fast path so the backtracking runs.
    let pat = format!("*{}?{}b", "a".repeat(512), "a".repeat(511));
    let text = format!("{}c", "a".repeat(255));
    assert!(!glob_match(&pat, &text));
    assert!(glob_match(
        &format!("*{}", "a".repeat(1024)),
        &"a".repeat(3000)
    ));
}

#[test]
fn default_excludes_skip_changelog_and_markdown() {
    let cfg = FileManagerConfig::default();
    assert!(cfg.exclude_patterns.iter().any(|p| p == "Changelog.txt"));
    assert!(cfg.exclude_patterns.iter().any(|p| p == "*.md"));
}

/// `is_ignored_logical_path` reads the static directly instead of building
/// a config per call, so the two must not drift apart.
#[test]
fn default_excludes_match_the_shared_static() {
    let cfg = FileManagerConfig::default();
    assert_eq!(cfg.exclude_patterns, DEFAULT_EXCLUDE_PATTERNS);
    for pat in DEFAULT_EXCLUDE_PATTERNS {
        let mut sample = pat.replace('*', "notes");
        if !sample.contains('/') {
            sample.insert_str(0, "common/");
        }
        assert!(
            is_ignored_logical_path(&sample, &[]),
            "{sample} should be ignored"
        );
        assert!(
            is_ignored_logical_path(&sample.replace('/', "\\"), &[]),
            "{sample} should be ignored behind a backslash too"
        );
    }
    for (path, ignored) in [
        ("map/buildings.txt", true),
        ("map/unitstacks.txt", true),
        ("map/railways.txt", false),
        ("common/map/buildings.txt", false),
        ("common/ideas/usa.txt", false),
    ] {
        assert_eq!(is_ignored_logical_path(path, &[]), ignored, "{path}");
    }
}

#[test]
fn exclude_dir_patterns_skips_matching_dirs() {
    use std::fs;
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let root = tmp.path();

    for rel in [
        "common/foo.txt",
        "temp/skipme.txt",
        "template/keepme.txt",
        "notes/Changelog.txt",
    ] {
        if let Some(parent) = std::path::Path::new(rel).parent() {
            fs::create_dir_all(root.join(parent)).unwrap();
        }
        fs::write(root.join(rel), "").unwrap();
    }

    let cfg = FileManagerConfig {
        root: root.to_path_buf(),
        include_dirs: vec![".".into()],
        exclude_dir_patterns: vec!["temp".into()],
        ..Default::default()
    };

    let fm = FileManager::new(cfg);
    let mut paths = Vec::new();
    fm.collect_paths(root, &mut paths, &mut Vec::new()).unwrap();
    let names: Vec<String> = paths.iter().map(|(_, lp)| lp.clone()).collect();

    assert!(names.iter().any(|n| n.ends_with("common/foo.txt")));
    assert!(
        names.iter().any(|n| n.ends_with("template/keepme.txt")),
        "template/ should NOT match the exact 'temp' pattern"
    );
    assert!(
        !names.iter().any(|n| n.ends_with("temp/skipme.txt")),
        "temp/ should be skipped by exclude_dir_patterns"
    );
    assert!(
        !names.iter().any(|n| n.ends_with("notes/Changelog.txt")),
        "Changelog.txt should be skipped by default exclude_patterns"
    );
}

/// A pattern also covers the folders a walk starts in and those above them (#2044).
#[test]
fn exclude_dir_patterns_cover_the_included_folders() {
    let tmp = tempfile::TempDir::new().unwrap();
    let mod_root = tmp.path().join("alpha");
    for file in ["common/a.txt", "events/b.txt", "map/galaxy/c.txt"] {
        let path = mod_root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "x = 1").unwrap();
    }
    std::fs::create_dir(tmp.path().join("mod")).unwrap();
    std::fs::write(tmp.path().join("mod/alpha.mod"), "path = \"alpha\"").unwrap();
    let found = |pattern: &str| {
        let manager = |root: &Path| {
            FileManager::new(FileManagerConfig {
                root: root.to_path_buf(),
                include_dirs: ["common", "events", "map/galaxy"].map(Into::into).into(),
                exclude_dir_patterns: vec![pattern.into()],
                ..Default::default()
            })
        };
        let names = |files: Vec<DiscoveredFile>| -> Vec<String> {
            files.into_iter().map(|file| file.logical_path).collect()
        };
        let single = names(manager(&mod_root).discover_files().unwrap());
        let multi = names(manager(tmp.path()).discover_files_multi_mod().unwrap());
        assert_eq!(single, multi, "{pattern}");
        single
    };
    for pattern in ["events", "events/", "**/events", "ev*"] {
        assert_eq!(
            found(pattern),
            ["common/a.txt", "map/galaxy/c.txt"],
            "{pattern}"
        );
    }
    for pattern in ["map", "galaxy", "map/galaxy", "map/*"] {
        assert_eq!(
            found(pattern),
            ["common/a.txt", "events/b.txt"],
            "{pattern}"
        );
    }
    assert_eq!(found("event").len(), 3);
}

/// The whole root is no folder that a pattern can name.
#[test]
fn exclude_dir_patterns_spare_the_root() {
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir(tmp.path().join(".hidden")).unwrap();
    for file in ["a.txt", ".hidden/b.txt"] {
        std::fs::write(tmp.path().join(file), "x = 1").unwrap();
    }
    let manager = FileManager::new(FileManagerConfig {
        root: tmp.path().to_path_buf(),
        include_dirs: vec![".".into()],
        exclude_dir_patterns: vec![".*".into()],
        ..Default::default()
    });
    let files = manager.discover_files().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].logical_path, "a.txt");
}

/// `exclude_dir_patterns` (`ignoreDirectories`) must prune an ignored subtree in a
/// multi-mod workspace just as it does for single-mod discovery, so the two paths
/// agree on directory ignore semantics (#412).
#[test]
fn exclude_dir_patterns_skips_matching_dirs_multi_mod() {
    use std::fs;
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws = tmp.path();

    fs::create_dir_all(ws.join("mod")).unwrap();
    fs::write(
        ws.join("mod/alpha.mod"),
        "name = \"Alpha Mod\"\npath = \"alpha\"\n",
    )
    .unwrap();
    fs::create_dir_all(ws.join("alpha/common/temp")).unwrap();
    fs::create_dir_all(ws.join("alpha/common/template")).unwrap();
    fs::write(ws.join("alpha/common/keep.txt"), "x = 1").unwrap();
    fs::write(ws.join("alpha/common/temp/skip.txt"), "x = 1").unwrap();
    fs::write(ws.join("alpha/common/template/keep2.txt"), "x = 1").unwrap();

    let fm = FileManager::new(FileManagerConfig {
        root: ws.to_path_buf(),
        include_dirs: vec!["common".into()],
        exclude_dir_patterns: vec!["temp".into()],
        ..Default::default()
    });
    let names: Vec<String> = fm
        .discover_files_multi_mod()
        .unwrap()
        .into_iter()
        .map(|f| f.logical_path)
        .collect();

    assert!(
        names.iter().any(|n| n.ends_with("common/keep.txt")),
        "keep must survive: {names:?}"
    );
    assert!(
        names
            .iter()
            .any(|n| n.ends_with("common/template/keep2.txt")),
        "template/ must NOT match the exact 'temp' pattern: {names:?}"
    );
    assert!(
        !names.iter().any(|n| n.ends_with("common/temp/skip.txt")),
        "temp/ must be skipped by exclude_dir_patterns in multi-mod: {names:?}"
    );
}

#[test]
fn root_resources_skipped_but_common_resources_indexed() {
    use std::fs;
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let root = tmp.path();
    for rel in ["common/resources/00_resources.txt", "resources/scratch.txt"] {
        fs::create_dir_all(root.join(Path::new(rel).parent().unwrap())).unwrap();
        fs::write(root.join(rel), "").unwrap();
    }

    let fm = FileManager::new(FileManagerConfig {
        root: root.to_path_buf(),
        include_dirs: vec![".".into()],
        ..Default::default()
    });
    let mut paths = Vec::new();
    fm.collect_paths(root, &mut paths, &mut Vec::new()).unwrap();
    let files: Vec<String> = paths.iter().map(|(_, lp)| lp.clone()).collect();
    assert!(
        files
            .iter()
            .any(|n| n.ends_with("common/resources/00_resources.txt")),
        "common/resources must be indexed: {files:?}"
    );
    assert!(
        !files.iter().any(|n| n.ends_with("resources/scratch.txt")),
        "root resources/ must be skipped: {files:?}"
    );
}

#[test]
fn classification_ignores_files_named_mod_or_mods() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("mod"), "ordinary file").unwrap();
    std::fs::write(tmp.path().join("mods"), "ordinary file").unwrap();
    let (kind, failures) = classify_directory_with_failures(tmp.path());
    assert_eq!(kind, DirectoryType::Unknown);
    assert!(failures.is_empty());
}

#[test]
fn classify_ext() {
    assert_eq!(classify_extension(Path::new("foo.txt")), FileKind::Script);
    assert_eq!(classify_extension(Path::new("foo.gui")), FileKind::Script);
    assert_eq!(classify_extension(Path::new("foo.gfx")), FileKind::Script);
    assert_eq!(classify_extension(Path::new("foo.asset")), FileKind::Script);
    assert_eq!(
        classify_extension(Path::new("foo.yml")),
        FileKind::Localisation
    );
    assert_eq!(classify_extension(Path::new("foo.csv")), FileKind::Resource);
    assert_eq!(classify_extension(Path::new("foo.dds")), FileKind::Resource);
    assert_eq!(classify_extension(Path::new("foo.png")), FileKind::Resource);
}

#[test]
fn logical_path_stripping() {
    let root = PathBuf::from("/mnt/mod");
    let path = PathBuf::from("/mnt/mod/common/effects/foo.txt");
    assert_eq!(compute_logical_path(&path, &root), "common/effects/foo.txt");
}

#[test]
fn logical_path_fallback() {
    let root = PathBuf::from("/other");
    let path = PathBuf::from("/mnt/mod/foo.txt");
    assert_eq!(compute_logical_path(&path, &root), "foo.txt");
}

#[test]
fn cp1252_e_acute_0xe9() {
    assert_eq!(cp1252_byte(0xE9), 'é');
}

#[test]
fn cp1252_euro_sign_0x80() {
    assert_eq!(cp1252_byte(0x80), '€');
}

#[test]
fn cp1252_ascii_passthrough() {
    assert_eq!(cp1252_byte(b'A'), 'A');
    assert_eq!(cp1252_byte(b'\n'), '\n');
}

#[test]
fn read_text_cp1252_bytes_via_tmpfile() {
    use std::io::Write as _;

    let bytes: &[u8] = b"caf\xE9\n";
    let mut tmp = tempfile::NamedTempFile::new().expect("tempfile");
    tmp.write_all(bytes).expect("write");

    let text = read_text(tmp.path()).expect("read_text");
    assert_eq!(text, "caf\u{E9}\n", "0xE9 should decode as é (U+00E9)");
}

#[test]
fn decode_bytes_reports_the_encoding_the_leading_bytes_describe() {
    let body = b"l_english:\n key: \"hi\"\n";

    let mut with_bom = UTF8_BOM.to_vec();
    with_bom.extend_from_slice(body);
    let (text, enc) = decode_bytes(with_bom);
    assert_eq!(enc, FileEncoding::Utf8Bom);
    assert!(
        text.starts_with('\u{FEFF}'),
        "the BOM stays in the text for the parsers to strip, got: {text:?}"
    );

    let (text, enc) = decode_bytes(body.to_vec());
    assert_eq!(enc, FileEncoding::Utf8NoBom);
    assert_eq!(text.as_bytes(), body);

    // A lone 0xE9 is valid CP-1252 and invalid UTF-8, so the sniff has to
    // fall through to the byte-wise decode rather than report a BOM-less
    // UTF-8 file.
    let (text, enc) = decode_bytes(b"key: \"caf\xE9\"\n".to_vec());
    assert_eq!(enc, FileEncoding::NonUtf8);
    assert!(text.contains('\u{E9}'), "got: {text:?}");
}

/// A UTF-16 file is not UTF-8 with a BOM, and it has to be reported as such
/// rather than mistaken for one: `FF FE` / `FE FF` are not the UTF-8 BOM,
/// and a UTF-16 body is not valid UTF-8 either.
#[test]
fn decode_bytes_does_not_take_a_utf16_bom_for_a_utf8_one() {
    for bom in [[0xFFu8, 0xFE], [0xFE, 0xFF]] {
        let mut bytes = bom.to_vec();
        bytes.extend_from_slice(&[0x6C, 0x00, 0x5F, 0x00]); // "l_" in UTF-16
        let (_, enc) = decode_bytes(bytes);
        assert_eq!(enc, FileEncoding::NonUtf8, "for BOM {bom:02X?}");
    }
}

/// A prefix of the BOM is not a BOM. Two of the three bytes and the file is
/// still BOM-less, which is what CW254 reports.
#[test]
fn decode_bytes_needs_all_three_bom_bytes() {
    let mut bytes = UTF8_BOM[..2].to_vec();
    bytes.extend_from_slice(b"l_english:\n");
    let (_, enc) = decode_bytes(bytes);
    assert_eq!(enc, FileEncoding::NonUtf8, "0xEF 0xBB alone is not UTF-8");

    let (_, enc) = decode_bytes(UTF8_BOM.to_vec());
    assert_eq!(enc, FileEncoding::Utf8Bom, "a BOM and nothing else");
}

#[test]
fn read_text_with_encoding_sniffs_a_real_bom_off_disk() {
    use std::io::Write as _;

    let body = b"l_english:\n key: \"hi\"\n";
    let mut bommed = UTF8_BOM.to_vec();
    bommed.extend_from_slice(body);

    let mut tmp = tempfile::NamedTempFile::new().expect("tempfile");
    tmp.write_all(&bommed).expect("write");
    let (_, enc) = read_text_with_encoding(tmp.path()).expect("read");
    assert_eq!(enc, FileEncoding::Utf8Bom);

    let mut plain = tempfile::NamedTempFile::new().expect("tempfile");
    plain.write_all(body).expect("write");
    let (_, enc, len) = read_text_capped_with_encoding(plain.path(), 1024).expect("read");
    assert_eq!(enc, FileEncoding::Utf8NoBom);
    assert_eq!(len, body.len() as u64);
}

#[test]
fn layer_shadow_replacement_fingerprint_is_stable_and_order_independent() {
    let mut first = LayerShadow::default();
    first.claim([], &["common\\Ideas/".to_string(), "events".to_string()]);
    assert_eq!(first.replacement_fingerprint(), "rp:02d0a63899a8bce8");

    let mut reversed = LayerShadow::default();
    reversed.claim([], &["events".to_string(), "common/ideas".to_string()]);
    reversed.claim([], &["events".to_string()]);
    assert_eq!(reversed.replacement_fingerprint(), "rp:02d0a63899a8bce8");
}

#[test]
fn layer_shadow_hides_a_same_path_file_case_insensitively() {
    let mut shadow = LayerShadow::default();
    shadow.claim(["common/ideas/X.txt"], &[]);
    assert!(shadow.hides("common/ideas/x.txt"));
    assert!(shadow.hides("common\\ideas\\X.TXT"));
    assert!(!shadow.hides("common/ideas/y.txt"));
}

#[test]
fn layer_shadow_replace_path_hides_direct_children_not_nested_or_sibling_files() {
    let mut shadow = LayerShadow::default();
    shadow.claim([], &["common\\Ideas/".to_string()]);
    assert!(shadow.hides("common/ideas/a.txt"));
    assert!(!shadow.hides("common/ideas/nested/b.txt"));
    assert!(!shadow.hides("common/ideas_extra/c.txt"));
    assert!(!shadow.hides("common/national_focus/d.txt"));
}

#[test]
fn layer_shadow_claims_descriptor_paths_relative_to_the_install_root() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let mod_root = tmp.path().join("mod");
    let vanilla_root = tmp.path().join("vanilla");
    let hidden = vanilla_root.join("common/IDEAS/hidden.txt");
    let nested = vanilla_root.join("common/IDEAS/nested/kept.txt");
    let sibling = vanilla_root.join("common/ideas_extra/kept.txt");
    std::fs::create_dir_all(hidden.parent().unwrap()).unwrap();
    std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
    std::fs::create_dir_all(sibling.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&mod_root).unwrap();
    std::fs::write(
        mod_root.join("descriptor.mod"),
        r#"name = "Mod"
replace_path = "COMMON/ideas"
"#,
    )
    .unwrap();

    let mut shadow = LayerShadow::default();
    shadow.claim_descriptor(&mod_root);

    assert!(shadow.hides_file_under(&vanilla_root, &hidden));
    assert!(!shadow.hides_file_under(&vanilla_root, &nested));
    assert!(!shadow.hides_file_under(&vanilla_root, &sibling));
}

#[cfg(unix)]
#[test]
fn layer_shadow_matches_cached_paths_through_a_different_root_alias() {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let mod_root = tmp.path().join("mod");
    let vanilla_root = tmp.path().join("vanilla");
    let vanilla_alias = tmp.path().join("vanilla-alias");
    let hidden = vanilla_root.join("common/ideas/hidden.txt");
    std::fs::create_dir_all(&mod_root).unwrap();
    std::fs::create_dir_all(hidden.parent().unwrap()).unwrap();
    std::fs::write(&hidden, "").unwrap();
    std::fs::write(
        mod_root.join("descriptor.mod"),
        "replace_path = \"common/ideas\"\n",
    )
    .unwrap();
    symlink(&vanilla_root, &vanilla_alias).unwrap();

    let mut shadow = LayerShadow::default();
    shadow.claim_descriptor(&mod_root);

    assert!(shadow.hides_file_under(&vanilla_alias, &hidden));
}

#[cfg(windows)]
#[test]
fn layer_shadow_matches_cached_paths_when_root_casing_changes() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let mod_root = tmp.path().join("mod");
    let vanilla_root = tmp.path().join("VanillaInstall");
    let hidden = vanilla_root.join("common/ideas/hidden.txt");
    std::fs::create_dir_all(&mod_root).unwrap();
    std::fs::create_dir_all(hidden.parent().unwrap()).unwrap();
    std::fs::write(&hidden, "").unwrap();
    std::fs::write(
        mod_root.join("descriptor.mod"),
        "replace_path = \"common/ideas\"\n",
    )
    .unwrap();
    let differently_cased_root = PathBuf::from(vanilla_root.to_string_lossy().to_ascii_uppercase());

    let mut shadow = LayerShadow::default();
    shadow.claim_descriptor(&mod_root);

    assert!(shadow.hides_file_under(&differently_cased_root, &hidden));
}

#[test]
fn layer_shadow_later_parent_hides_an_earlier_one_but_not_the_primary() {
    // Walk order is primary, then parents last-loaded first. A parent's
    // replace_path is claimed after the primary's files were kept, so it
    // only reaches the parents below it.
    let mut shadow = LayerShadow::default();
    shadow.claim(["common/ideas/primary.txt"], &[]);
    let later_parent = ["common/ideas/primary.txt", "common/ideas/shared.txt"];
    let kept: Vec<&str> = later_parent
        .into_iter()
        .filter(|path| !shadow.hides(path))
        .collect();
    assert_eq!(kept, vec!["common/ideas/shared.txt"]);
    shadow.claim(kept, &["common/ideas".to_string()]);
    assert!(shadow.hides("common/ideas/shared.txt"));
    assert!(shadow.hides("common/ideas/earlier_only.txt"));
}

#[test]
fn read_root_descriptor_reads_replace_paths_and_tolerates_a_missing_file() {
    let dir = tempfile::TempDir::new().expect("tmpdir");
    assert!(read_root_descriptor(dir.path()).is_none());
    std::fs::write(
        dir.path().join("descriptor.mod"),
        "name=\"Parent\"\nreplace_path=\"common/ideas\"\n",
    )
    .unwrap();
    let descriptor = read_root_descriptor(dir.path()).expect("descriptor");
    assert_eq!(descriptor.name, "Parent");
    assert_eq!(descriptor.replace_paths, vec!["common/ideas".to_string()]);
}

#[test]
fn multi_mod_replace_path_suppresses_vanilla() {
    use std::collections::HashMap;
    use std::fs;

    let workspace = tempfile::TempDir::new().expect("tmpdir");
    let wsp = workspace.path();

    let vanilla = wsp.join("vanilla");
    fs::create_dir_all(vanilla.join("common")).unwrap();
    fs::write(vanilla.join("common/foo.txt"), "vanilla").unwrap();

    let moda_root = wsp.join("moda");
    fs::create_dir_all(moda_root.join("common")).unwrap();
    fs::write(moda_root.join("common/foo.txt"), "moda").unwrap();

    let modb_root = wsp.join("modb");
    fs::create_dir_all(modb_root.join("events")).unwrap();
    fs::write(modb_root.join("events/bar.txt"), "modb").unwrap();

    let mods = vec![
        ResolvedMod {
            descriptor: ModDescriptor {
                name: "ModA".into(),
                path: Some(moda_root.to_str().unwrap().to_string()),
                replace_paths: vec!["common".into()],
            },
            root: moda_root.clone(),
        },
        ResolvedMod {
            descriptor: ModDescriptor {
                name: "ModB".into(),
                path: Some(modb_root.to_str().unwrap().to_string()),
                replace_paths: vec![],
            },
            root: modb_root.clone(),
        },
    ];

    let include_dirs = vec!["common".to_string(), "events".to_string()];
    let files = discover_files_multi_mod(
        Some(&vanilla),
        &mods,
        &include_dirs,
        &[],
        ScanBudget::default(),
    )
    .unwrap();

    let by_logical: HashMap<String, String> = files
        .iter()
        .map(|(abs, logical)| {
            let content = fs::read_to_string(abs).unwrap_or_default();
            (logical.clone(), content)
        })
        .collect();

    assert_eq!(
        by_logical.get("common/foo.txt").map(|s| s.as_str()),
        Some("moda"),
        "ModA's common/foo.txt should win; vanilla suppressed by replace_path"
    );

    assert!(
        by_logical.contains_key("events/bar.txt"),
        "ModB events/bar.txt should be present"
    );
}

#[test]
fn multi_mod_workspace_expands_and_overrides() {
    use std::collections::HashMap;
    use std::fs;

    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let ws = tmp.path();

    fs::create_dir_all(ws.join("mod")).unwrap();
    fs::write(
        ws.join("mod/alpha.mod"),
        "name = \"Alpha Mod\"\npath = \"alpha\"\n",
    )
    .unwrap();
    fs::write(
        ws.join("mod/bravo.mod"),
        "name = \"Bravo Mod\"\npath = \"bravo\"\n",
    )
    .unwrap();

    fs::create_dir_all(ws.join("alpha/common")).unwrap();
    fs::create_dir_all(ws.join("alpha/localisation")).unwrap();
    fs::write(ws.join("alpha/common/foo.txt"), "shared = alpha").unwrap();
    fs::write(ws.join("alpha/common/only_a.txt"), "only = alpha").unwrap();
    fs::write(ws.join("alpha/common/README.md"), "notes").unwrap();
    fs::write(ws.join("alpha/localisation/x.yml"), "l_english:").unwrap();

    fs::create_dir_all(ws.join("bravo/common")).unwrap();
    fs::create_dir_all(ws.join("bravo/events")).unwrap();
    fs::write(ws.join("bravo/common/foo.txt"), "shared = bravo").unwrap();
    fs::write(ws.join("bravo/events/e.txt"), "evt = bravo").unwrap();

    assert_eq!(classify_directory(ws), DirectoryType::MultipleMod);

    let mods = expand_multiple_mods(ws);
    assert_eq!(
        mods.iter()
            .map(|m| m.descriptor.name.as_str())
            .collect::<Vec<_>>(),
        vec!["Alpha Mod", "Bravo Mod"],
        "mods resolve name-sorted"
    );

    let mut fm = FileManager::new(FileManagerConfig {
        root: ws.to_path_buf(),
        include_dirs: vec!["common".into(), "events".into()],
        ..Default::default()
    });
    let files = fm
        .discover_and_parse_multi_mod()
        .expect("multi-mod discover");

    let by_logical: HashMap<String, PathBuf> = files
        .iter()
        .map(|f| (f.logical_path.clone(), f.path.clone()))
        .collect();

    let foo = by_logical
        .get("common/foo.txt")
        .expect("common/foo.txt present");
    assert_eq!(
        fs::read_to_string(foo).unwrap(),
        "shared = bravo",
        "Bravo's common/foo.txt overrides Alpha's"
    );
    assert!(by_logical.contains_key("common/only_a.txt"));
    assert!(by_logical.contains_key("events/e.txt"));
    assert!(
        !by_logical.keys().any(|k| k.ends_with("README.md")),
        "*.md excluded: {by_logical:?}"
    );
    assert!(
        !by_logical.keys().any(|k| k.ends_with(".yml")),
        "loc files are not script-discovered: {by_logical:?}"
    );
}

#[test]
fn multi_mod_parsing_preserves_errors_and_read_limits() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("mod")).unwrap();
    std::fs::create_dir_all(root.join("alpha/common")).unwrap();
    std::fs::write(root.join("mod/alpha.mod"), "name = Alpha\npath = alpha\n").unwrap();
    std::fs::write(root.join("alpha/common/broken.txt"), "x = { # comment\n").unwrap();
    std::fs::write(root.join("alpha/common/large.txt"), "x".repeat(100)).unwrap();
    let mut fm = FileManager::new(FileManagerConfig {
        root: root.to_path_buf(),
        scan_budget: ScanBudget {
            max_file_size: 50,
            ..Default::default()
        },
        ..Default::default()
    });

    let files = fm.discover_and_parse_multi_mod().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, root.join("alpha/common/broken.txt"));
    assert_eq!(files[0].logical_path, "common/broken.txt");
    assert!(!files[0].errors.is_empty());
    assert!(files[0].arena.comments.is_empty());

    fm.config.scan_budget.max_bytes = 1;
    assert!(fm.discover_and_parse_multi_mod().unwrap().is_empty());
}

#[test]
fn single_mod_directory_classifies_as_mod() {
    use std::fs;
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let root = tmp.path();
    fs::create_dir_all(root.join("common")).unwrap();
    fs::create_dir_all(root.join("events")).unwrap();
    fs::write(root.join("common/foo.txt"), "x = 1").unwrap();

    assert_eq!(classify_directory(root), DirectoryType::Mod);

    let fm = FileManager::new(FileManagerConfig {
        root: root.to_path_buf(),
        include_dirs: vec!["common".into()],
        ..Default::default()
    });
    let mut paths = Vec::new();
    fm.collect_paths(root, &mut paths, &mut Vec::new()).unwrap();
    assert!(paths.iter().any(|(_, lp)| lp.ends_with("common/foo.txt")));
}

#[test]
fn collect_paths_returns_sorted_order() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let root = tmp.path();
    for name in ["zebra.txt", "alpha.txt", "middle.txt"] {
        std::fs::write(root.join(name), "").unwrap();
    }
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::write(root.join("sub").join("aaa.txt"), "").unwrap();

    let fm = FileManager::new(FileManagerConfig {
        root: root.to_path_buf(),
        include_dirs: vec![".".into()],
        ..Default::default()
    });
    let mut paths = Vec::new();
    fm.collect_paths(root, &mut paths, &mut Vec::new()).unwrap();
    let names: Vec<String> = paths
        .iter()
        .map(|(path, _)| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    let pos = |n: &str| names.iter().position(|x| x == n).expect("file present");
    assert!(pos("alpha.txt") < pos("middle.txt"), "got: {:?}", names);
    assert!(pos("middle.txt") < pos("zebra.txt"), "got: {:?}", names);
}

/// #244: path globs are applied to root-relative paths and can prune a subtree.
#[test]
fn collect_paths_honours_path_globs() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let root = tmp.path();
    std::fs::create_dir_all(root.join("common/units")).unwrap();
    std::fs::write(root.join("skip.txt"), "").unwrap();
    std::fs::write(root.join("common/units/skip.txt"), "").unwrap();
    std::fs::write(root.join("common/units/keep.txt"), "").unwrap();

    let names = |globs: &[String], dirs: &[String]| -> Vec<String> {
        let mut config = FileManagerConfig {
            root: root.to_path_buf(),
            include_dirs: vec![".".into()],
            ..Default::default()
        };
        config.exclude_patterns.extend(globs.iter().cloned());
        config.exclude_dir_patterns.extend(dirs.iter().cloned());
        let fm = FileManager::new(config);
        let mut paths = Vec::new();
        fm.collect_paths(root, &mut paths, &mut Vec::new()).unwrap();
        paths.into_iter().map(|(_, logical)| logical).collect()
    };

    let all = names(&[], &[]);
    assert_eq!(all.len(), 3, "nothing ignored yet: {all:?}");

    let filtered = names(&["**/skip.txt".to_string()], &[]);
    assert_eq!(filtered, ["common/units/keep.txt"], "got: {filtered:?}");

    let anchored = names(&["common/**/skip.txt".to_string()], &[]);
    assert!(
        anchored.contains(&"skip.txt".to_string()),
        "got: {anchored:?}"
    );
    assert!(
        !anchored.contains(&"common/units/skip.txt".to_string()),
        "got: {anchored:?}"
    );

    let pruned = names(&[], &["common/units".to_string()]);
    assert_eq!(pruned, ["skip.txt"], "got: {pruned:?}");
}

#[test]
fn discover_and_parse_missing_root_is_an_error() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let missing = tmp.path().join("no_such_mod");
    let mut fm = FileManager::new(FileManagerConfig {
        root: missing.clone(),
        ..Default::default()
    });
    let Err(err) = fm.discover_and_parse() else {
        panic!("missing root must error");
    };
    assert!(
        err.to_string().contains(&missing.display().to_string()),
        "error must name the missing root, got: {err}"
    );
}

#[test]
fn discover_and_parse_empty_root_is_ok() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let mut fm = FileManager::new(FileManagerConfig {
        root: tmp.path().to_path_buf(),
        ..Default::default()
    });
    assert!(fm.discover_and_parse().expect("empty root").is_empty());
}

// ── symlink / special-file / budget hardening (#161) ───────────────────────

/// A symlinked directory or file must not be discovered: a dir symlink can
/// point outside the root or into a cycle, and a file symlink can point at a
/// special file (e.g. `/dev/zero`) that reports length 0 and reads to EOF.
#[cfg(unix)]
#[test]
fn collect_paths_rejects_symlinks() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let root = tmp.path();

    std::fs::write(root.join("real.txt"), "x").unwrap();
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::write(root.join("sub").join("inside.txt"), "x").unwrap();
    symlink(root.join("sub"), root.join("dir_link")).unwrap();
    symlink(root.join("real.txt"), root.join("file_link.txt")).unwrap();
    symlink("/dev/zero", root.join("zero.txt")).unwrap();

    let fm = FileManager::new(FileManagerConfig {
        root: root.to_path_buf(),
        include_dirs: vec![".".into()],
        ..Default::default()
    });
    let mut paths = Vec::new();
    fm.collect_paths(root, &mut paths, &mut Vec::new()).unwrap();
    let names: Vec<String> = paths.iter().map(|(_, lp)| lp.clone()).collect();
    assert!(names.iter().any(|n| n.ends_with("real.txt")));
    assert!(names.iter().any(|n| n.ends_with("inside.txt")));
    assert!(
        !names.iter().any(|n| n.contains("dir_link")),
        "dir symlink must not be followed: {names:?}"
    );
    assert!(
        !names.iter().any(|n| n.contains("file_link")),
        "file symlink must be rejected: {names:?}"
    );
    assert!(
        !names.iter().any(|n| n.contains("zero")),
        "symlink to /dev/zero must be rejected: {names:?}"
    );
}

#[test]
fn collect_paths_enforces_file_budget() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let root = tmp.path();
    for i in 0..10 {
        std::fs::write(root.join(format!("f{i}.txt")), "x").unwrap();
    }
    let config = FileManagerConfig {
        root: root.to_path_buf(),
        include_dirs: vec![".".into()],
        scan_budget: ScanBudget {
            max_files: 3,
            max_bytes: 0,
            max_file_size: 0,
        },
        ..Default::default()
    };
    let fm = FileManager::new(config);
    let mut paths = Vec::new();
    fm.collect_paths(root, &mut paths, &mut Vec::new()).unwrap();
    assert_eq!(paths.len(), 3, "discovery must stop at the file budget");
}

#[test]
fn discovery_shares_budget_and_reports_only_omitted_eligible_files() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("a")).unwrap();
    std::fs::create_dir_all(root.join("b")).unwrap();
    std::fs::write(root.join("a/one.txt"), "x").unwrap();
    std::fs::write(root.join("b/two.txt"), "x").unwrap();
    std::fs::write(root.join("b/ignored.txt"), "x").unwrap();
    let config = FileManagerConfig {
        root: root.to_path_buf(),
        include_dirs: vec!["a".into(), "b".into()],
        exclude_patterns: vec!["ignored.txt".into()],
        scan_budget: ScanBudget {
            max_files: 2,
            max_bytes: 0,
            max_file_size: 0,
        },
        ..Default::default()
    };
    let fm = FileManager::new(config);
    let (files, failures) = fm.discover_files_with_failures().unwrap();
    assert_eq!(
        files
            .iter()
            .map(|f| f.logical_path.as_str())
            .collect::<Vec<_>>(),
        ["a/one.txt", "b/two.txt"]
    );
    assert!(
        failures.is_empty(),
        "an exact cap and excluded files are complete"
    );

    std::fs::write(root.join("b/three.txt"), "x").unwrap();
    let (files, failures) = fm.discover_files_with_failures().unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].logical_path, "a/one.txt");
    assert!(failures.iter().any(DiscoveryFailure::is_file_count_budget));
    assert!(matches!(
        fm.discover_files(),
        Err(FileError::FileCountBudget(_))
    ));
}

#[test]
fn collect_paths_treats_a_zero_file_budget_as_unlimited() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let root = tmp.path();
    for i in 0..10 {
        std::fs::write(root.join(format!("f{i}.txt")), "x").unwrap();
    }
    let config = FileManagerConfig {
        root: root.to_path_buf(),
        include_dirs: vec![".".into()],
        scan_budget: ScanBudget {
            max_files: 0,
            max_bytes: 0,
            max_file_size: 0,
        },
        ..Default::default()
    };
    let fm = FileManager::new(config);
    let mut paths = Vec::new();
    fm.collect_paths(root, &mut paths, &mut Vec::new()).unwrap();
    assert_eq!(
        paths.len(),
        10,
        "a zero file budget must not stop discovery: {paths:?}"
    );
}

/// The multi-mod walk must reject symlinks too.
#[cfg(unix)]
#[test]
fn multi_mod_walk_rejects_symlinks() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let root = tmp.path();
    std::fs::create_dir_all(root.join("moda/common")).unwrap();
    std::fs::write(root.join("moda/common/real.txt"), "x").unwrap();
    symlink(
        root.join("moda/common/real.txt"),
        root.join("moda/common/link.txt"),
    )
    .unwrap();

    let mods = vec![ResolvedMod {
        descriptor: ModDescriptor {
            name: "ModA".into(),
            path: Some(root.join("moda").to_str().unwrap().to_string()),
            replace_paths: vec![],
        },
        root: root.join("moda"),
    }];
    let files = discover_files_multi_mod(
        None,
        &mods,
        &["common".to_string()],
        &[],
        ScanBudget::default(),
    )
    .unwrap();
    let names: Vec<String> = files.iter().map(|(_, lp)| lp.clone()).collect();
    assert!(names.iter().any(|n| n.ends_with("real.txt")));
    assert!(
        !names.iter().any(|n| n.ends_with("link.txt")),
        "multi-mod walk must reject file symlinks: {names:?}"
    );
}

#[test]
fn multi_mod_budget_ignores_excluded_files() {
    let tmp = tempfile::tempdir().unwrap();
    let roots = [tmp.path().join("a"), tmp.path().join("b")];
    for root in &roots {
        std::fs::create_dir_all(root.join("common")).unwrap();
        std::fs::write(root.join("common/shared.txt"), "x").unwrap();
    }
    std::fs::write(roots[1].join("common/ignored.txt"), "x").unwrap();
    let mods: Vec<_> = roots
        .iter()
        .enumerate()
        .map(|(i, root)| ResolvedMod {
            descriptor: ModDescriptor {
                name: i.to_string(),
                path: None,
                replace_paths: vec![],
            },
            root: root.clone(),
        })
        .collect();
    let config = FileManagerConfig {
        include_dirs: vec!["common".into()],
        exclude_patterns: vec!["ignored.txt".into()],
        ..Default::default()
    };
    let discover = || {
        discover_files_multi_mod_with_failures(
            None,
            &mods,
            &config.include_dirs,
            &[],
            ScanBudget {
                max_files: 2,
                max_bytes: 0,
                max_file_size: 0,
            },
            &|path, logical| accept_script_file(&config, path, logical),
        )
    };
    let (files, failures, _) = discover();
    let paths: Vec<PathBuf> = files.into_iter().map(|(path, _)| path).collect();
    assert_eq!(paths, [roots[1].join("common/shared.txt")]);
    assert!(
        failures.is_empty(),
        "excluded files do not exhaust an exact budget"
    );

    std::fs::write(roots[1].join("common/extra.txt"), "x").unwrap();
    let (_, failures, _) = discover();
    assert!(failures.iter().any(DiscoveryFailure::is_file_count_budget));
}

#[test]
fn multi_mod_walk_treats_a_zero_file_budget_as_unlimited() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let root = tmp.path();
    std::fs::create_dir_all(root.join("moda/common")).unwrap();
    std::fs::write(root.join("moda/common/one.txt"), "x").unwrap();
    std::fs::write(root.join("moda/common/two.txt"), "x").unwrap();

    let mods = vec![ResolvedMod {
        descriptor: ModDescriptor {
            name: "ModA".into(),
            path: Some(root.join("moda").to_str().unwrap().to_string()),
            replace_paths: vec![],
        },
        root: root.join("moda"),
    }];
    let files = discover_files_multi_mod(
        None,
        &mods,
        &["common".to_string()],
        &[],
        ScanBudget {
            max_files: 0,
            ..ScanBudget::default()
        },
    )
    .unwrap();
    assert_eq!(
        files.len(),
        2,
        "a zero file budget must not stop the walk: {files:?}"
    );
}

/// `read_text_capped` refuses a file over the cap rather than truncating it,
/// so a special file that reports length 0 can't be read to EOF.
#[test]
fn read_text_capped_refuses_over_limit() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let file = tmp.path().join("big.txt");
    std::fs::write(&file, "x".repeat(100)).unwrap();

    let ok = read_text_capped(&file, 1000).expect("under cap reads");
    assert_eq!(ok.0, "x".repeat(100));
    assert_eq!(ok.1, 100);

    let Err(err) = read_text_capped(&file, 50) else {
        panic!("over-cap file must be refused");
    };
    assert!(
        err.to_string().contains("read cap"),
        "error must name the cap, got: {err}"
    );
}

#[test]
fn read_text_capped_refuses_a_hard_zero_cap() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let file = tmp.path().join("any.txt");
    std::fs::write(&file, "x").unwrap();
    assert!(
        matches!(read_text_capped(&file, 0), Err(FileError::OverLimit { .. })),
        "a zero cap must refuse a non-empty file"
    );
    std::fs::write(&file, "").unwrap();
    assert_eq!(
        read_text_capped(&file, 0)
            .expect("an empty file fits a zero cap")
            .1,
        0
    );
}

/// `discover_and_parse` must skip a file over the per-file cap instead of reading
/// it to EOF (the CLI's metadata-only check didn't protect special files that
/// report length 0).
#[test]
fn discover_and_parse_skips_over_limit_file() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let root = tmp.path();
    std::fs::write(root.join("ok.txt"), "x = 1").unwrap();
    std::fs::write(root.join("big.txt"), "x = 1".repeat(1000)).unwrap();

    let mut fm = FileManager::new(FileManagerConfig {
        root: root.to_path_buf(),
        include_dirs: vec![".".into()],
        scan_budget: ScanBudget {
            max_file_size: 100,
            ..Default::default()
        },
        ..Default::default()
    });
    let files = fm.discover_and_parse().expect("discover");
    let names: Vec<String> = files.iter().map(|f| f.logical_path.clone()).collect();
    assert!(names.iter().any(|n| n.ends_with("ok.txt")));
    assert!(
        !names.iter().any(|n| n.ends_with("big.txt")),
        "over-cap file must be skipped: {names:?}"
    );
}

#[test]
fn discover_and_parse_treats_a_zero_cap_as_unlimited() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let root = tmp.path();
    std::fs::write(root.join("ok.txt"), "x = 1").unwrap();

    let mut fm = FileManager::new(FileManagerConfig {
        root: root.to_path_buf(),
        include_dirs: vec![".".into()],
        scan_budget: ScanBudget {
            max_file_size: 0,
            ..Default::default()
        },
        ..Default::default()
    });
    let files = fm.discover_and_parse().expect("discover");
    assert_eq!(
        files.len(),
        1,
        "a zero cap must not refuse the discovered file"
    );
    assert_eq!(
        files[0].root_children.len(),
        1,
        "the file must be parsed whole"
    );
}

#[test]
fn parse_files_rejects_whole_input_over_a_positive_cap() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let file = tmp.path().join("layered.txt");
    std::fs::write(&file, "x = 1").unwrap();

    let fm = FileManager::new(FileManagerConfig {
        root: tmp.path().to_path_buf(),
        include_dirs: vec![".".into()],
        scan_budget: ScanBudget {
            max_file_size: 2,
            ..Default::default()
        },
        ..Default::default()
    });
    let files = fm.parse_files(vec![DiscoveredFile {
        path: file,
        logical_path: "layered.txt".to_string(),
    }]);
    assert!(
        files.is_empty(),
        "an over-cap file must be refused, not truncated"
    );
}

#[test]
fn is_ignored_path_preserves_directory_prefix_semantics() {
    let paths = [
        "a/b/file.txt",
        "/a/b/file.txt",
        "a//b/file.txt",
        r"a\b\file.txt",
        "å/世界/file.txt",
        "file.txt",
    ];
    let patterns = ["a", "a/", "a/**", "*/b", "**/世界", "?", "å/*", "missing"];
    for path in paths {
        let normalized = normalize_slashes(std::borrow::Cow::Borrowed(path));
        let segments: Vec<_> = normalized.split('/').collect();
        for pattern in patterns {
            let mut prefix = String::new();
            let mut old = false;
            for (index, name) in segments.iter().take(segments.len() - 1).enumerate() {
                if index > 0 {
                    prefix.push('/');
                }
                prefix.push_str(name);
                old |= ignore_glob_match(pattern, name, &prefix);
            }
            assert_eq!(
                is_ignored_path(path, &[], &[pattern.to_string()]),
                old,
                "{path:?}, {pattern:?}"
            );
        }
    }
}

#[test]
fn is_ignored_logical_path_applies_engine_baseline() {
    assert!(is_ignored_logical_path("README.txt", &[]));
    assert!(is_ignored_logical_path("Changelog.txt", &[]));
    assert!(is_ignored_logical_path("LICENSE.txt", &[]));
    assert!(is_ignored_logical_path("docs/readme.md", &[]));
    assert!(is_ignored_logical_path("notes/README.md", &[]));
    assert!(!is_ignored_logical_path("common/ideas/foo.txt", &[]));
    assert!(!is_ignored_logical_path("events/kept.txt", &[]));
}

#[test]
fn is_ignored_logical_path_bare_name_matches_any_depth() {
    let extra = vec!["ignored.txt".to_string()];
    assert!(is_ignored_logical_path("ignored.txt", &extra));
    assert!(is_ignored_logical_path("common/ignored.txt", &extra));
    assert!(is_ignored_logical_path("a/b/c/ignored.txt", &extra));
    assert!(!is_ignored_logical_path("kept.txt", &extra));
    assert!(!is_ignored_logical_path("common/kept.txt", &extra));
}

#[test]
fn is_ignored_logical_path_path_globs_match_location() {
    assert!(is_ignored_logical_path(
        "common/units/skip.txt",
        &["**/skip.txt".to_string()]
    ));
    assert!(is_ignored_logical_path(
        "skip.txt",
        &["**/skip.txt".to_string()]
    ));
    assert!(!is_ignored_logical_path(
        "common/units/keep.txt",
        &["**/skip.txt".to_string()]
    ));
    assert!(is_ignored_logical_path(
        "common/units/skip.txt",
        &["common/**/skip.txt".to_string()]
    ));
    assert!(!is_ignored_logical_path(
        "skip.txt",
        &["common/**/skip.txt".to_string()]
    ));
    assert!(is_ignored_logical_path(
        "common/units/foo.txt",
        &["common/units/".to_string()]
    ));
    assert!(!is_ignored_logical_path(
        "common/other/foo.txt",
        &["common/units/".to_string()]
    ));
}

#[test]
fn is_ignored_logical_path_empty_is_never_ignored() {
    assert!(!is_ignored_logical_path("", &[]));
    assert!(!is_ignored_logical_path("", &["ignored.txt".to_string()]));
}

fn assert_ignore_discovery(
    entries: &[(&str, bool)],
    files: &[String],
    dirs: &[String],
    ignored: impl Fn(&str) -> bool,
) {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let root = tmp.path();
    for &(rel, _) in entries {
        let file = root.join(rel);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "").unwrap();
    }
    let mut config = FileManagerConfig {
        root: root.to_path_buf(),
        include_dirs: vec![".".into()],
        ..Default::default()
    };
    config.exclude_patterns.extend_from_slice(files);
    config.exclude_dir_patterns.extend_from_slice(dirs);
    let mut paths = Vec::new();
    FileManager::new(config)
        .collect_paths(root, &mut paths, &mut Vec::new())
        .unwrap();
    let discovered: std::collections::HashSet<_> =
        paths.into_iter().map(|(_, logical)| logical).collect();
    for &(rel, excluded) in entries {
        assert_eq!(!discovered.contains(rel), excluded, "discovery: {rel}");
        assert_eq!(ignored(rel), excluded, "predicate: {rel}");
    }
}

#[test]
fn is_ignored_logical_path_matches_discovery() {
    let files = ["ignored.txt".to_string(), "**/skip.txt".to_string()];
    assert_ignore_discovery(
        &[
            ("README.txt", true),
            ("Changelog.txt", true),
            ("docs/readme.md", true),
            ("common/keep.txt", false),
            ("common/ignored.txt", true),
            ("events/skip.txt", true),
            ("common/units/keep.txt", false),
        ],
        &files,
        &[],
        |rel| is_ignored_logical_path(rel, &files),
    );
}

#[test]
fn is_ignored_path_applies_dir_globs() {
    assert!(is_ignored_path("scratch/foo.txt", &[], &["scratch".into()]));
    assert!(is_ignored_path(
        "common/scratch/foo.txt",
        &[],
        &["scratch".into()]
    ));
    assert!(!is_ignored_path(
        "common/keep/foo.txt",
        &[],
        &["scratch".into()]
    ));
    assert!(is_ignored_path(
        "common/scratch/foo.txt",
        &[],
        &["common/scratch".into()]
    ));
    assert!(!is_ignored_path(
        "events/scratch/foo.txt",
        &[],
        &["common/scratch".into()]
    ));
    assert!(is_ignored_path(
        "a/b/scratch/foo.txt",
        &[],
        &["**/scratch".into()]
    ));
    assert!(is_ignored_path(
        "scratch/README.txt",
        &[],
        &["scratch".into()]
    ));
    assert!(is_ignored_path(
        "common/ignored.txt",
        &["ignored.txt".into()],
        &[]
    ));
    assert!(is_ignored_path(
        "scratch/ignored.txt",
        &["ignored.txt".into()],
        &["scratch".into()]
    ));
}

#[test]
fn is_ignored_path_uses_baseline_file_patterns() {
    assert!(is_ignored_path("README.txt", &[], &[]));
    assert!(is_ignored_path("docs/readme.md", &[], &[]));
    assert!(!is_ignored_path("common/ideas/foo.txt", &[], &[]));
}

#[test]
fn is_ignored_path_handles_windows_separators() {
    assert!(is_ignored_path(
        "common\\scratch/foo.txt",
        &[],
        &["scratch".into()]
    ));
    assert!(is_ignored_path(
        "common/scratch/foo.txt",
        &[],
        &["common\\scratch".into()]
    ));
}

#[test]
fn is_ignored_path_matches_directory_discovery() {
    let dirs = ["scratch".to_string(), "**/skip".to_string()];
    assert_ignore_discovery(
        &[
            ("scratch/foo.txt", true),
            ("common/scratch/foo.txt", true),
            ("common/skip/foo.txt", true),
            ("common/keep/foo.txt", false),
            ("events/keep.txt", false),
        ],
        &[],
        &dirs,
        |rel| is_ignored_path(rel, &[], &dirs),
    );
}

#[test]
fn is_ignored_logical_path_handles_windows_separators() {
    assert!(is_ignored_logical_path(
        "common\\ignored.txt",
        &["ignored.txt".to_string()]
    ));
    assert!(is_ignored_logical_path(
        "common/ignored.txt",
        &["common\\ignored.txt".to_string()]
    ));
    assert!(is_ignored_logical_path(
        "a\\b\\skip.txt",
        &["**/skip.txt".to_string()]
    ));
    assert!(is_ignored_logical_path(
        "a/b/skip.txt",
        &["**\\skip.txt".to_string()]
    ));
}

#[test]
fn discover_paths_applies_kind_and_ignore_policy_once() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for path in [
        "common/keep.txt",
        "localisation/keep_l_english.yml",
        "localisation/ignored_l_english.yml",
        ".cache/localisation/hidden_l_english.yml",
        "gfx/icon.dds",
    ] {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }
    let mut config = FileManagerConfig {
        root: root.to_path_buf(),
        ..Default::default()
    };
    config
        .exclude_patterns
        .push("localisation/ignored_l_english.yml".to_string());

    let report = discover_paths(
        &[root],
        &config,
        &[FileKind::Script, FileKind::Localisation, FileKind::Resource],
    )
    .unwrap();
    let files: Vec<(FileKind, String)> = report
        .files
        .iter()
        .map(|file| (file.kind, file.root_relative_path.clone()))
        .collect();

    assert_eq!(
        files,
        vec![
            (FileKind::Script, "common/keep.txt".to_string()),
            (FileKind::Resource, "gfx/icon.dds".to_string()),
            (
                FileKind::Localisation,
                "localisation/keep_l_english.yml".to_string()
            ),
        ]
    );
    assert!(report.failures.is_empty());
}

#[test]
fn discover_paths_shares_the_budget_across_roots() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    for root in [first.path(), second.path()] {
        let path = root.join("localisation/test_l_english.yml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }
    let config = FileManagerConfig {
        root: first.path().to_path_buf(),
        scan_budget: ScanBudget {
            max_files: 1,
            ..Default::default()
        },
        ..Default::default()
    };

    let report = discover_paths(
        &[first.path(), second.path()],
        &config,
        &[FileKind::Localisation],
    )
    .unwrap();

    assert_eq!(report.files.len(), 1);
    assert!(report.files[0].path.starts_with(first.path()));
    assert_eq!(report.failures.len(), 1);
    assert!(report.failures[0].is_file_count_budget());
    assert!(report.failures[0].path.starts_with(second.path()));
}

#[test]
fn discover_paths_treats_a_zero_file_budget_as_unlimited() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    for root in [first.path(), second.path()] {
        for name in ["a_l_english.yml", "b_l_english.yml"] {
            let path = root.join("localisation").join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
    }
    let config = FileManagerConfig {
        root: first.path().to_path_buf(),
        scan_budget: ScanBudget {
            max_files: 0,
            ..Default::default()
        },
        ..Default::default()
    };

    let report = discover_paths(
        &[first.path(), second.path()],
        &config,
        &[FileKind::Localisation],
    )
    .unwrap();

    assert_eq!(
        report.files.len(),
        4,
        "a zero file budget must not stop discovery: {:?}",
        report.files
    );
}

#[test]
fn discover_paths_multi_mod_layers_localisation_and_resources() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for (name, path, replace_path) in [("a", "mods/a", None), ("b", "mods/b", Some("localisation"))]
    {
        let descriptor = root.join("mod").join(format!("{name}.mod"));
        std::fs::create_dir_all(descriptor.parent().unwrap()).unwrap();
        let replace_path = replace_path
            .map(|path| format!("replace_path = \"{path}\"\n"))
            .unwrap_or_default();
        std::fs::write(
            descriptor,
            format!("name = \"{name}\"\npath = \"{path}\"\n{replace_path}"),
        )
        .unwrap();
    }
    for path in [
        "mods/a/localisation/shared_l_english.yml",
        "mods/a/gfx/shared.dds",
        "mods/b/localisation/shared_l_english.yml",
        "mods/b/gfx/shared.dds",
    ] {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }
    let config = FileManagerConfig {
        root: root.to_path_buf(),
        ..Default::default()
    };

    let report = discover_paths_multi_mod(&config, &[FileKind::Localisation, FileKind::Resource]);

    assert_eq!(report.files.len(), 2);
    assert!(
        report
            .files
            .iter()
            .all(|file| file.path.starts_with(root.join("mods/b")))
    );
    assert_eq!(
        report
            .files
            .iter()
            .map(|file| file.root_relative_path.as_str())
            .collect::<Vec<_>>(),
        ["gfx/shared.dds", "localisation/shared_l_english.yml"]
    );
}

#[test]
fn discover_paths_missing_root_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("missing");
    let config = FileManagerConfig {
        root: missing.clone(),
        ..Default::default()
    };

    let error = discover_paths(&[&missing], &config, &[FileKind::Localisation]).unwrap_err();

    assert!(matches!(error, FileError::MissingRoot(path) if path == missing));
}
