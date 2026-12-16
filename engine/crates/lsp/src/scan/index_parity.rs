//! A workspace scan must leave the same index as indexing each file in turn.
//! The reference here is the plain serial loop over `InfoService`, in
//! discovery order, so a scan that collects in parallel or merges out of order
//! shows up as a diff.

use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::{FutureExt, StreamExt};
use tower_lsp::LanguageServer;
use tower_lsp::jsonrpc::Request;
use tower_lsp::lsp_types::{
    Diagnostic, DidChangeTextDocumentParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
    FileRename, NumberOrString, PublishDiagnosticsParams, RenameFilesParams,
    TextDocumentContentChangeEvent, TextDocumentIdentifier, TextDocumentItem, Url,
    VersionedTextDocumentIdentifier,
};

use cwtools_info::{InfoService, variable_defining_effects};
use cwtools_parser::parser::{parse_string, parse_string_without_comments};
use cwtools_rules::rules_converter::ast_to_ruleset;
use cwtools_rules::rules_types::RuleSet;
use cwtools_string_table::string_table::StringTable;
use cwtools_validation::CancelFlag;

use crate::command_progress::{CommandProgress, ScanOutcome};
use crate::paths::{path_to_uri, workspace_prefix_of};
use crate::state::DocumentState;
use crate::testing::{handshaken_backend_for, test_backend};
use crate::{Backend, ValidateTrigger};

const FILES_PER_KIND: usize = 24;

const RULES: &str = r#"
types = {
    type[effect_def] = { path = "game/common/scripted_effects" }
    type[decision] = { path = "game/common/decisions" }
}
enums = {
    complex_enum[effect_marker] = {
        path = "game/common/scripted_effects"
        start_from_root = yes
        name = {
            enum_name = scalar
        }
    }
}
decision = {
    requires = <effect_def>
    complete_effect = { alias_name[effect] = alias_match_left[effect] }
}
effect_def = { alias_name[effect] = alias_match_left[effect] }
alias[effect:<effect_def>] = yes
alias[effect:set_variable] = {
    var = value_set[variable]
    value = int_variable_field
}
alias[effect:set_country_flag] = value_set[country_flag]
alias[effect:save_event_target_as] = scalar
alias[effect:log] = scalar
"#;

fn ruleset() -> RuleSet {
    let table = StringTable::new();
    ast_to_ruleset(&parse_string(RULES, &table), &table)
}

/// Writes `FILES_PER_KIND` files of each kind under `root` and returns their
/// root-relative paths in discovery (sorted) order.
fn write_workspace(root: &std::path::Path) -> Vec<String> {
    type Content = fn(usize) -> String;
    let kinds: [(&str, &str, Content); 4] = [
        ("common/decisions", "dec", |i| {
            let next = (i + 1) % FILES_PER_KIND;
            format!(
                "dec_{i:02} = {{\n    requires = se_{next:02}\n    \
                 complete_effect = {{ se_{next:02} = yes }}\n    \
                 inline_script = {{ script = shared/block_{i:02} }}\n}}\n"
            )
        }),
        ("common/scripted_effects", "se", |i| {
            format!(
                "@c_{i:02} = {i}\nse_{i:02} = {{\n    \
                 set_variable = {{ var = v_{i:02} value = {i} }}\n    \
                 set_country_flag = flag_{i:02}\n    \
                 save_event_target_as = tgt_{i:02}\n    log = \"hello\"\n}}\n"
            )
        }),
        ("common/scripted_guis", "sg", |i| {
            format!(
                "scripted_gui = {{\n    sg_{i:02} = {{\n        \
                 effects = {{ click_{i:02} = {{ }} }}\n        \
                 triggers = {{ visible_{i:02} = {{ }} }}\n    }}\n}}\n"
            )
        }),
        ("common/scripted_localisation", "sl", |i| {
            format!("defined_text = {{\n    name = sl_{i:02}\n    text = {{ }}\n}}\n")
        }),
    ];
    let mut relative = Vec::new();
    for (dir, stem, content) in kinds {
        std::fs::create_dir_all(root.join(dir)).unwrap();
        for i in 0..FILES_PER_KIND {
            let rel = format!("{dir}/{stem}_{i:02}.txt");
            std::fs::write(root.join(&rel), content(i)).unwrap();
            relative.push(rel);
        }
    }
    relative.sort();
    relative
}

fn backend_for(root: &std::path::Path, cache_dir: &std::path::Path) -> Backend {
    let backend = test_backend();
    let ws_uri = Url::from_file_path(root).unwrap();
    {
        let mut cfg = backend.state.config.write();
        cfg.workspace_uri = Some(ws_uri.as_str().into());
        cfg.workspace_prefix = Some(workspace_prefix_of(ws_uri.as_str()));
        cfg.cache_dir = Some(cache_dir.to_path_buf());
    }
    backend.set_ruleset(ruleset());
    backend
}

async fn scan(backend: &Backend) {
    let progress =
        CommandProgress::for_tests(backend.state.clone(), Arc::new(AtomicBool::new(false)));
    assert_eq!(
        backend
            .validate_entire_workspace_tracked(false, Some(&progress))
            .await,
        ScanOutcome::Ran
    );
}

/// Indexes every file in order through `InfoService` alone.
fn serial_reference(root: &std::path::Path, relative: &[String]) -> InfoService {
    let ruleset = ruleset();
    let table = StringTable::new();
    let mut info = InfoService::new();
    info.update_ruleset_data(variable_defining_effects(&ruleset));
    for rel in relative {
        let path = root.join(rel);
        let uri = path_to_uri(&path);
        let parsed =
            parse_string_without_comments(&std::fs::read_to_string(&path).unwrap(), &table);
        let collected = cwtools_info::collect_type_instances_with_subtypes(
            &ruleset,
            &parsed,
            rel,
            &table,
            cwtools_validation::subtype_membership_for_instance,
        );
        info.begin_file_replacement(&uri);
        info.clear_file(&uri);
        info.index_file_with_precomputed_instances(
            &uri, &parsed, &table, &ruleset, rel, collected, false,
        );
        info.finish_file_replacement(&uri);
    }
    info.rebuild_alias_key_index(&ruleset);
    info
}

type Snapshot = BTreeMap<String, Vec<String>>;

/// Everything the scan writes into the index, as sorted sections. Sections
/// whose order is part of the contract (instances per type, definitions per
/// type, variables per namespace) keep it.
fn snapshot(info: &InfoService) -> Snapshot {
    let mut out = Snapshot::new();
    let sorted = |mut lines: Vec<String>| {
        lines.sort();
        lines
    };
    for (type_name, instances) in info.type_index.map() {
        let lines = instances
            .iter()
            .map(|(uri, inst)| {
                format!(
                    "{uri} {} {}:{}",
                    inst.name, inst.location.line, inst.location.col
                )
            })
            .collect();
        out.insert(format!("instances:{type_name}"), lines);
    }
    for (type_name, defs) in &info.all_type_defs {
        let lines = defs
            .iter()
            .map(|(uri, loc)| format!("{uri} {}:{}", loc.line, loc.col))
            .collect();
        out.insert(format!("type_defs:{type_name}"), lines);
    }
    for (uri, file) in &info.files {
        let mut lines = vec![format!(
            "export {} references {}",
            info.export_fingerprint(uri),
            info.reference_fingerprint(uri)
        )];
        let mut namespaces: Vec<_> = file.defined_variables_ns.iter().collect();
        namespaces.sort_by_key(|(ns, _)| ns.as_str());
        for (ns, vars) in namespaces {
            lines.extend(vars.iter().map(|v| {
                format!(
                    "var {ns} {} {:?} {}:{}",
                    v.name, v.value, v.location.line, v.location.col
                )
            }));
        }
        lines.extend(file.saved_event_targets_detailed.iter().map(|t| {
            format!(
                "target {} {}:{} {}",
                t.name, t.location.line, t.location.col, t.is_global
            )
        }));
        lines.extend(sorted(
            file.saved_event_targets
                .iter()
                .map(|t| format!("saved {t}"))
                .collect(),
        ));
        lines.extend(sorted(
            file.inline_scripts
                .iter()
                .map(|(name, loc)| format!("inline {name} {}:{}", loc.line, loc.col))
                .collect(),
        ));
        lines.extend(sorted(
            file.type_definitions
                .iter()
                .flat_map(|(ty, locs)| {
                    locs.iter()
                        .map(move |loc| format!("typedef {ty} {}:{}", loc.line, loc.col))
                })
                .collect(),
        ));
        lines.extend(sorted(
            file.type_references
                .iter()
                .flat_map(|(ty, locs)| {
                    locs.iter()
                        .map(move |loc| format!("typeref {ty} {}:{}", loc.line, loc.col))
                })
                .collect(),
        ));
        lines.extend(sorted(
            file.defined_variables
                .keys()
                .map(|name| format!("at {name}"))
                .collect(),
        ));
        lines.extend(sorted(
            file.export_instance_names
                .iter()
                .map(|name| format!("export_name {name}"))
                .collect(),
        ));
        lines.extend(sorted(
            info.file_reference_sites(uri)
                .iter()
                .map(|site| {
                    format!(
                        "use {} {} {}:{} {}",
                        site.type_name,
                        site.name,
                        site.site.key.line,
                        site.site.key.col,
                        site.case_insensitive
                    )
                })
                .collect(),
        ));
        out.insert(format!("file:{uri}"), lines);
    }
    for (section, counts) in [
        ("variables", &info.variable_counts),
        ("event_targets", &info.event_target_counts),
        ("inline_scripts", &info.inline_script_counts),
    ] {
        let lines = counts
            .iter()
            .map(|(name, count)| format!("{name}={count}"))
            .collect();
        out.insert(format!("counts:{section}"), sorted(lines));
    }
    let type_index = &info.type_index;
    for (kind, sets) in [
        ("value_set", type_index.value_set_values.export()),
        ("complex_enum", type_index.complex_enum_values.export()),
    ] {
        for (name, values) in sets {
            out.insert(format!("{kind}:{name}"), sorted(values));
        }
    }
    out.insert(
        "scripted_loc".into(),
        sorted(
            type_index
                .scripted_loc_index
                .names()
                .map(str::to_string)
                .collect(),
        ),
    );
    out.insert(
        "scripted_gui".into(),
        sorted(
            type_index
                .scripted_gui_index
                .names()
                .map(str::to_string)
                .collect(),
        ),
    );
    out.insert(
        "var_index".into(),
        sorted(type_index.var_index.names().cloned().collect()),
    );
    out
}

fn section<'a>(snapshot: &'a Snapshot, key: &str) -> &'a [String] {
    snapshot
        .get(key)
        .unwrap_or_else(|| panic!("no section {key}; have {:?}", snapshot.keys()))
}

fn numbered(format: impl Fn(usize) -> String) -> Vec<String> {
    (0..FILES_PER_KIND).map(format).collect()
}

/// The collectors must each have produced something, or the comparison below
/// proves nothing about them.
fn assert_collectors_ran(snapshot: &Snapshot, root: &std::path::Path) {
    let effect_names: Vec<String> = section(snapshot, "instances:effect_def")
        .iter()
        .map(|line| line.split(' ').nth(1).unwrap().to_string())
        .collect();
    assert_eq!(
        effect_names,
        numbered(|i| format!("se_{i:02}")),
        "instances merge in discovery order"
    );
    let decision_names: Vec<String> = section(snapshot, "instances:decision")
        .iter()
        .map(|line| line.split(' ').nth(1).unwrap().to_string())
        .collect();
    assert_eq!(decision_names, numbered(|i| format!("dec_{i:02}")));
    assert_eq!(
        section(snapshot, "value_set:country_flag"),
        numbered(|i| format!("flag_{i:02}"))
    );
    assert_eq!(
        section(snapshot, "complex_enum:effect_marker"),
        numbered(|i| format!("@c_{i:02}"))
    );
    assert_eq!(
        section(snapshot, "scripted_loc"),
        numbered(|i| format!("sl_{i:02}"))
    );
    let mut guis = numbered(|i| format!("click_{i:02}"));
    guis.extend(numbered(|i| format!("visible_{i:02}")));
    guis.sort();
    assert_eq!(section(snapshot, "scripted_gui"), guis);
    let vars = section(snapshot, "var_index");
    for i in 0..FILES_PER_KIND {
        assert!(vars.contains(&format!("v_{i:02}")), "v_{i:02} indexed");
    }
    assert_eq!(
        section(snapshot, "counts:inline_scripts").len(),
        FILES_PER_KIND
    );
    assert_eq!(
        section(snapshot, "counts:event_targets"),
        numbered(|i| format!("tgt_{i:02}=1")).as_slice()
    );
    let decision = path_to_uri(&root.join("common/decisions/dec_00.txt"));
    let decision_file = section(snapshot, &format!("file:{decision}"));
    assert!(
        decision_file
            .iter()
            .any(|line| line.starts_with("use effect_def se_01 ")),
        "a type reference is indexed: {decision_file:?}"
    );
    assert!(
        decision_file
            .iter()
            .any(|line| line.starts_with("use effect_def se_01 ") && line.ends_with(" true")),
        "an alias-key reference is classified: {decision_file:?}"
    );
    assert!(
        decision_file
            .iter()
            .any(|line| line.starts_with("inline shared/block_00 ")),
        "an inline script call is indexed: {decision_file:?}"
    );
    let effect = path_to_uri(&root.join("common/scripted_effects/se_00.txt"));
    let effect_file = section(snapshot, &format!("file:{effect}"));
    assert!(effect_file.iter().any(|l| l.starts_with("var @ @c_00 ")));
    assert!(
        effect_file
            .iter()
            .any(|l| l.starts_with("var variable v_00 "))
    );
    assert!(effect_file.iter().any(|l| l.starts_with("target tgt_00 ")));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scan_indexes_what_a_serial_pass_over_the_files_would() {
    let tmp = tempfile::TempDir::new().unwrap();
    let relative = write_workspace(tmp.path());
    let backend = backend_for(tmp.path(), &tmp.path().join("cache"));
    let reference = snapshot(&serial_reference(tmp.path(), &relative));
    assert_collectors_ran(&reference, tmp.path());

    scan(&backend).await;
    let cold = snapshot(&backend.state.info_service.read());
    assert_same(&cold, &reference, "cold scan");

    let restarted = backend_for(tmp.path(), &tmp.path().join("cache"));
    scan(&restarted).await;
    let warm = snapshot(&restarted.state.info_service.read());
    assert_same(&warm, &reference, "warm start, every file a cache hit");
    if cwtools_cache::workspace::PATH_METADATA_CACHE_SUPPORTED {
        assert_eq!(
            restarted.state.scan_source_reads.load(Ordering::Relaxed),
            0,
            "the warm start parsed nothing, so it indexed from the cache"
        );
    }
}

/// `assert_eq!` on two snapshots prints both in full. Name the sections that
/// differ and the first line where each does.
fn assert_same(actual: &Snapshot, expected: &Snapshot, what: &str) {
    let diffs = snapshot_diffs(actual, expected);
    assert!(
        diffs.is_empty(),
        "{what} differs from serial:\n{}",
        diffs.join("\n")
    );
}

/// The first few sections that differ, each with its first differing line.
fn snapshot_diffs(actual: &Snapshot, expected: &Snapshot) -> Vec<String> {
    let keys: std::collections::BTreeSet<_> = actual.keys().chain(expected.keys()).collect();
    keys.into_iter()
        .filter(|&key| actual.get(key) != expected.get(key))
        .take(5)
        .map(|key| {
            let (got, want) = (actual.get(key), expected.get(key));
            let first = got.into_iter().flatten().zip(want.into_iter().flatten());
            let line = first
                .enumerate()
                .find(|(_, (a, b))| a != b)
                .map(|(i, (a, b))| format!("line {i}: got {a:?}, want {b:?}"))
                .unwrap_or_else(|| {
                    format!(
                        "lengths got {:?}, want {:?}",
                        got.map(Vec::len),
                        want.map(Vec::len)
                    )
                });
            format!("{key}: {line}")
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn watched_effect_lifecycle_matches_cold_index_after_each_batch() {
    let root = tempfile::tempdir().unwrap();
    let caches = tempfile::tempdir().unwrap();
    let effects = root.path().join("common/scripted_effects");
    std::fs::create_dir_all(&effects).unwrap();
    let original = effects.join("source.txt");
    let renamed = effects.join("renamed.txt");
    let backend = backend_for(root.path(), &caches.path().join("live"));
    {
        let mut config = backend.state.config.write();
        config.workspace_roots = vec![root.path().to_path_buf()];
        config.refresh_roots();
    }
    scan(&backend).await;

    // Process the same batches that the watcher drains, synchronously; do not
    // race a debounce timer or refresh the incremental backend between steps.
    for (step, operation) in ["create", "edit", "rename", "delete"].iter().enumerate() {
        let (changed, deleted, created, expected) = match *operation {
            "create" => {
                std::fs::write(&original, "first_effect = { log = one }").unwrap();
                (Some(&original), None, true, Some("first_effect"))
            }
            "edit" => {
                std::fs::write(&original, "another_effect = { log = updated }").unwrap();
                (Some(&original), None, false, Some("another_effect"))
            }
            "rename" => {
                std::fs::rename(&original, &renamed).unwrap();
                (
                    Some(&renamed),
                    Some(&original),
                    true,
                    Some("another_effect"),
                )
            }
            "delete" => {
                std::fs::remove_file(&renamed).unwrap();
                (None, Some(&renamed), false, None)
            }
            _ => unreachable!(),
        };
        let changes: std::collections::HashSet<_> =
            changed.into_iter().map(|p| path_to_uri(p)).collect();
        if created {
            backend.state.watched_created.lock().extend(changes.clone());
        }
        backend
            .process_watched_batch(
                changes,
                deleted.into_iter().map(|p| path_to_uri(p)).collect(),
            )
            .await;

        let fresh = backend_for(root.path(), &caches.path().join(step.to_string()));
        scan(&fresh).await;
        let mut wanted = snapshot(&fresh.state.info_service.read());
        let mut actual = snapshot(&backend.state.info_service.read());
        // Vacant per-type buckets carry no symbol or reference information.
        wanted.retain(|_, lines| !lines.is_empty());
        actual.retain(|_, lines| !lines.is_empty());
        // Pin the oracle as well: two empty indexes must not pass a create.
        let names: Vec<_> = wanted
            .get("instances:effect_def")
            .into_iter()
            .flatten()
            .map(|line| line.split_whitespace().nth(1).unwrap())
            .collect();
        assert_eq!(
            names,
            expected.into_iter().collect::<Vec<_>>(),
            "{operation}"
        );
        assert_same(
            &actual,
            &wanted,
            &format!("watched lifecycle through {operation}"),
        );
    }
}

// Incremental transitions against a fresh load of the same final inputs.
//
// Each test replays an explicit operation sequence through the handlers the
// editor calls, then loads a second server from the final files and open
// buffers and compares the index and the open files' diagnostics with it.
//
// Closed files' diagnostics are not compared: a closed file's diagnostics only
// refresh on the next scan (docs/engine/ARCHITECTURE.md, "Same staleness
// contract as CW100", and docs/engine/ERROR_CODES.md, CW239). The index is
// expected to match for every file.

const SE_A: &str = "se_a = {\n    log = one\n}\n";
const SE_B: &str = "se_b = {\n    se_a = yes\n    set_country_flag = flag_b\n}\n";
const DEC_A: &str = "dec_a = {\n    requires = se_a\n    complete_effect = { se_b = yes }\n}\n";
const SE_A_UNKNOWN_KEY: &str = "se_a = {\n    log = one\n    bogus_key = yes\n}\n";
const SE_X: &str = "se_x = {\n    set_variable = { var = v_x value = 1 }\n}\n";

const SE_A_PATH: &str = "common/scripted_effects/se_a.txt";
const SE_B_PATH: &str = "common/scripted_effects/se_b.txt";
const SE_C_PATH: &str = "common/scripted_effects/se_c.txt";
const DEC_A_PATH: &str = "common/decisions/dec_a.txt";

const SMALL_WORKSPACE: [(&str, &str); 5] = [
    (SE_A_PATH, SE_A),
    (SE_B_PATH, SE_B),
    (DEC_A_PATH, DEC_A),
    (
        "common/scripted_guis/sg_a.txt",
        "scripted_gui = {\n    sg_a = {\n        effects = { click_a = { } }\n    }\n}\n",
    ),
    (
        "common/scripted_localisation/sl_a.txt",
        "defined_text = {\n    name = sl_a\n    text = { }\n}\n",
    ),
];

#[derive(Clone, Copy, Debug)]
enum RulesVersion {
    Full,
    /// Drops the `log` effect and moves decisions to another folder.
    Reduced,
}

impl RulesVersion {
    fn text(self) -> String {
        match self {
            Self::Full => RULES.to_string(),
            Self::Reduced => RULES
                .replace("alias[effect:log] = scalar\n", "")
                .replace("game/common/decisions", "game/common/other"),
        }
    }
}

/// One editor or watcher event. `Create`, `Modify`, `Delete` and `Rename`
/// change the disk first, then deliver what the client's file watcher sends.
#[derive(Clone, Copy, Debug)]
enum Op {
    Open(&'static str),
    Edit(&'static str, &'static str),
    Close(&'static str),
    Create(&'static str, &'static str),
    Modify(&'static str, &'static str),
    Delete(&'static str),
    Rename(&'static str, &'static str),
    Rules(RulesVersion),
}

struct Buffer {
    version: i32,
    text: String,
}

/// A backend past the handshake, with the latest diagnostics it published per file.
struct Server {
    backend: Backend,
    socket: tower_lsp::ClientSocket,
    published: BTreeMap<String, Vec<String>>,
}

impl Server {
    async fn start(root: &Path, cache_dir: &Path, rules_dir: &Path) -> Self {
        let mut server = Self::unscanned(root, cache_dir, rules_dir).await;
        server.reload_rules(rules_dir).await;
        server
    }

    async fn unscanned(root: &Path, cache_dir: &Path, rules_dir: &Path) -> Self {
        let (backend, socket) = handshaken_backend_for(Arc::new(DocumentState::new())).await;
        let ws_uri = Url::from_file_path(root).unwrap();
        {
            let mut cfg = backend.state.config.write();
            cfg.workspace_uri = Some(ws_uri.as_str().into());
            cfg.workspace_prefix = Some(workspace_prefix_of(ws_uri.as_str()));
            cfg.cache_dir = Some(cache_dir.to_path_buf());
            cfg.workspace_roots = vec![root.to_path_buf()];
            cfg.rules_dir = Some(rules_dir.to_path_buf());
            cfg.refresh_roots();
        }
        Self {
            backend,
            socket,
            published: BTreeMap::new(),
        }
    }

    /// Runs `work` while recording what the server publishes, which would
    /// otherwise block it on the socket, then picks up what is still queued.
    async fn drive<T>(&mut self, work: impl Future<Output = T>) -> T {
        let Self {
            backend: _,
            socket,
            published,
        } = self;
        tokio::pin!(work);
        let output = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                tokio::select! {
                    output = &mut work => break output,
                    Some(message) = socket.next() => record(published, &message),
                }
            }
        })
        .await
        .expect("the server stopped making progress");
        while let Some(Some(message)) = socket.next().now_or_never() {
            record(published, &message);
        }
        output
    }

    /// Waits out the validations the last event started.
    async fn settle(&mut self) {
        let state = self.backend.state.clone();
        self.drive(async move {
            while !state.debounce_handles.lock().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await;
    }

    async fn open(&mut self, uri: &str, buffer: &Buffer) {
        let backend = self.backend.clone();
        let params = DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: Url::parse(uri).unwrap(),
                language_id: "paradox".into(),
                version: buffer.version,
                text: buffer.text.clone(),
            },
        };
        self.drive(async move { backend.did_open_impl(params).await })
            .await;
        self.settle().await;
    }

    async fn edit(&mut self, uri: &str, buffer: &Buffer) {
        let backend = self.backend.clone();
        let params = DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: Url::parse(uri).unwrap(),
                version: buffer.version,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: buffer.text.clone(),
            }],
        };
        let uri = uri.to_string();
        let version = buffer.version;
        self.drive(async move {
            backend.did_change_impl(params).await;
            // The keystroke debounce is a timer, not a state transition: take
            // its validation off the timer and run it now.
            let pending = backend.state.debounce_handles.lock().remove(&uri);
            if let Some(pending) = pending {
                pending.cancel();
                let _ = pending.finished.await;
            }
            let generation = backend.state.edit_generation.load(Ordering::Relaxed);
            backend
                .debounced_validate(
                    uri,
                    version,
                    generation,
                    ValidateTrigger::DidChange,
                    &CancelFlag::default(),
                )
                .await;
        })
        .await;
        self.settle().await;
    }

    async fn close(&mut self, uri: &str) {
        let backend = self.backend.clone();
        let params = DidCloseTextDocumentParams {
            text_document: TextDocumentIdentifier {
                uri: Url::parse(uri).unwrap(),
            },
        };
        self.drive(async move { backend.did_close_impl(params).await })
            .await;
        self.settle().await;
    }

    /// Delivers one watcher batch the way the debounce window drains it.
    async fn watch(&mut self, changed: &[String], created: &[String], deleted: Vec<String>) {
        let backend = self.backend.clone();
        backend
            .state
            .watched_created
            .lock()
            .extend(created.iter().cloned());
        let changes: HashSet<String> = changed.iter().chain(created).cloned().collect();
        self.drive(async move { backend.process_watched_batch(changes, deleted).await })
            .await;
        self.settle().await;
    }

    async fn rename(&mut self, old_uri: &str, new_uri: &str) {
        let backend = self.backend.clone();
        let params = RenameFilesParams {
            files: vec![FileRename {
                old_uri: old_uri.to_string(),
                new_uri: new_uri.to_string(),
            }],
        };
        self.drive(async move {
            backend.did_rename_files(params).await;
            backend.wait_for_notifications().await;
        })
        .await;
    }

    /// Loads the rules and scans, which is what the reload command does.
    async fn reload_rules(&mut self, rules_dir: &Path) {
        let backend = self.backend.clone();
        let rules_dir = rules_dir.to_path_buf();
        self.drive(async move {
            assert!(backend.load_rules_config(&rules_dir).await);
            let deadline = crate::scan::retry_deadline(Duration::from_secs(60));
            assert_eq!(
                backend.wait_for_scan(deadline, None).await,
                ScanOutcome::Ran
            );
        })
        .await;
        self.settle().await;
    }

    /// The index plus the latest diagnostics of each open file.
    fn observe(&self, open: &BTreeMap<String, Buffer>) -> Snapshot {
        let mut seen = snapshot(&self.backend.state.info_service.read());
        for uri in open.keys() {
            let lines = self
                .published
                .get(uri)
                .cloned()
                .unwrap_or_else(|| vec!["never published".to_string()]);
            seen.insert(format!("diagnostics:{uri}"), lines);
        }
        // Vacant per-type buckets carry no symbol or reference information. Only
        // a scan promises discovery order; an incremental update appends.
        seen.retain(|_, lines| !lines.is_empty());
        seen.values_mut().for_each(|lines| lines.sort());
        seen
    }
}

fn record(published: &mut BTreeMap<String, Vec<String>>, message: &Request) {
    if message.method() != "textDocument/publishDiagnostics" {
        return;
    }
    let params: PublishDiagnosticsParams =
        serde_json::from_value(message.params().cloned().unwrap()).unwrap();
    let mut lines: Vec<String> = params.diagnostics.iter().map(describe).collect();
    lines.sort();
    published.insert(params.uri.to_string(), lines);
}

fn describe(diagnostic: &Diagnostic) -> String {
    let code = match &diagnostic.code {
        Some(NumberOrString::Number(number)) => number.to_string(),
        Some(NumberOrString::String(code)) => code.clone(),
        None => "-".to_string(),
    };
    let range = diagnostic.range;
    format!(
        "{code} {}:{}-{}:{} {:?} {}",
        range.start.line,
        range.start.character,
        range.end.line,
        range.end.character,
        diagnostic.severity,
        diagnostic.message
    )
}

struct Lab {
    root: tempfile::TempDir,
    rules: tempfile::TempDir,
    caches: tempfile::TempDir,
    live: Server,
    open: BTreeMap<String, Buffer>,
    fresh_loads: usize,
}

impl Lab {
    async fn unscanned() -> Self {
        let root = tempfile::tempdir().unwrap();
        let rules = tempfile::tempdir().unwrap();
        let caches = tempfile::tempdir().unwrap();
        for (rel, text) in SMALL_WORKSPACE {
            write_file(root.path(), rel, text);
        }
        let live = Server::unscanned(root.path(), &caches.path().join("live"), rules.path()).await;
        Self {
            root,
            rules,
            caches,
            live,
            open: BTreeMap::new(),
            fresh_loads: 0,
        }
    }

    fn uri(&self, rel: &str) -> String {
        path_to_uri(&self.root.path().join(rel))
    }

    async fn apply(&mut self, op: Op) {
        match op {
            Op::Open(rel) => {
                let uri = self.uri(rel);
                let text = std::fs::read_to_string(self.root.path().join(rel)).unwrap();
                let buffer = Buffer { version: 1, text };
                self.live.open(&uri, &buffer).await;
                self.open.insert(uri, buffer);
            }
            Op::Edit(rel, text) => {
                let uri = self.uri(rel);
                let buffer = self.open.get_mut(&uri).expect("an edit needs an open file");
                buffer.version += 1;
                buffer.text = text.to_string();
                self.live.edit(&uri, buffer).await;
            }
            Op::Close(rel) => {
                let uri = self.uri(rel);
                self.open.remove(&uri).expect("a close needs an open file");
                self.live.close(&uri).await;
            }
            Op::Create(rel, text) => {
                write_file(self.root.path(), rel, text);
                self.live.watch(&[], &[self.uri(rel)], Vec::new()).await;
            }
            Op::Modify(rel, text) => {
                write_file(self.root.path(), rel, text);
                self.live.watch(&[self.uri(rel)], &[], Vec::new()).await;
            }
            Op::Delete(rel) => {
                std::fs::remove_file(self.root.path().join(rel)).unwrap();
                self.live.watch(&[], &[], vec![self.uri(rel)]).await;
            }
            Op::Rename(from, to) => {
                std::fs::rename(self.root.path().join(from), self.root.path().join(to)).unwrap();
                let (old, new) = (self.uri(from), self.uri(to));
                self.live.rename(&old, &new).await;
                self.live.watch(&[], &[new], vec![old]).await;
            }
            Op::Rules(version) => {
                std::fs::write(self.rules.path().join("rules.cwt"), version.text()).unwrap();
                self.live.reload_rules(self.rules.path()).await;
            }
        }
    }

    /// What a server started on the current files, rules and open buffers shows.
    async fn fresh_view(&mut self) -> Snapshot {
        self.fresh_loads += 1;
        let cache = self
            .caches
            .path()
            .join(format!("fresh{}", self.fresh_loads));
        let mut fresh = Server::start(self.root.path(), &cache, self.rules.path()).await;
        for (uri, buffer) in &self.open {
            fresh.open(uri, buffer).await;
        }
        fresh.observe(&self.open)
    }
}

fn write_file(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// Applies `ops` in order and, after each, compares the live server with a
/// fresh load of the same inputs. Returns the fresh load's view after each
/// step, so a test can pin that the oracle saw what it was meant to compare.
async fn replay(ops: &[Op]) -> Vec<Snapshot> {
    let mut lab = Lab::unscanned().await;
    lab.apply(Op::Rules(RulesVersion::Full)).await;
    let mut views = Vec::with_capacity(ops.len());
    for (step, op) in ops.iter().enumerate() {
        lab.apply(*op).await;
        let wanted = lab.fresh_view().await;
        assert!(
            wanted.contains_key("instances:effect_def"),
            "the fresh load must index the fixture: {:?}",
            wanted.keys()
        );
        let actual = lab.live.observe(&lab.open);
        let diffs = snapshot_diffs(&actual, &wanted);
        let sequence: Vec<String> = ops[..=step].iter().map(|op| format!("  {op:?}")).collect();
        assert!(
            diffs.is_empty(),
            "the incremental state differs from a fresh load after step {step}\noperations:\n{}\ndifferences:\n{}",
            sequence.join("\n"),
            diffs.join("\n")
        );
        views.push(wanted);
    }
    views
}

/// The diagnostics a view holds for the open file whose path ends with `file`.
fn diagnostics_of<'a>(view: &'a Snapshot, file: &str) -> &'a [String] {
    view.iter()
        .find(|(key, _)| key.starts_with("diagnostics:") && key.ends_with(file))
        .map_or(&[], |(_, lines)| lines.as_slice())
}

#[tokio::test(flavor = "multi_thread")]
async fn edits_match_a_fresh_load() {
    let views = replay(&[
        Op::Open(DEC_A_PATH),
        Op::Open(SE_A_PATH),
        Op::Edit(SE_A_PATH, SE_A_UNKNOWN_KEY),
        Op::Edit(SE_A_PATH, SE_X),
        Op::Edit(SE_A_PATH, SE_A),
    ])
    .await;
    assert!(diagnostics_of(&views[2], "se_a.txt")[0].contains("bogus_key"));
    assert!(diagnostics_of(&views[4], "se_a.txt").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_a_file_with_discarded_edits_matches_a_fresh_load() {
    replay(&[
        Op::Open(SE_A_PATH),
        Op::Open(DEC_A_PATH),
        Op::Edit(SE_A_PATH, SE_X),
        Op::Close(SE_A_PATH),
        Op::Edit(DEC_A_PATH, "dec_a = {\n    requires = se_missing\n}\n"),
        Op::Close(DEC_A_PATH),
    ])
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn watched_creates_and_deletes_match_a_fresh_load() {
    replay(&[
        Op::Open(DEC_A_PATH),
        Op::Create(SE_C_PATH, "se_c = {\n    log = c\n}\n"),
        Op::Delete(SE_C_PATH),
        Op::Create(SE_C_PATH, SE_X),
    ])
    .await;
}

// A watched delete of a definition leaves the alias-key references to it in
// the index (se_b's `se_a = yes`); a fresh load has none.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a watched delete keeps alias-key references to the deleted definition, see report"]
async fn deleting_a_referenced_definition_matches_a_fresh_load() {
    replay(&[Op::Delete(SE_A_PATH)]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn watched_modifications_match_a_fresh_load() {
    replay(&[
        Op::Open(DEC_A_PATH),
        Op::Modify(SE_A_PATH, SE_A_UNKNOWN_KEY),
        Op::Modify(
            SE_B_PATH,
            "se_b = {\n    set_country_flag = flag_other\n}\n",
        ),
        Op::Modify(SE_A_PATH, SE_X),
        Op::Modify(SE_A_PATH, SE_A),
    ])
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn renames_match_a_fresh_load() {
    replay(&[
        Op::Open(DEC_A_PATH),
        Op::Rename(SE_B_PATH, "common/scripted_effects/se_b2.txt"),
        // Out of the effect folder, so its definition leaves the index.
        Op::Rename(SE_A_PATH, "common/scripted_guis/se_a_moved.txt"),
        Op::Rename("common/scripted_guis/se_a_moved.txt", SE_A_PATH),
    ])
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rules_reloads_match_a_fresh_load() {
    let views = replay(&[
        Op::Open(SE_A_PATH),
        Op::Rules(RulesVersion::Reduced),
        Op::Rules(RulesVersion::Full),
    ])
    .await;
    assert!(diagnostics_of(&views[0], "se_a.txt").is_empty());
    assert!(diagnostics_of(&views[1], "se_a.txt")[0].contains("log"));
    assert!(diagnostics_of(&views[2], "se_a.txt").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn edits_before_first_checkout_match_a_fresh_load() {
    let mut lab = Lab::unscanned().await;
    lab.live.backend.set_ruleset(RuleSet::new());
    lab.apply(Op::Open(SE_A_PATH)).await;
    lab.apply(Op::Edit(SE_A_PATH, SE_A_UNKNOWN_KEY)).await;
    lab.apply(Op::Rules(RulesVersion::Full)).await;
    let fresh = lab.fresh_view().await;
    assert!(diagnostics_of(&fresh, "se_a.txt")[0].contains("bogus_key"));
    assert_same(&lab.live.observe(&lab.open), &fresh, "first checkout");
}

#[tokio::test(flavor = "multi_thread")]
async fn rules_reload_reindexes_open_files() {
    replay(&[
        Op::Open(DEC_A_PATH),
        Op::Rules(RulesVersion::Reduced),
        Op::Edit(DEC_A_PATH, "unsaved = { requires = se_a }\n"),
        Op::Rules(RulesVersion::Full),
    ])
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mixed_editor_and_watcher_events_match_a_fresh_load() {
    replay(&[
        Op::Open(DEC_A_PATH),
        Op::Edit(DEC_A_PATH, "dec_a = {\n    requires = se_b\n}\n"),
        Op::Delete(SE_B_PATH),
        Op::Create(SE_B_PATH, SE_B),
        Op::Close(DEC_A_PATH),
        Op::Rename(SE_A_PATH, "common/scripted_effects/se_a2.txt"),
        Op::Rules(RulesVersion::Reduced),
        Op::Open("common/scripted_effects/se_a2.txt"),
        Op::Edit("common/scripted_effects/se_a2.txt", SE_A_UNKNOWN_KEY),
        Op::Rules(RulesVersion::Full),
        Op::Close("common/scripted_effects/se_a2.txt"),
    ])
    .await;
}
