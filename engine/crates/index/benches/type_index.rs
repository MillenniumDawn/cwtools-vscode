//! Realistic-scale `TypeIndex` reads: hundreds of files each contributing a
//! handful of instances to a few high-cardinality types (state, character,
//! technology), the shape that made `instances_in_file`/`remove_file` scan a
//! type's entire instance list per call (#129).

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use cwtools_index::dynamic_values::collect_complex_enum_values;
use cwtools_index::vanilla_cache;
use cwtools_index::{BaseGameFile, BaseGameFiles, SourceLocation, TypeIndex, TypeInstance};
use cwtools_parser::parser::parse_string;
use cwtools_rules::rules_converter::ast_to_ruleset;
use cwtools_string_table::string_table::StringTable;
use std::collections::HashMap;
use std::hint::black_box;

const FILE_COUNT: usize = 400;
const TYPES: &[&str] = &["state", "character", "technology"];
const INSTANCES_PER_TYPE_PER_FILE: usize = 12;

fn file_uri(index: usize) -> String {
    format!("file:///mod/common/{index}.txt")
}

fn instance(type_name: &str, file_index: usize, n: usize) -> TypeInstance {
    TypeInstance {
        name: format!("{type_name}_{file_index}_{n}"),
        location: SourceLocation {
            line: n as u32,
            col: 0,
            end: (n as u32, 0),
        },
        primary_loc_key: None,
        required_loc_keys: Vec::new(),
    }
}

fn build_index() -> TypeIndex {
    let mut idx = TypeIndex::new();
    for file_index in 0..FILE_COUNT {
        let uri = file_uri(file_index);
        let per_type: HashMap<String, Vec<TypeInstance>> = TYPES
            .iter()
            .map(|&ty| {
                let instances = (0..INSTANCES_PER_TYPE_PER_FILE)
                    .map(|n| instance(ty, file_index, n))
                    .collect();
                (ty.to_string(), instances)
            })
            .collect();
        idx.merge(&uri, per_type);
    }
    idx
}

fn bench_instances_in_file(c: &mut Criterion) {
    let idx = build_index();
    let target = file_uri(FILE_COUNT / 2);
    c.bench_function("type_index/instances_in_file", |b| {
        b.iter(|| idx.instances_in_file(black_box(&target)))
    });
}

fn bench_remove_file(c: &mut Criterion) {
    let target = file_uri(FILE_COUNT / 2);
    c.bench_function("type_index/remove_file", |b| {
        b.iter_batched(
            build_index,
            // Return `idx` instead of dropping it here: `iter_batched` times
            // the whole routine call, and dropping a many-thousand-entry
            // `TypeIndex` inline would swamp `remove_file`'s own cost. Handing
            // it back lets criterion drop it after `end` is recorded.
            |mut idx| {
                idx.remove_file(black_box(&target));
                idx
            },
            BatchSize::LargeInput,
        )
    });
}

fn build_primary_loc_index(instance_count: usize) -> TypeIndex {
    let instances = (0..instance_count)
        .map(|i| {
            let target = i + 1 == instance_count;
            TypeInstance {
                name: if target {
                    "target_instance".to_string()
                } else {
                    format!("unrelated_instance_{i}")
                },
                location: SourceLocation {
                    line: i as u32,
                    col: 0,
                    end: (i as u32, 0),
                },
                primary_loc_key: target.then(|| "target_title".to_string()),
                required_loc_keys: Vec::new(),
            }
        })
        .collect();
    let mut idx = TypeIndex::new();
    idx.merge(
        "file:///mod/common/events.txt",
        HashMap::from([("event".to_string(), instances)]),
    );
    idx
}

// The lookups should stay flat as the type grows (#485). `build` and `clone`
// are here because the name index is paid for on every merge and snapshot.
fn bench_name_lookups(c: &mut Criterion) {
    for count in [100, 10_000, 100_000] {
        let idx = build_primary_loc_index(count);
        c.bench_function(
            &format!("type_index/primary_loc_key/instances_{count}"),
            |b| b.iter(|| idx.primary_loc_key(black_box("event"), black_box("TARGET_INSTANCE"))),
        );
        c.bench_function(
            &format!("type_index/instance_locations/instances_{count}"),
            |b| b.iter(|| idx.instance_locations(black_box("TARGET_INSTANCE"))),
        );
        // The bucket scan the navigation requests used before `instances_named`.
        c.bench_function(
            &format!("type_index/instances_scan/instances_{count}"),
            |b| {
                b.iter(|| {
                    idx.instances(black_box("event"))
                        .iter()
                        .filter(|(_, inst)| {
                            inst.name.eq_ignore_ascii_case(black_box("TARGET_INSTANCE"))
                        })
                        .collect::<Vec<_>>()
                })
            },
        );
        c.bench_function(
            &format!("type_index/instances_named/instances_{count}"),
            |b| b.iter(|| idx.instances_named(black_box("event"), black_box("TARGET_INSTANCE"))),
        );
    }
}

fn bench_build_and_clone(c: &mut Criterion) {
    c.bench_function("type_index/build/instances_100000", |b| {
        b.iter(|| build_primary_loc_index(black_box(100_000)))
    });
    let index = build_primary_loc_index(100_000);
    c.bench_function("type_index/clone/instances_100000", |b| {
        b.iter(|| index.clone())
    });
}

// A base-game sized `.cwv`: the cost under test is the per-instance type and path strings.
fn bench_vanilla_cache_load(c: &mut Criterion) {
    const INSTANCES: usize = 100_000;
    const FILES: usize = 4_000;
    let instances_of = |file: usize| {
        let type_name = TYPES[file % TYPES.len()];
        let of_type = (0..INSTANCES / FILES).map(|line| instance(type_name, file, line));
        vec![(type_name.to_string(), of_type.collect())]
    };
    let base_game = BaseGameFiles {
        files: (0..FILES)
            .map(|file| BaseGameFile {
                source: format!(
                    "C:/Program Files (x86)/Steam/steamapps/common/Hearts of Iron IV/common/{file}.txt"
                ),
                game_path: format!("common/{file}.txt"),
                instances: instances_of(file),
                ..BaseGameFile::default()
            })
            .collect(),
        file_paths: Vec::new(),
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("vanilla-bench.cwv");
    let saved = vanilla_cache::save(&base_game, "hoi4", "bench", &path).expect("save cache");
    assert_eq!(saved, INSTANCES);

    c.bench_function("vanilla_cache/load/instances_100000", |b| {
        b.iter_with_large_drop(|| {
            let (_, _, base_game) = vanilla_cache::load(black_box(&path)).expect("load cache");
            base_game.visible(|_| false)
        })
    });
}

// Keep the AST and output fixed while varying the number of path probes.
fn bench_complex_enum_paths(c: &mut Criterion) {
    let table = StringTable::new();
    let parsed = parse_string("item = value", &table);
    let path = r"DLC\pack/common/ideas/example.txt";
    for count in [0, 1, 128] {
        let mut rules = String::from("enums = {\n");
        for i in 0..count {
            rules.push_str(&format!(
                "complex_enum[e{i}] = {{ path = \"game/common/other_{i}\" start_from_root = yes name = {{ enum_name = scalar }} }}\n"
            ));
        }
        rules.push('}');
        let rs = ast_to_ruleset(&parse_string(&rules, &table), &table);
        assert_eq!(rs.complex_enums.len(), count);
        assert!(collect_complex_enum_values(&rs, &parsed, path, &table).is_empty());
        c.bench_function(&format!("complex_enum_paths/{count}"), |b| {
            b.iter(|| collect_complex_enum_values(&rs, &parsed, black_box(path), &table))
        });
    }
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(30);
    targets = bench_instances_in_file,
        bench_remove_file,
        bench_name_lookups,
        bench_build_and_clone,
        bench_vanilla_cache_load,
        bench_complex_enum_paths
}
criterion_main!(benches);
