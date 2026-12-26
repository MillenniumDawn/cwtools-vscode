use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;

use crate::Backend;
use crate::lines::DocLines;
use crate::navigation::helpers::TokenCase;
use crate::paths::logical_path_from_uri;

use super::{
    brace_folding_ranges, brace_pairs, build_doc_symbols, code_token_cols_in_line,
    comment_and_region_folds, highlight_kind, make_symbol, selection_spans, word_at_position,
};

impl Backend {
    pub(crate) async fn folding_range_impl(
        &self,
        params: FoldingRangeParams,
    ) -> Result<Option<Vec<FoldingRange>>> {
        let uri = params.text_document.uri.to_string();
        let Some(text) = self.file_text_for(&uri).await else {
            return Ok(None);
        };
        let mut ranges = brace_folding_ranges(&text);
        ranges.extend(comment_and_region_folds(&text));
        if ranges.is_empty() {
            Ok(None)
        } else {
            Ok(Some(ranges))
        }
    }

    pub(crate) async fn selection_range_impl(
        &self,
        params: SelectionRangeParams,
    ) -> Result<Option<Vec<SelectionRange>>> {
        let uri = params.text_document.uri.to_string();
        let Some(text) = self.file_text_for(&uri).await else {
            return Ok(None);
        };
        let encoding = self.position_encoding();
        let pairs = brace_pairs(&text);
        let lines = DocLines::new(&text, encoding.clone());
        let out: Vec<SelectionRange> = params
            .positions
            .iter()
            .map(|pos| {
                // Through the index, not `lsp_pos_to_source_in_text`: this runs
                // once per requested position, and that would rescan the whole
                // document each time (#471).
                let col = lines.source_column(*pos);
                let spans = selection_spans(&text, &pairs, pos.line, col as u32);
                let mut node: Option<SelectionRange> = None;
                for &((sl, sc), (el, ec)) in spans.iter().rev() {
                    node = Some(SelectionRange {
                        range: Range {
                            start: lines.position(sl, sc),
                            end: lines.position(el, ec),
                        },
                        parent: node.map(Box::new),
                    });
                }
                node.unwrap_or(SelectionRange {
                    range: Range {
                        start: *pos,
                        end: *pos,
                    },
                    parent: None,
                })
            })
            .collect();
        Ok(Some(out))
    }

    pub(crate) async fn document_highlight_impl(
        &self,
        params: DocumentHighlightParams,
    ) -> Result<Option<Vec<DocumentHighlight>>> {
        let uri = params
            .text_document_position_params
            .text_document
            .uri
            .to_string();
        let pos = params.text_document_position_params.position;
        if let Some(name) = tokio::task::block_in_place(|| self.meta_name_at(&uri, pos)) {
            let highlight = |range, kind| DocumentHighlight {
                range,
                kind: Some(kind),
            };
            let fields = name.fields.iter().map(|(range, _)| range);
            let fields = fields.map(|range| highlight(*range, DocumentHighlightKind::WRITE));
            let uses = name.uses.iter();
            let uses = uses.map(|range| highlight(*range, DocumentHighlightKind::READ));
            return Ok(Some(fields.chain(uses).collect()));
        }
        let Some(text) = self.file_text_for(&uri).await else {
            return Ok(None);
        };
        tokio::task::block_in_place(|| {
            #[cfg(test)]
            self.hold(crate::state::HoldPoint::HighlightWalk);
            let (ws_prefix, position_encoding) = {
                let cfg = self.state.config.read();
                (cfg.workspace_prefix.clone(), cfg.position_encoding.clone())
            };
            let logical_path = logical_path_from_uri(&uri, &ws_prefix);
            // Built before the symbol lookup rather than after it, so the cursor's
            // own column comes out of the index too (#471).
            let lines = DocLines::new(&text, position_encoding);
            let source_col = lines.source_column(pos);
            let symbol = self
                .type_ref_at_cursor(&uri, pos, &logical_path)
                .map(|(_, name)| name)
                .or_else(|| word_at_position(&text, pos.line, source_col as u32))
                .filter(|s| !s.is_empty());
            let Some(symbol) = symbol else {
                return Ok(None);
            };
            let symbol = symbol.as_str();
            let lines = &lines;
            let highlights: Vec<DocumentHighlight> = lines
                .iter()
                .flat_map(|(line0, line)| {
                    code_token_cols_in_line(line, symbol, TokenCase::Sensitive)
                        .into_iter()
                        .map(move |col| DocumentHighlight {
                            range: lines.token_range(line0, col, symbol),
                            kind: Some(highlight_kind(line, col, symbol)),
                        })
                })
                .collect();
            if highlights.is_empty() {
                Ok(None)
            } else {
                Ok(Some(highlights))
            }
        })
    }

    pub(crate) async fn document_symbol_impl(
        &self,
        params: DocumentSymbolParams,
    ) -> Result<Option<DocumentSymbolResponse>> {
        let uri = params.text_document.uri.to_string();

        if crate::paths::is_loc_file(&uri)
            && let Some(resp) = self.loc_document_symbols(&params).await
        {
            return Ok(Some(resp));
        }

        if self
            .state
            .hierarchical_symbols
            .load(std::sync::atomic::Ordering::Relaxed)
            && let Some(ast) = self.ast_for(&uri)
        {
            let text = self.file_text_for(&uri).await.unwrap_or_default();
            let syms = tokio::task::block_in_place(|| {
                #[cfg(test)]
                self.hold(crate::state::HoldPoint::NestedSymbolWalk);
                let lines = DocLines::new(&text, self.position_encoding());
                build_doc_symbols(
                    &ast.root_children,
                    &ast.arena,
                    &self.state.string_table,
                    &lines,
                )
            });
            if !syms.is_empty() {
                return Ok(Some(DocumentSymbolResponse::Nested(syms)));
            }
        }

        let (instances, variables) = tokio::task::block_in_place(|| {
            let info = self.state.info_service.read();
            let instances = info
                .type_index
                .instances_in_file(&uri)
                .into_iter()
                .map(|(type_name, inst)| (type_name.to_string(), inst.name.clone(), inst.location))
                .collect::<Vec<_>>();
            let variables = info
                .files
                .get(&uri)
                .map(|file_info| file_info.defined_variables.clone())
                .unwrap_or_default();
            (instances, variables)
        });

        let text = self.file_text_for(&uri).await;
        tokio::task::block_in_place(|| {
            #[cfg(test)]
            self.hold(crate::state::HoldPoint::FlatSymbolWalk);
            let lines = text
                .as_deref()
                .map(|text| DocLines::new(text, self.position_encoding()));

            let mut symbols: Vec<SymbolInformation> = instances
                .into_iter()
                .map(|(type_name, name, loc)| {
                    make_symbol(
                        name.clone(),
                        SymbolKind::STRUCT,
                        Location {
                            uri: params.text_document.uri.clone(),
                            range: self.source_range_with_lines(
                                lines.as_ref(),
                                loc.line.saturating_sub(1),
                                loc.col as u32,
                                &name,
                            ),
                        },
                        Some(type_name),
                    )
                })
                .collect();

            for (name, loc) in variables {
                symbols.push(make_symbol(
                    name.clone(),
                    SymbolKind::CONSTANT,
                    Location {
                        uri: params.text_document.uri.clone(),
                        range: self.source_range_with_lines(
                            lines.as_ref(),
                            loc.line.saturating_sub(1),
                            loc.col as u32,
                            &name,
                        ),
                    },
                    None,
                ));
            }

            if symbols.is_empty() {
                Ok(None)
            } else {
                Ok(Some(DocumentSymbolResponse::Flat(symbols)))
            }
        })
    }

    async fn loc_document_symbols(
        &self,
        params: &DocumentSymbolParams,
    ) -> Option<DocumentSymbolResponse> {
        let uri = params.text_document.uri.to_string();
        let text = self.file_text_for(&uri).await?;
        tokio::task::block_in_place(|| {
            #[cfg(test)]
            self.hold(crate::state::HoldPoint::LocSymbolWalk);
            if text.trim().is_empty() {
                return None;
            }
            let path = crate::paths::uri_to_path_str(&uri);
            let game = self.state.config.read().game();
            let files = cwtools_localization::parse_loc_files_for_game(&path, &text, None, game)
                .unwrap_or_default();
            if files.iter().all(|f| f.entries.is_empty()) {
                return None;
            }
            let lines = DocLines::new(&text, self.position_encoding());
            let hierarchical = self
                .state
                .hierarchical_symbols
                .load(std::sync::atomic::Ordering::Relaxed);
            let entries = loc_symbol_ranges(&files, &lines);
            let response = if hierarchical {
                #[allow(deprecated)]
                let syms: Vec<DocumentSymbol> = entries
                    .map(|(key, range)| DocumentSymbol {
                        name: key.to_string(),
                        detail: None,
                        kind: SymbolKind::KEY,
                        tags: None,
                        deprecated: None,
                        range,
                        selection_range: range,
                        children: None,
                    })
                    .collect();
                DocumentSymbolResponse::Nested(syms)
            } else {
                let symbols: Vec<SymbolInformation> = entries
                    .map(|(key, range)| {
                        make_symbol(
                            key.to_string(),
                            SymbolKind::KEY,
                            Location {
                                uri: params.text_document.uri.clone(),
                                range,
                            },
                            None,
                        )
                    })
                    .collect();
                DocumentSymbolResponse::Flat(symbols)
            };
            Some(response)
        })
    }
}

/// Each localisation entry's key with its range: the key's first occurrence
/// on its line (column 0 when the line does not contain it), in file and
/// entry order. Shared by the flat and hierarchical outlines.
fn loc_symbol_ranges<'a>(
    files: &'a [cwtools_localization::LocFile],
    lines: &'a DocLines,
) -> impl Iterator<Item = (&'a str, Range)> + 'a {
    files.iter().flat_map(|file| &file.entries).map(|entry| {
        let line0 = entry.position.line.saturating_sub(1) as u32;
        let line_text = lines.line(line0);
        let col = line_text
            .find(&entry.key)
            .map(|b| line_text[..b].chars().count() as u32)
            .unwrap_or(0);
        (
            entry.key.as_str(),
            lines.token_range(line0, col, &entry.key),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranges(path: &str, text: &str, encoding: PositionEncodingKind) -> Vec<(String, Range)> {
        let files = cwtools_localization::parse_loc_files(path, text, None).unwrap_or_default();
        let lines = DocLines::new(text, encoding);
        loc_symbol_ranges(&files, &lines)
            .map(|(key, range)| (key.to_string(), range))
            .collect()
    }

    fn range(line: u32, start: u32, end: u32) -> Range {
        Range::new(Position::new(line, start), Position::new(line, end))
    }

    #[test]
    fn yml_keys_keep_order_and_indentation() {
        let text = "l_english:\n first:0 \"a\"\n\t  second:1 \"b\"\n";
        assert_eq!(
            ranges(
                "localisation/x_l_english.yml",
                text,
                PositionEncodingKind::UTF16
            ),
            [
                ("first".to_string(), range(1, 1, 6)),
                ("second".to_string(), range(2, 3, 9)),
            ]
        );
    }

    #[test]
    fn a_non_ascii_key_is_measured_in_the_negotiated_encoding() {
        let text = "l_english:\n cl\u{e9}_\u{1F600}:0 \"x\"\n";
        for (encoding, end) in [
            (PositionEncodingKind::UTF16, 7),
            (PositionEncodingKind::UTF32, 6),
        ] {
            assert_eq!(
                ranges("localisation/x_l_english.yml", text, encoding.clone()),
                [("cl\u{e9}_\u{1F600}".to_string(), range(1, 1, end))],
                "{encoding:?}"
            );
        }
    }

    #[test]
    fn csv_projection_finds_keys_on_their_rows() {
        let text = "key;english;french\nalpha;A;Aa\nbeta;B;Bb\n";
        let found = ranges("localisation/x.csv", text, PositionEncodingKind::UTF16);
        let keys: Vec<(&str, u32, u32)> = found
            .iter()
            .map(|(k, r)| (k.as_str(), r.start.line, r.start.character))
            .collect();
        assert!(keys.contains(&("alpha", 1, 0)), "got: {keys:?}");
        assert!(keys.contains(&("beta", 2, 0)), "got: {keys:?}");
    }

    #[test]
    fn empty_text_has_no_symbols() {
        assert!(
            ranges(
                "localisation/x_l_english.yml",
                "",
                PositionEncodingKind::UTF16
            )
            .is_empty()
        );
    }
}
