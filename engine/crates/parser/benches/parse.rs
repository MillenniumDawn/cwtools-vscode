use criterion::{Criterion, criterion_group, criterion_main};
use cwtools_parser::ast::{SourcePos, SourceRange};
use cwtools_parser::fix::{
    SpanEdit, apply_edits, apply_planned_edits, line_start_bytes, plan_file_edits,
    plan_resolved_edits, pos_to_byte,
};
use cwtools_parser::format::{FormatOptions, format_edits};
use cwtools_parser::parser::parse_string;
use cwtools_string_table::string_table::StringTable;
use std::fmt::Write as _;
use std::hint::black_box;

// Representative Paradox script: nested clauses, quoted strings, numbers,
// bool keywords, comments, @-variables. Exercises the parser/interner hot path.
const SAMPLE: &str = r#"
@cost = 10
focus_tree = {
    id = test_tree
    country = { factor = 1 }
    # a comment line
    focus = {
        id = test_focus
        x = 1
        y = 1
        cost = @cost
        text = "Quoted focus name"
        available = { has_country_flag = some_flag }
        completion_reward = {
            add_political_power = 100
            hidden_effect = { set_country_flag = done }
        }
        ai_will_do = { factor = 1.5 }
    }
    focus = {
        id = second_focus
        prerequisite = { focus = test_focus }
        relative_position_id = test_focus
        x = 2
        y = 1
        cost = 7
        available = { yes }
    }
}
"#;

const STATE_FILE: &str = r#"state={
    id=1024
    name="STATE_1024"
    manpower=8150200
    state_category=pastoral
    victory_points={
        1024 10
        1025 5
    }
    history={
        owner=GER
        1936.1.1={
            buildings={
                infrastructure=2
                arms_factory=1
                industrial_complex=4
                air_base=2
            }
            division={
                "1. Division"={
                    location=1024
                    division_template="1. Division"
                    start_experience_factor=0.25
                    start_strength=1
                }
            }
        }
    }
    provinces={
        3072 3073 3074 3075 3076 3077 3078 3079 3080 3081 3082 3083
    }
}
"#;

fn comment_heavy_fixture() -> String {
    let mut input = String::with_capacity(16_384);
    input.push_str("root={\n");
    for index in 0..256 {
        writeln!(input, "  # comment {index} about item_{index}").expect("write fixture");
        writeln!(input, "  item_{index}={index}").expect("write fixture");
    }
    input.push_str("}\n");
    input
}

fn bench_parse(c: &mut Criterion) {
    let table = StringTable::new();
    c.bench_function("parse_string/focus_tree", |b| {
        b.iter(|| parse_string(black_box(SAMPLE), black_box(&table)))
    });

    let comment_heavy = comment_heavy_fixture();
    c.bench_function("parse_string/comment_heavy", |b| {
        b.iter(|| parse_string(black_box(&comment_heavy), black_box(&table)))
    });

    let base = StringTable::new();
    c.bench_function("parse_string/state_file", |b| {
        b.iter(|| {
            let table = base.with_overlay();
            parse_string(black_box(STATE_FILE), black_box(&table))
        })
    });
}

fn changed_fixture() -> String {
    let mut input = String::with_capacity(16_384);
    input.push_str("root={\n");
    for index in 0..128 {
        writeln!(input, " item_{index}={{").expect("write fixture");
        writeln!(input, "  value={index}").expect("write fixture");
        input.push_str("  inner={\n   enabled=yes\n  }\n }\n");
    }
    input.push_str("}\n");
    input
}

fn bench_format_edits(c: &mut Criterion) {
    let input = changed_fixture();
    let table = StringTable::new();
    let options = FormatOptions::default();
    assert!(
        format_edits(&input, &table, &options).is_ok_and(|edits| !edits.is_empty()),
        "fixture must need formatting"
    );
    c.bench_function("format_edits/changed_file", |b| {
        b.iter(|| format_edits(black_box(&input), black_box(&table), black_box(&options)))
    });
}

/// Long multibyte lines with many edits per line, as a bulk fix over minified data would produce.
fn fix_batch_fixture() -> (String, Vec<(u32, SpanEdit)>) {
    let text = format!("{}\n", "界x".repeat(1_000)).repeat(100);
    let planned = (1..=100u32)
        .flat_map(|line| {
            (0..50u16).map(move |i| {
                let col = i * 40;
                let range = SourceRange {
                    start: SourcePos { line, col },
                    end: SourcePos { line, col: col + 2 },
                };
                (
                    line,
                    SpanEdit {
                        range,
                        replacement: "ab".to_string(),
                    },
                )
            })
        })
        .collect();
    (text, planned)
}

fn bench_fix_batch(c: &mut Criterion) {
    let (text, planned) = fix_batch_fixture();
    let mut group = c.benchmark_group("fix_batch");
    group.bench_function("apply/resolve_twice", |b| {
        b.iter(|| {
            let (kept, _) = plan_file_edits(black_box(&text), black_box(planned.clone()));
            apply_edits(&text, &kept)
        })
    });
    group.bench_function("apply/resolve_once", |b| {
        b.iter(|| {
            let (kept, _) = plan_resolved_edits(black_box(&text), black_box(planned.clone()));
            apply_planned_edits(&text, &kept)
        })
    });
    group.bench_function("preview/resolve_again", |b| {
        b.iter(|| {
            let (kept, _) = plan_file_edits(black_box(&text), black_box(planned.clone()));
            let starts = line_start_bytes(&text);
            kept.iter()
                .map(|e| {
                    (
                        pos_to_byte(&text, &starts, e.range.start),
                        pos_to_byte(&text, &starts, e.range.end),
                    )
                })
                .collect::<Vec<_>>()
        })
    });
    group.bench_function("preview/resolve_once", |b| {
        b.iter(|| plan_resolved_edits(black_box(&text), black_box(planned.clone())))
    });
    group.finish();
}

criterion_group!(benches, bench_parse, bench_format_edits, bench_fix_batch);
criterion_main!(benches);
