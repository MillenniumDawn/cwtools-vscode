//! Golden format/layout contract for the `.cwb` rkyv payload.

use cwtools_cache::cache_format::CachedFile;
use cwtools_cache::io::CacheError;
use cwtools_cache::{convert, io};
use cwtools_parser::ast::{Arena, Child, Value};
use cwtools_parser::parser::parse_string;
use cwtools_string_table::string_table::StringTable;
use std::fmt::Write as _;

const MAGIC: &[u8; 4] = b"CWB\0";
const FORMAT_VERSION: u8 = 8;
const HEADER_LEN: usize = MAGIC.len() + 1;
const SOURCE: &str = r#"# issue 520 layout fixture
alpha = "one"
beta = "one"
nested = {
    count = 42
    enabled = yes
    [[FEATURE_GATE] bonus = 1 ]
}
again = { count = 7 }
rgb = rgb { 255 0 0 }
hsv = hsv { 0.5 1.0 1.0 }
hsv_degrees = hsv360 { 340 60 55 }
"#;
const FIXTURE_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/layout-v8.cwb");
/// The tracked previous-format fixtures, kept as the old-layout rejection cases.
const OLD_FIXTURE_PATHS: [&str; 2] = [
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/layout-v7.cwb"),
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/layout-v6.cwb"),
];

fn canonical(arena: &Arena, roots: &[Child], table: &StringTable) -> String {
    fn canonical_value(value: &Value, table: &StringTable, out: &mut String) {
        match value {
            Value::String(token) => {
                let _ = write!(out, "String({:?})", table.get_string(token.normal));
            }
            Value::QString(token) => {
                let _ = write!(out, "QString({:?})", table.get_string(token.normal));
            }
            Value::Float(number) => {
                let _ = write!(out, "Float({number:?})");
            }
            Value::Int(number) => {
                let _ = write!(out, "Int({number})");
            }
            Value::Bool(value) => {
                let _ = write!(out, "Bool({value})");
            }
            Value::Clause(children) => {
                let _ = write!(out, "Clause({children:?})");
            }
        }
    }

    let mut out = format!("roots={roots:?}");
    for leaf in &arena.leaves {
        let _ = write!(
            out,
            "|leaf key={:?} op={:?} pos={:?} value_pos={:?} value=",
            table.get_string(leaf.key.normal),
            leaf.op,
            leaf.pos,
            leaf.value_pos
        );
        let _ = write!(out, "{:?}:", leaf.color_prefix);
        canonical_value(&leaf.value, table, &mut out);
    }
    for leaf_value in &arena.leaf_values {
        let _ = write!(
            out,
            "|leaf_value pos={:?} prefix={:?} value=",
            leaf_value.pos, leaf_value.color_prefix
        );
        canonical_value(&leaf_value.value, table, &mut out);
    }
    for comment in &arena.comments {
        let _ = write!(
            out,
            "|comment text={:?} range={:?} pos={:?}",
            arena.comment_text(comment).unwrap_or_default(),
            comment.text,
            comment.pos
        );
    }
    for param in &arena.conditional_params {
        let _ = write!(
            out,
            "|conditional_param name={:?} negated={} pos={:?}",
            param.name.map(|name| table.get_string(name.normal)),
            param.negated,
            param.pos
        );
    }
    out
}

fn payload(bytes: &[u8]) -> Vec<u8> {
    assert!(bytes.len() >= HEADER_LEN);
    zstd::decode_all(&bytes[HEADER_LEN..]).unwrap()
}

fn serialized_sample() -> (CachedFile, String) {
    let table = StringTable::new();
    let parsed = parse_string(SOURCE, &table);
    let canonical = canonical(&parsed.arena, &parsed.root_children, &table);
    let cached = convert::arena_to_cached(&parsed.arena, &parsed.root_children, &table);
    (cached, canonical)
}

#[test]
fn versioned_layout_fixture_has_expected_ast_and_rkyv_payload() {
    let (cached, expected_semantics) = serialized_sample();
    let generated = tempfile::NamedTempFile::with_suffix(".cwb").unwrap();
    io::serialize_to_file(&cached, generated.path()).unwrap();
    let generated = std::fs::read(generated.path()).unwrap();

    if std::env::var_os("CWTOOLS_UPDATE_LAYOUT_FIXTURE").as_deref()
        == Some(std::ffi::OsStr::new("1"))
    {
        let parent = std::path::Path::new(FIXTURE_PATH).parent().unwrap();
        std::fs::create_dir_all(parent).unwrap();
        std::fs::write(FIXTURE_PATH, &generated).unwrap();
    }

    let fixture = std::fs::read(FIXTURE_PATH).expect("committed cache format fixture");
    let mut expected_header = MAGIC.to_vec();
    expected_header.push(FORMAT_VERSION);
    assert_eq!(&fixture[..HEADER_LEN], expected_header);
    assert_eq!(
        &generated[..HEADER_LEN],
        &fixture[..HEADER_LEN],
        "serializer header/version differs from the committed layout fixture"
    );

    let fixture_tmp = tempfile::NamedTempFile::with_suffix(".cwb").unwrap();
    std::fs::write(fixture_tmp.path(), &fixture).unwrap();
    let table = StringTable::new();
    let (actual_semantics, original) = io::with_archived_file(fixture_tmp.path(), |archived| {
        let (arena, roots) = convert::archived_to_arena(archived, &table).unwrap();
        let original = rkyv::deserialize::<CachedFile, rkyv::rancor::Error>(archived).unwrap();
        (canonical(&arena, &roots, &table), original)
    })
    .unwrap();
    assert_eq!(actual_semantics, expected_semantics);

    assert_eq!(
        payload(&generated),
        payload(&fixture),
        "serialized rkyv payload changed without updating the tagged fixture"
    );

    // Compare complete files with the same zstd version, keeping the fixture's original pool.
    io::serialize_to_file(&original, fixture_tmp.path()).unwrap();
    assert_eq!(generated, std::fs::read(fixture_tmp.path()).unwrap());
}

/// The tracked v7 and v6 fixtures pin the previous on-disk layouts: after the v8
/// bump the io load path must reject them as an incompatible header, not
/// reinterpret them. Same header refusal as `common::is_bad_header` in the
/// corrupt target.
#[test]
fn previous_layout_fixtures_are_rejected_as_an_incompatible_header() {
    for path in OLD_FIXTURE_PATHS {
        let previous = std::fs::read(path).expect("committed previous-layout fixture");
        let tmp = tempfile::NamedTempFile::with_suffix(".cwb").unwrap();
        std::fs::write(tmp.path(), &previous).unwrap();
        let table = StringTable::new();
        let err = io::with_archived_file(tmp.path(), |archived| {
            convert::archived_to_arena(archived, &table).map(|_| ())
        })
        .expect_err("the previous layout must not load");
        assert!(
            matches!(
                err,
                CacheError::Deserialize {
                    msg: "incompatible or missing cache header",
                    source: None
                }
            ),
            "{path}: got {err:?}"
        );
    }
}
