//! The `[NAME]`s in the text of a `meta_effect` or `meta_trigger`. HOI4 replaces each with the
//! value of the field called `NAME` next to the text, then runs the result.

use cwtools_info::leaf_value_string;
use cwtools_parser::ast::{Child, Leaf, ParsedFile, SourcePos, SourceRange, Value};
use cwtools_string_table::string_table::StringTable;
use tower_lsp::lsp_types::{CompletionItem, CompletionItemKind, Position, Range, TextEdit};

use crate::Backend;
use crate::lines::DocLines;

/// The fields that the block reads itself, so they fill nothing in.
const SETTINGS: [&str; 2] = ["text", "debug"];

/// A name under the cursor, with all its places in the block.
pub(crate) struct MetaName {
    pub(crate) name: String,
    pub(crate) here: Range,
    /// Where the text has it, without the brackets.
    pub(crate) uses: Vec<Range>,
    /// The field, and what it puts there. More than one only by mistake.
    pub(crate) fields: Vec<(Range, String)>,
    /// The other names in the block.
    taken: Vec<String>,
}

impl MetaName {
    /// The field first, then each use.
    pub(crate) fn places(&self) -> impl Iterator<Item = Range> {
        let fields = self.fields.iter().map(|(range, _)| *range);
        fields.chain(self.uses.iter().copied())
    }

    /// The edits that turn it into `new_name`, or why it can't have that name.
    pub(crate) fn renamed(&self, new_name: &str) -> Result<Vec<TextEdit>, String> {
        if new_name.is_empty() || !new_name.chars().all(is_name_char) {
            return Err("the name can only have letters, digits and underscores".to_string());
        }
        let same = |name: &String| name.eq_ignore_ascii_case(new_name);
        if self.taken.iter().any(same) {
            return Err(format!("this block already has a '{new_name}'"));
        }
        let edit = |range| TextEdit::new(range, new_name.to_string());
        Ok(self.places().map(edit).collect())
    }
}

impl Backend {
    /// The name under the cursor, as a `[NAME]` in the text or as the field that fills it in.
    pub(crate) fn meta_name_at(&self, uri: &str, pos: Position) -> Option<MetaName> {
        let (ast, line, col) = self.ast_at_cursor(uri, pos)?;
        let text = self.state.documents.lock().text_of(uri)?;
        let blocks = MetaBlocks::around((line, col), &ast, &self.state.string_table, &text);
        let (block, here) = blocks.name_at((line, col))?;

        let lines = DocLines::new(&text, self.position_encoding());
        let range = |place: &Place| lines.token_range(place.line0, place.col, &place.name);
        let uses = block.uses.iter().filter(|place| place.is(&here.name));
        let fields = block.fields.iter();
        let fields = fields.filter(|(place, _)| place.is(&here.name));
        let names = block
            .uses
            .iter()
            .chain(block.fields.iter().map(|(place, _)| place));
        let others = names.filter(|place| !place.is(&here.name));
        Some(MetaName {
            name: here.name.clone(),
            here: range(here),
            uses: uses.map(range).collect(),
            fields: fields
                .map(|(place, value)| (range(place), value.clone()))
                .collect(),
            taken: others
                .map(|place| place.name.clone())
                .chain(SETTINGS.map(str::to_string))
                .collect(),
        })
    }
}

/// One name in a block, from 0-based line `line0` and char column `col` on.
struct Place {
    name: String,
    line0: u32,
    col: u32,
    in_quotes: bool,
}

impl Place {
    fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }

    /// Whether the cursor touches the name with `margin` more characters on both sides.
    fn is_at(&self, (line, col): (u32, u16), margin: u32) -> bool {
        let end = self.col + self.name.chars().count() as u32 + margin;
        let start = self.col.saturating_sub(margin);
        self.line0 + 1 == line && (start..=end).contains(&u32::from(col))
    }
}

struct MetaBlock {
    /// Whether the cursor is in the text.
    in_text: bool,
    uses: Vec<Place>,
    /// Every field except the [`SETTINGS`], with its value.
    fields: Vec<(Place, String)>,
}

impl MetaBlock {
    fn fills_in(&self, name: &str) -> bool {
        self.fields.iter().any(|(field, _)| field.is(name))
    }
}

/// The meta effects and triggers around the cursor, the outermost first.
pub(crate) struct MetaBlocks(Vec<MetaBlock>);

impl MetaBlocks {
    /// The blocks around `at` in `ast`, the tree of the script `text`.
    pub(crate) fn around(
        at: (u32, u16),
        ast: &ParsedFile,
        table: &StringTable,
        text: &str,
    ) -> Self {
        let mut blocks = Vec::new();
        let mut children = &ast.root_children;
        while let Some((leaf, inner)) = leaves(ast, children).find_map(|leaf| match &leaf.value {
            Value::Clause(inner) if holds(&leaf.value_pos, at) => Some((leaf, inner)),
            _ => None,
        }) {
            children = inner;
            let key = table.get_string(leaf.key.normal).unwrap_or_default();
            if !["meta_effect", "meta_trigger"]
                .iter()
                .any(|name| key.eq_ignore_ascii_case(name))
            {
                continue;
            }
            let mut block = MetaBlock {
                in_text: false,
                uses: Vec::new(),
                fields: Vec::new(),
            };
            for leaf in leaves(ast, inner) {
                let name = table.get_string(leaf.key.normal).unwrap_or_default();
                if name.eq_ignore_ascii_case("text") {
                    block.in_text |= holds(&leaf.value_pos, at);
                    block.uses.extend(names_between(text, &leaf.value_pos));
                } else if !SETTINGS
                    .iter()
                    .any(|setting| name.eq_ignore_ascii_case(setting))
                {
                    let SourcePos { line, col } = leaf.pos.start;
                    let place = Place {
                        name,
                        line0: line.saturating_sub(1),
                        col: col.into(),
                        in_quotes: false,
                    };
                    block
                        .fields
                        .push((place, leaf_value_string(&leaf.value, table)));
                }
            }
            blocks.push(block);
        }
        Self(blocks)
    }

    /// The name at `at` and the block it belongs to. `None` for one that no field fills in, as
    /// it may name something else, such as the scripted text `[my_text]`.
    fn name_at(&self, at: (u32, u16)) -> Option<(&MetaBlock, &Place)> {
        let mut uses = self.0.iter().flat_map(|block| &block.uses);
        if let Some(here) = uses.find(|place| place.is_at(at, 1)) {
            // An outer block runs before those in its text, so its fields come first.
            let mut blocks = self.0.iter().filter(|block| block.in_text);
            let owner = blocks.find(|block| block.fills_in(&here.name))?;
            return Some((owner, here));
        }
        let block = self.0.last()?;
        let (here, _) = block.fields.iter().find(|(place, _)| place.is_at(at, 0))?;
        let used = block.uses.iter().any(|place| place.is(&here.name));
        used.then_some((block, here))
    }

    pub(crate) fn in_text(&self) -> bool {
        self.0.iter().any(|block| block.in_text)
    }

    /// What can stand after a `[` in the text: the names that a field fills in.
    pub(crate) fn name_items(&self, after_cursor: &str) -> Vec<CompletionItem> {
        let closed = after_cursor
            .trim_start_matches(is_name_char)
            .starts_with(']');
        let blocks = self.0.iter().filter(|block| block.in_text);
        blocks
            .flat_map(|block| &block.fields)
            .map(|(field, value)| CompletionItem {
                label: field.name.clone(),
                kind: Some(CompletionItemKind::CONSTANT),
                detail: Some(value.clone()),
                insert_text: Some(field.name.clone() + if closed { "" } else { "]" }),
                ..Default::default()
            })
            .collect()
    }

    /// The fields that the block still lacks for the names in its text. A name in quotes is mostly
    /// a command, such as `log = "[GetDateText]"`.
    pub(crate) fn field_items(&self) -> Vec<CompletionItem> {
        let Some(block) = self.0.last().filter(|block| !block.in_text) else {
            return Vec::new();
        };
        let mut missing: Vec<&Place> = Vec::new();
        for place in block.uses.iter().filter(|place| !place.in_quotes) {
            if !block.fills_in(&place.name) && !missing.iter().any(|known| known.is(&place.name)) {
                missing.push(place);
            }
        }
        missing
            .into_iter()
            .map(|place| CompletionItem {
                label: place.name.clone(),
                kind: Some(CompletionItemKind::FIELD),
                insert_text: Some(format!("{} = ", place.name)),
                sort_text: Some(format!("0_{}", place.name)),
                ..Default::default()
            })
            .collect()
    }
}

fn leaves<'a>(ast: &'a ParsedFile, children: &'a [Child]) -> impl Iterator<Item = &'a Leaf> {
    children.iter().filter_map(|child| match child {
        Child::Leaf(idx) => Some(&ast.arena.leaves[*idx as usize]),
        _ => None,
    })
}

fn holds(range: &SourceRange, at: (u32, u16)) -> bool {
    (range.start.line, range.start.col) < at && at <= (range.end.line, range.end.col)
}

/// The `[NAME]`s in a part of the script `text`.
fn names_between(text: &str, range: &SourceRange) -> Vec<Place> {
    let place = |pos: SourcePos| (pos.line.saturating_sub(1), u32::from(pos.col));
    let (start, end) = (place(range.start), place(range.end));
    (0..=end.0)
        .zip(text.lines())
        .skip(start.0 as usize)
        .flat_map(|(line0, line)| names_in_line(line0, line))
        .filter(|name| (start..end).contains(&(name.line0, name.col)))
        .collect()
}

/// Each `[NAME]` in a line of script.
fn names_in_line(line0: u32, line: &str) -> impl Iterator<Item = Place> {
    let mut quoted = false;
    let comment = line.find(|c| {
        quoted ^= c == '"';
        c == '#' && !quoted
    });
    let code = &line[..comment.unwrap_or(line.len())];
    code.match_indices('[').filter_map(move |(open, _)| {
        let (before, name) = code.split_at(open + 1);
        let (name, _) = name.split_once(']')?;
        let place = || Place {
            name: name.to_string(),
            line0,
            col: before.chars().count() as u32,
            in_quotes: before.matches('"').count() % 2 == 1,
        };
        (!name.is_empty() && name.chars().all(is_name_char)).then(place)
    })
}

pub(crate) fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}
