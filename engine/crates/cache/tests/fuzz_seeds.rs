//! The `.cwb` seeds the `with_archived_file` fuzz target replays in CI.
//!
//! Random bytes rarely get past the header, zstd and rkyv checks, so the target
//! only reaches the arena rebuild's own checks through seeds that are valid
//! archives: one clean file, and one for each kind of damage the rebuild has to
//! refuse. They are generated here so a format bump cannot leave them stale:
//! this test fails until they are rewritten with
//!
//!   CWTOOLS_UPDATE_FUZZ_SEEDS=1 cargo test -p cwtools_cache --test fuzz_seeds

use std::path::{Path, PathBuf};

use cwtools_cache::cache_format::{
    CachedChild, CachedComment, CachedFile, CachedLeaf, CachedOperator, CachedValue,
};
use cwtools_cache::{convert, io};
use cwtools_parser::parser::{MAX_CLAUSE_DEPTH, parse_string};
use cwtools_string_table::string_table::StringTable;

/// `CWB\0` and the format version byte, which come before the zstd frame.
const HEADER_LEN: usize = 5;

fn seed_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/seeds/with_archived_file")
}

fn leaf(key: u32, value: CachedValue) -> CachedLeaf {
    CachedLeaf {
        key,
        value,
        op: CachedOperator::Equals,
        start_line: 1,
        start_col: 0,
        end_line: 1,
        end_col: 5,
        value_start_line: 1,
        value_start_col: 0,
        value_end_line: 1,
        value_end_col: 5,
        color_prefix: None,
    }
}

fn file(root_children: Vec<CachedChild>, leaves: Vec<CachedLeaf>) -> CachedFile {
    CachedFile {
        root_children,
        leaves,
        leaf_values: vec![],
        comments: vec![],
        conditional_params: vec![],
        comment_text_pool: String::new(),
        strings: vec!["a".to_string()],
    }
}

fn clean() -> CachedFile {
    let source = "# a comment\nfoo = bar\nnested = {\n\ta = 1\n\tb = \"hello\"\n\t[[GATE] c = yes ]\n\t{ 1 2 }\n}\ncolor = rgb { 1 2 3 }\n";
    let table = StringTable::new();
    let parsed = parse_string(source, &table);
    convert::arena_to_cached(&parsed.arena, &parsed.root_children, &table)
}

/// Every seed, with the exact rebuild error it must end in (`None` for the
/// clean one).
fn seeds() -> Vec<(&'static str, CachedFile, Option<&'static str>)> {
    let mut chain = vec![leaf(0, CachedValue::Int(1))];
    let depth = MAX_CLAUSE_DEPTH + 2;
    for below in 0..depth {
        chain.push(leaf(0, CachedValue::Clause(vec![CachedChild::Leaf(below)])));
    }
    let mut comment = file(vec![CachedChild::Comment(0)], vec![]);
    comment.comment_text_pool = "ab".to_string();
    comment.comments = vec![CachedComment {
        text_start: 0,
        text_end: 3,
        start_line: 1,
        start_col: 0,
        end_line: 1,
        end_col: 3,
    }];
    vec![
        ("archive-clean.cwb", clean(), None),
        (
            "archive-child-out-of-bounds.cwb",
            file(
                vec![CachedChild::Leaf(0)],
                vec![leaf(0, CachedValue::Clause(vec![CachedChild::Leaf(7)]))],
            ),
            Some("cache child index out of bounds"),
        ),
        (
            "archive-clause-too-deep.cwb",
            file(vec![CachedChild::Leaf(depth)], chain),
            Some("cache clause nesting too deep"),
        ),
        (
            "archive-comment-past-pool.cwb",
            comment,
            Some("cache comment text range is out of order or past the comment text pool"),
        ),
        (
            "archive-string-out-of-bounds.cwb",
            file(
                vec![CachedChild::Leaf(0)],
                vec![leaf(9, CachedValue::Int(1))],
            ),
            Some("cache string index out of bounds"),
        ),
    ]
}

fn serialized(cached: &CachedFile) -> Vec<u8> {
    let tmp = tempfile::NamedTempFile::with_suffix(".cwb").unwrap();
    io::serialize_to_file(cached, tmp.path()).unwrap();
    std::fs::read(tmp.path()).unwrap()
}

/// The header (magic and format version) and the decoded rkyv body of `file`.
/// The compressed bytes move with the zstd version, so comparing them would blame
/// a stale format for a dependency bump. `None` when the file is not a valid
/// frame.
fn content(file: &[u8]) -> Option<(&[u8], Vec<u8>)> {
    let (header, body) = file.split_at_checked(HEADER_LEN)?;
    Some((header, zstd::decode_all(body).ok()?))
}

/// Whether `error` is the rebuild's refusal carrying `msg`.
fn is_rejection(error: &io::CacheError, msg: &str) -> bool {
    matches!(error, io::CacheError::Deserialize { msg: got, source: None } if *got == msg)
}

#[test]
fn archive_seeds_are_current_and_reach_the_arena_rebuild() {
    let update =
        std::env::var_os("CWTOOLS_UPDATE_FUZZ_SEEDS").as_deref() == Some(std::ffi::OsStr::new("1"));
    for (name, cached, expected) in seeds() {
        let path = seed_dir().join(name);
        let bytes = serialized(&cached);
        if update {
            std::fs::write(&path, &bytes).unwrap();
        }
        let committed = std::fs::read(&path).unwrap_or_default();
        assert!(
            content(&committed) == content(&bytes),
            "fuzz seed {name} is missing or stale; rewrite the seeds with \
             CWTOOLS_UPDATE_FUZZ_SEEDS=1 cargo test -p cwtools_cache --test fuzz_seeds"
        );

        // What the fuzz target does with it: pass the archive checks, then rebuild.
        let rebuilt = io::with_archived_file(&path, |archived| {
            convert::archived_to_arena(archived, &StringTable::new()).map(|_| ())
        })
        .unwrap_or_else(|e| panic!("{name} must pass the archive checks: {e:?}"));
        match (expected, rebuilt) {
            (None, Ok(())) => {}
            (Some(msg), Err(e)) => assert!(
                is_rejection(&e, msg),
                "{name} failed the rebuild for the wrong reason: {e:?}"
            ),
            (expected, got) => panic!("{name}: expected {expected:?}, got {got:?}"),
        }
    }
}
