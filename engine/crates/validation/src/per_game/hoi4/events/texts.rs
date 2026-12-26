//! HOI4 events that show the wrong text, which copying an event or an option easily leaves
//! behind (CW123).

use cwtools_parser::ast::{Child, SourceRange, Value};
use cwtools_parser::fix::SuggestedFix;
use cwtools_parser::unquote;

use super::event_id;
use crate::ctx::ValidationCtx;
use crate::per_game::common::{as_block, assigned_leaf, child_key_eq};
use crate::{ValidationError, error_codes};

/// Where an event shows a text.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    Title,
    Description,
    Option,
}

struct Text {
    /// The name of the text, with its quotes.
    written: String,
    range: SourceRange,
    place: Place,
}

impl Text {
    fn name(&self) -> &str {
        unquote(&self.written)
    }
}

/// A text in the wrong place.
struct Mistake<'a> {
    problem: &'static str,
    /// The text that belongs there.
    meant: String,
    /// The text above with the same name.
    same: Option<&'a Text>,
}

/// Reports a text of another event, and one that the event shows twice, when the event has a
/// text for that place which nothing uses.
pub(super) fn check(ctx: &ValidationCtx, errors: &mut Vec<ValidationError>) {
    for root in &ctx.ast.root_children {
        let Some(event) = as_block(root, ctx.ast) else {
            continue;
        };
        let Some((id, _)) = event_id(ctx, event.children) else {
            continue;
        };
        let texts = texts(ctx, event.children);
        for (i, text) in texts.iter().enumerate() {
            let Some(mistake) = mistake(ctx, &id, &texts[..i], text) else {
                continue;
            };
            let meant = &mistake.meant;
            let start = text.range.start;
            let title = cwtools_i18n::format(cwtools_i18n::Key::ActionDidYouMean, &[meant]);
            let replacement = text.written.replace(text.name(), meant);
            let mut error = ValidationError::from_code(
                &error_codes::CW123_WRONG_EVENT_TEXT,
                ctx.file_path,
                start.line,
                start.col,
                &[mistake.problem, meant],
            )
            .with_end(text.range.end)
            .with_fix(SuggestedFix::replace(title, text.range, replacement));
            if let Some(same) = mistake.same {
                error = error.with_related("the same text", same.range);
            }
            errors.push(error);
        }
    }
}

fn texts(ctx: &ValidationCtx, event: &[Child]) -> Vec<Text> {
    let mut texts = Vec::new();
    let is = |child: &Child, key: &str| child_key_eq(child, ctx.ast, ctx.table, key);
    for child in event {
        if is(child, "title") {
            add_text(ctx, child, Place::Title, &mut texts);
        } else if is(child, "desc") {
            add_text(ctx, child, Place::Description, &mut texts);
        } else if is(child, "option")
            && let Some(option) = as_block(child, ctx.ast)
        {
            for child in option.children.iter().filter(|child| is(child, "name")) {
                add_text(ctx, child, Place::Option, &mut texts);
            }
        }
    }
    texts
}

/// Reads `title = my_text`, or each `text` of `title = { text = my_text trigger = { ... } }`.
fn add_text(ctx: &ValidationCtx, child: &Child, place: Place, texts: &mut Vec<Text>) {
    let Some(leaf) = assigned_leaf(child, ctx.ast) else {
        return;
    };
    match &leaf.value {
        Value::String(name) | Value::QString(name) => {
            if let Some(name) = ctx.table.get_string(name.normal) {
                texts.push(Text {
                    written: name.to_string(),
                    range: leaf.value_pos,
                    place,
                });
            }
        }
        Value::Clause(cases) => {
            for case in cases {
                if child_key_eq(case, ctx.ast, ctx.table, "text") {
                    add_text(ctx, case, place, texts);
                }
            }
        }
        _ => {}
    }
}

fn mistake<'a>(
    ctx: &ValidationCtx,
    id: &str,
    above: &'a [Text],
    text: &Text,
) -> Option<Mistake<'a>> {
    let is_unused = |name: &String| is_unused_text(ctx, name);
    let name = text.name();
    if !is_of(name, id) {
        let other = event_of(name, id)?;
        // A mod that overrides `germany.1` may call its text `my_germany.1.t`.
        let is_event = ctx.type_index?.contains("event", other);
        let meant = is_event.then(|| name_for(name, other, id));
        return Some(Mistake {
            problem: "This is a text of another event",
            meant: meant.filter(is_unused)?,
            same: None,
        });
    }
    let mut same = above
        .iter()
        .filter(|other| other.name().eq_ignore_ascii_case(name));
    let first = same.next()?;
    let meant = if first.place == text.place {
        later_name(text, 1 + same.count()).filter(is_unused)
    } else if text.place == Place::Description {
        let (event, title) = name.split_at(id.len());
        // Written together: `.t` and `.d`, `.name` and `.desc`.
        let ends = if title == ".t" {
            [".d", ".desc"]
        } else {
            [".desc", ".d"]
        };
        ends.map(|end| format!("{event}{end}"))
            .into_iter()
            .find(is_unused)
    } else {
        None
    };
    Some(Mistake {
        problem: "This event has the same text above",
        meant: meant?,
        same: Some(first),
    })
}

/// Whether `text` is named after the event `id`, as `my_event.12.a` is after `my_event.12`.
fn is_of(text: &str, id: &str) -> bool {
    text.get(..id.len())
        .is_some_and(|event| event.eq_ignore_ascii_case(id))
        && text[id.len()..].starts_with('.')
}

/// The ID that `text` starts with when it has as many dots as `id`: `my_event.12` for
/// `my_event.12.a`. `None` when it is too short for the text of an event.
fn event_of<'t>(text: &'t str, id: &str) -> Option<&'t str> {
    let dots = id.matches('.').count();
    let (end, _) = text.match_indices('.').nth(dots)?;
    Some(&text[..end])
}

/// `text` of the event `other`, renamed after the event `id`: `my_event.13.a` for
/// `my_event.12.a`.
fn name_for(text: &str, other: &str, id: &str) -> String {
    let rest = &text[other.len()..];
    let namespace = id.rfind('.').unwrap_or(0);
    // The namespace of the texts may be written in another case than in the ID.
    let id = match other.rfind('.') {
        Some(dot) if other[..dot].eq_ignore_ascii_case(&id[..namespace]) => {
            format!("{}{}", &other[..dot], &id[namespace..])
        }
        _ => id.to_string(),
    };
    id + rest
}

/// `my_event.12.c` for the option text `my_event.12.a` and two steps. The texts of several
/// titles or descriptions only differ in a number, as `my_event.12.d1` does.
fn later_name(text: &Text, steps: usize) -> Option<String> {
    let name = text.name();
    let last = *name.as_bytes().last()?;
    let later = last.checked_add(u8::try_from(steps).ok()?)?;
    let is_series =
        last.is_ascii_digit() || last.is_ascii_alphabetic() && text.place == Place::Option;
    is_series.then(|| format!("{}{}", &name[..name.len() - 1], char::from(later)))
}

/// Whether the text `name` exists and no line of the file has it.
fn is_unused_text(ctx: &ValidationCtx, name: &str) -> bool {
    let name = name.to_lowercase();
    let exists = ctx.loc_index.is_some_and(|loc| loc.exists_any(&name));
    exists
        && ctx.table.with_read(|strings| {
            let is_name = |value: &str| unquote(value) == name;
            !ctx.ast.arena.leaves.iter().any(|leaf| match &leaf.value {
                Value::String(value) | Value::QString(value) => {
                    strings.get(value.lower).is_some_and(is_name)
                }
                _ => false,
            })
        })
}
