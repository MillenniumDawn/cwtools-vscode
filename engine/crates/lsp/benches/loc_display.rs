//! The localisation display pass over Millennium Dawn, English-only and all languages.
//!
//! Times one `collect_loc_display` pass as the workspace scan runs it, with English as
//! the primary language and the default hover setting. Before timing, it prints each
//! input's allocation count, peak live heap and retained heap for one pass, from a
//! counting global allocator, and how many entry keys are not already lowercase. It
//! checks every entry's `LocIndex::key_reusing` result against a lookup by a fresh
//! `to_lowercase` copy, and the `key_lookup_*` cases time the two lookups alone.
//!
//!   cargo bench -p cwtools_lsp --bench loc_display
//!
//! Finds the corpus and rules like `workspace_load` (`CWTOOLS_CORPUS`, `CWTOOLS_RULES`
//! or sibling checkouts) and measures nothing without them.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use criterion::{Criterion, criterion_group, criterion_main};
use cwtools_driver::{
    DiscoveryPolicy, RulesInput, WorkspaceDiscoveryRequest, discover_workspace, load_rules,
    workspace_discovery_config,
};
use cwtools_file_manager::{FileKind, ScanBudget};
use cwtools_localization::{Lang, LocIndex, LocService};
use cwtools_lsp::bench_support::LocDisplay;
use cwtools_string_table::string_table::StringTable;
use cwtools_test_support::{checkout, rules_dir};

struct Counting;

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);
static LIVE: AtomicI64 = AtomicI64::new(0);
static PEAK: AtomicI64 = AtomicI64::new(0);

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn grow(bytes: usize) {
    let bytes = bytes as i64;
    let live = LIVE.fetch_add(bytes, Ordering::Relaxed) + bytes;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

fn shrink(bytes: usize) {
    LIVE.fetch_sub(bytes as i64, Ordering::Relaxed);
}

// SAFETY: every operation is forwarded unchanged to `System`; the counters only
// observe sizes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded with the caller's layout.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
            grow(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded unchanged.
        unsafe { System.dealloc(ptr, layout) };
        shrink(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded unchanged.
        let new = unsafe { System.realloc(ptr, layout, new_size) };
        if !new.is_null() {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
            if new_size >= layout.size() {
                grow(new_size - layout.size());
            } else {
                shrink(layout.size() - new_size);
            }
        }
        new
    }
}

/// Allocations, peak live bytes and retained bytes of one display pass.
fn heap_of_one_pass(service: &LocService, index: &LocIndex) -> (u64, i64, i64, (usize, usize)) {
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let allocations = ALLOCATIONS.load(Ordering::Relaxed);
    let display = LocDisplay::collect(service, index, Lang::English, false);
    let allocations = ALLOCATIONS.load(Ordering::Relaxed) - allocations;
    let peak = PEAK.load(Ordering::Relaxed) - before;
    let retained = LIVE.load(Ordering::Relaxed) - before;
    let counts = display.counts();
    drop(display);
    (allocations, peak, retained, counts)
}

fn mib(bytes: i64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn bench_loc_display(c: &mut Criterion) {
    let (Some(corpus), Some(rules)) = (checkout("CWTOOLS_CORPUS", "Millennium-Dawn"), rules_dir())
    else {
        eprintln!(
            "loc_display: set CWTOOLS_CORPUS and CWTOOLS_RULES, or provide sibling checkouts"
        );
        return;
    };
    let table = StringTable::new();
    let (ruleset, errors) = load_rules(&RulesInput::Dir(rules), &table).expect("load rules");
    assert!(errors.is_empty(), "loc_display: rules problems: {errors:?}");
    let discovery = discover_workspace(WorkspaceDiscoveryRequest {
        roots: vec![corpus.clone()],
        kinds: vec![FileKind::Localisation],
        config: workspace_discovery_config(&corpus, Some(&ruleset)),
        policy: DiscoveryPolicy::Workspace,
    })
    .expect("discover corpus");
    let paths: Vec<_> = discovery.files.into_iter().map(|file| file.path).collect();
    assert!(!paths.is_empty(), "corpus has no localisation files");

    let english = [Lang::English];
    let inputs = [
        ("english_only", Some(&english[..])),
        ("all_languages", None),
    ]
    .map(|(name, langs)| {
        let service = LocService::from_paths(paths.clone(), ScanBudget::default(), langs);
        assert!(
            service.errors().is_empty(),
            "localisation read/parse failed"
        );
        let index = LocIndex::build_scoped(&service, langs);
        (name, service, index)
    });

    for (name, service, index) in &inputs {
        let entries: Vec<_> = service
            .files()
            .iter()
            .flat_map(|file| &file.entries)
            .collect();
        // The display maps are keyed by this lookup, so matching it entry by entry
        // against a fresh `to_lowercase` copy keeps the display results unchanged.
        let mut lower = String::new();
        for entry in &entries {
            let reused = index.key_reusing(&entry.key, &mut lower);
            let copied = index.union().get(entry.key.to_lowercase().as_str());
            assert!(
                match (&reused, copied) {
                    (Some(reused), Some(copied)) => std::sync::Arc::ptr_eq(reused, copied),
                    (None, None) => true,
                    _ => false,
                },
                "loc_display {name}: key lookup differs for {:?}",
                entry.key
            );
        }
        let not_lowercase = entries
            .iter()
            .filter(|entry| {
                !entry
                    .key
                    .bytes()
                    .all(|byte| byte.is_ascii() && !byte.is_ascii_uppercase())
            })
            .count();
        let (allocations, peak, retained, (translations, site_keys)) =
            heap_of_one_pass(service, index);
        eprintln!(
            "loc_display {name}: {} files, {} entries, {} index keys, {not_lowercase} \
             entries not already lowercase; one pass: {allocations} allocations, \
             peak {:.1} MiB, retained {:.1} MiB, {translations} translations, \
             {site_keys} site keys",
            service.files().len(),
            entries.len(),
            index.union().len(),
            mib(peak),
            mib(retained),
        );
    }

    let mut group = c.benchmark_group("loc_display");
    group.sample_size(10);
    for (name, service, index) in &inputs {
        group.bench_function(*name, |b| {
            b.iter_with_large_drop(|| LocDisplay::collect(service, index, Lang::English, false))
        });
    }
    let (_, service, index) = &inputs[1];
    group.bench_function("key_lookup_lowercase_copy", |b| {
        b.iter(|| {
            for file in service.files() {
                for entry in &file.entries {
                    black_box(index.union().get(entry.key.to_lowercase().as_str()));
                }
            }
        })
    });
    group.bench_function("key_lookup_reused_buffer", |b| {
        let mut lower = String::new();
        b.iter(|| {
            for file in service.files() {
                for entry in &file.entries {
                    black_box(index.key_reusing(&entry.key, &mut lower));
                }
            }
        })
    });
    group.finish();
}

criterion_group!(benches, bench_loc_display);
criterion_main!(benches);
