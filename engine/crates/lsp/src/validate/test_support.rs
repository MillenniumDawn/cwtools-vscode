use super::*;
use std::sync::Arc;

use crate::state::ParsedDoc;
use crate::testing::test_backend;
use cwtools_parser::parser::parse_string;
use cwtools_string_table::string_table::StringTable;
use futures_util::FutureExt;
use futures_util::stream::StreamExt;

pub(super) fn open_stale_publication_doc(backend: &Backend, uri: &str, text: &str) {
    backend
        .state
        .documents
        .lock()
        .open(
            uri.to_string(),
            ParsedDoc {
                version: 1,
                text: Arc::from(text),
                ast: None,
                ast_version: None,
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();
}

pub(super) fn backend_with_ignore(patterns: Vec<String>, workspace_uri: Option<&str>) -> Backend {
    let backend = test_backend();
    {
        let mut cfg = backend.state.config.write();
        cfg.ignore_file_patterns = patterns;
        if let Some(ws) = workspace_uri {
            cfg.workspace_prefix = Some(crate::paths::workspace_prefix_of(ws));
            if let Some(path) = crate::access::file_uri_to_path(ws) {
                if let Ok(canonical) = std::fs::canonicalize(&path) {
                    cfg.workspace_roots = vec![canonical.clone()];
                    cfg.refresh_roots();
                } else {
                    cfg.workspace_roots = vec![path];
                    cfg.refresh_roots();
                }
            }
        }
    }
    backend
}

/// Like `backend_with_ignore`, but the client has passed the `initialize`
/// handshake.
pub(super) async fn handshaken_backend_with_workspace(
    workspace_uri: &str,
) -> (Backend, tower_lsp::ClientSocket) {
    let state = backend_with_ignore(Vec::new(), Some(workspace_uri)).state;
    crate::testing::handshaken_backend_for(state).await
}

pub(super) fn backend_with_ignore_and_dirs(
    file_patterns: Vec<String>,
    dir_patterns: Vec<String>,
    workspace_uri: Option<&str>,
) -> Backend {
    let backend = backend_with_ignore(file_patterns, workspace_uri);
    {
        let mut cfg = backend.state.config.write();
        cfg.ignore_dir_patterns = dir_patterns;
    }
    backend
}

/// Install a filepath rule and open the supplied document under the workspace.
pub(super) fn open_filepath_document(
    backend: &Backend,
    workspace: &std::path::Path,
    doc_text: String,
) -> String {
    let table = StringTable::new();
    let parsed = parse_string(
        "spriteType = {\n    texturefile = filepath[gfx/]\n}\ntypes = {\n    type[spriteType] = {\n        path = \"gfx\"\n    }\n}\n",
        &table,
    );
    let ruleset = cwtools_rules::rules_converter::ast_to_ruleset(&parsed, &table);
    backend.state.rules.write().ruleset = Some(Arc::new(ruleset));
    let doc_uri = Url::from_file_path(workspace.join("gfx/ref.gfx"))
        .unwrap()
        .to_string();
    // Parse like `parse_and_validate` does, so string ids resolve through the shared table.
    let doc_ast = parse_string(&doc_text, &backend.state.string_table);
    backend
        .state
        .documents
        .lock()
        .open(
            doc_uri.clone(),
            crate::state::ParsedDoc {
                version: 1,
                text: Arc::from(doc_text),
                ast: Some(Arc::new(doc_ast)),
                ast_version: Some(1),
                ast_source_bytes: 0,
                loc_cache: None,
            },
        )
        .unwrap();
    doc_uri
}

/// A `should_be_used` type, so validation installs tracked `<thing>` uses.
pub(super) const TRACKING_RULES: &str = r#"
types = {
    type[thing] = { path = "game/common/things" should_be_used = yes }
    type[user] = { path = "game/common/users" }
}
thing = { x = scalar }
user = { uses = <thing> }
"#;

pub(super) fn tracking_ruleset() -> RuleSet {
    let table = cwtools_string_table::string_table::StringTable::new();
    cwtools_rules::rules_converter::ast_to_ruleset(&parse_string(TRACKING_RULES, &table), &table)
}

/// The tracked type uses installed for `uri`, by instance name.
pub(super) fn installed_use_names(backend: &Backend, uri: &str) -> Vec<String> {
    let store = backend.state.type_uses.read();
    let Some(uses) = store.get(uri) else {
        return Vec::new();
    };
    let mut names: Vec<String> = uses
        .changed_names(&UsedInstances::default())
        .into_iter()
        .collect();
    names.sort();
    names
}

pub(super) fn drain_publication_versions(socket: &mut tower_lsp::ClientSocket) -> Vec<Option<i32>> {
    let mut versions = Vec::new();
    while let Some(Some(message)) = socket.next().now_or_never() {
        if message.method() == "textDocument/publishDiagnostics" {
            let params: PublishDiagnosticsParams =
                serde_json::from_value(message.params().cloned().unwrap()).unwrap();
            versions.push(params.version);
        }
    }
    versions
}

/// Run `step` to its end and return the diagnostics `uri` shows then.
pub(super) async fn shown_after(
    socket: &mut tower_lsp::ClientSocket,
    uri: &str,
    step: impl Future<Output = ()>,
) -> Vec<Diagnostic> {
    let mut shown = None;
    let mut keep = |message: tower_lsp::jsonrpc::Request| {
        if message.method() == "textDocument/publishDiagnostics" {
            let params: PublishDiagnosticsParams =
                serde_json::from_value(message.params().cloned().unwrap()).unwrap();
            if params.uri.as_str() == uri {
                shown = Some(params.diagnostics);
            }
        }
    };
    tokio::pin!(step);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            tokio::select! {
                () = &mut step => break,
                message = socket.next() => keep(message.unwrap()),
            }
        }
    })
    .await
    .expect("the step must finish");
    while let Some(Some(message)) = socket.next().now_or_never() {
        keep(message);
    }
    shown.expect("the step must publish diagnostics")
}
