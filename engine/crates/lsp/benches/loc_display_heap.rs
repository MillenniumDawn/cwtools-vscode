//! Count live heap separately so allocator instrumentation cannot affect pass timings.

#[path = "support/args.rs"]
mod args;
#[path = "support/loc_inputs.rs"]
mod loc_inputs;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use cwtools_localization::Lang;
use cwtools_lsp::bench_support::LocDisplay;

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

// SAFETY: all operations forward the caller's pointer and layout unchanged to System.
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
        let ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !ptr.is_null() {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
            if new_size >= layout.size() {
                grow(new_size - layout.size());
            } else {
                shrink(layout.size() - new_size);
            }
        }
        ptr
    }
}

fn report(name: &str, variant: &str, pass: impl FnOnce() -> LocDisplay) {
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let allocations = ALLOCATIONS.load(Ordering::Relaxed);
    let display = std::hint::black_box(pass());
    let allocations = ALLOCATIONS.load(Ordering::Relaxed) - allocations;
    let peak = PEAK.load(Ordering::Relaxed) - before;
    let retained = LIVE.load(Ordering::Relaxed) - before;
    drop(display);
    println!(
        "{name} {variant}: {allocations} allocations, peak {peak} bytes, retained {retained} bytes"
    );
}

fn main() {
    args::dispatch("loc_display_heap", std::env::args().skip(1), || {
        loc_inputs::each(|name, service, index| {
            report(name, "before", || {
                LocDisplay::before(service, index, Lang::English, false)
            });
            report(name, "after", || {
                LocDisplay::collect(service, index, Lang::English, false)
            });
        });
    });
}
