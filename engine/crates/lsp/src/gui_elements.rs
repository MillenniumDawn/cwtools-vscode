//! The elements of interface windows that HOI4 scripted GUIs and focus inlay windows work with.
//! Their entries are named after them: `my_button_click` after the button `my_button`.

use std::sync::Arc;

use cwtools_game::constants::Game;
use cwtools_info::{SourceLocation, leaf_value_string};
use cwtools_parser::ast::{Arena, Child, ParsedFile};
use cwtools_parser::unquote;
use cwtools_string_table::string_table::StringTable;
use cwtools_validation::per_game::hoi4::gui_elements;
use tower_lsp::lsp_types::{Location, Position, Url};

use crate::Backend;
use crate::access::{MAX_URI_READ_BYTES, read_authorized_text};
use crate::cursor::open_blocks;
use crate::navigation::locations_at;

const WINDOW: &str = "containerWindowType";

/// The fields that name a window: the one of the scripted GUI, and the ones that a list repeats.
const WINDOW_FIELDS: [&str; 3] = [
    "window_name",
    "entry_container",
    "country_scope_entry_container",
];

/// The keys of the blocks whose entries are named after elements: by the folder of their files,
/// and by how deep they are in a file.
type BlockKeys = &'static [(usize, &'static [&'static str])];
const BLOCKS: [(&str, BlockKeys); 2] = [
    (
        "common/scripted_guis",
        &[
            (
                3,
                &[
                    "effects",
                    "triggers",
                    "properties",
                    "dynamic_lists",
                    "ai_weights",
                ],
            ),
            // The weights for the entries of a list stand in the list.
            (5, &["ai_weights"]),
        ],
    ),
    (
        "common/focus_inlay_windows",
        &[(
            2,
            &[
                "scripted_images",
                "scripted_buttons",
                "scripted_progressbars",
            ],
        )],
    ),
];

/// A named part of a window, such as a button, an icon or a text.
pub(crate) struct GuiElement {
    /// `buttonType`, `iconType`, `background` and so on.
    pub(crate) kind: String,
    pub(crate) name: String,
    uri: Arc<str>,
    location: SourceLocation,
}

/// One of the [`BLOCKS`], with the elements that its entries can be named after.
pub(crate) struct GuiBlock {
    pub(crate) kind: &'static str,
    pub(crate) elements: Vec<GuiElement>,
    /// Whether these are all elements. A window can be unknown, as one of the base game without
    /// that loaded, or have a name that the game makes up.
    pub(crate) is_complete: bool,
}

impl Backend {
    /// The innermost block at `cursor`, if its entries are named after elements. This reads the
    /// files of the windows, so call it where that can block.
    pub(crate) fn gui_block_at(
        &self,
        ast: &ParsedFile,
        logical_path: &str,
        cursor: (u32, u16),
    ) -> Option<GuiBlock> {
        // The scripted GUIs of CK3 and Victoria 3 look different.
        if self.state.config.read().game() != Some(Game::Hoi4) {
            return None;
        }
        let path = logical_path.replace('\\', "/").to_ascii_lowercase();
        let (_, keys) = BLOCKS
            .iter()
            .find(|(folder, _)| cwtools_info::path_contains_segment(&path, folder))?;
        let table = &self.state.string_table;
        let blocks = open_blocks(ast, table, cursor)?;
        let [.., (_, around), (key, _)] = &blocks[..] else {
            return None;
        };
        let (_, keys) = keys.iter().find(|(depth, _)| *depth == blocks.len())?;
        let kind = keys.iter().find(|kind| key.eq_ignore_ascii_case(kind))?;
        let tree = Tree {
            arena: &ast.arena,
            table,
        };
        let (elements, is_complete) = self.elements_of(&tree.windows(around, kind));
        Some(GuiBlock {
            kind,
            elements,
            is_complete,
        })
    }

    /// Where the element is that the entry at `pos` is named after.
    pub(crate) fn gui_element_locations(
        &self,
        uri: &str,
        pos: Position,
        logical_path: &str,
        fallback: &Url,
    ) -> Option<Vec<Location>> {
        let (ast, line, col) = self.ast_at_cursor(uri, pos)?;
        let block = self.gui_block_at(&ast, logical_path, (line, col))?;
        let (entry, _) = cwtools_info::leaf_at_position(&ast, line, col)?;
        let entry = self.state.string_table.get_string(entry.key.normal)?;
        gui_elements(block.kind, unquote(&entry)).find_map(|name| {
            let elements = block.elements.iter();
            let places: Vec<_> = elements
                .filter(|element| element.name.eq_ignore_ascii_case(name))
                .map(|element| (element.uri.to_string(), element.location))
                .collect();
            (!places.is_empty()).then(|| locations_at(self, places, name, fallback))
        })
    }

    /// The elements of the `windows`, and whether each of those is found.
    fn elements_of(&self, windows: &[String]) -> (Vec<GuiElement>, bool) {
        let mut elements = Vec::new();
        let mut missing: Vec<&str> = windows.iter().map(String::as_str).collect();
        for (uri, in_file) in self.files_of(windows) {
            let Some(text) = self.text_now(&uri) else {
                continue;
            };
            let table = self.state.string_table.with_overlay();
            let ast = cwtools_parser::parser::parse_string(&text, &table);
            let tree = Tree {
                arena: &ast.arena,
                table: &table,
            };
            let roots = tree.blocks(&ast.root_children);
            for (kind, block) in roots.flat_map(|(_, gui_types)| tree.blocks(gui_types)) {
                let Some((name, _)) = tree.field(block, "name") else {
                    continue;
                };
                let is_it = |window: &&str| window.eq_ignore_ascii_case(&name);
                if kind.eq_ignore_ascii_case(WINDOW) && in_file.iter().any(is_it) {
                    missing.retain(|window| !is_it(window));
                    tree.add_elements(block, &uri, &mut elements);
                }
            }
        }
        (elements, !windows.is_empty() && missing.is_empty())
    }

    /// The files that have the `windows`, in that order, and which ones each has.
    fn files_of<'a>(&self, windows: &'a [String]) -> Vec<(Arc<str>, Vec<&'a str>)> {
        let info = self.state.info_service.read();
        let index = &info.type_index;
        let mut files: Vec<(Arc<str>, Vec<&str>)> = Vec::new();
        for window in windows {
            let mut places = index.instances_named(WINDOW, window);
            // The mod's window replaces the one of the base game.
            if places.iter().any(|(uri, _)| !index.is_base_game_file(uri)) {
                places.retain(|(uri, _)| !index.is_base_game_file(uri));
            }
            for (uri, _) in places {
                match files.iter_mut().find(|(file, _)| file == uri) {
                    Some((_, windows)) => windows.push(window),
                    None => files.push((Arc::clone(uri), vec![window])),
                }
            }
        }
        files
    }

    /// The text of `uri` in the editor, else on the disk.
    fn text_now(&self, uri: &str) -> Option<Arc<str>> {
        let open = self.state.documents.lock().text_of(uri);
        open.or_else(|| {
            let roots = self.state.config.read().authorized_roots.clone();
            read_authorized_text(uri, &roots, MAX_URI_READ_BYTES).map(Arc::from)
        })
    }
}

struct Tree<'a> {
    arena: &'a Arena,
    table: &'a StringTable,
}

impl<'a> Tree<'a> {
    /// The blocks among `children`, each with its key.
    fn blocks(&self, children: &'a [Child]) -> impl Iterator<Item = (String, &'a [Child])> {
        children.iter().filter_map(|child| {
            let block = self.arena.keyed_clause(child)?;
            Some((self.table.get_string(block.key.normal)?, block.children))
        })
    }

    /// The value of the field `name`, without quotes, and its place.
    fn field(&self, children: &[Child], name: &str) -> Option<(String, SourceLocation)> {
        children.iter().find_map(|child| {
            let Child::Leaf(idx) = child else { return None };
            let leaf = &self.arena.leaves[*idx as usize];
            let is_it = |key: &str| key.eq_ignore_ascii_case(name);
            if self.table.with_string(leaf.key.normal, is_it) != Some(true) {
                return None;
            }
            let written = leaf_value_string(&leaf.value, self.table);
            let (start, end) = (leaf.value_pos.start, leaf.value_pos.end);
            let location = SourceLocation {
                line: start.line,
                col: start.col + u16::from(written.starts_with('"')),
                end: (end.line, end.col),
            };
            Some((unquote(&written).to_string(), location))
        })
    }

    /// The windows whose elements the block `kind` in `around` works with: that of the scripted
    /// GUI, and those that its lists repeat.
    fn windows(&self, around: &'a [Child], kind: &str) -> Vec<String> {
        let named_in = |block| {
            let fields = WINDOW_FIELDS.iter();
            fields.filter_map(move |field| self.field(block, field))
        };
        let lists = self
            .blocks(around)
            .filter(|(key, _)| kind != "ai_weights" && key.eq_ignore_ascii_case("dynamic_lists"))
            .flat_map(|(_, lists)| self.blocks(lists));
        let repeated = lists.flat_map(|(_, list)| named_in(list));
        let names = named_in(around).chain(repeated).map(|(name, _)| name);
        names.collect()
    }

    /// Add the elements in `children`, and those in the windows among them.
    fn add_elements(&self, children: &'a [Child], uri: &Arc<str>, elements: &mut Vec<GuiElement>) {
        for (kind, block) in self.blocks(children) {
            let lower = kind.to_ascii_lowercase();
            let is_shown = lower.ends_with("type") && lower != "positiontype";
            if (is_shown || lower == "background")
                && let Some((name, location)) = self.field(block, "name")
            {
                elements.push(GuiElement {
                    kind,
                    name,
                    uri: Arc::clone(uri),
                    location,
                });
            }
            self.add_elements(block, uri, elements);
        }
    }
}
