//! Completion and Go to Definition for the entries of scripted GUIs and focus inlay windows,
//! which are named after the elements of the window that they show.

use serde_json::{Value, json};

use crate::common::{TestServer, feature_builder, feature_start, locations};

const RULES: &str = r#"
types = {
    type[containerWindowType] = {
        path = "game/interface"
        path_extension = .gui
        name_field = name
        skip_root_key = guiTypes
    }
    type[scripted_gui] = { path = "game/common/scripted_guis" skip_root_key = scripted_gui }
    type[focus_inlay_window] = { path = "game/common/focus_inlay_windows" }
}
containerWindowType = { name = scalar alias_name[gui] = alias_match_left[gui] }
alias[gui:containerWindowType] = { name = value_set[gui_element_name] alias_name[gui] = alias_match_left[gui] }
alias[gui:background] = { name = value_set[gui_element_name] }
alias[gui:buttonType] = { name = value_set[gui_element_name] }
alias[gui:guiButtonType] = { name = value_set[gui_element_name] }
alias[gui:iconType] = { name = value_set[gui_element_name] }
alias[gui:positionType] = { name = value_set[gui_element_name] }
alias[gui:gridBoxType] = { name = value_set[gui_element_name] name = value_set[grid_box_name] }
scripted_gui = {
    window_name = <containerWindowType>
    effects = { scalar = { alias_name[effect] = alias_match_left[effect] } }
    triggers = { scalar = { alias_name[trigger] = alias_match_left[trigger] } }
    properties = { value[gui_element_name] = { frame = variable_field } }
    dynamic_lists = {
        value[grid_box_name] = {
            array = variable_field
            entry_container = scalar
            country_scope_entry_container = scalar
            ai_weights = { scalar = { factor = int } }
        }
    }
    ai_weights = { weight = int scalar = { factor = int } }
}
focus_inlay_window = {
    window_name = <containerWindowType>
    scripted_images = { value[gui_element_name] = { scalar = yes } }
    scripted_buttons = { value[gui_element_name] = { available = { alias_name[trigger] = alias_match_left[trigger] } } }
    scripted_progressbars = { value[gui_element_name] = { progress = variable_field } }
}
alias[effect:set_variable] = { value_set[variable] = variable_field }
alias[effect:add_political_power] = variable_field
alias[trigger:has_war] = bool
"#;

const WINDOWS: &str = "interface/windows.gui";
const WINDOWS_TEXT: &str = r#"guiTypes = {
	containerWindowType = {
		name = "main_window"
		background = { name = "backdrop" }
		positionType = { name = "anchor" }
		buttonType = { name = "arrow" }
		buttonType = { name = "Arrow_Right" }
		containerWindowType = {
			name = "inner"
			iconType = { name = flag }
		}
		gridBoxType = { name = "rows" }
	}
	containerWindowType = { name = "row" guiButtonType = { name = "pick me" } }
	containerWindowType = { name = "other_window" buttonType = { name = "elsewhere" } }
}
"#;

const ICONS_TEXT: &str = "guiTypes = { containerWindowType = { name = icons iconType = { name = flag } iconType = { name = badge } } }";

const OTHER_TEXT: &str =
    "scripted_gui = { other = { effects = { a_click = { set_variable = { a_variable = 1 } } } } }";

const FILES: &[(&str, &str)] = &[
    (WINDOWS, WINDOWS_TEXT),
    ("interface/icons.gui", ICONS_TEXT),
    ("common/scripted_guis/other.txt", OTHER_TEXT),
];

/// A scripted GUI for the window `window` with `content`.
fn gui(window: &str, content: &str) -> String {
    let content = content.replace('\n', "\n\t\t");
    format!(
        "scripted_gui = {{\n\tmy_gui = {{\n\t\twindow_name = {window}\n\t\t{content}\n\t}}\n}}\n"
    )
}

/// A focus inlay window for the window `main_window` with `content`.
fn inlay_window(content: &str) -> String {
    format!("my_inlay_window = {{\n\twindow_name = \"main_window\"\n\t{content}\n}}\n")
}

/// A server over the files above that asks about new scripts.
struct Session {
    server: TestServer,
    opened: usize,
}

impl Session {
    fn start() -> Self {
        let builder = feature_builder(RULES, FILES, json!({}));
        let server = feature_start(builder, FILES, &[]);
        Self { server, opened: 0 }
    }

    /// The answer to `method` at the cursor `|` of `marked`, a new file in `folder`.
    fn ask(&mut self, method: &str, folder: &str, marked: &str) -> Value {
        let (before, after) = marked.split_once('|').expect("a cursor");
        self.opened += 1;
        let rel = format!("common/{folder}/case_{}.txt", self.opened);
        self.server.open_and_wait(&rel, &format!("{before}{after}"));
        let line_start = before.rfind('\n').map_or(0, |at| at + 1);
        let uri = self.server.uri(&rel);
        self.server.request(
            method,
            json!({
                "textDocument": { "uri": uri },
                "position": {
                    "line": before.matches('\n').count(),
                    "character": before[line_start..].chars().count(),
                },
            }),
        )
    }

    /// The labels that completion offers, in the order of the list.
    fn offers(&mut self, folder: &str, marked: &str) -> Vec<String> {
        let answer = self.ask("textDocument/completion", folder, marked);
        let items = answer.as_array().or_else(|| answer["items"].as_array());
        let mut items: Vec<_> = items
            .into_iter()
            .flatten()
            .map(|item| ["sortText", "label"].map(|key| item[key].as_str().unwrap()))
            .collect();
        items.sort_unstable();
        items.iter().map(|[_, label]| label.to_string()).collect()
    }

    /// The lines that Go to Definition opens, of the files as they are on the disk.
    fn opens(&mut self, folder: &str, marked: &str) -> Vec<String> {
        let answer = self.ask("textDocument/definition", folder, marked);
        let line_of = |(uri, line): (String, u32)| {
            let file = FILES.iter().find(|(rel, _)| uri.ends_with(rel));
            let (_, text) = file.expect(&uri);
            text.lines().nth(line as usize).unwrap().trim().to_string()
        };
        locations(&answer).into_iter().map(line_of).collect()
    }
}

#[test]
fn an_entry_is_offered_for_each_element_of_the_shown_windows() {
    let mut session = Session::start();
    let lists = "dynamic_lists = {
\trows = { entry_container = row }
\tmore = { country_scope_entry_container = \"icons\" }
}";
    let mut offers = |lists: &str, block: &str| {
        let content = format!("{lists}\n{block} = {{ | }}");
        session.offers("scripted_guis", &gui("\"Main_Window\"", &content))
    };
    let clicks = [
        "Arrow_Right_click",
        "arrow_click",
        "Arrow_Right_alt_click",
        "Arrow_Right_control_click",
        "Arrow_Right_right_click",
        "Arrow_Right_shift_click",
        "arrow_alt_click",
        "arrow_control_click",
        // `arrow_right_click` stands above, as the click on `Arrow_Right`.
        "arrow_shift_click",
    ];
    assert_eq!(offers("", "effects"), clicks);
    let own = ["Arrow_Right", "arrow", "backdrop", "flag", "inner", "rows"];
    assert_eq!(offers("", "properties"), own);
    let mut all = own.to_vec();
    all.extend(["badge", "pick me"]);
    all.sort_unstable();
    assert_eq!(offers(lists, "properties"), all);
    assert_eq!(offers(lists, "dynamic_lists"), ["rows"]);

    let shown = own.map(|name| format!("{name}_visible"));
    let mut wanted = [&shown[..], &clicks.map(|name| format!("{name}_enabled"))].concat();
    let mut triggers = offers("", "triggers");
    triggers.sort_unstable();
    wanted.sort_unstable();
    assert_eq!(triggers, wanted);

    // The weights for a list stand in the list.
    let mut weights = offers(lists, "ai_weights");
    weights.retain(|name| name != "weight");
    assert_eq!(weights, clicks);
    let content = "dynamic_lists = { rows = { entry_container = row ai_weights = { | } } }";
    let weights = session.offers("scripted_guis", &gui("main_window", content));
    assert_eq!(weights.len(), 5);
    assert_eq!(weights[0], "pick me_click");
}

#[test]
fn an_unknown_window_gives_no_entries_of_its_own() {
    let mut session = Session::start();
    let mut offers = |content: &str| session.offers("scripted_guis", &gui("gone", content));
    let none: [&str; 0] = [];
    assert_eq!(
        offers("effects = { | }"),
        none,
        "and not the variables of the mod"
    );
    assert_eq!(offers("triggers = { | }"), none);
    assert_eq!(offers("ai_weights = { | }"), ["weight"]);
    // The rules know the names of all elements.
    let elements = offers("properties = { | }");
    assert!(
        elements.iter().any(|name| name == "elsewhere"),
        "{elements:?}"
    );
    let content = "dynamic_lists = { rows = { entry_container = gone } }\nproperties = { | }";
    let with_half = session.offers("scripted_guis", &gui("main_window", content));
    assert_eq!(with_half, elements);
}

#[test]
fn an_entry_opens_its_element() {
    let mut session = Session::start();
    let arrow = "buttonType = { name = \"arrow\" }";
    let arrow_right = "buttonType = { name = \"Arrow_Right\" }";
    let flag = "iconType = { name = flag }";
    let rows = "gridBoxType = { name = \"rows\" }";
    for (content, opened) in [
        ("effects = { arr|ow_click = { } }", &[arrow][..]),
        ("effects = { arrow_ri|ght_click = { } }", &[arrow_right]),
        ("effects = { arrow_shift_cl|ick = { } }", &[arrow]),
        ("effects = { else|where_click = { } }", &[]),
        ("triggers = { |arrow_click_enabled = { } }", &[arrow]),
        ("triggers = { fl|ag_visible = { } }", &[flag]),
        ("properties = { \"ro|ws\" = { } }", &[rows]),
        ("dynamic_lists = { ro|ws = { } }", &[rows]),
        ("ai_weights = { arrow_cli|ck = { } }", &[arrow]),
        ("ai_weights = { we|ight = 5 }", &[]),
        // A window that a list repeats counts as well.
        (
            "dynamic_lists = { rows = { entry_container = icons } }\ntriggers = { fl|ag_visible = { } }",
            &[flag, ICONS_TEXT],
        ),
        // What is in an entry leads where it always did.
        (
            "effects = { arrow_click = { add_political_power = a_vari|able } }",
            &[OTHER_TEXT],
        ),
    ] {
        let lines = session.opens("scripted_guis", &gui("main_window", content));
        assert_eq!(lines, opened, "{content}");
    }
}

#[test]
fn a_focus_inlay_window_works_with_elements_too() {
    let mut session = Session::start();
    let mut offers = |block: &str| {
        let window = inlay_window(&format!("{block} = {{ | }}"));
        session.offers("focus_inlay_windows", &window)
    };
    let all = ["Arrow_Right", "arrow", "backdrop", "flag", "inner", "rows"];
    assert_eq!(offers("scripted_images"), all);
    assert_eq!(offers("scripted_progressbars"), all);
    assert_eq!(offers("scripted_buttons"), ["Arrow_Right", "arrow"]);
    let window = inlay_window("scripted_buttons = { arr|ow = { } }");
    let opened = session.opens("focus_inlay_windows", &window);
    assert_eq!(opened, ["buttonType = { name = \"arrow\" }"]);
}

#[test]
fn a_window_counts_as_it_stands_in_the_editor() {
    let mut session = Session::start();
    let text = WINDOWS_TEXT.replace("\"arrow\"", "\"pointer\"");
    let text = format!("# not saved yet\n{text}");
    session.server.open_and_wait(WINDOWS, &text);
    let content = "effects = { | }";
    let offered = session.offers("scripted_guis", &gui("main_window", content));
    assert_eq!(offered[..2], ["Arrow_Right_click", "pointer_click"]);
    let content = "effects = { point|er_click = { } }";
    let answer = session.ask(
        "textDocument/definition",
        "scripted_guis",
        &gui("main_window", content),
    );
    let mut lines = text.lines().zip(0..);
    let (line, number) = lines.find(|(line, _)| line.contains("pointer")).unwrap();
    let column = line.find("pointer").unwrap();
    assert_eq!(
        answer,
        json!([{
            "uri": session.server.uri(WINDOWS),
            "range": {
                "start": { "line": number, "character": column },
                "end": { "line": number, "character": column + "pointer".len() },
            },
        }])
    );
}

#[test]
fn the_window_of_the_mod_replaces_the_one_of_the_base_game() {
    let base_game = r#"guiTypes = {
        containerWindowType = { name = "main_window" gridBoxType = { name = "old" } }
        containerWindowType = { name = "game_window" gridBoxType = { name = "new" } }
    }"#;
    let builder = feature_builder(RULES, FILES, json!({}));
    let builder = builder.vanilla_file("interface/game_windows.gui", base_game);
    let server = feature_start(builder, FILES, &[]);
    let mut session = Session { server, opened: 0 };
    let mut offers =
        |window: &str| session.offers("scripted_guis", &gui(window, "dynamic_lists = { | }"));
    assert_eq!(offers("main_window"), ["rows"]);
    assert_eq!(offers("game_window"), ["new"]);
}

#[test]
fn the_scripted_guis_of_other_games_have_no_such_entries() {
    let language = json!({ "language": "stellaris" });
    let builder = feature_builder(RULES, FILES, json!({})).init_opts(language);
    let server = feature_start(builder, FILES, &[]);
    let mut session = Session { server, opened: 0 };
    let names = session.offers("scripted_guis", &gui("main_window", "ai_weights = { | }"));
    assert_eq!(names, ["weight"]);
}
