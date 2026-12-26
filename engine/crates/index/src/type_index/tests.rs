use super::*;

#[test]
fn file_index_collapses_double_slashes() {
    let mut idx = FileIndex::new();
    idx.add_paths(vec!["gfx/interface/x.dds".to_string()]);
    assert!(
        idx.contains("gfx//interface/x.dds"),
        "double-slash reference must resolve"
    );
    assert!(idx.contains("gfx/interface/x.dds"));
}

#[test]
fn file_index_exact_case_flag_enforces_original_case() {
    let mut idx = FileIndex::new();
    idx.set_case_sensitive(true);
    idx.add_paths(vec!["gfx/interface/x.dds".to_string()]);
    assert!(
        !idx.contains("GFX/interface/X.dds"),
        "case mismatch must be flagged in case-sensitive mode"
    );
    assert!(idx.contains("gfx/interface/x.dds"));
}

#[test]
fn file_index_reports_the_on_disk_case_of_a_mismatch() {
    let mut idx = FileIndex::new();
    idx.set_case_sensitive(true);
    idx.add_paths(vec!["gfx/interface/x.dds".to_string()]);
    assert_eq!(
        idx.on_disk_case("GFX/interface/X.dds"),
        Some("gfx/interface/x.dds")
    );
    assert_eq!(
        idx.on_disk_case("gfx/interface/x.dds"),
        None,
        "a reference that already matches has nothing to report"
    );
    assert_eq!(idx.on_disk_case("gfx/interface/missing.dds"), None);
}

/// Two DLC packs of Hearts of Iron IV have the same pictures, but not in the same case.
#[test]
fn file_index_keeps_both_cases_of_a_base_game_file() {
    let mut idx = FileIndex::new();
    idx.set_case_sensitive(true);
    idx.add_paths(["gfx/CZE_tank.dds", "gfx/cze_tank.dds", "gfx/cze_tank.dds"]);
    assert!(idx.contains("gfx/CZE_tank.dds"));
    assert!(idx.contains("gfx/cze_tank.dds"));
    assert!(!idx.contains("gfx/Cze_tank.dds"));
    let mut paths: Vec<_> = idx.paths_exact().collect();
    paths.sort_unstable();
    assert_eq!(paths, ["gfx/CZE_tank.dds", "gfx/cze_tank.dds"]);
}

#[test]
fn file_index_flag_off_skips_exact_case_collection() {
    let mut idx = FileIndex::new();
    idx.add_paths(vec!["gfx/interface/x.dds".to_string()]);
    assert!(idx.files_exact.is_empty());
    assert!(idx.contains("GFX/interface/X.dds"));
}

#[test]
fn file_index_exact_case_applies_to_cache_restored_paths() {
    let mut idx = FileIndex::new();
    idx.set_case_sensitive(true);
    idx.add_paths(vec!["gfx/interface/y.dds".to_string()]);
    assert!(
        !idx.contains("GFX/interface/Y.dds"),
        "cache-restored case mismatch must be flagged too"
    );
    assert!(idx.contains("gfx/interface/y.dds"));
}

#[test]
fn instance_locations_finds_dotted_id_case_insensitive() {
    // Goto-definition (#39): an event/decision reference resolves by its
    // dotted id (the instance name), case-insensitively.
    let mut idx = TypeIndex::new();
    let mut map = HashMap::new();
    map.insert(
        "event".to_string(),
        vec![TypeInstance {
            name: "GER_some.1".to_string(),
            location: SourceLocation {
                line: 7,
                col: 4,
                end: (7, 4),
            },
            primary_loc_key: None,
            required_loc_keys: Vec::new(),
        }],
    );
    idx.merge("file://e.txt", map);
    let locs = idx.instance_locations("ger_some.1");
    assert_eq!(locs.len(), 1, "should resolve case-insensitively");
    assert_eq!(locs[0].1.line, 7);
    assert!(idx.instance_locations("nope.1").is_empty());
}

#[test]
fn keyed_instance_lookups_preserve_duplicates_case_and_file_removal() {
    let mut idx = TypeIndex::new();
    idx.merge(
        "file://first.txt",
        HashMap::from([
            (
                "event".to_string(),
                vec![
                    TypeInstance {
                        primary_loc_key: Some("first_title".to_string()),
                        ..inst("Shared_Event", 1)
                    },
                    TypeInstance {
                        primary_loc_key: Some("duplicate_title".to_string()),
                        ..inst("shared_event", 5)
                    },
                ],
            ),
            (
                "decision".to_string(),
                vec![TypeInstance {
                    primary_loc_key: Some("decision_title".to_string()),
                    ..inst("shared_event", 2)
                }],
            ),
        ]),
    );
    idx.merge(
        "file://second.txt",
        HashMap::from([(
            "event".to_string(),
            vec![TypeInstance {
                primary_loc_key: Some("second_title".to_string()),
                ..inst("SHARED_EVENT", 3)
            }],
        )]),
    );

    assert_eq!(
        idx.primary_loc_key("event", "shared_event"),
        Some("first_title")
    );
    assert_eq!(idx.primary_loc_key("EVENT", "shared_event"), None);
    let locations = idx.instance_locations("sHaReD_eVeNt");
    assert_eq!(locations.len(), 4);
    let event_lines: Vec<_> = locations
        .iter()
        .filter(|(uri, _)| uri.as_ref() == "file://first.txt")
        .map(|(_, loc)| loc.line)
        .filter(|line| *line == 1 || *line == 5)
        .collect();
    assert_eq!(event_lines, vec![1, 5], "same-type duplicates keep order");
    let mut got: Vec<_> = locations
        .iter()
        .map(|(uri, loc)| (uri.as_ref(), loc.line))
        .collect();
    got.sort_by_key(|(_, line)| *line);
    assert_eq!(
        got,
        vec![
            ("file://first.txt", 1),
            ("file://first.txt", 2),
            ("file://second.txt", 3),
            ("file://first.txt", 5),
        ]
    );

    idx.remove_file("file://first.txt");
    assert_eq!(idx.instance_locations("shared_event").len(), 1);
    assert_eq!(
        idx.primary_loc_key("event", "shared_event"),
        Some("second_title")
    );
    assert_eq!(
        idx.primary_loc_key("decision", "shared_event"),
        None,
        "removed type/name entries must not remain in the keyed view"
    );
    assert!(idx.instance_locations("missing").is_empty());
}

#[test]
fn keyed_instance_lookups_remove_bulk_files_and_keep_surviving_duplicates() {
    let mut idx = TypeIndex::new();
    idx.merge(
        "file://a.txt",
        HashMap::from([(
            "event".to_string(),
            vec![
                TypeInstance {
                    primary_loc_key: Some("a_title".into()),
                    ..inst("same", 1)
                },
                TypeInstance {
                    primary_loc_key: Some("a_second_title".into()),
                    ..inst("same", 2)
                },
            ],
        )]),
    );
    idx.merge_base_game_with_uris([(
        "event".to_string(),
        vec![(Arc::<str>::from("file://b.txt"), inst("SAME", 3))],
    )]);
    idx.merge(
        "file://c.txt",
        HashMap::from([("event".to_string(), vec![inst("same", 4)])]),
    );

    let removed = HashSet::from([
        Arc::<str>::from("file://a.txt"),
        Arc::<str>::from("file://b.txt"),
    ]);
    idx.remove_files(&removed);

    let locations = idx.instance_locations("SAME");
    assert_eq!(locations.len(), 1);
    assert_eq!(locations[0].0.as_ref(), "file://c.txt");
    assert_eq!(locations[0].1.line, 4);
    assert_eq!(idx.primary_loc_key("event", "same"), None);
}

#[test]
fn keyed_primary_lookup_skips_missing_keys_and_indexes_base_game_uris() {
    let mut idx = TypeIndex::new();
    idx.merge_base_game_with_uris([(
        "event".to_string(),
        vec![(Arc::<str>::from("file://vanilla.txt"), inst("shared", 1))],
    )]);
    idx.merge(
        "file://mod.txt",
        HashMap::from([(
            "event".to_string(),
            vec![TypeInstance {
                primary_loc_key: Some("mod_title".to_string()),
                ..inst("SHARED", 2)
            }],
        )]),
    );

    assert_eq!(
        idx.primary_loc_key("event", "shared"),
        Some("mod_title"),
        "a preceding instance without a primary key must not hide a later key"
    );
    assert_eq!(idx.instance_locations("shared").len(), 2);

    idx.remove_file("file://vanilla.txt");
    assert_eq!(idx.instance_locations("shared").len(), 1);
    assert_eq!(idx.primary_loc_key("event", "shared"), Some("mod_title"));
}

#[test]
fn primary_lookup_tracks_the_last_instance_moved_by_file_removal() {
    let mut idx = TypeIndex::new();
    idx.merge(
        "file://a.txt",
        HashMap::from([("event".to_string(), vec![inst("shared", 1)])]),
    );
    idx.merge(
        "file://b.txt",
        HashMap::from([(
            "event".to_string(),
            vec![TypeInstance {
                primary_loc_key: Some("b_title".into()),
                ..inst("shared", 2)
            }],
        )]),
    );
    idx.merge(
        "file://c.txt",
        HashMap::from([(
            "event".to_string(),
            vec![TypeInstance {
                primary_loc_key: Some("c_title".into()),
                ..inst("shared", 3)
            }],
        )]),
    );
    assert_eq!(idx.primary_loc_key("event", "shared"), Some("b_title"));

    idx.remove_file("file://a.txt");
    assert_eq!(
        idx.primary_loc_key("event", "shared"),
        Some("c_title"),
        "swap_remove moves the last entry ahead of intervening matches"
    );
    assert_eq!(
        idx.instance_locations("shared")
            .iter()
            .map(|(_, location)| location.line)
            .collect::<Vec<_>>(),
        vec![3, 2]
    );
}

/// The keyed lookup must match a scan of the type's bucket, in bucket order,
/// through merges, subtype keys, removals and file replacement.
#[test]
fn instances_named_matches_a_bucket_scan_through_edits() {
    let scan = |idx: &TypeIndex, ty: &str, name: &str| -> Vec<(String, u32)> {
        idx.instances(ty)
            .iter()
            .filter(|(_, i)| i.name.eq_ignore_ascii_case(name))
            .map(|(uri, i)| (uri.to_string(), i.location.line))
            .collect()
    };
    let keyed = |idx: &TypeIndex, ty: &str, name: &str| -> Vec<(String, u32)> {
        idx.instances_named(ty, name)
            .into_iter()
            .map(|(uri, i)| (uri.to_string(), i.location.line))
            .collect()
    };
    let mut idx = TypeIndex::new();
    for (uri, name, line) in [
        ("file://a.txt", "Shared", 1),
        ("file://b.txt", "SHARED", 2),
        ("file://a.txt", "other", 3),
        ("file://c.txt", "shared", 4),
    ] {
        idx.merge(
            uri,
            HashMap::from([
                ("event".to_string(), vec![inst(name, line)]),
                ("event.subt".to_string(), vec![inst(name, line)]),
            ]),
        );
    }
    let check = |idx: &TypeIndex| {
        for ty in ["event", "event.subt", "missing"] {
            for name in ["shared", "SHARED", "Other", "gone"] {
                assert_eq!(keyed(idx, ty, name), scan(idx, ty, name), "{ty}/{name}");
            }
        }
    };
    check(&idx);
    assert_eq!(keyed(&idx, "event", "sHaReD").len(), 3);
    assert_eq!(keyed(&idx, "event.subt", "shared").len(), 3);

    // Removing the first file relocates the last entry into its slot.
    idx.remove_file("file://a.txt");
    check(&idx);
    assert_eq!(
        keyed(&idx, "event", "shared"),
        vec![
            ("file://c.txt".to_string(), 4),
            ("file://b.txt".to_string(), 2)
        ]
    );
    assert!(keyed(&idx, "event", "other").is_empty());

    // A rename is a replacement of the file's instances.
    idx.begin_file_replacement("file://b.txt");
    idx.remove_file("file://b.txt");
    idx.merge(
        "file://b.txt",
        HashMap::from([("event".to_string(), vec![inst("renamed", 2)])]),
    );
    idx.finish_file_replacement("file://b.txt");
    check(&idx);
    assert_eq!(keyed(&idx, "event", "shared").len(), 1);
    assert_eq!(keyed(&idx, "event", "RENAMED").len(), 1);

    idx.remove_files(&HashSet::from([Arc::<str>::from("file://c.txt")]));
    check(&idx);
    assert!(keyed(&idx, "event", "shared").is_empty());
}

#[test]
fn instances_in_file_only_this_files_entries_excludes_subtype_keys() {
    let mut idx = TypeIndex::new();
    idx.merge(
        "file://a.txt",
        HashMap::from([
            ("event".to_string(), vec![inst("a_ev", 1)]),
            ("tech".to_string(), vec![inst("a_tech", 2), inst("a_ev", 1)]),
        ]),
    );
    idx.merge_base_game_with_uris(vec![
        (
            "event".to_string(),
            vec![(Arc::<str>::from("file://b.txt"), inst("b_ev", 3))],
        ),
        (
            "event.subt".to_string(),
            vec![(Arc::<str>::from("file://a.txt"), inst("a_ev", 1))],
        ),
    ]);

    let mut got: Vec<(&str, &str)> = idx
        .instances_in_file("file://a.txt")
        .into_iter()
        .map(|(ty, i)| (ty, i.name.as_str()))
        .collect();
    got.sort();
    assert_eq!(
        got,
        vec![("event", "a_ev"), ("tech", "a_ev"), ("tech", "a_tech")]
    );
    let location = SourceLocation {
        line: 1,
        col: 0,
        end: (1, 0),
    };
    let mut type_names = idx.instance_type_names_in_file("file://a.txt", "event", "a_ev", location);
    type_names.sort();
    assert_eq!(type_names, vec!["event", "event.subt"]);
    assert_eq!(
        idx.instance_type_names_in_file("file://a.txt", "tech", "a_ev", location),
        vec!["tech"]
    );

    assert!(idx.instances_in_file("file://never.txt").is_empty());
}

#[test]
fn instance_at_uses_the_requested_file_type_and_source_position() {
    let mut idx = TypeIndex::new();
    idx.merge(
        "file://a.txt",
        HashMap::from([("event".to_string(), vec![inst("a_ev", 1), inst("b_ev", 2)])]),
    );
    idx.merge(
        "file://b.txt",
        HashMap::from([("event".to_string(), vec![inst("a_ev", 1)])]),
    );

    assert_eq!(
        idx.instance_at("file://a.txt", "event", "b_ev", 2, 0)
            .map(|instance| instance.name.as_str()),
        Some("b_ev")
    );
    assert!(
        idx.instance_at("file://a.txt", "event", "b_ev", 1, 0)
            .is_none()
    );
    assert!(
        idx.instance_at("file://b.txt", "event", "b_ev", 2, 0)
            .is_none()
    );
    assert!(
        idx.instance_at("file://a.txt", "other", "b_ev", 2, 0)
            .is_none()
    );
}

#[test]
fn loc_bindable_names_includes_instances_and_variables() {
    let mut idx = TypeIndex::new();
    let mut per_type: HashMap<String, Vec<TypeInstance>> = HashMap::new();
    per_type.insert(
        "ln".to_string(),
        vec![TypeInstance {
            name: "Education_Dynamic_Modifier".to_string(),
            location: SourceLocation {
                line: 1,
                col: 0,
                end: (1, 0),
            },
            primary_loc_key: None,
            required_loc_keys: Vec::new(),
        }],
    );
    idx.merge("common/lns/x.txt", per_type);
    idx.var_index.add_name("My_Variable");

    let names: std::collections::HashSet<String> = idx.loc_bindable_names().collect();
    assert!(
        names.contains("education_dynamic_modifier"),
        "instance names (lowercased) must be bindable, got {:?}",
        names
    );
    assert!(
        names.contains("my_variable"),
        "defined variables (lowercased) must be bindable, got {:?}",
        names
    );
}

fn inst(name: &str, line: u32) -> TypeInstance {
    TypeInstance {
        name: name.to_string(),
        location: SourceLocation {
            line,
            col: 0,
            end: (line, 0),
        },
        primary_loc_key: None,
        required_loc_keys: Vec::new(),
    }
}

#[test]
fn name_changes_track_distinct_membership_transitions() {
    let mut idx = TypeIndex::new();
    idx.merge(
        "a.txt",
        HashMap::from([(
            "effect".to_string(),
            vec![inst("Alpha", 0), inst("ALPHA", 1), inst("Beta", 2)],
        )]),
    );
    let changed = |idx: &TypeIndex| {
        let mut names: Vec<_> = idx
            .take_instance_name_changes()
            .into_iter()
            .flat_map(|(kind, names)| names.into_iter().map(move |name| format!("{kind} {name}")))
            .collect();
        names.sort();
        names
    };
    assert_eq!(
        changed(&idx),
        ["effect alpha", "effect beta"],
        "case-only duplicate is not a new name"
    );

    idx.merge(
        "b.txt",
        HashMap::from([("effect".to_string(), vec![inst("alpha", 0)])]),
    );
    assert!(changed(&idx).is_empty());
    idx.remove_file("a.txt");
    assert_eq!(changed(&idx), ["effect beta"]);
    assert!(idx.contains("effect", "alpha"));

    idx.remove_file("b.txt");
    assert_eq!(changed(&idx), ["effect alpha"]);
    assert!(!idx.contains("effect", "alpha"));
}

#[test]
fn lowercase_name_keys_share_one_allocation() {
    let mut idx = TypeIndex::new();
    idx.merge(
        "file://event.txt",
        HashMap::from([("event".to_string(), vec![inst("Shared_Event", 1)])]),
    );

    let name = idx.name_counts.keys().next().unwrap();
    let set_name = idx
        .instance_sets
        .get("event")
        .unwrap()
        .keys()
        .next()
        .unwrap();
    assert!(Arc::ptr_eq(name, set_name));
}

type Snap = (
    std::collections::BTreeMap<String, Vec<(String, String, u32)>>,
    std::collections::BTreeMap<String, usize>,
    std::collections::BTreeMap<String, std::collections::BTreeMap<String, (usize, usize)>>,
);

fn snapshot(idx: &TypeIndex) -> Snap {
    use std::collections::BTreeMap;
    let mut map = BTreeMap::new();
    for (ty, entries) in &idx.map {
        let mut v: Vec<(String, String, u32)> = entries
            .iter()
            .map(|(uri, i)| (uri.to_string(), i.name.clone(), i.location.line))
            .collect();
        v.sort();
        map.insert(ty.clone(), v);
    }
    let name_counts: BTreeMap<String, usize> = idx
        .name_counts
        .iter()
        .map(|(k, v)| (k.to_string(), *v))
        .collect();
    let instance_sets: BTreeMap<String, BTreeMap<String, (usize, usize)>> = idx
        .instance_sets
        .iter()
        .map(|(k, m)| {
            (
                k.clone(),
                m.iter()
                    .map(|(kk, vv)| (kk.to_string(), (vv.total, vv.workspace)))
                    .collect(),
            )
        })
        .collect();
    // Every name's positions must point at exactly its own instances.
    for (ty, names) in &idx.instance_sets {
        for (name, refs) in names {
            let mut got = refs.positions.to_vec();
            got.sort_unstable();
            let want: Vec<usize> = idx
                .map
                .get(ty)
                .into_iter()
                .flatten()
                .enumerate()
                .filter(|(_, (_, inst))| inst.name.to_ascii_lowercase() == **name)
                .map(|(i, _)| i)
                .collect();
            assert_eq!(got, want, "positions of {ty}/{name}");
        }
    }
    (map, name_counts, instance_sets)
}

#[test]
fn mixed_case_single_and_batched_vanilla_merges_match_after_removal() {
    let mut single = TypeIndex::new();
    let mut bulk = TypeIndex::new();
    for idx in [&mut single, &mut bulk] {
        idx.merge(
            "mod",
            HashMap::from([("event".to_string(), vec![inst("SHARED", 1)])]),
        );
    }
    let files = [("vanilla-a", "Shared"), ("vanilla-b", "shared")];
    for (uri, name) in files {
        for ty in ["event", "event.sub"] {
            single.merge_base_game(uri, HashMap::from([(ty.to_string(), vec![inst(name, 2)])]));
        }
    }
    bulk.merge_base_game_with_uris(["event", "event.sub"].map(|ty| {
        (
            ty.to_string(),
            files
                .iter()
                .map(|(uri, name)| (Arc::from(*uri), inst(name, 2)))
                .collect(),
        )
    }));
    for uri in ["vanilla-a", "mod", "vanilla-b"] {
        assert_eq!(snapshot(&single), snapshot(&bulk));
        assert!(single.contains("event", "shared"));
        single.remove_file(uri);
        bulk.remove_file(uri);
    }
    assert_eq!(snapshot(&single), snapshot(&bulk));
    assert!(!single.is_any_instance("shared"));
}

#[test]
fn remove_file_parity_removing_merge_file() {
    let build = |include_b: bool| -> TypeIndex {
        let mut idx = TypeIndex::new();
        idx.merge(
            "file://a.txt",
            HashMap::from([
                (
                    "event".to_string(),
                    vec![inst("shared_ev", 1), inst("a_only", 2)],
                ),
                ("tech".to_string(), vec![inst("a_tech", 3)]),
            ]),
        );
        if include_b {
            idx.merge(
                "file://b.txt",
                HashMap::from([("event".to_string(), vec![inst("shared_ev", 5)])]),
            );
        }
        idx.merge_base_game_with_uris(vec![
            (
                "event".to_string(),
                vec![
                    (Arc::<str>::from("file://c.txt"), inst("shared_ev", 7)),
                    (Arc::<str>::from("file://d.txt"), inst("d_ev", 8)),
                ],
            ),
            (
                "event.subt".to_string(),
                vec![(Arc::<str>::from("file://c.txt"), inst("shared_ev", 7))],
            ),
        ]);
        idx
    };

    let mut full = build(true);
    full.remove_file("file://b.txt");
    assert_eq!(snapshot(&full), snapshot(&build(false)));
    assert!(full.contains("event", "shared_ev"));
    assert!(full.is_any_instance("shared_ev"));
}

#[test]
fn remove_file_parity_removing_merge_base_game_with_uris_file() {
    let build = |include_c: bool| -> TypeIndex {
        let mut idx = TypeIndex::new();
        idx.merge(
            "file://a.txt",
            HashMap::from([("event".to_string(), vec![inst("shared_ev", 1)])]),
        );
        let mut batch = vec![(
            "event".to_string(),
            vec![(Arc::<str>::from("file://d.txt"), inst("d_ev", 8))],
        )];
        if include_c {
            batch.push((
                "event".to_string(),
                vec![(Arc::<str>::from("file://c.txt"), inst("shared_ev", 7))],
            ));
            batch.push((
                "event.subt".to_string(),
                vec![(Arc::<str>::from("file://c.txt"), inst("shared_ev", 7))],
            ));
        }
        idx.merge_base_game_with_uris(batch);
        idx
    };

    let mut full = build(true);
    full.remove_file("file://c.txt");
    assert_eq!(snapshot(&full), snapshot(&build(false)));
    assert!(!full.contains("event.subt", "shared_ev"));
    assert!(full.contains("event", "shared_ev")); // still via a
}

#[test]
fn merge_remove_remerge_cycles_stay_clean() {
    let mut idx = TypeIndex::new();
    let payload = || HashMap::from([("event".to_string(), vec![inst("ev", 1)])]);
    for _ in 0..3 {
        idx.merge("file://x.txt", payload());
        assert!(idx.contains("event", "ev"));
        idx.remove_file("file://x.txt");
        assert!(!idx.contains("event", "ev"));
        assert!(!idx.is_any_instance("ev"));
        assert!(idx.instances("event").is_empty());
        assert!(
            !idx.map.contains_key("event"),
            "empty bucket must be pruned"
        );
    }
    assert!(idx.map.is_empty());
    assert!(idx.name_counts.is_empty());
    assert!(idx.instance_sets.is_empty());
}

#[test]
fn remove_files_bulk_then_remove_file_singular() {
    let mut idx = TypeIndex::new();
    idx.merge_base_game_with_uris(vec![(
        "event".to_string(),
        vec![
            (Arc::<str>::from("v1"), inst("e1", 1)),
            (Arc::<str>::from("v2"), inst("e2", 2)),
        ],
    )]);
    idx.merge(
        "m.txt",
        HashMap::from([("event".to_string(), vec![inst("me", 3)])]),
    );

    let mut bulk = HashSet::new();
    bulk.insert(Arc::<str>::from("v1"));
    bulk.insert(Arc::<str>::from("v2"));
    idx.remove_files(&bulk);
    assert!(!idx.contains("event", "e1"));
    assert!(!idx.contains("event", "e2"));
    assert!(idx.contains("event", "me"));

    idx.remove_file("m.txt");
    assert!(!idx.contains("event", "me"));
    assert!(idx.map.is_empty());
    assert!(idx.name_counts.is_empty());
    assert!(idx.instance_sets.is_empty());
}

#[test]
fn remove_file_with_no_entries_is_noop() {
    let mut idx = TypeIndex::new();
    idx.merge(
        "file://a.txt",
        HashMap::from([("event".to_string(), vec![inst("ev", 1)])]),
    );
    let before = snapshot(&idx);
    idx.remove_file("file://never-merged.txt");
    assert_eq!(before, snapshot(&idx));
    assert!(idx.contains("event", "ev"));
}

#[test]
fn removing_early_file_relocates_and_repairs_a_later_files_positions() {
    let build = |skip: &[usize]| -> TypeIndex {
        let mut idx = TypeIndex::new();
        for f in 0..20 {
            if skip.contains(&f) {
                continue;
            }
            let uri = format!("file://f{f}.txt");
            let instances = (0..3).map(|n| inst(&format!("f{f}_s{n}"), n)).collect();
            idx.merge(&uri, HashMap::from([("state".to_string(), instances)]));
        }
        idx
    };
    let assert_survivors_intact = |idx: &TypeIndex, removed: &[usize]| {
        for f in (0..20).filter(|f| !removed.contains(f)) {
            let uri = format!("file://f{f}.txt");
            let mut got: Vec<String> = idx
                .instances_in_file(&uri)
                .into_iter()
                .map(|(_, i)| i.name.clone())
                .collect();
            got.sort();
            let mut want = vec![format!("f{f}_s0"), format!("f{f}_s1"), format!("f{f}_s2")];
            want.sort();
            assert_eq!(
                got, want,
                "file {uri} lost or gained instances after removing {removed:?}"
            );
        }
        for f in removed {
            assert!(
                idx.instances_in_file(&format!("file://f{f}.txt"))
                    .is_empty()
            );
        }
    };

    let mut idx = build(&[]);
    idx.remove_file("file://f5.txt");
    assert_eq!(snapshot(&idx), snapshot(&build(&[5])));
    assert_survivors_intact(&idx, &[5]);

    idx.remove_file("file://f19.txt");
    assert_eq!(snapshot(&idx), snapshot(&build(&[5, 19])));
    assert_survivors_intact(&idx, &[5, 19]);
}

#[test]
fn subtype_key_removal_preserves_name_counts_exemption() {
    let mut idx = TypeIndex::new();
    idx.merge_base_game_with_uris(vec![
        (
            "event".to_string(),
            vec![(Arc::<str>::from("f.txt"), inst("ev", 1))],
        ),
        (
            "event.subt".to_string(),
            vec![(Arc::<str>::from("f.txt"), inst("ev", 1))],
        ),
    ]);
    assert_eq!(idx.name_counts.get("ev").copied(), Some(1));
    assert!(idx.contains("event.subt", "ev"));
    idx.remove_file("f.txt");
    assert!(!idx.name_counts.contains_key("ev"));
    assert!(idx.map.is_empty());
    assert!(idx.instance_sets.is_empty());
}

#[test]
fn file_index_resolves_reference_relative_to_asset_dir() {
    let mut fi = FileIndex::new();
    fi.add_paths([
        "sound/zom/zom_vo.asset".to_string(),
        "sound/zom/zom_idle_001.wav".to_string(),
    ]);

    assert!(
        fi.resolve_relative(
            "/home/user/Millennium-Dawn/sound/zom/zom_vo.asset",
            "zom_idle_001.wav"
        ),
        "a sibling beside the .asset should resolve"
    );
    assert!(
        !fi.resolve_relative(
            "/home/user/Millennium-Dawn/sound/zom/zom_vo.asset",
            "ku_move_007.wav"
        ),
        "a genuinely-missing sibling must not resolve"
    );
}

// ── ScriptedNameIndex (#348) ──────────────────────────────────────────────

#[test]
fn scripted_loc_and_gui_names_stay_separate() {
    let mut idx = TypeIndex::new();
    idx.scripted_loc_index
        .merge_file("a.txt", vec!["OnlyLoc".into()]);
    idx.scripted_gui_index
        .merge_file("a.txt", vec!["OnlyGui".into()]);
    assert!(!idx.scripted_loc_index.contains("OnlyGui"));
    assert!(!idx.scripted_gui_index.contains("OnlyLoc"));
}

fn scripted_loc_index_with(file: &str, names: &[&str]) -> ScriptedNameIndex {
    let mut idx = ScriptedNameIndex::default();
    idx.merge_file(file, names.iter().map(|s| s.to_string()).collect());
    idx
}

#[test]
fn scripted_loc_lookup_is_case_insensitive() {
    let idx = scripted_loc_index_with("a.txt", &["AST_GetNavyName"]);
    assert!(idx.contains("ast_getnavyname"));
    assert!(idx.contains("AST_GETNAVYNAME"));
    assert!(!idx.contains("AST_Typo"));
}

#[test]
fn scripted_loc_empty_until_a_name_lands() {
    let mut idx = ScriptedNameIndex::default();
    assert!(idx.is_empty(), "no names means the check has no data");
    idx.merge_file("a.txt", vec!["Foo".into()]);
    assert!(!idx.is_empty());
}

#[test]
fn scripted_loc_remove_file_drops_only_that_files_names() {
    let mut idx = scripted_loc_index_with("a.txt", &["Shared", "OnlyA"]);
    idx.merge_file("b.txt", vec!["Shared".into()]);
    idx.remove_file("a.txt");
    assert!(!idx.contains("OnlyA"), "a.txt's own name goes");
    assert!(idx.contains("Shared"), "b.txt still defines it");
    idx.remove_file("b.txt");
    assert!(idx.is_empty());
}

#[test]
fn scripted_loc_reindex_replaces_a_files_names() {
    let mut idx = scripted_loc_index_with("a.txt", &["Old"]);
    idx.merge_file("a.txt", vec!["New".into()]);
    assert!(!idx.contains("Old"), "the previous set must not leak");
    assert!(idx.contains("New"));
}

#[test]
fn scripted_loc_vanilla_survives_a_mod_file_clear() {
    let mut idx = scripted_loc_index_with("a.txt", &["Shared"]);
    idx.set_vanilla_names(&["Shared".into(), "VanillaOnly".into()]);
    idx.remove_file("a.txt");
    assert!(idx.contains("Shared"), "the base-game definition stays");
    assert!(idx.contains("VanillaOnly"));
}

#[test]
fn scripted_loc_vanilla_remerge_replaces_not_accumulates() {
    let mut idx = ScriptedNameIndex::default();
    idx.set_vanilla_names(&["First".into()]);
    idx.set_vanilla_names(&["Second".into()]);
    assert!(!idx.contains("First"));
    assert!(idx.contains("Second"));
}

#[test]
fn scripted_loc_names_are_the_workspace_half_only() {
    let mut idx = scripted_loc_index_with("a.txt", &["ModOne"]);
    idx.set_vanilla_names(&["VanillaOne".into()]);
    let names: Vec<&str> = idx.names().collect();
    assert_eq!(names, vec!["modone"], "the cache stores vanilla separately");
}

#[test]
fn type_index_remove_file_drops_scripted_locs() {
    let mut idx = TypeIndex::new();
    idx.scripted_loc_index
        .merge_file("a.txt", vec!["Foo".into()]);
    idx.remove_file("a.txt");
    assert!(
        !idx.scripted_loc_index.contains("Foo"),
        "the LSP's clear_file path routes through remove_file"
    );
}

#[test]
fn scripted_gui_lookup_is_case_insensitive() {
    let mut idx = ScriptedNameIndex::default();
    idx.merge_file("a.txt", vec!["Topbar_Icon_Click".into()]);
    assert!(idx.contains("topbar_icon_click"));
    assert!(idx.contains("TOPBAR_ICON_CLICK"));
}

#[test]
fn scripted_gui_reindex_and_removal_are_per_file() {
    let mut idx = ScriptedNameIndex::default();
    idx.merge_file("a.txt", vec!["Old".into(), "Shared".into()]);
    idx.merge_file("b.txt", vec!["Shared".into()]);
    idx.merge_file("a.txt", vec!["New".into()]);
    assert!(!idx.contains("Old"));
    assert!(idx.contains("New"));
    assert!(idx.contains("Shared"));
    idx.remove_file("b.txt");
    assert!(!idx.contains("Shared"));
}

#[test]
fn scripted_gui_vanilla_survives_workspace_removal() {
    let mut idx = ScriptedNameIndex::default();
    idx.merge_file("a.txt", vec!["Shared".into()]);
    idx.set_vanilla_names(&["Shared".into(), "VanillaOnly".into()]);
    idx.remove_file("a.txt");
    assert!(idx.contains("Shared"));
    assert!(idx.contains("VanillaOnly"));
    assert_eq!(idx.names().count(), 0, "cache export excludes vanilla");
}

#[test]
fn type_index_remove_file_drops_scripted_gui_callbacks() {
    let mut idx = TypeIndex::new();
    idx.scripted_gui_index
        .merge_file("a.txt", vec!["callback".into()]);
    idx.remove_file("a.txt");
    assert!(idx.scripted_gui_index.is_empty());
}

// ── VarIndex vanilla provenance (#306) ────────────────────────────────────

#[test]
fn var_index_vanilla_set_makes_contains_true() {
    let mut vi = VarIndex::new();
    vi.set_vanilla_names(&["vanilla_var".to_string()]);
    assert!(vi.contains("vanilla_var"));
}

#[test]
fn var_index_vanilla_set_case_insensitive() {
    let mut vi = VarIndex::new();
    vi.set_vanilla_names(&["vanilla_var".to_string()]);
    assert!(vi.contains("VANILLA_VAR"));
}

#[test]
fn var_index_vanilla_set_is_empty_and_len() {
    let mut vi = VarIndex::new();
    assert!(vi.is_empty());
    vi.set_vanilla_names(&["vanilla_var".to_string()]);
    assert!(!vi.is_empty());
    assert_eq!(vi.len(), 1);
}

#[test]
fn var_index_vanilla_quoted_trim_normalized() {
    let mut vi = VarIndex::new();
    vi.set_vanilla_names(&["\"quoted_var\"".to_string()]);
    assert!(vi.contains("quoted_var"));
}

#[test]
fn var_index_vanilla_dot_last_segment() {
    let mut vi = VarIndex::new();
    vi.set_vanilla_names(&["foo.bar^2".to_string()]);
    assert!(vi.contains("bar"));
}

#[test]
fn var_index_scope_prefix_names_the_same_variable() {
    let mut vi = VarIndex::new();
    vi.add_name("my_card:total_copies");
    assert!(vi.contains("total_copies"));
    assert!(vi.contains("GER.total_copies"));
    assert!(!vi.contains("my_card"));
}

#[test]
fn var_index_vanilla_suffix_stripping() {
    let mut vi = VarIndex::new();
    vi.set_vanilla_names(&["my_var?100".to_string(), "my_var@GER".to_string()]);
    assert!(vi.contains("my_var"));
    assert_eq!(vi.len(), 1, "? and @ suffixes collapse to same key");
}

#[test]
fn var_index_at_suffix_reads_back_expanded() {
    let mut vi = VarIndex::new();
    vi.add_name("area_@GER");
    vi.add_name("plain_var");
    assert!(vi.contains("area_GER"));
    assert!(vi.contains("area_64"));
    assert!(!vi.contains("region_GER"));
    assert!(!vi.contains("plain_other"));
}

#[test]
fn var_index_vanilla_empty_and_whitespace_skipped() {
    let mut vi = VarIndex::new();
    vi.set_vanilla_names(&["   ".to_string(), "".to_string()]);
    assert!(vi.is_empty());
    assert_eq!(vi.len(), 0);
}

#[test]
fn var_index_vanilla_len_union_does_not_double_count_shared() {
    let mut vi = VarIndex::new();
    vi.add_name("shared_var");
    vi.set_vanilla_names(&["shared_var".to_string(), "vanilla_only".to_string()]);
    assert!(vi.contains("shared_var"));
    assert!(vi.contains("vanilla_only"));
    assert_eq!(vi.len(), 2, "shared name counts once");
    assert!(!vi.is_empty());
}

#[test]
fn var_index_vanilla_loc_bindable_includes_vanilla() {
    let mut idx = TypeIndex::new();
    idx.var_index
        .set_vanilla_names(&["vanilla_loc_var".to_string()]);
    let names: HashSet<String> = idx.loc_bindable_names().collect();
    assert!(
        names.contains("vanilla_loc_var"),
        "vanilla vars must be loc-bindable, got {:?}",
        names
    );
    idx.var_index.add_name("mod_var");
    let names2: HashSet<String> = idx.loc_bindable_names().collect();
    assert!(names2.contains("mod_var"));
    assert!(names2.contains("vanilla_loc_var"));
}

#[test]
fn var_index_vanilla_survives_clear_file_on_shared_name() {
    let mut vi = VarIndex::new();
    vi.add_name("shared_var");
    vi.set_vanilla_names(&["shared_var".to_string()]);
    vi.remove_name("shared_var");
    assert!(
        vi.contains("shared_var"),
        "vanilla must survive a mod clear_file on same name"
    );
    assert_eq!(vi.len(), 1);
}

#[test]
fn var_index_vanilla_remerge_replaces_not_accumulates() {
    let mut vi = VarIndex::new();
    vi.set_vanilla_names(&["old_var".to_string()]);
    assert!(vi.contains("old_var"));
    vi.set_vanilla_names(&["new_var".to_string()]);
    assert!(
        !vi.contains("old_var"),
        "re-merge must replace, not accumulate"
    );
    assert!(vi.contains("new_var"));
    assert_eq!(vi.len(), 1);
}

#[test]
fn var_index_vanilla_clear_drops_vanilla_retains_mod() {
    let mut vi = VarIndex::new();
    vi.add_name("mod_var");
    vi.set_vanilla_names(&["vanilla_var".to_string()]);
    vi.clear_vanilla_names();
    assert!(!vi.contains("vanilla_var"));
    assert!(vi.contains("mod_var"));
    assert!(!vi.is_empty());
}

#[test]
fn var_index_vanilla_second_clear_idempotent() {
    let mut vi = VarIndex::new();
    vi.add_name("mod_var");
    vi.set_vanilla_names(&["vanilla_var".to_string()]);
    vi.clear_vanilla_names();
    vi.clear_vanilla_names();
    assert!(vi.contains("mod_var"));
    assert!(!vi.contains("vanilla_var"));
}

#[test]
fn var_index_vanilla_empty_vector_clears_previous() {
    let mut vi = VarIndex::new();
    vi.set_vanilla_names(&["a".to_string()]);
    vi.set_vanilla_names(&[]);
    assert!(!vi.contains("a"));
    assert!(vi.is_empty());
}

#[test]
fn var_index_merge_does_not_copy_vanilla_names() {
    let mut vanilla = VarIndex::new();
    vanilla.set_vanilla_names(&["vanilla_only".to_string()]);
    let mut mod_idx = VarIndex::new();
    mod_idx.merge(&vanilla);
    assert!(
        !mod_idx.contains("vanilla_only"),
        "merge copies only mod names, vanilla stays separate"
    );
}

#[test]
fn var_index_all_names_dedups_shared() {
    let mut vi = VarIndex::new();
    vi.add_name("shared");
    vi.set_vanilla_names(&["shared".to_string(), "vanilla".to_string()]);
    assert_eq!(vi.all_names().count(), vi.len());
    assert_eq!(vi.len(), 2);
}

#[test]
fn var_index_all_names_count_equals_len_when_shared_cross_form() {
    let mut vi = VarIndex::new();
    vi.add_name("SHARED_VAR");
    vi.set_vanilla_names(&[
        "shared_var".to_string(),
        "My_Var@GER".to_string(),
        "foo.bar".to_string(),
    ]);
    vi.add_name("my_var");
    vi.add_name("bar");
    assert_eq!(vi.all_names().count(), vi.len());
    assert_eq!(vi.len(), 3);
}

#[test]
fn vanilla_names_iter_returns_staged() {
    let mut vi = VarIndex::new();
    vi.set_vanilla_names(&["b".to_string(), "a".to_string()]);
    let mut v: Vec<_> = vi.vanilla_names_iter().cloned().collect();
    v.sort();
    assert_eq!(v, vec!["a", "b"]);
}

#[test]
fn var_index_add_name_quoted_stripped() {
    let mut vi = VarIndex::new();
    vi.add_name("\"My_Var\"");
    assert!(vi.contains("my_var"));
}

#[test]
fn var_index_add_name_at_suffix_stripped() {
    let mut vi = VarIndex::new();
    vi.add_name("My_Var@GER");
    assert!(vi.contains("my_var"));
}

#[test]
fn var_index_add_name_dot_and_selectors_stripped() {
    let mut vi = VarIndex::new();
    vi.add_name("foo.bar?100");
    assert!(vi.contains("bar"));
    vi.add_name("baz^2");
    assert!(vi.contains("baz"));
}

#[test]
fn var_index_add_name_whitespace_skipped() {
    let mut vi = VarIndex::new();
    vi.add_name("\"My_Var\"");
    vi.add_name("My_Var@GER");
    vi.add_name("foo.bar?100");
    assert_eq!(vi.len(), 2);
    vi.add_name("   ");
    assert_eq!(vi.len(), 2);
}

#[test]
fn clone_file_index_is_independent() {
    let mut idx = TypeIndex::new();
    idx.file_index.insert("gfx/a.dds");
    let snap = idx.clone();
    let mut mutated = snap.clone();
    mutated.file_index.insert("gfx/b.dds");
    assert!(!idx.file_index.contains("gfx/b.dds"));
    assert!(mutated.file_index.contains("gfx/b.dds"));
}

#[test]
fn clone_file_index_exact_case_is_independent() {
    let mut idx = TypeIndex::new();
    idx.file_index.set_case_sensitive(true);
    idx.file_index.insert("gfx/a.dds");
    let snap = idx.clone();
    let mut mutated = snap.clone();
    mutated.file_index.insert("gfx/B.dds");
    assert!(!idx.file_index.contains("gfx/B.dds"));
    assert!(mutated.file_index.contains("gfx/B.dds"));
    assert_eq!(idx.file_index.on_disk_case("gfx/a.dds"), None);
    assert!(snap.file_index.contains("gfx/a.dds"));
}

#[test]
fn clone_var_index_is_independent() {
    let mut idx = TypeIndex::new();
    idx.var_index.add_name("My_Var");
    let snap = idx.clone();
    let mut mutated = snap.clone();
    mutated.var_index.add_name("Other_Var");
    assert!(!idx.var_index.contains("other_var"));
    assert!(mutated.var_index.contains("other_var"));
}

#[test]
fn clone_var_index_vanilla_is_independent() {
    let mut idx = TypeIndex::new();
    idx.var_index
        .set_vanilla_names(&["Vanilla_Var".to_string()]);
    let snap = idx.clone();
    let mut mutated = snap.clone();
    mutated
        .var_index
        .set_vanilla_names(&["Other_Vanilla".to_string()]);
    assert!(mutated.var_index.contains("other_vanilla"));
    assert!(snap.var_index.contains("vanilla_var"));
    assert!(!snap.var_index.contains("other_vanilla"));
    assert!(!idx.var_index.contains("other_vanilla"));
}

#[test]
fn clone_remove_file_is_independent() {
    let mut idx = TypeIndex::new();
    idx.merge(
        "file://a.txt",
        HashMap::from([("event".to_string(), vec![inst("ev_a", 1)])]),
    );
    idx.merge(
        "file://b.txt",
        HashMap::from([("event".to_string(), vec![inst("ev_b", 2)])]),
    );
    let snap = idx.clone();
    let mut mutated = snap.clone();
    mutated.merge(
        "file://c.txt",
        HashMap::from([("event".to_string(), vec![inst("ev_c", 3)])]),
    );
    assert!(!idx.contains("event", "ev_c"));
    assert!(mutated.contains("event", "ev_c"));
    let snap2 = idx.clone();
    idx.remove_file("file://a.txt");
    assert!(!idx.contains("event", "ev_a"));
    assert!(snap2.contains("event", "ev_a"));
}

/// Scan pass 2 validates against a clone of the live index. A clone that dropped the
/// dynamic-value indexes would leave every unit test green while silently moving scan
/// diagnostics (the #332 trap). Pin that the snapshot still answers membership.
#[test]
fn clone_carries_dynamic_value_indexes() {
    let mut idx = TypeIndex::new();
    idx.value_set_values.merge_file(
        "file://a.txt",
        HashMap::from([("character_token".to_string(), vec!["tok_a".to_string()])]),
    );
    idx.complex_enum_values.merge_file(
        "file://a.txt",
        HashMap::from([(
            "equipment_stat".to_string(),
            vec!["build_cost_ic".to_string()],
        )]),
    );
    let snap = idx.clone();
    assert!(snap.value_set_values.contains("character_token", "tok_a"));
    assert!(
        snap.complex_enum_values
            .contains("equipment_stat", "build_cost_ic")
    );
}

#[test]
fn clone_dynamic_value_indexes_are_independent() {
    let mut idx = TypeIndex::new();
    idx.value_set_values.merge_file(
        "file://a.txt",
        HashMap::from([("character_token".to_string(), vec!["tok_a".to_string()])]),
    );
    let snap = idx.clone();
    let mut mutated = snap.clone();
    mutated.value_set_values.merge_file(
        "file://b.txt",
        HashMap::from([("character_token".to_string(), vec!["tok_b".to_string()])]),
    );
    assert!(!idx.value_set_values.contains("character_token", "tok_b"));
    assert!(
        mutated
            .value_set_values
            .contains("character_token", "tok_b")
    );
    idx.value_set_values.remove_file("file://a.txt");
    assert!(snap.value_set_values.contains("character_token", "tok_a"));
}

/// A clone must keep answering with the view it was taken from. `remove_file`
/// compacts the shared type vec, so a clone that aliased `map` or `file_positions`
/// would read a surviving file's positions against a compacted vec (#328).
#[test]
fn clone_instances_in_file_is_a_snapshot_of_the_live_index() {
    let mut idx = TypeIndex::new();
    for f in 0..4 {
        let instances = (0..3).map(|n| inst(&format!("f{f}_s{n}"), n)).collect();
        idx.merge(
            &format!("file://f{f}.txt"),
            HashMap::from([("state".to_string(), instances)]),
        );
    }
    let snap = idx.clone();
    let names = |idx: &TypeIndex, uri: &str| -> Vec<String> {
        let mut got: Vec<String> = idx
            .instances_in_file(uri)
            .into_iter()
            .map(|(_, i)| i.name.clone())
            .collect();
        got.sort();
        got
    };

    idx.remove_file("file://f0.txt");
    idx.merge(
        "file://f9.txt",
        HashMap::from([("state".to_string(), vec![inst("f9_s0", 0)])]),
    );

    for f in 0..4 {
        assert_eq!(
            names(&snap, &format!("file://f{f}.txt")),
            vec![format!("f{f}_s0"), format!("f{f}_s1"), format!("f{f}_s2")],
            "snapshot answered for f{f} from the live index"
        );
    }
    assert!(snap.instances_in_file("file://f9.txt").is_empty());
    assert!(names(&idx, "file://f0.txt").is_empty());
}

#[test]
fn clone_preserves_replacement_coalescing_and_shares_the_name_changes() {
    let mut idx = TypeIndex::new();
    idx.merge(
        "file://a.txt",
        HashMap::from([("state".to_string(), vec![inst("kept", 1)])]),
    );
    idx.take_instance_name_changes();
    idx.begin_file_replacement("file://a.txt");
    idx.remove_file("file://a.txt");

    let mut cloned = idx.clone();
    assert!(Arc::ptr_eq(
        &idx.instance_name_changes,
        &cloned.instance_name_changes,
    ));
    cloned.merge(
        "file://a.txt",
        HashMap::from([("state".to_string(), vec![inst("kept", 5)])]),
    );
    cloned.finish_file_replacement("file://a.txt");
    assert!(cloned.take_instance_name_changes().is_empty());
    assert_eq!(cloned.instance_locations("kept")[0].1.line, 5);
    assert!(idx.instance_locations("kept").is_empty());

    cloned.remove_file("file://a.txt");
    let changes = idx.take_instance_name_changes();
    assert_eq!(changes["state"], FxHashSet::from_iter([Arc::from("kept")]));
    assert!(cloned.take_instance_name_changes().is_empty());
}

/// A release drops a workspace-only key and keeps one a lower layer also
/// provides, whether the workspace claimed it before or after that layer (#1067).
#[test]
fn file_index_release_keeps_lower_layer_keys() {
    let mut idx = FileIndex::new();
    assert!(idx.claim_workspace("GFX/Solo.dds"));
    assert!(idx.claim_workspace("gfx/shared.dds"));
    idx.add_paths(["gfx/Shared.DDS".to_string(), "gfx/base.dds".to_string()]);

    assert!(idx.release_workspace("gfx/solo.DDS"));
    assert!(!idx.contains("gfx/solo.dds"));
    assert!(!idx.release_workspace("gfx/shared.dds"));
    assert!(idx.contains("gfx/shared.dds"));
    assert!(!idx.release_workspace("gfx/base.dds"), "never claimed");

    assert!(!idx.claim_workspace("gfx/Base.dds"), "no new key");
    assert!(idx.is_workspace_owned("gfx/base.dds"));
    assert!(!idx.release_workspace("gfx/base.dds"));
    assert!(idx.contains("gfx/base.dds"));
    assert!(!idx.is_workspace_owned("gfx/base.dds"));
}

#[test]
fn file_index_clears_all_workspace_claims_and_preserves_parent_and_base_paths() {
    let mut idx = FileIndex::new();
    idx.add_paths([
        "gfx/shared-parent.dds".to_string(),
        "gfx/shared-base.dds".to_string(),
    ]);
    idx.claim_workspace("gfx/workspace-only.dds");
    idx.claim_workspace("gfx/shared-parent.dds");
    idx.claim_workspace("gfx/shared-base.dds");

    assert!(idx.release_all_workspace());
    assert!(!idx.contains("gfx/workspace-only.dds"));
    assert!(idx.contains("gfx/shared-parent.dds"));
    assert!(idx.contains("gfx/shared-base.dds"));
    assert!(!idx.is_workspace_owned("gfx/shared-parent.dds"));
    assert!(!idx.is_workspace_owned("gfx/shared-base.dds"));
    assert!(!idx.release_all_workspace());
}

/// A folder delete reaches every workspace key below it, at any depth, on whole
/// path segments, and never a key a lower layer alone provides (#1092).
#[test]
fn file_index_workspace_owned_under_matches_whole_segments() {
    let mut idx = FileIndex::new();
    for key in [
        "gfx/Pack/a.dds",
        "gfx/pack/deep/er/b.dds",
        "gfx/packed/c.dds",
        "gfx/pack.dds",
        "gfx/other/d.dds",
    ] {
        idx.claim_workspace(key);
    }
    idx.add_paths(["gfx/pack/base.dds".to_string()]);

    let mut found = idx.workspace_owned_under(&["GFX\\pack/".to_string()]);
    found.sort();
    assert_eq!(found, ["gfx/pack/a.dds", "gfx/pack/deep/er/b.dds"]);

    assert!(
        idx.workspace_owned_under(&["gfx/pack/a.dds".to_string()])
            .is_empty()
    );
    assert!(
        idx.workspace_owned_under(&["gfx/pac".to_string()])
            .is_empty()
    );
    assert!(
        idx.workspace_owned_under(&["".to_string(), "/".to_string()])
            .is_empty()
    );
    assert!(idx.workspace_owned_under(&[]).is_empty());
}

/// Case-sensitive: the workspace spelling wins while it exists, and the lower
/// layer's key stays after the release with its case unchecked (#1067).
#[test]
fn file_index_case_sensitive_claim_keeps_the_workspace_spelling() {
    let mut idx = FileIndex::new();
    idx.set_case_sensitive(true);
    assert!(idx.claim_workspace("gfx/Shared.DDS"));
    idx.add_paths(["gfx/shared.dds".to_string()]);
    assert!(idx.contains("gfx/Shared.DDS"));
    assert!(!idx.contains("gfx/shared.dds"));

    assert!(!idx.release_workspace("gfx/Shared.DDS"));
    assert!(idx.contains("gfx/shared.dds"));
    assert!(idx.contains("gfx/Shared.DDS"));
}
