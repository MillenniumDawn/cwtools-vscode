use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tracing::Subscriber;
use tracing::span::{Attributes, Id};
use tracing_subscriber::fmt::FormattedFields;
use tracing_subscriber::fmt::format::DefaultFields;
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

/// How many of the slowest span closes the summary keeps.
pub(crate) const SLOWEST_KEPT: usize = 10;

/// The most bytes of a span's fields kept in one slowest close.
pub(crate) const FIELDS_CAP: usize = 160;

/// Feeds each span close into a [`Summary`]. Stack it above the `fmt` layer, so
/// the span's formatted fields exist by the time it closes.
pub(crate) struct SummaryLayer {
    summary: Arc<Mutex<Summary>>,
}

impl SummaryLayer {
    pub(crate) fn new(summary: Arc<Mutex<Summary>>) -> Self {
        Self { summary }
    }
}

/// When a span was created, to time it at close.
struct Opened(Instant);

impl<S> Layer<S> for SummaryLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, _attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        if let Some(span) = ctx.span(id) {
            span.extensions_mut().insert(Opened(Instant::now()));
        }
    }

    fn on_close(&self, id: Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(&id) else {
            return;
        };
        let extensions = span.extensions();
        let Some(Opened(opened)) = extensions.get::<Opened>() else {
            return;
        };
        let elapsed = opened.elapsed();
        let metadata = span.metadata();
        let op = Op {
            target: metadata.target(),
            name: metadata.name(),
        };
        let fields = extensions
            .get::<FormattedFields<DefaultFields>>()
            .map(|fields| fields.as_str());
        if let Ok(mut summary) = self.summary.lock() {
            summary.record(op, elapsed, fields);
        }
    }
}

/// What the profiling export keeps after the raw log rolls over: totals per
/// operation, and the slowest single closes.
///
/// Operations are keyed by span target and name, both fixed at compile time, so
/// the key count never grows with the workload. Span fields (file URIs and the
/// like) only appear in the bounded slowest list.
pub(crate) struct Summary {
    pub(crate) ops: HashMap<Op, Stat>,
    /// Longest first, at most [`SLOWEST_KEPT`] long.
    pub(crate) slowest: Vec<Example>,
    started: Instant,
}

/// One kind of span: where it was declared and what it is called.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct Op {
    pub(crate) target: &'static str,
    pub(crate) name: &'static str,
}

impl fmt::Display for Op {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { target, name } = self;
        write!(f, "{target}::{name}")
    }
}

/// Close count and open-time totals for one [`Op`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Stat {
    pub(crate) count: u64,
    pub(crate) total: Duration,
    pub(crate) max: Duration,
}

/// One slow span close.
#[derive(Clone, Debug)]
pub(crate) struct Example {
    pub(crate) op: Op,
    pub(crate) elapsed: Duration,
    /// How long after the summary started the span closed.
    pub(crate) at: Duration,
    /// The span's fields, cut to [`FIELDS_CAP`] bytes.
    pub(crate) fields: String,
}

impl Summary {
    pub(crate) fn new() -> Self {
        Self {
            ops: HashMap::new(),
            slowest: Vec::with_capacity(SLOWEST_KEPT + 1),
            started: Instant::now(),
        }
    }

    /// Count one close of `op` that was open for `elapsed`. `fields` is the span's
    /// formatted fields, copied only if this close is among the slowest.
    pub(crate) fn record(&mut self, op: Op, elapsed: Duration, fields: Option<&str>) {
        let stat = self.ops.entry(op).or_default();
        stat.count += 1;
        stat.total = stat.total.saturating_add(elapsed);
        stat.max = stat.max.max(elapsed);

        let full = self.slowest.len() >= SLOWEST_KEPT;
        if full
            && self
                .slowest
                .last()
                .is_some_and(|last| elapsed <= last.elapsed)
        {
            return;
        }
        let at = self.started.elapsed();
        let position = self
            .slowest
            .partition_point(|example| example.elapsed >= elapsed);
        let example = Example {
            op,
            elapsed,
            at,
            fields: cap_fields(fields.unwrap_or_default()),
        };
        self.slowest.insert(position, example);
        self.slowest.truncate(SLOWEST_KEPT);
    }
}

/// Renders nothing until a span has closed, so an unused export stays empty.
impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            ops,
            slowest,
            started: _,
        } = self;
        if ops.is_empty() {
            return Ok(());
        }
        let mut rows: Vec<(String, &Stat)> = ops
            .iter()
            .map(|(op, stat)| (op.to_string(), stat))
            .collect();
        rows.sort_by(|(a_label, a), (b_label, b)| {
            b.total.cmp(&a.total).then_with(|| a_label.cmp(b_label))
        });
        let closes: u64 = ops.values().map(|stat| stat.count).sum();
        let width = rows
            .iter()
            .map(|(label, _)| label.len())
            .max()
            .unwrap_or(0)
            .max("operation".len());

        writeln!(
            f,
            "== span summary: {closes} closes of {} operations, kept after the raw log rolls over ==",
            rows.len()
        )?;
        writeln!(
            f,
            "times are open time, from span creation to close (busy plus idle)"
        )?;
        writeln!(
            f,
            "{:<width$}  {:>9}  {:>12}  {:>10}",
            "operation", "count", "total ms", "max ms"
        )?;
        for (label, Stat { count, total, max }) in &rows {
            let (total, max) = (millis(*total), millis(*max));
            writeln!(f, "{label:<width$}  {count:>9}  {total:>12.1}  {max:>10.1}")?;
        }
        writeln!(
            f,
            "slowest {} closes: open ms, seconds since start, operation{{fields}}",
            slowest.len()
        )?;
        for Example {
            op,
            elapsed,
            at,
            fields,
        } in slowest
        {
            let (elapsed, at) = (millis(*elapsed), at.as_secs_f64());
            write!(f, "{elapsed:>10.1}  {at:>8.1}  {op}")?;
            if !fields.is_empty() {
                write!(f, "{{{fields}}}")?;
            }
            writeln!(f)?;
        }
        writeln!(f)
    }
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// `fields` cut to at most [`FIELDS_CAP`] bytes on a character boundary, with
/// `...` after a cut.
fn cap_fields(fields: &str) -> String {
    if fields.len() <= FIELDS_CAP {
        return fields.to_owned();
    }
    let end = fields
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|&index| index <= FIELDS_CAP)
        .last()
        .unwrap_or(0);
    format!("{}...", &fields[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Op = Op {
        target: "t",
        name: "a",
    };
    const B: Op = Op {
        target: "t",
        name: "b",
    };

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn empty_summary_renders_nothing() {
        assert_eq!(Summary::new().to_string(), "");
    }

    #[test]
    fn closes_aggregate_per_operation_and_sort_by_total() {
        let mut summary = Summary::new();
        for n in [10, 20, 30] {
            summary.record(A, ms(n), None);
        }
        summary.record(B, ms(100), None);

        let stat = summary.ops[&A];
        assert_eq!((stat.count, stat.total, stat.max), (3, ms(60), ms(30)));
        let stat = summary.ops[&B];
        assert_eq!((stat.count, stat.total, stat.max), (1, ms(100), ms(100)));

        let text = summary.to_string();
        assert!(text.contains("4 closes of 2 operations"), "{text}");
        let rows: Vec<Vec<&str>> = text
            .lines()
            .filter(|line| line.starts_with("t::"))
            .map(|line| line.split_whitespace().collect())
            .collect();
        assert_eq!(
            rows,
            [
                ["t::b", "1", "100.0", "100.0"],
                ["t::a", "3", "60.0", "30.0"]
            ]
        );
    }

    #[test]
    fn slowest_stays_bounded_and_sorted() {
        let mut summary = Summary::new();
        // Shuffled so inserts land at the front, middle and back.
        for n in (0..100u64).map(|n| (n * 37) % 100) {
            summary.record(A, ms(n), Some(&format!("n={n}")));
        }
        let kept: Vec<Duration> = summary.slowest.iter().map(|e| e.elapsed).collect();
        let expected: Vec<Duration> = (90..100).rev().map(ms).collect();
        assert_eq!(kept, expected);
        assert_eq!(summary.slowest[0].fields, "n=99");
        assert_eq!(summary.ops[&A].count, 100);
    }

    #[test]
    fn keys_do_not_grow_with_fields() {
        let mut summary = Summary::new();
        for n in 0..10_000u64 {
            summary.record(A, ms(n % 7), Some(&format!("uri=file:///mod/{n}.txt")));
        }
        assert_eq!(summary.ops.len(), 1);
        assert_eq!(summary.ops[&A].count, 10_000);
        assert_eq!(summary.slowest.len(), SLOWEST_KEPT);
    }

    #[test]
    fn fields_are_capped_on_a_char_boundary() {
        assert_eq!(cap_fields("short"), "short");
        let exact = "x".repeat(FIELDS_CAP);
        assert_eq!(cap_fields(&exact), exact);

        let long = "x".repeat(FIELDS_CAP + 1);
        assert_eq!(cap_fields(&long), format!("{}...", "x".repeat(FIELDS_CAP)));

        // Three bytes per char after two ASCII bytes, so byte FIELDS_CAP falls
        // inside a char and the cut has to back up to its start.
        let wide = format!("xx{}", "\u{20ac}".repeat(FIELDS_CAP));
        assert!(!wide.is_char_boundary(FIELDS_CAP));
        let capped = cap_fields(&wide);
        assert_eq!(capped.len(), FIELDS_CAP - 2 + "...".len());
        assert!(capped.starts_with("xx") && capped.ends_with("\u{20ac}..."));
    }
}
