//! Header validation and corruption handling for `.cwb` files.
//!
//! Every case here has to come back as a `CacheError`, because that is what the
//! consumers rely on: `cwtools_cache::workspace::load` collapses any error to
//! `None` and re-parses the source. A panic instead would take the server or CLI
//! down over a cache file that a crash, a full disk, or a stale format left behind.

use cwtools_cache::cache_format::{
    CachedChild, CachedComment, CachedConditionalParam, CachedFile, CachedLeaf, CachedLeafValue,
    CachedOperator, CachedValue,
};
use cwtools_cache::convert;
use cwtools_cache::io::{self, CacheError};
use cwtools_parser::parser::{MAX_CLAUSE_DEPTH, parse_string};
use cwtools_string_table::string_table::StringTable;
use std::path::Path;

mod common;

use common::{is_bad_header, written_bytes};

const MAGIC: [u8; 4] = *b"CWB\x00";
// Mirrors the private `io` constant; `sample_bytes_load_clean` catches drift.
const FORMAT_VERSION: u8 = 8;
const BAD_HEADER: &str = "incompatible or missing cache header";

/// A small but structurally complete cache: leaves, a nested clause, a comment.
fn sample_bytes() -> Vec<u8> {
    let input = r#"
# a comment
foo = bar
nested = {
    a = 1
    b = "hello"
    c = yes
}
"#;
    let table = StringTable::new();
    let parsed = parse_string(input, &table);
    let cached = convert::arena_to_cached(&parsed.arena, &parsed.root_children, &table);

    written_bytes(".cwb", |path| {
        io::serialize_to_file(&cached, path).unwrap();
    })
}

/// Write `bytes` to a temp `.cwb` and take it through the full load path the
/// consumers use: header check, rkyv access, arena rebuild.
fn load(bytes: &[u8]) -> Result<Result<(), CacheError>, CacheError> {
    let tmp = tempfile::NamedTempFile::with_suffix(".cwb").unwrap();
    std::fs::write(tmp.path(), bytes).unwrap();
    load_path(tmp.path())
}

fn load_path(path: &Path) -> Result<Result<(), CacheError>, CacheError> {
    fingerprint_path(path).map(|inner| inner.map(|_| ()))
}

/// Load and reduce the rebuilt arena to a comparable string, so a corruption
/// that decodes into a *different* AST is distinguishable from one that
/// reproduces the original.
fn fingerprint_path(path: &Path) -> Result<Result<String, CacheError>, CacheError> {
    let table = StringTable::new();
    io::with_archived_file(path, |archived| {
        convert::archived_to_arena(archived, &table).map(|(arena, root)| {
            use std::fmt::Write;
            let mut out = String::new();
            let _ = write!(out, "{root:?}");
            for l in &arena.leaves {
                let _ = write!(
                    out,
                    "|L {:?} {:?} {:?} {:?} {:?}",
                    table.get_string(l.key.normal),
                    l.value,
                    l.op,
                    l.pos,
                    l.value_pos
                );
            }
            for lv in &arena.leaf_values {
                let _ = write!(out, "|V {:?} {:?}", lv.value, lv.pos);
            }
            for c in &arena.comments {
                let _ = write!(out, "|C {:?} {:?}", arena.comment_text(c), c.pos);
            }
            out
        })
    })
}

fn fingerprint(bytes: &[u8]) -> Result<Result<String, CacheError>, CacheError> {
    let tmp = tempfile::NamedTempFile::with_suffix(".cwb").unwrap();
    std::fs::write(tmp.path(), bytes).unwrap();
    fingerprint_path(tmp.path())
}

fn is_rejection(e: &CacheError, expected: &str) -> bool {
    matches!(e, CacheError::Deserialize { msg, .. } if *msg == expected)
}

/// Serialize a hand-built archive and take it through the load path. The header
/// and rkyv stages accept anything well-formed, so what comes back is the arena
/// rebuild's own verdict.
fn convert_cached(cached: &CachedFile) -> Result<(), CacheError> {
    convert_cached_into(cached, &StringTable::new())
}

fn convert_cached_into(cached: &CachedFile, table: &StringTable) -> Result<(), CacheError> {
    let tmp = tempfile::NamedTempFile::with_suffix(".cwb").unwrap();
    io::serialize_to_file(cached, tmp.path()).unwrap();

    io::with_archived_file(tmp.path(), |archived| {
        convert::archived_to_arena(archived, table).map(|_| ())
    })
    .expect("header and rkyv access should succeed")
}

/// A leaf keyed by string 0, which its entry's pool must hold.
fn leaf(value: CachedValue) -> CachedLeaf {
    CachedLeaf {
        key: 0,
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

/// Sanity anchor: the unmodified bytes every other test mutates do load.
#[test]
fn sample_bytes_load_clean() {
    let bytes = sample_bytes();
    assert!(bytes.starts_with(&MAGIC), "sample lost its magic");
    assert_eq!(bytes[MAGIC.len()], FORMAT_VERSION, "sample version drifted");
    load(&bytes)
        .expect("sample must load")
        .expect("sample must convert");
}

/// An empty file is what a crash mid-write leaves behind. It must not reach
/// rkyv at all.
#[test]
fn zero_byte_file_is_rejected_as_a_bad_header() {
    let err = load(&[]).expect_err("empty file must not load");
    assert!(is_bad_header(&err, BAD_HEADER), "got {err:?}");
}

/// Any prefix shorter than magic+version is the same crash-mid-write case.
#[test]
fn header_shorter_than_magic_plus_version_is_rejected() {
    let bytes = sample_bytes();
    for len in 0..MAGIC.len() + 1 {
        let err = load(&bytes[..len]).unwrap_err();
        assert!(is_bad_header(&err, BAD_HEADER), "len {len} gave {err:?}");
    }
}

/// The point of `FORMAT_VERSION`: a `.cwb` from an older layout (v1, v2) or a
/// newer one is refused rather than reinterpreted. Two format bumps have
/// happened and neither was covered.
#[test]
fn wrong_format_version_is_rejected() {
    let bytes = sample_bytes();
    for version in [0u8, 1, 2, FORMAT_VERSION + 1, 255] {
        let mut corrupt = bytes.clone();
        corrupt[MAGIC.len()] = version;
        let err = load(&corrupt).unwrap_err();
        assert!(
            is_bad_header(&err, BAD_HEADER),
            "version {version} gave {err:?}"
        );
    }
}

/// A pre-v1 file was raw zstd with no header at all, and the first four bytes
/// of a zstd frame are not `CWB\0`.
#[test]
fn missing_magic_is_rejected() {
    let bytes = sample_bytes();
    let headerless = &bytes[MAGIC.len() + 1..];
    let err = load(headerless).unwrap_err();
    assert!(is_bad_header(&err, BAD_HEADER), "got {err:?}");

    // And a single wrong magic byte is enough.
    for i in 0..MAGIC.len() {
        let mut corrupt = bytes.clone();
        corrupt[i] ^= 0xff;
        let err = load(&corrupt).unwrap_err();
        assert!(
            is_bad_header(&err, BAD_HEADER),
            "magic byte {i} gave {err:?}"
        );
    }
}

/// A valid header over a body that stops early: the write was interrupted after
/// the header landed. zstd has to reject it, not the caller.
#[test]
fn truncated_payload_is_rejected() {
    let bytes = sample_bytes();
    let body_start = MAGIC.len() + 1;
    assert!(
        bytes.len() > body_start + 8,
        "sample body too small to truncate"
    );

    for len in body_start..bytes.len() {
        let truncated = &bytes[..len];
        match load(truncated) {
            Err(_) => {}
            Ok(inner) => {
                // A short read that still decompresses must at least be caught
                // by rkyv or the arena bounds check.
                assert!(
                    inner.is_err(),
                    "truncating to {len} of {} bytes loaded as valid",
                    bytes.len()
                );
            }
        }
    }
}

/// Bit rot in the compressed body. Every single-bit flip must either fail to
/// load or rebuild the original AST byte for byte. Silently decoding into a
/// *different* AST is the bad case: rkyv's checked `access` validates structure,
/// not content, so a flipped string byte or line number would sail through and
/// the editor would work off a parse tree that never existed.
///
/// The zstd frame checksum is what closes that. With it off, 66 of 507 flips
/// here decoded into an altered arena and were served as cache hits.
#[test]
fn bit_flipped_payload_never_yields_an_altered_ast() {
    let bytes = sample_bytes();
    let body_start = MAGIC.len() + 1;
    let clean = fingerprint(&bytes).unwrap().unwrap();
    let mut same = 0usize;
    let mut altered = 0usize;

    for i in body_start..bytes.len() {
        for bit in [0u8, 3, 7] {
            let mut corrupt = bytes.clone();
            corrupt[i] ^= 1 << bit;
            // Reaching the next line at all is the test: a panic inside the
            // load path fails here instead of degrading to a cache miss.
            if let Ok(Ok(got)) = fingerprint(&corrupt) {
                if got == clean {
                    same += 1;
                } else {
                    altered += 1;
                }
            }
        }
    }

    let attempts = (bytes.len() - body_start) * 3;
    assert_eq!(
        altered, 0,
        "{altered} of {attempts} bit flips decoded into a different AST and \
         were accepted as a cache hit"
    );
    // A handful of flips land in frame bits the decoder ignores and reproduce
    // the original exactly. Harmless, but if it were most of them the checksum
    // would not be doing anything.
    assert!(
        same * 4 < attempts,
        "{same} of {attempts} bit flips round-tripped unchanged"
    );
}

/// The frame checksum is a write-side setting only. A `.cwb` written before it
/// was turned on has no checksum in its frame and must still load, which is why
/// enabling it did not need a FORMAT_VERSION bump or a cache wipe.
#[test]
fn checksumless_frame_still_loads() {
    let input = "foo = bar\n";
    let table = StringTable::new();
    let parsed = parse_string(input, &table);
    let cached = convert::arena_to_cached(&parsed.arena, &parsed.root_children, &table);
    let rkyv_bytes = rkyv::to_bytes::<rkyv::rancor::Error>(&cached).unwrap();

    // `zstd::encode_all` is what the crate used before, and it writes no
    // frame checksum.
    let mut old_style = MAGIC.to_vec();
    old_style.push(FORMAT_VERSION);
    old_style.extend_from_slice(&zstd::encode_all(&rkyv_bytes[..], 3).unwrap());

    let fp = fingerprint(&old_style)
        .expect("a checksumless frame must still pass the header + zstd path")
        .expect("and still rebuild an arena");

    let mut current = Vec::new();
    let tmp = tempfile::NamedTempFile::with_suffix(".cwb").unwrap();
    io::serialize_to_file(&cached, tmp.path()).unwrap();
    current.extend_from_slice(&std::fs::read(tmp.path()).unwrap());
    let fp_current = fingerprint(&current).unwrap().unwrap();

    assert_eq!(
        fp, fp_current,
        "old and new frames must rebuild the same AST"
    );
}

/// A body that is not zstd at all (someone dropped a text file in the cache
/// dir and it happened to get the right header).
#[test]
fn non_zstd_payload_is_a_compression_error() {
    let mut bytes = MAGIC.to_vec();
    bytes.push(FORMAT_VERSION);
    bytes.extend_from_slice(b"this is not a zstd frame, it is prose");
    let err = load(&bytes).unwrap_err();
    assert!(
        matches!(err, CacheError::Compression(_)),
        "expected a compression error, got {err:?}"
    );
}

/// A missing cache file is the ordinary cold-start miss, and has to surface as
/// IO rather than anything the caller must special-case.
#[test]
fn missing_file_is_an_io_error() {
    let dir = tempfile::tempdir().unwrap();
    let err = load_path(&dir.path().join("absent.cwb")).unwrap_err();
    assert!(matches!(err, CacheError::Io(_)), "got {err:?}");
}

/// Comment texts pool into one buffer. Out-of-order or off-pool ranges would
/// make `Arena::comment_text` lose text silently, so the load path rejects them.
fn comment_entry(pool: &str, ranges: &[(u32, u32)]) -> CachedFile {
    CachedFile {
        root_children: (0..ranges.len() as u32).map(CachedChild::Comment).collect(),
        leaves: vec![],
        leaf_values: vec![],
        comments: ranges
            .iter()
            .map(|(text_start, text_end)| CachedComment {
                text_start: *text_start,
                text_end: *text_end,
                start_line: 1,
                start_col: 0,
                end_line: 1,
                end_col: 10,
            })
            .collect(),
        conditional_params: vec![],
        comment_text_pool: pool.to_string(),
        strings: vec![],
    }
}

#[test]
fn comment_ranges_off_the_pool_are_rejected() {
    // Second comment starts inside the first one's range.
    let err = convert_cached(&comment_entry("ab", &[(0, 2), (1, 2)])).unwrap_err();
    assert!(
        is_rejection(
            &err,
            "cache comment text range is out of order or past the comment text pool"
        ),
        "got {err:?}"
    );
}

#[test]
fn comment_ranges_past_the_pool_are_rejected() {
    let err = convert_cached(&comment_entry("ab", &[(0, 3)])).unwrap_err();
    assert!(
        is_rejection(
            &err,
            "cache comment text range is out of order or past the comment text pool"
        ),
        "got {err:?}"
    );
}

#[test]
fn comment_ranges_not_covering_the_pool_are_rejected() {
    let err = convert_cached(&comment_entry("abc", &[(0, 1)])).unwrap_err();
    assert!(
        is_rejection(
            &err,
            "cache comment text pool is not fully covered by comment ranges"
        ),
        "got {err:?}"
    );
}

#[test]
fn empty_comment_ranges_are_rejected() {
    // Tiles an empty pool; without the check every comment text resolves to
    // `None` and downstream passes skip the comments silently.
    let err = convert_cached(&comment_entry("", &[(0, 0), (0, 0)])).unwrap_err();
    assert!(
        is_rejection(&err, "cache comment text range is empty"),
        "got {err:?}"
    );

    // An empty range between two real ones still tiles the pool in order.
    let err = convert_cached(&comment_entry("ab", &[(0, 1), (1, 1), (1, 2)])).unwrap_err();
    assert!(
        is_rejection(&err, "cache comment text range is empty"),
        "got {err:?}"
    );
}

#[test]
fn comment_ranges_inside_a_multibyte_character_are_rejected() {
    // "aä" is [a, ä(2 bytes)]; (0, 2) splits the umlaut.
    let err = convert_cached(&comment_entry("aäb", &[(0, 2)])).unwrap_err();
    assert!(
        is_rejection(&err, "cache comment text range is not on a UTF-8 boundary"),
        "got {err:?}"
    );
}

/// The well-formed tile the parser itself writes must still load.
#[test]
fn a_pooled_comment_cache_from_the_parser_loads() {
    let input = "# kept\nfoo = bar\n";
    let table = StringTable::new();
    let parsed = parse_string(input, &table);
    let cached = convert::arena_to_cached(&parsed.arena, &parsed.root_children, &table);
    assert!(!cached.comment_text_pool.is_empty());
    convert_cached(&cached).expect("a cache the parser itself wrote must load");
}

/// Round-trip through a well-formed but semantically impossible archive: the
/// header and rkyv both accept it, so only the arena bounds check stands
/// between a corrupt index and a panicking consumer. Complements
/// `roundtrip::out_of_bounds_child_index_is_rejected` by covering the nested
/// clause path as well as the root list.
#[test]
fn out_of_bounds_index_inside_a_clause_is_rejected() {
    let cached = CachedFile {
        root_children: vec![CachedChild::Leaf(0)],
        leaves: vec![CachedLeaf {
            key: 0,
            // The clause points at leaf 7, and there is only leaf 0.
            value: CachedValue::Clause(vec![CachedChild::Leaf(7)]),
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
        }],
        leaf_values: vec![],
        comments: vec![],
        conditional_params: vec![],
        comment_text_pool: String::new(),
        strings: vec!["outer".to_string()],
    };

    let tmp = tempfile::NamedTempFile::with_suffix(".cwb").unwrap();
    io::serialize_to_file(&cached, tmp.path()).unwrap();

    let table = StringTable::new();
    let initial_len = table.len();
    let inner = io::with_archived_file(tmp.path(), |archived| {
        convert::archived_to_arena(archived, &table)
    })
    .expect("header and rkyv access should succeed");
    assert!(
        inner.is_err(),
        "out-of-bounds index inside a clause must be rejected at load"
    );
    assert_eq!(
        table.len(),
        initial_len,
        "rejected cache must not intern its archived strings"
    );
}

/// A clause that holds the very leaf it belongs to. Every index is in bounds, so
/// only the parse-order check stands between it and the recursive walks in
/// `cwtools_index::collect` / `cwtools_lsp::documentlink`, which would follow it
/// until the stack ran out and aborted the process.
#[test]
fn a_clause_holding_its_own_leaf_is_rejected() {
    let cached = CachedFile {
        root_children: vec![CachedChild::Leaf(0)],
        leaves: vec![leaf(CachedValue::Clause(vec![CachedChild::Leaf(0)]))],
        leaf_values: vec![],
        comments: vec![],
        conditional_params: vec![],
        comment_text_pool: String::new(),
        strings: vec!["a".to_string()],
    };

    let err = convert_cached(&cached).unwrap_err();
    assert!(
        is_rejection(&err, "cache child index out of parse order"),
        "got {err:?}"
    );
}

/// The parser pushes a leaf only once its clause's children are in the arena, so
/// a clause child pointing *up* the leaf vector cannot have come from it.
#[test]
fn a_forward_reference_inside_a_clause_is_rejected() {
    let cached = CachedFile {
        root_children: vec![CachedChild::Leaf(0)],
        leaves: vec![
            leaf(CachedValue::Clause(vec![CachedChild::Leaf(1)])),
            leaf(CachedValue::Int(1)),
        ],
        leaf_values: vec![],
        comments: vec![],
        conditional_params: vec![],
        comment_text_pool: String::new(),
        strings: vec!["a".to_string()],
    };

    let err = convert_cached(&cached).unwrap_err();
    assert!(
        is_rejection(&err, "cache child index out of parse order"),
        "got {err:?}"
    );
}

/// Leaves and leaf-values are numbered independently, so a cycle that hops
/// between the two vectors breaks no index ordering. The depth ceiling is what
/// catches this one.
#[test]
fn a_cycle_across_the_two_vectors_is_rejected() {
    let cached = CachedFile {
        root_children: vec![CachedChild::Leaf(0)],
        leaves: vec![leaf(CachedValue::Clause(vec![CachedChild::LeafValue(0)]))],
        leaf_values: vec![CachedLeafValue {
            value: CachedValue::Clause(vec![CachedChild::Leaf(0)]),
            start_line: 1,
            start_col: 0,
            end_line: 1,
            end_col: 5,
            color_prefix: None,
        }],
        comments: vec![],
        conditional_params: vec![],
        comment_text_pool: String::new(),
        strings: vec!["a".to_string()],
    };

    let err = convert_cached(&cached).unwrap_err();
    assert!(
        is_rejection(&err, "cache clause nesting too deep"),
        "got {err:?}"
    );
}

/// One pool entry (`a`) and a string index in every position that can hold one:
/// a leaf key and value, a bare value, and a conditional param name.
fn string_sites(key: u32, value: CachedValue, bare: CachedValue, name: u32) -> CachedFile {
    CachedFile {
        root_children: vec![
            CachedChild::Leaf(0),
            CachedChild::LeafValue(0),
            CachedChild::ConditionalParam(0),
        ],
        leaves: vec![CachedLeaf { key, ..leaf(value) }],
        leaf_values: vec![CachedLeafValue {
            value: bare,
            start_line: 1,
            start_col: 0,
            end_line: 1,
            end_col: 5,
            color_prefix: None,
        }],
        comments: vec![],
        conditional_params: vec![CachedConditionalParam {
            name: Some(name),
            negated: false,
            start_line: 1,
            start_col: 0,
            end_line: 1,
            end_col: 5,
        }],
        comment_text_pool: String::new(),
        strings: vec!["a".to_string()],
    }
}

/// The archive carries raw `u32` indexes, which rkyv accepts whatever they say,
/// so only the load path's own bounds check stands between a bad one and a panic
/// in the arena rebuild.
#[test]
fn a_string_index_past_the_pool_is_rejected_in_every_position() {
    let (plain, quoted) = (CachedValue::String, CachedValue::QString);

    convert_cached(&string_sites(0, plain(0), quoted(0), 0)).expect("in-range indexes load");

    for bad in [1, 2, u32::MAX] {
        let cases = [
            ("leaf key", string_sites(bad, plain(0), plain(0), 0)),
            ("leaf string", string_sites(0, plain(bad), plain(0), 0)),
            ("leaf qstring", string_sites(0, quoted(bad), plain(0), 0)),
            ("bare string", string_sites(0, plain(0), plain(bad), 0)),
            ("bare qstring", string_sites(0, plain(0), quoted(bad), 0)),
            ("param name", string_sites(0, plain(0), plain(0), bad)),
        ];
        for (position, cached) in cases {
            let err = convert_cached(&cached).unwrap_err();
            assert!(
                is_rejection(&err, "cache string index out of bounds"),
                "{position} index {bad} gave {err:?}"
            );
        }
    }
}

/// Like the child-index check, the string check runs before anything is
/// interned, so a rejected entry cannot grow the shared table. A pool entry no
/// site names is harmless and still loads.
#[test]
fn a_rejected_string_index_interns_nothing() {
    let pool = vec!["a".to_string(), "unused".to_string(), "b".to_string()];
    let table = StringTable::new();
    let initial_len = table.len();

    let bad = CachedFile {
        strings: pool.clone(),
        ..string_sites(3, CachedValue::String(0), CachedValue::String(0), 0)
    };
    assert!(convert_cached_into(&bad, &table).is_err());
    assert_eq!(
        table.len(),
        initial_len,
        "a rejected cache interned strings"
    );

    let unused = CachedFile {
        strings: pool,
        ..string_sites(0, CachedValue::String(0), CachedValue::String(2), 0)
    };
    convert_cached_into(&unused, &table).expect("an unreferenced pool entry is harmless");
    assert!(table.len() > initial_len);
}

/// A chain of `depth` nested clauses, the shape `a = { a = { ... } }` parses to:
/// `leaves[0]` holds a plain value and every leaf above it holds the one below.
fn clause_chain(depth: u32) -> CachedFile {
    let mut leaves = vec![leaf(CachedValue::Int(1))];
    for below in 0..depth {
        leaves.push(leaf(CachedValue::Clause(vec![CachedChild::Leaf(below)])));
    }
    CachedFile {
        root_children: vec![CachedChild::Leaf(depth)],
        leaves,
        leaf_values: vec![],
        comments: vec![],
        conditional_params: vec![],
        comment_text_pool: String::new(),
        strings: vec!["a".to_string()],
    }
}

/// The ceiling is one deeper than the parser descends, because a clause it
/// refuses to descend into is still written out as an empty one. Every index in
/// a chain runs backwards, so ordering has nothing to object to: without a depth
/// limit the walkers would recurse the whole way down.
#[test]
fn nesting_past_the_parser_ceiling_is_rejected() {
    let ceiling = MAX_CLAUSE_DEPTH + 1;
    convert_cached(&clause_chain(ceiling)).expect("the parser's own ceiling must load");

    for depth in [ceiling + 1, 100_000] {
        let err = convert_cached(&clause_chain(depth)).unwrap_err();
        assert!(
            is_rejection(&err, "cache clause nesting too deep"),
            "depth {depth} gave {err:?}"
        );
    }
}

/// And the other side of that ceiling: whatever the parser writes for a file
/// nested past its own limit has to load, or a legitimate cache entry starts
/// coming back as a miss.
///
/// Both shapes, because they exercise different halves of the check. Keyed
/// clauses land in the leaf vector, where the parse-order rule means the depth
/// walk settles them bottom-up one frame at a time; bare clauses land in the
/// leaf-value vector, which the walk only reaches from the leaf that opens the
/// chain, so it descends the whole way down and its stack comes to rest one
/// frame under the cycle guard.
#[test]
fn the_deepest_file_the_parser_writes_still_loads() {
    let depth = MAX_CLAUSE_DEPTH as usize + 50;
    for (prefix, open, shape) in [("", "a = { ", "keyed"), ("a = ", "{ ", "bare")] {
        let mut src = String::from(prefix);
        for _ in 0..depth {
            src.push_str(open);
        }
        src.push_str("x = 1");
        for _ in 0..depth {
            src.push_str(" }");
        }

        let table = StringTable::new();
        let parsed = parse_string(&src, &table);
        assert!(
            !parsed.errors.is_empty(),
            "{shape}: the parser's depth clamp must have fired"
        );

        let cached = convert::arena_to_cached(&parsed.arena, &parsed.root_children, &table);
        convert_cached(&cached).unwrap_or_else(|e| {
            panic!("{shape}: a cache the parser itself wrote must load: {e:?}")
        });
    }
}
