//! Compare display passes with the normal allocator. `loc_display_heap` counts allocations.

#[path = "support/args.rs"]
mod args;
#[path = "support/loc_inputs.rs"]
mod loc_inputs;

use std::hint::black_box;
use std::time::{Duration, Instant};

use cwtools_localization::Lang;
use cwtools_lsp::bench_support::LocDisplay;

fn time(pass: impl FnOnce() -> LocDisplay) -> Duration {
    let start = Instant::now();
    let display = black_box(pass());
    let elapsed = start.elapsed();
    drop(display);
    elapsed
}

fn main() {
    args::dispatch("loc_display", std::env::args().skip(1), || {
        loc_inputs::each(|name, service, index| {
            let before = || LocDisplay::before(service, index, Lang::English, false);
            let after = || LocDisplay::collect(service, index, Lang::English, false);
            after().assert_matches(&before());
            for pair in 0..6 {
                let (old, new) = if pair % 2 == 0 {
                    (time(before), time(after))
                } else {
                    let new = time(after);
                    (time(before), new)
                };
                println!(
                    "{name} pair {}: before {} ms, after {} ms",
                    pair + 1,
                    old.as_millis(),
                    new.as_millis()
                );
            }
        });
    });
}
