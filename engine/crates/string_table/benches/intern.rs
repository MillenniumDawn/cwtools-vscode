use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use cwtools_string_table::string_table::StringTable;
use std::hint::black_box;

// Distinct tokens — interning these into a FRESH table each iteration measures
// the cold-load path (#28/#76): shard write-lock + Arc::from per miss.
const TOKENS: &[&str] = &[
    "focus_tree",
    "id",
    "country",
    "factor",
    "focus",
    "x",
    "y",
    "cost",
    "text",
    "available",
    "has_country_flag",
    "completion_reward",
    "add_political_power",
    "hidden_effect",
    "set_country_flag",
    "ai_will_do",
    "prerequisite",
    "relative_position_id",
    "second_focus",
    "test_focus",
    "owner",
    "controller",
    "capital",
    "political_power",
    "stability",
    "war_support",
    "GER",
    "USA",
    "SOV",
    "ENG",
    "FRA",
    "ITA",
    "JAP",
    "add_stability",
    "add_war_support",
    "set_politics",
    "ruling_party",
    "fascism",
    "democratic",
    "communism",
    "neutrality",
    "create_country_leader",
    "set_party_name",
    "load_focus_tree",
    "mio:my_org",
    "var:my_var",
    "token:my_token",
    "event_target:my_target",
    "scope:root",
];

// Words whose lowercase form has a byte outside ASCII.
const NON_ASCII: &[&str] = &[
    "Köln",
    "école",
    "ÉCOLE",
    "Straße",
    "Zürich",
    "São_Paulo",
    "ΟΔΟΣ",
    "οδός",
    "Москва",
    "İstanbul",
];

// Identifiers of 2 to 44 bytes, some capitalised, in a scattered order and
// enough of them that the branch predictor cannot simply learn the lengths.
fn mixed_identifiers() -> Vec<String> {
    const PREFIXES: &[&str] = &["", "GER_", "has_", "add_", "generic_", "SOV_focus_"];
    const STEMS: &[&str] = &[
        "id",
        "NOT",
        "tag",
        "focus",
        "Modifier",
        "stability",
        "war_support",
        "political_power",
        "infrastructure",
        "industrial_complex",
    ];
    const SUFFIXES: &[&str] = &["", "_1", "_desc", "_tt", "_modifier_factor"];

    let mut words = Vec::new();
    for prefix in PREFIXES {
        for stem in STEMS {
            for suffix in SUFFIXES {
                words.push(format!("{prefix}{stem}{suffix}"));
            }
        }
    }
    // 131 shares no factor with the word count, so this visits each word once.
    (0..words.len())
        .map(|i| words[i * 131 % words.len()].clone())
        .collect()
}

fn bench_warm(c: &mut Criterion, name: &str, words: &[impl AsRef<str>]) {
    let table = StringTable::new();
    for word in words {
        table.intern(word.as_ref());
    }
    c.bench_function(name, |b| {
        b.iter(|| {
            for word in words {
                black_box(table.intern(black_box(word.as_ref())));
            }
        })
    });
}

fn bench_intern(c: &mut Criterion) {
    // Build the table outside the timed region: a sharded table costs 64 shard
    // inits, which would otherwise swamp 50 interns and hide the thing measured.
    c.bench_function("intern/cold_50_distinct", |b| {
        b.iter_batched(
            StringTable::new,
            |table| {
                for t in TOKENS {
                    black_box(table.intern(black_box(t)));
                }
            },
            BatchSize::SmallInput,
        )
    });

    // The path parsing actually spends its time on: every token already interned,
    // so each call is shard selection + a shared-lock hit.
    c.bench_function("intern/warm_50_hits", |b| {
        let table = StringTable::new();
        for t in TOKENS {
            table.intern(t);
        }
        b.iter(|| {
            for t in TOKENS {
                black_box(table.intern(black_box(t)));
            }
        })
    });

    bench_warm(c, "intern/warm_mixed_hits", &mixed_identifiers());
    bench_warm(c, "intern/warm_non_ascii_hits", NON_ASCII);
}

criterion_group!(benches, bench_intern);
criterion_main!(benches);
