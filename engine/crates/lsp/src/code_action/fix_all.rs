use std::collections::HashMap;

use tower_lsp::lsp_types::*;

use cwtools_parser::fix::{SpanEdit, plan_file_edits};
use cwtools_validation::inline_ignore::preserves_comments;

use crate::Backend;
use crate::format::workspace_edit_for_snapshots;

use super::payload::source_range_to_lsp;

struct PlannedFileFixes {
    uri: String,
    kept: Vec<SpanEdit>,
    skipped: usize,
}

/// Consumes the edit lists, so each file's edits are planned without a copy.
/// `text_of` borrows a file's current text; a URI without one is dropped.
fn plan_workspace_fixes<'a>(
    snapshot: HashMap<String, Vec<(String, SpanEdit)>>,
    text_of: impl Fn(&str) -> Option<&'a str>,
) -> Vec<PlannedFileFixes> {
    snapshot
        .into_iter()
        .filter_map(|(uri, mut entries)| {
            let text = text_of(&uri)?;
            let safe = preserves_comments(text);
            entries.retain(|(_, edit)| safe(edit));
            let (kept, skipped) = plan_file_edits(text, entries);
            Some(PlannedFileFixes {
                uri,
                kept,
                skipped: skipped.len(),
            })
        })
        .collect()
}

/// The `workspace/applyEdit` `changes` map for every file with at least one surviving
/// edit, converted to LSP `TextEdit`s with the negotiated encoding against each file's
/// own text. A URI that fails to parse is dropped rather than panicking.
fn workspace_edit_changes<'a>(
    planned: Vec<PlannedFileFixes>,
    text_of: impl Fn(&str) -> Option<&'a str>,
    encoding: &PositionEncodingKind,
) -> HashMap<Url, Vec<TextEdit>> {
    let mut changes = HashMap::new();
    for pf in planned {
        if pf.kept.is_empty() {
            continue;
        }
        let Ok(uri) = Url::parse(&pf.uri) else {
            continue;
        };
        let text = text_of(&pf.uri).unwrap_or("");
        let lines = crate::lines::DocLines::new(text, encoding.clone());
        let edits: Vec<TextEdit> = pf
            .kept
            .into_iter()
            .map(|e| TextEdit {
                range: source_range_to_lsp(e.range, &lines),
                new_text: e.replacement,
            })
            .collect();
        changes.insert(uri, edits);
    }
    changes
}

fn outside_workspace_summary(refused: usize) -> String {
    format!("Skipped {refused} file(s) with auto-fixable problems: they are outside the workspace.")
}

fn fixable_edits_match(
    expected: &crate::FixableEdits,
    current: Option<&crate::FileTextSnapshot>,
) -> bool {
    let Some(current) = current else {
        return false;
    };
    expected.version.map_or_else(
        || {
            expected
                .content_hash
                .is_some_and(|hash| hash == current.content_hash)
        },
        |version| {
            current.version == Some(version)
                && expected
                    .content_hash
                    .is_some_and(|hash| hash == current.content_hash)
        },
    )
}

fn fix_all_workspace_summary(
    edits_applied: usize,
    files_changed: usize,
    skipped_stale: usize,
    skipped_overlapping: usize,
    skipped_outside: usize,
) -> String {
    let mut msg = format!("Applied {edits_applied} fix(es) across {files_changed} file(s)");
    let skipped = skipped_stale + skipped_overlapping;
    if skipped > 0 {
        let reason = match (skipped_stale > 0, skipped_overlapping > 0) {
            (true, true) => format!("{skipped_stale} stale, {skipped_overlapping} overlapping"),
            (true, false) => "stale".to_string(),
            (false, true) => "overlapping".to_string(),
            (false, false) => unreachable!(),
        };
        msg.push_str(&format!("; {skipped} skipped ({reason})"));
    }
    if skipped_outside > 0 {
        msg.push_str(&format!(
            "; {skipped_outside} file(s) skipped (outside workspace)"
        ));
    }
    msg
}

impl Backend {
    pub(crate) async fn fix_all_workspace_impl(&self) -> String {
        let mut snapshot = self.state.fixable_edits.lock().clone();
        if snapshot.is_empty() {
            return "No auto-fixable problems in the workspace.".to_string();
        }

        // The edit boundary is workspace-only and performs synchronous canonicalization,
        // so keep it off the request worker too (#160).
        let edit_roots = self.state.config.read().editable_roots.clone();
        let candidate_uris: Vec<String> = snapshot.keys().cloned().collect();
        let editable = tokio::task::spawn_blocking(move || {
            candidate_uris
                .into_iter()
                .filter(|uri| crate::access::editable_path(uri, &edit_roots).is_ok())
                .collect::<std::collections::HashSet<_>>()
        })
        .await
        .unwrap_or_default();
        let fixable = snapshot.len();
        snapshot.retain(|uri, _| editable.contains(uri));
        let refused = fixable - snapshot.len();
        if snapshot.is_empty() {
            return outside_workspace_summary(refused);
        }

        let uris: Vec<String> = snapshot.keys().cloned().collect();
        let current = self.file_text_snapshots_for(&uris).await;
        let mut stale_entries = Vec::new();
        snapshot.retain(|uri, expected| {
            let matches = fixable_edits_match(expected, current.get(uri));
            if !matches {
                stale_entries.push((uri.clone(), expected.clone()));
            }
            matches
        });
        let skipped_stale: usize = stale_entries
            .iter()
            .map(|(_, entry)| entry.entries.len())
            .sum();
        if !stale_entries.is_empty() {
            let mut store = self.state.fixable_edits.lock();
            for (uri, expected) in stale_entries {
                if store.get(&uri) == Some(&expected) {
                    store.remove(&uri);
                }
            }
        }
        if snapshot.is_empty() {
            return fix_all_workspace_summary(0, 0, skipped_stale, 0, refused);
        }

        let edits_snapshot: HashMap<String, Vec<(String, SpanEdit)>> = snapshot
            .into_iter()
            .map(|(uri, entry)| (uri, entry.entries))
            .collect();
        // Borrow the captured texts; the snapshots stay whole for the version
        // checks in the workspace edit.
        let text_of = |uri: &str| current.get(uri).map(|snapshot| &*snapshot.text);
        let planned = plan_workspace_fixes(edits_snapshot, text_of);
        let encoding = self.state.config.read().position_encoding.clone();
        let skipped_overlapping: usize = planned.iter().map(|pf| pf.skipped).sum();
        let changes = workspace_edit_changes(planned, text_of, &encoding);
        if changes.is_empty() {
            if skipped_stale > 0 || skipped_overlapping > 0 {
                return fix_all_workspace_summary(
                    0,
                    0,
                    skipped_stale,
                    skipped_overlapping,
                    refused,
                );
            }
            return "No auto-fixable problems in the workspace.".to_string();
        }
        let edits_applied: usize = changes.values().map(Vec::len).sum();
        let files_changed = changes.len();
        let document_changes = self
            .state
            .workspace_edit_document_changes
            .load(std::sync::atomic::Ordering::Relaxed);
        let edit = workspace_edit_for_snapshots(changes, &current, document_changes);
        // The reply has to outlive this handler: tower-lsp panics when a
        // server→client request future is dropped before the client answers
        // (#675), and executeCommand handlers are cancellable.
        let client = self.client.clone();
        let applied =
            crate::scan::detached_client_request(async move { client.apply_edit(edit).await })
                .await;
        match applied {
            Some(Ok(resp)) if resp.applied => fix_all_workspace_summary(
                edits_applied,
                files_changed,
                skipped_stale,
                skipped_overlapping,
                refused,
            ),
            Some(Ok(resp)) => format!(
                "The client rejected the workspace edit{}.",
                resp.failure_reason
                    .map(|r| format!(": {r}"))
                    .unwrap_or_default()
            ),
            Some(Err(e)) => format!("The client rejected the workspace edit: {e}"),
            None => "The client rejected the workspace edit.".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cwtools_parser::ast::{SourcePos, SourceRange};

    fn range(sl: u32, sc: u16, el: u32, ec: u16) -> SourceRange {
        SourceRange {
            start: SourcePos { line: sl, col: sc },
            end: SourcePos { line: el, col: ec },
        }
    }

    fn span(sl: u32, sc: u16, el: u32, ec: u16, repl: &str) -> SpanEdit {
        SpanEdit {
            range: range(sl, sc, el, ec),
            replacement: repl.to_string(),
        }
    }

    #[test]
    fn plan_workspace_fixes_drops_uris_with_no_readable_text() {
        let mut snapshot = HashMap::new();
        snapshot.insert(
            "file:///a.txt".to_string(),
            vec![("CW253".to_string(), span(1, 0, 1, 4, "X"))],
        );
        snapshot.insert(
            "file:///unreadable.txt".to_string(),
            vec![("CW253".to_string(), span(1, 0, 1, 4, "X"))],
        );
        let mut texts = HashMap::new();
        texts.insert("file:///a.txt".to_string(), "aaaa bbbb\n".to_string());
        let planned = plan_workspace_fixes(snapshot, |uri| texts.get(uri).map(String::as_str));
        assert_eq!(planned.len(), 1, "the unreadable URI is dropped");
        assert_eq!(planned[0].uri, "file:///a.txt");
        assert_eq!(planned[0].kept.len(), 1);
        assert_eq!(planned[0].skipped, 0);
    }

    #[test]
    fn plan_workspace_fixes_reports_overlap_skips_per_file() {
        let mut snapshot = HashMap::new();
        snapshot.insert(
            "file:///a.txt".to_string(),
            vec![
                ("A".to_string(), span(1, 0, 1, 6, "X")),
                ("B".to_string(), span(1, 5, 1, 9, "Y")),
            ],
        );
        let mut texts = HashMap::new();
        texts.insert("file:///a.txt".to_string(), "aaaa bbbb\n".to_string());
        let planned = plan_workspace_fixes(snapshot, |uri| texts.get(uri).map(String::as_str));
        assert_eq!(planned.len(), 1);
        assert_eq!(planned[0].kept.len(), 1);
        assert_eq!(planned[0].skipped, 1);
    }

    #[test]
    fn workspace_edit_changes_skips_files_with_nothing_kept() {
        let planned = vec![
            PlannedFileFixes {
                uri: "file:///a.txt".to_string(),
                kept: vec![SpanEdit {
                    range: range(1, 0, 1, 4),
                    replacement: "X".to_string(),
                }],
                skipped: 0,
            },
            PlannedFileFixes {
                uri: "file:///b.txt".to_string(),
                kept: Vec::new(),
                skipped: 1,
            },
        ];
        let mut texts = HashMap::new();
        texts.insert("file:///a.txt".to_string(), "aaaa bbbb\n".to_string());
        texts.insert("file:///b.txt".to_string(), "cccc\n".to_string());
        let changes = workspace_edit_changes(
            planned,
            |uri| texts.get(uri).map(String::as_str),
            &PositionEncodingKind::UTF16,
        );
        assert_eq!(changes.len(), 1, "only the file with a surviving edit");
        let uri: Url = "file:///a.txt".parse().unwrap();
        assert_eq!(changes[&uri][0].new_text, "X");
    }

    /// Planning against the borrowed snapshot text gives the same edits as
    /// planning against an owned copy, with multibyte text and CRLF.
    #[test]
    fn planning_from_borrowed_snapshots_matches_owned_text() {
        let text = "\u{e9}t\u{e9} = \u{1F600}bbb\r\nx = y\r\n";
        let edits = || {
            let mut snapshot = HashMap::new();
            snapshot.insert(
                "file:///a.txt".to_string(),
                vec![
                    ("A".to_string(), span(1, 6, 1, 10, "X")),
                    ("B".to_string(), span(1, 7, 1, 9, "overlap")),
                    ("C".to_string(), span(2, 4, 2, 5, "z\u{e9}")),
                ],
            );
            snapshot
        };
        let snapshots: HashMap<String, crate::FileTextSnapshot> = [(
            "file:///a.txt".to_string(),
            crate::FileTextSnapshot {
                text: std::sync::Arc::from(text),
                version: Some(3),
                content_hash: 0,
            },
        )]
        .into();
        let owned: HashMap<String, String> =
            [("file:///a.txt".to_string(), text.to_string())].into();
        let borrowed = |uri: &str| snapshots.get(uri).map(|s| &*s.text);
        let copied = |uri: &str| owned.get(uri).map(String::as_str);
        for encoding in [PositionEncodingKind::UTF8, PositionEncodingKind::UTF16] {
            let from_snapshot = plan_workspace_fixes(edits(), borrowed);
            let from_copy = plan_workspace_fixes(edits(), copied);
            assert_eq!(from_snapshot[0].skipped, from_copy[0].skipped);
            assert_eq!(from_snapshot[0].skipped, 1);
            assert_eq!(
                workspace_edit_changes(from_snapshot, borrowed, &encoding),
                workspace_edit_changes(from_copy, copied, &encoding)
            );
        }
    }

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

    #[test]
    fn fix_all_workspace_summary_wording() {
        assert_eq!(
            fix_all_workspace_summary(3, 2, 0, 0, 0),
            "Applied 3 fix(es) across 2 file(s)"
        );
        assert_eq!(
            fix_all_workspace_summary(3, 2, 0, 1, 0),
            "Applied 3 fix(es) across 2 file(s); 1 skipped (overlapping)"
        );
        assert_eq!(
            fix_all_workspace_summary(3, 2, 0, 0, 1),
            "Applied 3 fix(es) across 2 file(s); 1 file(s) skipped (outside workspace)"
        );
    }

    #[test]
    fn fix_all_workspace_rejects_stale_versions_and_content() {
        let edit = SpanEdit {
            range: range(1, 0, 1, 4),
            replacement: "X".to_string(),
        };
        let versioned = crate::FixableEdits {
            entries: vec![("CW281".to_string(), edit.clone())],
            version: Some(1),
            content_hash: Some(7),
        };
        let open_v2 = crate::FileTextSnapshot {
            text: "aaaa\n".into(),
            version: Some(2),
            content_hash: 7,
        };
        assert!(!fixable_edits_match(&versioned, Some(&open_v2)));
        let unchanged_versioned = crate::FileTextSnapshot {
            text: "aaaa\n".into(),
            version: Some(1),
            content_hash: 7,
        };
        assert!(fixable_edits_match(&versioned, Some(&unchanged_versioned)));
        let reopened_same_version = crate::FileTextSnapshot {
            text: "bbbb\n".into(),
            version: Some(1),
            content_hash: 8,
        };
        assert!(!fixable_edits_match(
            &versioned,
            Some(&reopened_same_version)
        ));

        let closed = crate::FixableEdits {
            entries: vec![("CW281".to_string(), edit)],
            version: None,
            content_hash: Some(7),
        };
        let changed = crate::FileTextSnapshot {
            text: "bbbb\n".into(),
            version: None,
            content_hash: 8,
        };
        assert!(!fixable_edits_match(&closed, Some(&changed)));
        let unchanged = crate::FileTextSnapshot {
            content_hash: 7,
            ..changed
        };
        assert!(fixable_edits_match(&closed, Some(&unchanged)));
    }

    #[test]
    fn outside_workspace_summary_does_not_claim_there_is_nothing_to_fix() {
        let msg = outside_workspace_summary(2);
        assert_eq!(
            msg,
            "Skipped 2 file(s) with auto-fixable problems: they are outside the workspace."
        );
        assert!(!msg.contains("No auto-fixable problems"));
    }
}
