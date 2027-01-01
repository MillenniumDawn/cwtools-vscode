//! Hands the edits of a command over the whole workspace to the editor.

use std::collections::HashMap;

use tower_lsp::lsp_types::*;

use crate::command_progress::CommandProgress;
use crate::{Backend, FileTextSnapshot};

/// The most files in one edit. The editor opens all of them at once, and with the user's own tabs
/// they have to stay under [`crate::state::MAX_OPEN_DOCUMENTS`].
const FILES_PER_EDIT: usize = 50;

/// What was left out because the file changed after its edits were computed.
#[derive(Default)]
pub(crate) struct LeftOut {
    pub(crate) files: usize,
    pub(crate) edits: usize,
}

impl Backend {
    /// Applies `changes` in one or more edits. `Err` says why it stopped and how far it got.
    pub(crate) async fn apply_workspace_changes(
        &self,
        changes: HashMap<Url, Vec<TextEdit>>,
        snapshots: &HashMap<String, FileTextSnapshot>,
        progress: &CommandProgress,
    ) -> Result<LeftOut, String> {
        let document_changes = self
            .state
            .workspace_edit_document_changes
            .load(std::sync::atomic::Ordering::Relaxed);
        let total = changes.len();
        let mut files: Vec<_> = changes.into_iter().collect();
        files.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        let mut files = files.into_iter();
        let mut changed = 0;
        let mut left_out = LeftOut::default();
        for edits_left in (1..=total.div_ceil(FILES_PER_EDIT)).rev() {
            if progress.is_cancelled() {
                return Err(stopped("Cancelled", changed, total));
            }
            progress.report_files(total - files.len(), total).await;
            // An even split: VS Code saves the files of an edit only when there are several.
            let size = files.len().div_ceil(edits_left);
            let part: Vec<_> = files.by_ref().take(size).collect();
            let uris: Vec<String> = part.iter().map(|(uri, _)| uri.to_string()).collect();
            let current = self.file_text_snapshots_for(&uris).await;
            let hash = |texts: &HashMap<String, FileTextSnapshot>, uri: &Url| {
                texts.get(uri.as_str()).map(|text| text.content_hash)
            };
            let (part, stale): (Vec<_>, Vec<_>) = part
                .into_iter()
                .partition(|(uri, _)| hash(&current, uri) == hash(snapshots, uri));
            left_out.files += stale.len();
            left_out.edits += stale.iter().map(|(_, edits)| edits.len()).sum::<usize>();
            if part.is_empty() {
                continue;
            }
            let part_len = part.len();
            let edit = workspace_edit_for_snapshots(part, &current, document_changes);
            // The reply has to outlive this handler: tower-lsp panics when a
            // server→client request future is dropped before the client answers
            // (#675), and executeCommand handlers are cancellable.
            let client = self.client.clone();
            let applied =
                crate::scan::detached_client_request(async move { client.apply_edit(edit).await })
                    .await;
            let reason = match applied {
                Some(Ok(response)) if response.applied => {
                    changed += part_len;
                    continue;
                }
                Some(Ok(response)) => response.failure_reason,
                Some(Err(error)) => Some(error.to_string()),
                None => None,
            };
            let mut why = "The client rejected the workspace edit".to_string();
            if let Some(reason) = reason {
                why.push_str(&format!(": {reason}"));
            }
            return Err(stopped(&why, changed, total));
        }
        Ok(left_out)
    }
}

/// Why a command stopped, and what it had changed by then.
pub(crate) fn stopped(why: &str, changed: usize, total: usize) -> String {
    if changed == 0 {
        format!("{why}; no files were changed.")
    } else {
        format!("{why}; {changed} of {total} file(s) were changed.")
    }
}

fn workspace_edit_for_snapshots(
    changes: impl IntoIterator<Item = (Url, Vec<TextEdit>)>,
    snapshots: &HashMap<String, FileTextSnapshot>,
    document_changes: bool,
) -> WorkspaceEdit {
    if document_changes {
        let edits = changes
            .into_iter()
            .map(|(uri, edits)| TextDocumentEdit {
                text_document: OptionalVersionedTextDocumentIdentifier {
                    version: snapshots.get(uri.as_str()).and_then(|s| s.version),
                    uri,
                },
                edits: edits.into_iter().map(OneOf::Left).collect(),
            })
            .collect();
        WorkspaceEdit {
            changes: None,
            document_changes: Some(DocumentChanges::Edits(edits)),
            change_annotations: None,
        }
    } else {
        WorkspaceEdit {
            changes: Some(changes.into_iter().collect()),
            document_changes: None,
            change_annotations: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_edit_for_snapshots_uses_captured_versions() {
        let uri: Url = "file:///a.txt".parse().unwrap();
        let mut changes = HashMap::new();
        changes.insert(
            uri.clone(),
            vec![TextEdit {
                range: Range::new(Position::new(0, 0), Position::new(0, 4)),
                new_text: "X".to_string(),
            }],
        );
        let mut snapshots = HashMap::new();
        snapshots.insert(
            uri.to_string(),
            crate::FileTextSnapshot {
                text: "aaaa\n".into(),
                version: Some(7),
                content_hash: 0,
            },
        );

        let edit = workspace_edit_for_snapshots(changes, &snapshots, true);
        let Some(DocumentChanges::Edits(edits)) = edit.document_changes else {
            panic!("expected versioned document changes");
        };
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].text_document.uri, uri);
        assert_eq!(edits[0].text_document.version, Some(7));
        assert!(edit.changes.is_none());
    }
}
