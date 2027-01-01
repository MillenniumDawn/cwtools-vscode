use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;

use cwtools_parser::ast::SourcePos;
use cwtools_parser::fix::{EOF_POS, SpanEdit};
use cwtools_parser::format::{
    FormatRefusal, format_edits, format_edits_from_formatted_text, format_range_edits, format_text,
};

use crate::Backend;
use crate::command_progress::CommandProgress;
use crate::lines::DocLines;
use crate::paths::{lsp_pos_to_source_in_text, path_to_uri, uri_to_path_str};
use crate::workspace_edit::stopped;

enum DiscoverOutcome {
    Cancelled,
    Failed(String),
    Files(Vec<cwtools_file_manager::file_manager::DiscoveredFile>),
}

async fn hold_format_for_tests(progress: &CommandProgress) {
    let Ok(gate) = std::env::var("CWTOOLS_FORMAT_HOLD_FILE") else {
        return;
    };
    if let Ok(ready) = std::env::var("CWTOOLS_FORMAT_HOLD_READY_FILE") {
        let _ = std::fs::write(ready, b"held");
    }
    let gate = PathBuf::from(gate);
    while tokio::fs::try_exists(&gate).await.unwrap_or(false) {
        if progress.is_cancelled() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

/// Localisation is not Paradox script: the script formatter would strip the
/// indent of every key and drop its blank lines.
fn not_script(uri: &str) -> bool {
    crate::paths::has_loc_ext(uri)
}

impl Backend {
    pub(crate) async fn formatting_impl(
        &self,
        params: DocumentFormattingParams,
    ) -> Result<Option<Vec<TextEdit>>> {
        let uri = params.text_document.uri.to_string();
        if not_script(&uri) {
            return Ok(None);
        }
        let Some(text) = self.file_text_for(&uri).await else {
            return Ok(None);
        };
        let opts = self
            .state
            .config
            .read()
            .formatting
            .with_editor(params.options.tab_size, params.options.insert_spaces);
        let table = self.state.string_table.clone();
        let edits = tokio::task::block_in_place(|| format_edits(&text, &table, &opts));
        let edits = self.edits_or_refusal_notice(edits, &uri).await;
        Ok(text_edits_or_none(&edits, &text, &self.position_encoding()))
    }

    /// Only parse errors have a diagnostic, so any other refusal has to say so itself.
    async fn edits_or_refusal_notice(
        &self,
        edits: std::result::Result<Vec<SpanEdit>, FormatRefusal>,
        uri: &str,
    ) -> Vec<SpanEdit> {
        match edits {
            Ok(edits) => {
                self.state.clear_format_refusal(uri);
                edits
            }
            Err(FormatRefusal::ParseErrors) => Vec::new(),
            Err(refusal) => {
                let message = format!(
                    "CWTools: did not format {}: {refusal}.",
                    uri_to_path_str(uri)
                );
                if self.state.record_format_refusal(uri, refusal) {
                    self.client
                        .show_message(MessageType::WARNING, message.clone())
                        .await;
                }
                self.client.log_message(MessageType::WARNING, message).await;
                Vec::new()
            }
        }
    }

    pub(crate) async fn range_formatting_impl(
        &self,
        params: DocumentRangeFormattingParams,
    ) -> Result<Option<Vec<TextEdit>>> {
        let uri = params.text_document.uri.to_string();
        if not_script(&uri) {
            return Ok(None);
        }
        let Some(text) = self.file_text_for(&uri).await else {
            return Ok(None);
        };
        let encoding = self.position_encoding();
        let opts = self
            .state
            .config
            .read()
            .formatting
            .with_editor(params.options.tab_size, params.options.insert_spaces);
        let (sl, sc) = lsp_pos_to_source_in_text(&text, params.range.start, &encoding);
        let (el, ec) = lsp_pos_to_source_in_text(&text, params.range.end, &encoding);
        let range = cwtools_parser::ast::SourceRange {
            start: SourcePos { line: sl, col: sc },
            end: SourcePos { line: el, col: ec },
        };
        let table = self.state.string_table.clone();
        let edits = tokio::task::block_in_place(|| format_range_edits(&text, &table, &opts, range));
        let edits = self.edits_or_refusal_notice(edits, &uri).await;
        Ok(text_edits_or_none(&edits, &text, &encoding))
    }

    pub(crate) async fn format_workspace_impl(&self, token: Option<ProgressToken>) -> String {
        let progress = CommandProgress::begin(self, token, "CWTools: Format workspace", true).await;
        let message = self.format_workspace(&progress).await;
        progress.finish(Some(message.clone())).await;
        message
    }

    async fn format_workspace(&self, progress: &CommandProgress) -> String {
        let cancelled = || stopped("Cancelled", 0, 0);
        hold_format_for_tests(progress).await;
        if progress.is_cancelled() {
            return cancelled();
        }

        let snapshot = {
            let cfg = self.state.config.read();
            cfg.workspace_uri.as_ref().map(|uri| {
                (
                    PathBuf::from(uri_to_path_str(uri)),
                    cfg.ignore_file_patterns.clone(),
                    cfg.ignore_dir_patterns.clone(),
                    cfg.formatting,
                    cfg.position_encoding.clone(),
                    cfg.editable_roots.clone(),
                )
            })
        };
        let Some((root_path, extra_file_globs, extra_dir_globs, formatting, encoding, edit_roots)) =
            snapshot
        else {
            return "No workspace folder.".to_string();
        };
        let ruleset = self.state.rules.read().ruleset.clone();
        let cancel = progress.cancel_flag();

        let discovered = tokio::task::spawn_blocking(move || {
            if cancel.is_cancelled() {
                return DiscoverOutcome::Cancelled;
            }
            let mut fm_config =
                cwtools_driver::workspace_discovery_config(&root_path, ruleset.as_deref());
            fm_config
                .exclude_patterns
                .extend(extra_file_globs.iter().cloned());
            fm_config
                .exclude_dir_patterns
                .extend(extra_dir_globs.iter().cloned());
            match cwtools_driver::discover_workspace_files(fm_config) {
                Ok(files) => DiscoverOutcome::Files(files),
                Err(error) => DiscoverOutcome::Failed(error.to_string()),
            }
        })
        .await;
        let files = match discovered {
            Ok(DiscoverOutcome::Files(files)) => files,
            Ok(DiscoverOutcome::Cancelled) => return cancelled(),
            Ok(DiscoverOutcome::Failed(error)) => {
                return format!("Workspace discovery failed: {error}");
            }
            Err(_) => return "Workspace discovery failed.".to_string(),
        };

        let mut uris: Vec<String> = Vec::new();
        for file in &files {
            let uri = path_to_uri(&file.path);
            if crate::access::editable_path(&uri, &edit_roots).is_ok() {
                uris.push(uri);
            }
        }
        if uris.is_empty() {
            return "No files needed formatting.".to_string();
        }

        let snapshots = self.file_text_snapshots_for(&uris).await;
        if progress.is_cancelled() {
            return cancelled();
        }

        let table = self.state.string_table.clone();
        let cancel = progress.cancel_flag();
        let planned = tokio::task::spawn_blocking(move || {
            let mut skipped = 0usize;
            let mut refused: Vec<String> = Vec::new();
            let mut changed: Vec<(String, Arc<str>, Vec<SpanEdit>)> = Vec::new();
            for uri in uris {
                if cancel.is_cancelled() {
                    return None;
                }
                let Some(snapshot) = snapshots.get(&uri) else {
                    skipped += 1;
                    continue;
                };
                match format_text(&snapshot.text, &table, &formatting) {
                    Err(FormatRefusal::ParseErrors) => skipped += 1,
                    Err(refusal) => {
                        refused.push(format!("{}: {refusal}", uri_to_path_str(&uri)));
                    }
                    Ok(formatted) => {
                        let edits = format_edits_from_formatted_text(&snapshot.text, formatted);
                        if !edits.is_empty() {
                            changed.push((uri, snapshot.text.clone(), edits));
                        }
                    }
                }
            }
            Some((changed, skipped, refused, snapshots))
        })
        .await
        .ok()
        .flatten();

        let Some((changed, skipped, refused, snapshots)) = planned else {
            return cancelled();
        };
        for file in &refused {
            self.client
                .log_message(
                    MessageType::WARNING,
                    format!("CWTools: did not format {file}"),
                )
                .await;
        }

        let mut changes: HashMap<Url, Vec<TextEdit>> = HashMap::new();
        for (uri, text, edits) in &changed {
            let Ok(url) = Url::parse(uri) else { continue };
            let lines = DocLines::new(text, encoding.clone());
            let mapped: Vec<TextEdit> =
                edits.iter().map(|e| span_to_text_edit(e, &lines)).collect();
            changes.insert(url, mapped);
        }
        let note = skipped_note(skipped, refused.len(), 0);
        if changes.is_empty() {
            return format!("No files needed formatting{note}.");
        }
        let files_changed = changes.len();
        match self
            .apply_workspace_changes(changes, &snapshots, progress)
            .await
        {
            Ok(left_out) => format!(
                "Formatted {} file(s){}",
                files_changed - left_out.files,
                skipped_note(skipped, refused.len(), left_out.files)
            ),
            Err(stopped) => stopped,
        }
    }

    /// The encoding the client negotiated at `initialize`, which every published
    /// column is measured in. Cloned out of the config so no handler holds the
    /// read guard while it converts positions.
    pub(crate) fn position_encoding(&self) -> PositionEncodingKind {
        self.state.config.read().position_encoding.clone()
    }
}

fn skipped_note(parse_errors: usize, refused: usize, changed: usize) -> String {
    [
        (parse_errors, "parse errors"),
        (refused, "listed in the output"),
        (changed, "changed meanwhile"),
    ]
    .iter()
    .filter(|(files, _)| *files > 0)
    .map(|(files, why)| format!("; skipped {files} ({why})"))
    .collect()
}

fn text_edits_or_none(
    edits: &[SpanEdit],
    text: &str,
    encoding: &PositionEncodingKind,
) -> Option<Vec<TextEdit>> {
    if edits.is_empty() {
        None
    } else {
        let lines = DocLines::new(text, encoding.clone());
        Some(edits.iter().map(|e| span_to_text_edit(e, &lines)).collect())
    }
}

fn span_to_text_edit(edit: &SpanEdit, lines: &DocLines) -> TextEdit {
    TextEdit {
        range: Range {
            start: lines.position(
                edit.range.start.line.saturating_sub(1),
                u32::from(edit.range.start.col),
            ),
            end: if edit.range.end == EOF_POS {
                lines.document_end_position()
            } else {
                lines.position(
                    edit.range.end.line.saturating_sub(1),
                    u32::from(edit.range.end.col),
                )
            },
        },
        new_text: edit.replacement.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cwtools_parser::ast::SourceRange;

    #[test]
    fn eof_text_edit_end_uses_the_actual_document_end_for_each_encoding() {
        let last_line = format!("{}😀", "x".repeat(usize::from(u16::MAX) + 1));
        let text = format!("first\n{last_line}");
        let edit = SpanEdit {
            range: SourceRange {
                start: SourcePos { line: 1, col: 0 },
                end: EOF_POS,
            },
            replacement: String::new(),
        };

        for (encoding, expected_character) in [
            (PositionEncodingKind::UTF16, 65_538),
            (PositionEncodingKind::UTF32, 65_537),
        ] {
            let lines = DocLines::new(&text, encoding);
            let mapped = span_to_text_edit(&edit, &lines);
            assert_eq!(mapped.range.end, Position::new(1, expected_character));
        }
    }
}
