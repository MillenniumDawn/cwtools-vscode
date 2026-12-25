//! Find references. Uses in open documents come from their current text, the rest from the index.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use cwtools_parser::ast::ParsedFile;
use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;

use cwtools_info::PositionElement;

use crate::lines::{DocLines, index_snapshots};
use crate::navigation::helpers::{
    REQUEST_FAILED, TokenCase, code_token_cols_in_line, loc_def_site, word_in_line,
};
use crate::paths::{loc_ref_at_cursor_with_encoding, logical_path_from_uri, parse_uri};
use crate::{Backend, FileTextSnapshot};
use cwtools_info::ReferenceHint;

use super::{FileStamp, PreparedOpenSites, WordFilter, scan_use_sites};
use super::{
    dedup_locations, locations_at_with_lines, source_range_without_text, value_col_in_line,
    value_start_after_eq,
};

/// Reduce use sites to the `(uri, key_location)` pairs `resolve_value_sites`
/// takes. References and the graph still refine value columns from file text.
/// Rename and code lenses use the indexed value position directly (#472).
pub(crate) fn key_sites(
    sites: Vec<cwtools_info::UseSite>,
) -> Vec<(String, cwtools_info::SourceLocation)> {
    sites
        .into_iter()
        .map(|site| (site.file.to_string(), site.key))
        .collect()
}

fn navigation_snapshot_budget_error() -> tower_lsp::jsonrpc::Error {
    tower_lsp::jsonrpc::Error {
        code: tower_lsp::jsonrpc::ErrorCode::ServerError(REQUEST_FAILED),
        message: "Navigation cancelled: total text read budget exceeded.".into(),
        data: None,
    }
}

fn navigation_snapshot_read_error() -> tower_lsp::jsonrpc::Error {
    tower_lsp::jsonrpc::Error {
        code: tower_lsp::jsonrpc::ErrorCode::ServerError(REQUEST_FAILED),
        message: "Navigation cancelled: could not read text snapshots.".into(),
        data: None,
    }
}

fn navigation_snapshot_changed_error() -> tower_lsp::jsonrpc::Error {
    tower_lsp::jsonrpc::Error {
        code: tower_lsp::jsonrpc::ErrorCode::ContentModified,
        message:
            "Navigation cancelled: documents changed while results were being collected; try again"
                .into(),
        data: None,
    }
}

/// Only a candidate filter; the full token scan still decides results.
pub(super) fn has_ascii_case_insensitive_substring(text: &str, needle: &str) -> bool {
    let needle = needle.as_bytes();
    let text = text.as_bytes();
    let Some(&first) = needle.first() else {
        return true;
    };
    // For a letter, `| 0x20` folds both cases in one compare the loop can
    // vectorize; no other byte folds onto a lowercase letter.
    let folded = first.to_ascii_lowercase() | 0x20;
    let fold = first.is_ascii_alphabetic();
    let mut offset = 0;
    while offset + needle.len() <= text.len() {
        let Some(found) = (if fold {
            text[offset..]
                .iter()
                .position(|&byte| byte | 0x20 == folded)
        } else {
            text[offset..].iter().position(|&byte| byte == first)
        }) else {
            return false;
        };
        offset += found;
        if text.len() - offset < needle.len() {
            return false;
        }
        if text[offset..offset + needle.len()].eq_ignore_ascii_case(needle) {
            return true;
        }
        offset += 1;
    }
    false
}

/// Exact value references precede case-insensitive alias keys. Open text wins over both.
fn closed_use_sites(
    info: &cwtools_info::InfoService,
    type_name: &str,
    instance_name: &str,
    open_uris: &HashSet<String>,
    limit: usize,
) -> (Vec<cwtools_info::UseSite>, usize) {
    let (mut sites, total) =
        info.reference_index
            .references_bounded(type_name, instance_name, limit, open_uris);
    let (aliases, alias_total) = info.alias_key_index.references_ci_bounded(
        type_name,
        instance_name,
        limit - sites.len(),
        open_uris,
    );
    sites.extend(aliases);
    (sites, total + alias_total)
}

struct OpenSiteSnapshot {
    asts: Vec<(String, Arc<ParsedFile>)>,
    open_uris: HashSet<String>,
}

impl Backend {
    pub(crate) fn is_known_loc_key(&self, lower: &str) -> bool {
        if let Some(idx) = self.state.loc_index.read().as_deref()
            && idx.union().contains(lower)
        {
            return true;
        }
        for set in self.state.loc_live_overlay.read().values() {
            if set.contains(lower) {
                return true;
            }
        }
        for set in self.state.loc_watched_overlay.read().values() {
            if set.contains(lower) {
                return true;
            }
        }
        false
    }

    pub(crate) async fn loc_key_at_cursor(
        &self,
        uri: &str,
        pos: Position,
        logical_path: &str,
    ) -> Option<String> {
        if crate::paths::is_loc_file(uri) {
            let text = self.file_text_for(uri).await?;
            return tokio::task::block_in_place(|| {
                #[cfg(test)]
                self.hold(crate::state::HoldPoint::LocCursorTextWalk);
                let encoding = self.state.config.read().position_encoding.clone();
                let line = text.lines().nth(pos.line as usize).unwrap_or("");
                if let Some((key, _, _)) =
                    loc_ref_at_cursor_with_encoding(line, pos.character, &encoding)
                {
                    return Some(key.to_lowercase());
                }
                // `line` above is already `text.lines().nth(pos.line)`, which is all
                // `lsp_pos_to_source_in_text` and `word_at_position` would each go
                // and find again (#471).
                let byte = crate::paths::position_byte_index(line, pos.character, &encoding);
                let col = line[..byte].chars().count().min(u16::MAX as usize) as u32;
                let word = word_in_line(line, col)?;
                let lower = word.to_lowercase();
                if self.is_known_loc_key(&lower) {
                    return Some(lower);
                }
                if let Some(colon) = line.find(':')
                    && let Some(word_col) = line.find(&word)
                    && word_col < colon
                {
                    return Some(lower);
                }
                None
            });
        }
        let info = tokio::task::block_in_place(|| {
            #[cfg(test)]
            self.hold(crate::state::HoldPoint::LocCursorRuleWalk);
            self.rule_info_at_cursor(uri, pos, logical_path)
        });
        if let Some(info) = info
            && let ReferenceHint::LocRef { key } = info.hint
        {
            return Some(key.trim_matches('"').to_lowercase());
        }
        let text = self.file_text_for(uri).await?;
        tokio::task::block_in_place(|| {
            let encoding = self.state.config.read().position_encoding.clone();
            // One scan for the line, then both the column and the word off it; the
            // pair used to walk the document twice over (#471). A missing line
            // returns None here instead of at `word_at_position`'s own `?`.
            let line = text.lines().nth(pos.line as usize)?;
            let byte = crate::paths::position_byte_index(line, pos.character, &encoding);
            let col = line[..byte].chars().count().min(u16::MAX as usize) as u32;
            let word = word_in_line(line, col)?;
            let lower = word.to_lowercase();
            if self.is_known_loc_key(&lower) {
                Some(lower)
            } else {
                None
            }
        })
    }

    pub(crate) async fn loc_file_uris(&self) -> Vec<String> {
        tokio::task::block_in_place(|| {
            let mut uris = self
                .state
                .documents
                .lock()
                .keys()
                .filter(|uri| crate::paths::is_loc_file(uri))
                .cloned()
                .collect::<std::collections::HashSet<String>>();
            let (roots, ignore_files, ignore_dirs): (
                Vec<std::path::PathBuf>,
                Vec<String>,
                Vec<String>,
            ) = {
                let cfg = self.state.config.read();
                let roots = if !cfg.workspace_roots.is_empty() {
                    cfg.workspace_roots.clone()
                } else if let Some(ws) = &cfg.workspace_uri {
                    if let Ok(url) = Url::parse(ws)
                        && let Ok(p) = url.to_file_path()
                    {
                        vec![p]
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                };
                (
                    roots,
                    cfg.ignore_file_patterns.clone(),
                    cfg.ignore_dir_patterns.clone(),
                )
            };
            if !roots.is_empty() {
                let discovered = match cwtools_driver::discover_localisation_files(
                    &roots,
                    &ignore_files,
                    &ignore_dirs,
                    cwtools_driver::DiscoveryPolicy::Workspace,
                ) {
                    Ok(discovery) => {
                        for failure in discovery.failures {
                            tracing::warn!(
                                path = %failure.path.display(),
                                error = %failure.error,
                                "localisation discovery skipped path"
                            );
                        }
                        discovery
                            .files
                            .into_iter()
                            .filter(|file| {
                                file.kind == cwtools_file_manager::FileKind::Localisation
                            })
                            .map(|file| file.path)
                            .collect()
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "localisation discovery failed");
                        Vec::new()
                    }
                };
                for path in discovered {
                    uris.insert(crate::paths::path_to_uri(&path));
                }
            }
            uris.into_iter().collect()
        })
    }

    /// Where `keys` are defined: closed files from `loc_locations`, open loc
    /// documents from their buffers (the index is not written per keystroke,
    /// and an edit above the entry moves it). Only the files that hold a
    /// definition are read back, for the exact token range, instead of the
    /// whole localisation tree being read and parsed per request (#474).
    pub(crate) async fn collect_loc_definitions(
        &self,
        keys: &HashSet<String>,
        fallback: &Url,
    ) -> Result<Vec<Location>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let (sites, text_uris) = tokio::task::block_in_place(|| {
            #[cfg(test)]
            self.hold(crate::state::HoldPoint::LocDefinitionsWalk);
            let mut sites: Vec<(String, u32, String)> = Vec::new();
            let open_loc: Vec<(
                String,
                Arc<str>,
                Option<Arc<crate::state::LocDocumentCache>>,
            )> = {
                let docs = self.state.documents.lock();
                docs.iter()
                    .filter(|(uri, _)| crate::paths::is_loc_file(uri))
                    .map(|(uri, doc)| {
                        let cache = doc
                            .loc_cache
                            .clone()
                            .filter(|cache| cache.version == doc.version);
                        (uri.clone(), Arc::clone(&doc.text), cache)
                    })
                    .collect()
            };
            let open_uris: HashSet<&str> =
                open_loc.iter().map(|(uri, _, _)| uri.as_str()).collect();
            {
                let locations = self.state.loc_locations.read();
                for key in keys {
                    for (uri, line0) in locations.workspace_sites(key) {
                        if !open_uris.contains(uri.as_ref()) {
                            sites.push((uri.to_string(), line0, key.clone()));
                        }
                    }
                }
            }
            let game = self.state.config.read().game();
            for (uri, text, cache) in &open_loc {
                let parsed;
                let files = match cache {
                    Some(cache) => cache.files.as_slice(),
                    None => {
                        let path = crate::paths::uri_to_path_str(uri);
                        parsed =
                            cwtools_localization::parse_loc_files_for_game(&path, text, None, game)
                                .unwrap_or_default();
                        parsed.as_slice()
                    }
                };
                for entry in files.iter().flat_map(|file| &file.entries) {
                    let lower = entry.key.to_lowercase();
                    if keys.contains(&lower) {
                        let line0 = (entry.position.line.saturating_sub(1)) as u32;
                        sites.push((uri.clone(), line0, lower));
                    }
                }
            }
            let text_uris: Vec<String> = sites.iter().map(|(uri, _, _)| uri.clone()).collect();
            (sites, text_uris)
        });
        if sites.is_empty() {
            return Ok(Vec::new());
        }
        let texts = self.file_text_snapshots_for_navigation(&text_uris).await?;
        let locations = tokio::task::block_in_place(|| {
            #[cfg(test)]
            self.hold(crate::state::HoldPoint::LocDefinitionsResultWalk);
            let indexed = index_snapshots(&texts, &self.position_encoding());
            let mut sites = sites;
            sites.sort();
            sites
                .into_iter()
                .filter_map(|(uri, line0, key_lower)| {
                    let lines = indexed.get(uri.as_str())?;
                    let (line0, col) = loc_def_site(lines, line0, &key_lower)?;
                    Some(Location {
                        uri: parse_uri(&uri, fallback),
                        range: lines.token_range(line0, col, &key_lower),
                    })
                })
                .collect()
        });
        Ok(locations)
    }

    /// Every script file the index or the editor knows.
    pub(crate) fn script_uris(&self) -> Vec<String> {
        let mut script_uris: HashSet<String> = HashSet::new();
        {
            let info = self.state.info_service.read();
            for uri in info.files.keys() {
                if crate::paths::is_script_file(uri) {
                    script_uris.insert(uri.clone());
                }
            }
        }
        for uri in self.state.documents.lock().keys() {
            if crate::paths::is_script_file(uri) {
                script_uris.insert(uri.clone());
            }
        }
        script_uris.into_iter().collect()
    }

    /// Runs `scan` over the current text of every `uri`, retaining no closed
    /// file after its scan finishes. Open buffers are read from one document
    /// snapshot and closed files are authorized and decoded on the blocking
    /// pool. The shared budget bounds peak in-flight read, decoding and scan
    /// allocations, not cumulative bytes processed sequentially (#823).
    pub(crate) async fn scan_workspace_texts<T, F>(
        &self,
        uris: Vec<String>,
        scan: F,
    ) -> Result<Vec<T>>
    where
        T: Send + 'static,
        F: Fn(&str, &str) -> Vec<T> + Send + Sync + 'static,
    {
        self.scan_workspace_filtered(uris, None, scan)
            .await
            .map(|(hits, _)| hits)
    }

    /// Filter only the closed half of this snapshot. A second document lookup
    /// could otherwise cache an unsaved buffer under a disk stamp (#1432).
    async fn scan_workspace_filtered<T, F>(
        &self,
        uris: Vec<String>,
        keys: Option<Arc<[String]>>,
        scan: F,
    ) -> Result<(Vec<T>, usize)>
    where
        T: Send + 'static,
        F: Fn(&str, &str) -> Vec<T> + Send + Sync + 'static,
    {
        let limit = {
            #[cfg(test)]
            {
                self.state
                    .navigation_snapshot_budget_override
                    .lock()
                    .unwrap_or(crate::access::MAX_NAVIGATION_SNAPSHOT_BYTES)
            }
            #[cfg(not(test))]
            {
                crate::access::MAX_NAVIGATION_SNAPSHOT_BYTES
            }
        };
        let (open, closed, open_versions) = tokio::task::block_in_place(|| {
            #[cfg(test)]
            self.hold(crate::state::HoldPoint::NavigationSnapshotWalk);
            let mut open = Vec::new();
            let mut closed = Vec::new();
            let mut seen = HashSet::with_capacity(uris.len());
            {
                let docs = self.state.documents.lock();
                for uri in uris {
                    if !seen.insert(uri.clone()) {
                        continue;
                    }
                    if let Some(doc) = docs.get(&uri) {
                        open.push((
                            uri.clone(),
                            Arc::clone(&doc.text),
                            doc.version,
                            docs.content_hash(&uri),
                        ));
                    } else {
                        closed.push(uri);
                    }
                }
            }
            let open_versions = open
                .iter()
                .map(|(uri, _, version, hash)| (uri.clone(), *version, *hash))
                .collect::<Vec<_>>();
            (open, closed, open_versions)
        });
        let budget = crate::access::ReadBudget::new(limit);
        crate::scan::hold_for_tests(
            "CWTOOLS_NAV_SNAPSHOT_HOLD_FILE",
            Some("CWTOOLS_NAV_SNAPSHOT_HOLD_READY_FILE"),
        )
        .await;
        let roots = self.state.config.read().authorized_roots.clone();
        let state = Arc::clone(&self.state);
        let scanned = tokio::task::spawn_blocking(move || {
            let mut scanned = Vec::new();
            let mut reads = 0;
            if keys.is_some() {
                let listed = closed.iter().map(String::as_str).collect();
                state.script_word_filters.lock().retain_listed(&listed);
            }
            for (uri, text, _, _) in &open {
                let part = crate::access::with_read_budget(
                    &budget,
                    crate::access::scan_peak_bytes(text.len()),
                    || scan(uri, text),
                )
                .map_err(|_| navigation_snapshot_budget_error())?;
                scanned.extend(part);
            }
            for uri in closed {
                if let Some(keys) = &keys
                    && let Some(path) = crate::access::authorized_path(&uri, &roots)
                    && let Ok(meta) = std::fs::metadata(path)
                    && let Some(stamp) = FileStamp::of(&meta)
                    && state
                        .script_word_filters
                        .lock()
                        .rules_out(&uri, &stamp, keys)
                {
                    continue;
                }
                let part = crate::access::scan_authorized_text_with_budget(
                    &uri,
                    &roots,
                    crate::access::MAX_URI_READ_BYTES,
                    &budget,
                    |text, metadata| {
                        reads += 1;
                        if keys.is_some()
                            && let Some(stamp) = FileStamp::of(metadata)
                            && stamp.settled()
                            && !state.script_word_filters.lock().is_current(&uri, stamp)
                        {
                            let filter = WordFilter::from_text(text);
                            state
                                .script_word_filters
                                .lock()
                                .insert(uri.clone(), stamp, filter);
                        }
                        scan(&uri, text)
                    },
                )
                .map_err(|_| navigation_snapshot_budget_error())?
                .ok_or_else(navigation_snapshot_read_error)?;
                scanned.extend(part);
            }
            Ok::<_, tower_lsp::jsonrpc::Error>((scanned, reads))
        })
        .await
        .map_err(|_| navigation_snapshot_read_error())??;
        let unchanged = {
            let docs = self.state.documents.lock();
            open_versions.iter().all(|(uri, version, hash)| {
                docs.get(uri)
                    .is_some_and(|doc| doc.version == *version && docs.content_hash(uri) == *hash)
            })
        };
        if !unchanged {
            return Err(navigation_snapshot_changed_error());
        }
        Ok(scanned)
    }

    /// Script-side uses of `keys`, from a budgeted scan of the script files that can hold them.
    pub(crate) async fn collect_loc_script_usages(
        &self,
        keys: &HashSet<String>,
        fallback: &Url,
    ) -> Result<Vec<Location>> {
        self.loc_script_scan(keys, fallback, true)
            .await
            .map(|(hits, _)| hits)
    }

    pub(crate) async fn loc_script_scan(
        &self,
        keys: &HashSet<String>,
        fallback: &Url,
        filtered: bool,
    ) -> Result<(Vec<Location>, usize)> {
        if keys.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let keys: Arc<[String]> = keys.iter().cloned().collect();
        let script_uris = self.script_uris();
        let filter = filtered.then(|| Arc::clone(&keys));
        let encoding = self.position_encoding();
        let fallback = fallback.clone();
        let (mut out, reads) = self
            .scan_workspace_filtered(script_uris, filter, move |uri, text| {
                // Most files hold no key at all; skip their line index and
                // lowercase copy.
                if !keys
                    .iter()
                    .any(|key| has_ascii_case_insensitive_substring(text, key))
                {
                    return Vec::new();
                }
                let uri = parse_uri(uri, &fallback);
                let lines = DocLines::new(text, encoding.clone());
                // Lines without the key skip the per-line char walk the
                // matcher does; the matcher itself folds ASCII case too.
                let lower = text.to_ascii_lowercase();
                let mut hits = Vec::new();
                for ((line0, line), lower_line) in lines.iter().zip(lower.lines()) {
                    for key_lower in keys.iter() {
                        if !lower_line.contains(key_lower.as_str()) {
                            continue;
                        }
                        for col in
                            code_token_cols_in_line(line, key_lower, TokenCase::AsciiInsensitive)
                        {
                            hits.push(Location {
                                uri: uri.clone(),
                                range: lines.token_range(line0, col, key_lower),
                            });
                        }
                    }
                }
                hits
            })
            .await?;
        out.sort_by(|a, b| (a.uri.as_str(), a.range.start).cmp(&(b.uri.as_str(), b.range.start)));
        Ok((out, reads))
    }

    pub(crate) async fn references_impl(
        &self,
        params: ReferenceParams,
    ) -> Result<Option<Vec<Location>>> {
        let pos = params.text_document_position.position;
        let uri = params.text_document_position.text_document.uri.to_string();

        let ws_prefix = self.state.config.read().workspace_prefix.clone();
        let logical_path = logical_path_from_uri(&uri, &ws_prefix);

        if let Some(key_lower) = self.loc_key_at_cursor(&uri, pos, &logical_path).await {
            let include_declaration = params.context.include_declaration;
            let fallback = &params.text_document_position.text_document.uri;
            let mut keys: HashSet<String> = HashSet::new();
            keys.insert(key_lower.clone());
            let mut all_locs: Vec<Location> = Vec::new();
            if include_declaration {
                all_locs.extend(self.collect_loc_definitions(&keys, fallback).await?);
            }
            all_locs.extend(self.collect_loc_script_usages(&keys, fallback).await?);
            let all_locs = dedup_locations(all_locs);
            if !all_locs.is_empty() {
                return Ok(Some(all_locs));
            }
        }

        let include_declaration = params.context.include_declaration;

        let type_ref_sites = tokio::task::block_in_place(|| {
            #[cfg(test)]
            self.hold(crate::state::HoldPoint::ReferencesWalk);
            let (type_name, instance_name) = self.type_ref_at_cursor(&uri, pos, &logical_path)?;
            let definitions = if include_declaration {
                let info = self.state.info_service.read();
                info.type_index
                    .instances_named(&type_name, &instance_name)
                    .into_iter()
                    .filter(|(_, inst)| inst.name == instance_name)
                    .map(|(file_uri, inst)| (file_uri.to_string(), inst.location))
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let sites = key_sites(self.collect_use_sites(&type_name, &instance_name));
            let text_uris: Vec<String> = definitions
                .iter()
                .map(|(file_uri, _)| file_uri.clone())
                .chain(sites.iter().map(|(file_uri, _)| file_uri.clone()))
                .collect();
            // `GFX_idea_army` uses the `idea_picture` `army` after its prefix.
            let name_prefix = self.state.rules.read().ruleset.as_ref().and_then(|rs| {
                let idx = *rs.type_by_name().get(&type_name)?;
                rs.types[idx].name_prefix.clone()
            });
            Some((instance_name, definitions, sites, text_uris, name_prefix))
        });
        if let Some((instance_name, definitions, sites, text_uris, name_prefix)) = type_ref_sites {
            let fallback = &params.text_document_position.text_document.uri;
            let texts = self.file_text_snapshots_for_navigation(&text_uris).await?;
            let all_locs = tokio::task::block_in_place(|| {
                #[cfg(test)]
                self.hold(crate::state::HoldPoint::ReferencesResultWalk);
                let indexed = index_snapshots(&texts, &self.position_encoding());
                let mut all_locs: Vec<Location> =
                    locations_at_with_lines(self, definitions, &instance_name, fallback, &indexed);
                for (file_uri, line0, col, _) in
                    self.resolve_value_sites(&sites, &instance_name, name_prefix.as_deref(), &texts)
                {
                    all_locs.push(Location {
                        uri: parse_uri(&file_uri, fallback),
                        range: self.source_range_with_lines(
                            indexed.get(file_uri.as_str()),
                            line0,
                            col,
                            &instance_name,
                        ),
                    });
                }

                dedup_locations(all_locs)
            });
            if !all_locs.is_empty() {
                return Ok(Some(all_locs));
            }
        }

        let symbol_sites = tokio::task::block_in_place(|| {
            let symbol = match self.element_at_cursor(&uri, pos)? {
                PositionElement::Leaf { key, .. } => key,
                PositionElement::LeafValue { value } => value,
            };
            let (definitions, references) = {
                let info = self.state.info_service.read();
                (
                    if include_declaration {
                        info.find_definitions(&symbol).cloned().unwrap_or_default()
                    } else {
                        Vec::new()
                    },
                    info.find_references(&symbol).unwrap_or_default(),
                )
            };
            let mut pairs = definitions;
            pairs.extend(references);
            let text_uris: Vec<String> =
                pairs.iter().map(|(file_uri, _)| file_uri.clone()).collect();
            Some((symbol, pairs, text_uris))
        });
        if let Some((symbol, pairs, text_uris)) = symbol_sites {
            let fallback = &params.text_document_position.text_document.uri;
            let texts = self.file_text_snapshots_for_navigation(&text_uris).await?;
            let all_locs = tokio::task::block_in_place(|| {
                let indexed = index_snapshots(&texts, &self.position_encoding());
                locations_at_with_lines(self, pairs, &symbol, fallback, &indexed)
            });
            if !all_locs.is_empty() {
                return Ok(Some(all_locs));
            }
        }
        Ok(None)
    }

    /// Every use site of `instance_name`: open documents from their in-memory
    /// ASTs, everything else from the reference index.
    ///
    /// The open-document ASTs and the open-URI set are snapshotted under one
    /// `documents` lock and the guard released before anything is walked —
    /// every `did_change` needs that same mutex, and holding `config` across
    /// another lock is what `DocumentState`'s lock order forbids (#472).
    pub(crate) fn collect_use_sites(
        &self,
        type_name: &str,
        instance_name: &str,
    ) -> Vec<cwtools_info::UseSite> {
        let OpenSiteSnapshot { asts, open_uris } = self.open_site_snapshot();
        self.use_sites_from_snapshot(type_name, instance_name, &asts, &open_uris)
    }

    fn open_site_snapshot(&self) -> OpenSiteSnapshot {
        let docs = self.state.documents.lock();
        OpenSiteSnapshot {
            asts: docs
                .iter()
                .filter_map(|(uri, doc)| doc.ast.clone().map(|ast| (uri.clone(), ast)))
                .collect(),
            open_uris: docs.keys().cloned().collect(),
        }
    }

    pub(crate) fn prepare_graph_sites<'a>(
        &'a self,
        ruleset: &'a cwtools_rules::rules_types::RuleSet,
        workspace_prefix: &Option<Arc<str>>,
    ) -> PreparedOpenSites<'a> {
        let OpenSiteSnapshot { asts, open_uris } = self.open_site_snapshot();
        PreparedOpenSites::new(
            asts,
            open_uris,
            ruleset,
            workspace_prefix,
            &self.state.string_table,
        )
    }

    /// Rename reparses matching open scripts from current text. Only other buffers
    /// need their stored ASTs, and no open file should contribute indexed sites.
    pub(super) fn type_rename_candidates(
        &self,
        reference_types: &[String],
        instance_name: &str,
    ) -> (Vec<String>, Vec<cwtools_info::UseSite>) {
        let (open_uris, open_matches, other_asts) = {
            let docs = self.state.documents.lock();
            let mut matches = Vec::new();
            let mut other_asts = Vec::new();
            for (uri, doc) in docs.iter() {
                if crate::paths::is_script_file(uri) {
                    if has_ascii_case_insensitive_substring(&doc.text, instance_name) {
                        matches.push(uri.clone());
                    }
                } else if let Some(ast) = &doc.ast {
                    other_asts.push((uri.clone(), Arc::clone(ast)));
                }
            }
            (docs.keys().cloned().collect(), matches, other_asts)
        };
        let sites = reference_types
            .iter()
            .flat_map(|reference_type| {
                self.use_sites_from_snapshot(reference_type, instance_name, &other_asts, &open_uris)
            })
            .collect();
        (open_matches, sites)
    }

    fn use_sites_from_snapshot(
        &self,
        type_name: &str,
        instance_name: &str,
        asts: &[(String, Arc<ParsedFile>)],
        open_uris: &HashSet<String>,
    ) -> Vec<cwtools_info::UseSite> {
        let (closed_sites, definitions) = {
            let info = self.state.info_service.read();
            let (closed, _) =
                closed_use_sites(&info, type_name, instance_name, open_uris, usize::MAX);
            if asts.is_empty() {
                return closed;
            }
            let definitions = info
                .type_index
                .instances_named(type_name, instance_name)
                .into_iter()
                .map(|(file, inst)| (file.to_string(), inst.location))
                .collect::<Vec<_>>();
            (closed, definitions)
        };
        let Some(ruleset) = self.state.rules.read().ruleset.clone() else {
            return closed_sites;
        };
        let ws_prefix = self.state.config.read().workspace_prefix.clone();
        let mut sites = scan_use_sites(
            type_name,
            instance_name,
            asts,
            &ruleset,
            &ws_prefix,
            &self.state.string_table,
            &definitions,
        );
        sites.extend(closed_sites);
        sites
    }

    /// Collect graph use sites without materializing the complete workspace
    /// result. Open documents retain precedence over closed index entries, and
    /// the returned count includes every omitted match for graph diagnostics.
    pub(crate) fn collect_use_sites_bounded(
        &self,
        prepared: &PreparedOpenSites<'_>,
        type_name: &str,
        instance_name: &str,
        limit: usize,
    ) -> (Vec<cwtools_info::UseSite>, usize) {
        let definitions = {
            let info = self.state.info_service.read();
            info.type_index
                .instances_named(type_name, instance_name)
                .into_iter()
                .map(|(file, inst)| (file.to_string(), inst.location))
                .collect::<Vec<_>>()
        };

        let open = prepared.scan_bounded(type_name, instance_name, &definitions, limit);
        let mut sites = open.sites;
        let remaining = limit.saturating_sub(sites.len());
        let (closed, closed_total) = closed_use_sites(
            &self.state.info_service.read(),
            type_name,
            instance_name,
            &prepared.open_uris,
            remaining,
        );
        sites.extend(closed);
        let total = open.total + closed_total;
        (sites, total.saturating_sub(limit))
    }

    pub(crate) fn resolve_value_sites(
        &self,
        sites: &[(String, cwtools_info::SourceLocation)],
        name: &str,
        name_prefix: Option<&str>,
        texts: &HashMap<String, FileTextSnapshot>,
    ) -> Vec<(String, u32, u32, bool)> {
        // The name alone, or written after the type's whole prefix.
        let prefixed =
            name_prefix.map(|prefix| (format!("{prefix}{name}"), prefix.chars().count()));
        let name_col = |line: &str, from: u32| {
            value_col_in_line(line, name, from).or_else(|| {
                let (full, skip) = prefixed.as_ref()?;
                value_col_in_line(line, full, from).map(|col| col + *skip as u32)
            })
        };
        let mut by_file: HashMap<&str, Vec<cwtools_info::SourceLocation>> = HashMap::new();
        for (uri, loc) in sites {
            by_file.entry(uri.as_str()).or_default().push(*loc);
        }
        let mut out = Vec::new();
        for (uri, locs) in by_file {
            let lines: Option<Vec<&str>> = texts
                .get(uri)
                .map(|snapshot| snapshot.text.lines().collect());
            for loc in locs {
                let key_line0 = loc.line.saturating_sub(1);
                let key_col = loc.col as u32;
                let mut resolved = None;
                if let Some(lines) = &lines {
                    if let Some(line) = lines.get(key_line0 as usize)
                        && let Some(from) = value_start_after_eq(line, key_col)
                        && let Some(col) = name_col(line, from)
                    {
                        resolved = Some((key_line0, col));
                    }
                    if resolved.is_none()
                        && let Some(line) = lines.get(key_line0 as usize + 1)
                        && let Some(col) = name_col(line, 0)
                    {
                        resolved = Some((key_line0 + 1, col));
                    }
                }
                match resolved {
                    Some((line0, col)) => out.push((uri.to_string(), line0, col, true)),
                    None => out.push((uri.to_string(), key_line0, key_col, false)),
                }
            }
        }
        out
    }

    /// The current text of `uri`: the open-doc buffer if open, else read from
    /// disk through the access boundary on Tokio's blocking pool.
    ///
    /// `Arc<str>` rather than `String` because the callers are the requests
    /// that fire at cursor-movement and scroll cadence — code actions, inlay
    /// hints, semantic tokens — and copying the buffer for each of them cost a
    /// document-sized allocation per request. The open-doc path is a refcount
    /// bump. The disk path pays one copy wrapping the read (an `Arc` cannot
    /// adopt a `String`'s buffer), which is noise next to the read itself.
    pub(crate) async fn file_text_for(&self, uri: &str) -> Option<Arc<str>> {
        {
            // Scoped so the guard is gone before the blocking read, the same
            // way the copy it replaced was.
            let docs = self.state.documents.lock();
            if let Some(text) = docs.text_of(uri) {
                return Some(text);
            }
        }
        let roots = self.state.config.read().authorized_roots.clone();
        let uri = uri.to_string();
        tokio::task::spawn_blocking(move || {
            crate::access::read_authorized_text(&uri, &roots, crate::access::MAX_URI_READ_BYTES)
        })
        .await
        .ok()
        .flatten()
        .map(Arc::from)
    }

    /// Snapshots navigation text under one cumulative memory budget. Unlike
    /// `file_text_snapshots_for`, this fails the whole request rather than
    /// returning an incomplete set of texts that could produce partial edits.
    pub(crate) async fn file_text_snapshots_for_navigation(
        &self,
        uris: &[String],
    ) -> Result<HashMap<String, FileTextSnapshot>> {
        #[cfg(test)]
        let limit = self
            .state
            .navigation_snapshot_budget_override
            .lock()
            .unwrap_or(crate::access::MAX_NAVIGATION_SNAPSHOT_BYTES);
        #[cfg(not(test))]
        let limit = crate::access::MAX_NAVIGATION_SNAPSHOT_BYTES;
        self.file_text_snapshots_for_navigation_with_limit(uris, limit)
            .await
    }

    async fn file_text_snapshots_for_navigation_with_limit(
        &self,
        uris: &[String],
        limit: usize,
    ) -> Result<HashMap<String, FileTextSnapshot>> {
        let budget = crate::access::ReadBudget::new(limit);
        let (mut snapshots, closed) = tokio::task::block_in_place(|| {
            #[cfg(test)]
            self.hold(crate::state::HoldPoint::NavigationTextSnapshotWalk);
            let mut snapshots = HashMap::new();
            let mut closed = Vec::new();
            let mut seen = HashSet::with_capacity(uris.len());
            {
                let docs = self.state.documents.lock();
                for uri in uris {
                    if !seen.insert(uri.as_str()) {
                        continue;
                    }
                    if let Some(snapshot) = docs.text_snapshot(uri) {
                        if !budget.reserve_retained(snapshot.text.len()) {
                            return Err(navigation_snapshot_budget_error());
                        }
                        snapshots.insert(uri.clone(), snapshot);
                    } else {
                        closed.push(uri.clone());
                    }
                }
            }
            Ok::<_, tower_lsp::jsonrpc::Error>((snapshots, closed))
        })?;
        crate::scan::hold_for_tests(
            "CWTOOLS_NAV_SNAPSHOT_HOLD_FILE",
            Some("CWTOOLS_NAV_SNAPSHOT_HOLD_READY_FILE"),
        )
        .await;
        if closed.is_empty() {
            return Ok(snapshots);
        }
        let roots = self.state.config.read().authorized_roots.clone();
        let read = tokio::task::spawn_blocking(move || {
            use rayon::prelude::*;
            closed
                .into_par_iter()
                .map(|uri| {
                    let text = crate::access::read_authorized_text_with_budget(
                        &uri,
                        &roots,
                        crate::access::MAX_URI_READ_BYTES,
                        &budget,
                    )
                    .map_err(|_| navigation_snapshot_budget_error())?;
                    Ok(text.map(|text| {
                        (
                            uri,
                            FileTextSnapshot {
                                content_hash: cwtools_cache::workspace::content_hash(&text),
                                text: Arc::from(text),
                                version: None,
                            },
                        )
                    }))
                })
                .collect::<Result<Vec<_>>>()
        })
        .await
        .map_err(|_| navigation_snapshot_read_error())??;
        snapshots.extend(read.into_iter().flatten());
        Ok(snapshots)
    }

    pub(crate) async fn file_text_snapshots_for(
        &self,
        uris: &[String],
    ) -> HashMap<String, FileTextSnapshot> {
        let mut snapshots = HashMap::new();
        let mut closed = Vec::new();
        let mut seen_closed = HashSet::new();
        {
            let docs = self.state.documents.lock();
            for uri in uris {
                if let Some(snapshot) = docs.text_snapshot(uri) {
                    snapshots.insert(uri.clone(), snapshot);
                } else if seen_closed.insert(uri.clone()) {
                    closed.push(uri.clone());
                }
            }
        }
        if closed.is_empty() {
            return snapshots;
        }
        let roots = self.state.config.read().authorized_roots.clone();
        use rayon::prelude::*;
        if let Ok(read) = tokio::task::spawn_blocking(move || {
            closed
                .into_par_iter()
                .filter_map(|uri| {
                    let text = crate::access::read_authorized_text(
                        &uri,
                        &roots,
                        crate::access::MAX_URI_READ_BYTES,
                    )?;
                    Some((
                        uri,
                        FileTextSnapshot {
                            content_hash: cwtools_cache::workspace::content_hash(&text),
                            text: Arc::from(text),
                            version: None,
                        },
                    ))
                })
                .collect::<HashMap<_, _>>()
        })
        .await
        {
            snapshots.extend(read);
        }
        snapshots
    }

    /// The open buffers among `uris`, shared by reference. A closed file is
    /// left out and never read, so its caller falls back to the index column.
    pub(crate) fn open_text_snapshots_for(
        &self,
        uris: &[String],
    ) -> HashMap<String, FileTextSnapshot> {
        let docs = self.state.documents.lock();
        uris.iter()
            .filter_map(|uri| Some((uri.clone(), docs.text_snapshot(uri)?)))
            .collect()
    }

    pub(crate) fn source_range_with_lines(
        &self,
        lines: Option<&DocLines>,
        line: u32,
        column: u32,
        token: &str,
    ) -> Range {
        lines.map_or_else(
            || {
                let encoding = self.position_encoding();
                source_range_without_text(line, column, token, &encoding)
            },
            |lines| lines.token_range(line, column, token),
        )
    }

    pub(crate) fn source_location_with_lines(
        &self,
        uri: &str,
        line: u32,
        column: u32,
        token: &str,
        fallback: &Url,
        lines: Option<&DocLines>,
    ) -> Location {
        Location {
            uri: parse_uri(uri, fallback),
            range: self.source_range_with_lines(lines, line, column, token),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{DocumentState, ParsedDoc};

    const DOC_URI: &str = if cfg!(windows) {
        "file:///C:/ws/common/national_focus/tree.txt"
    } else {
        "file:///ws/common/national_focus/tree.txt"
    };

    /// A `Backend` over a fresh state, with the `Client` captured out of the
    /// service builder — the only way to get one without a live connection.
    fn backend() -> (Backend, Arc<DocumentState>) {
        let backend = crate::testing::test_backend();
        let state = backend.state.clone();
        (backend, state)
    }

    /// A workspace of closed script files for the loc key lookup tests: `rare_key` is in
    /// one of them, `common_key` in ten, and the rest hold neither.
    struct LocScriptFixture {
        backend: Backend,
        state: Arc<DocumentState>,
        workspace: tempfile::TempDir,
        fallback: Url,
    }

    const LOC_SCRIPT_FILES: usize = 20;
    const RARE_FILE: usize = 3;

    fn settle(path: &std::path::Path, secs_ago: u64) {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(secs_ago))
            .unwrap();
    }

    impl LocScriptFixture {
        fn new() -> Self {
            let (backend, state) = backend();
            let workspace = tempfile::TempDir::new().expect("tmpdir");
            let common = workspace.path().join("common");
            std::fs::create_dir(&common).unwrap();
            for idx in 0..LOC_SCRIPT_FILES {
                let mut text = format!("filler_{idx} = yes\n");
                if idx == RARE_FILE {
                    text.push_str("title = rare_key\n");
                }
                if idx % 2 == 0 {
                    text.push_str("name = \"Common_Key\"\n# common_key_in_comment_only\n");
                }
                let path = common.join(format!("f{idx}.txt"));
                std::fs::write(&path, text).unwrap();
                settle(&path, 3600);
            }
            let root = std::fs::canonicalize(workspace.path()).expect("canonical root");
            state.config.write().authorized_roots = Arc::from([root]);
            let fixture = Self {
                backend,
                state,
                workspace,
                fallback: Url::parse("file:///fallback.txt").unwrap(),
            };
            for idx in 0..LOC_SCRIPT_FILES {
                fixture
                    .state
                    .info_service
                    .write()
                    .files
                    .insert(fixture.uri(idx), Default::default());
            }
            fixture
        }

        fn path(&self, idx: usize) -> std::path::PathBuf {
            self.workspace.path().join(format!("common/f{idx}.txt"))
        }

        fn uri(&self, idx: usize) -> String {
            Url::from_file_path(self.path(idx)).unwrap().to_string()
        }

        /// Hits for `key` and the number of closed files read from disk to find them.
        async fn lookup(&self, key: &str) -> (Vec<Location>, usize) {
            let keys = HashSet::from([key.to_string()]);
            let before = crate::access::recorded_reads_under(self.workspace.path());
            let hits = self
                .backend
                .collect_loc_script_usages(&keys, &self.fallback)
                .await
                .unwrap();
            let reads = crate::access::recorded_reads_under(self.workspace.path()) - before;
            (hits, reads)
        }

        fn open(&self, idx: usize, text: &str) {
            self.state
                .documents
                .lock()
                .open(
                    self.uri(idx),
                    ParsedDoc {
                        version: 1,
                        text: Arc::from(text),
                        ast: None,
                        ast_version: None,
                        ast_source_bytes: 0,
                        loc_cache: None,
                    },
                )
                .expect("the store accepts one small doc");
        }
    }

    /// Counts closed files read per lookup (#1432). Before the word filters every
    /// lookup, cold or warm, read all `LOC_SCRIPT_FILES`.
    #[tokio::test(flavor = "multi_thread")]
    async fn loc_script_lookup_reads_only_files_that_can_hold_the_key() {
        let fixture = LocScriptFixture::new();

        let (hits, reads) = fixture.lookup("rare_key").await;
        assert_eq!((hits.len(), reads), (1, LOC_SCRIPT_FILES), "cold rare");
        let (hits, reads) = fixture.lookup("rare_key").await;
        assert_eq!((hits.len(), reads), (1, 1), "warm rare");
        let (hits, reads) = fixture.lookup("common_key").await;
        assert_eq!(
            (hits.len(), reads),
            (10, 10),
            "warm common: comments and case"
        );
        let (hits, reads) = fixture.lookup("absent_key").await;
        assert_eq!((hits.len(), reads), (0, 0), "warm absent");
        let bytes = fixture.state.script_word_filters.lock().retained_bytes();
        assert!(bytes < LOC_SCRIPT_FILES * 400, "{bytes}");

        // A live buffer is read from memory, wins over its disk copy, and is
        // not filtered by the disk copy's words.
        fixture.open(7, "title = Rare_Key\n");
        let (hits, reads) = fixture.lookup("rare_key").await;
        assert_eq!((hits.len(), reads), (2, 1), "warm rare with a live buffer");
        fixture.open(RARE_FILE, "title = other\n");
        let (hits, reads) = fixture.lookup("rare_key").await;
        assert_eq!(
            (hits.len(), reads),
            (1, 0),
            "live buffer hides the disk text"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn loc_script_lookup_never_caches_a_buffer_opened_before_the_snapshot() {
        use crate::state::{HoldGate, HoldPoint};

        let fixture = Arc::new(LocScriptFixture::new());
        let gate = HoldGate::new(HoldPoint::NavigationSnapshotWalk);
        *fixture.state.hold_gate.lock() = Some(gate.clone());
        let lookup = tokio::spawn({
            let fixture = fixture.clone();
            async move { fixture.lookup("rare_key").await }
        });
        let arrived = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !gate.has_arrived() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        fixture.open(RARE_FILE, "title = other\n");
        gate.release();
        arrived.expect("lookup reached the snapshot");
        let (hits, reads) = lookup.await.unwrap();
        assert_eq!((hits.len(), reads), (0, LOC_SCRIPT_FILES - 1));

        fixture
            .state
            .documents
            .lock()
            .remove(&fixture.uri(RARE_FILE));
        let (hits, reads) = fixture.lookup("rare_key").await;
        assert_eq!((hits.len(), reads), (1, 1), "disk wins after close");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn loc_script_lookup_rereads_a_file_edited_on_disk() {
        let fixture = LocScriptFixture::new();
        fixture.lookup("rare_key").await;

        // Same size as before, so only the modification time can tell.
        let edited = fixture.path(5);
        let old = std::fs::read_to_string(&edited).unwrap();
        let new = old.replacen("filler_5 = yes", "rare_key = yes", 1);
        assert_eq!(old.len(), new.len());
        std::fs::write(&edited, new).unwrap();
        settle(&edited, 1800);
        let (hits, reads) = fixture.lookup("rare_key").await;
        assert_eq!((hits.len(), reads), (2, 2));

        // A file edited moments ago is never trusted, so the next lookup reads it.
        std::fs::write(&edited, "title = fresh\n").unwrap();
        let (hits, reads) = fixture.lookup("rare_key").await;
        assert_eq!((hits.len(), reads), (1, 2));
        let (_, reads) = fixture.lookup("rare_key").await;
        assert_eq!(reads, 2, "an unsettled file stays a candidate");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn loc_script_lookup_scans_keys_the_filter_cannot_judge() {
        let fixture = LocScriptFixture::new();
        fixture.lookup("rare_key").await;
        let (_, reads) = fixture.lookup("rare key").await;
        assert_eq!(reads, LOC_SCRIPT_FILES);
    }

    #[test]
    fn substring_search_folds_ascii_case_only() {
        assert!(has_ascii_case_insensitive_substring("a = My_Key", "my_key"));
        assert!(has_ascii_case_insensitive_substring("MY_KEY", "my_key"));
        assert!(has_ascii_case_insensitive_substring("x @key", "@KEY"));
        assert!(!has_ascii_case_insensitive_substring("`key", "@key"));
        assert!(!has_ascii_case_insensitive_substring("my_ke", "my_key"));
        assert!(has_ascii_case_insensitive_substring("9_key", "9_KEY"));
        assert!(has_ascii_case_insensitive_substring("anything", ""));
    }

    #[test]
    fn ascii_case_insensitive_substring_never_rejects_a_file_holding_the_key() {
        for text in [
            "value = TARGET_KEY\n",
            "quoted = \"target_key\"",
            "tTarget_Key",
            "target_key",
        ] {
            assert!(has_ascii_case_insensitive_substring(text, "target_key"));
        }
        for text in ["", "other_key = value", "1234567890t", "target_ke"] {
            assert!(!has_ascii_case_insensitive_substring(text, "target_key"));
        }
        assert!(has_ascii_case_insensitive_substring("", ""));
    }

    struct IndexedTypeNavigationFixture {
        backend: Backend,
        definition_uri: String,
        source_text: String,
        source_uri: Url,
        state: Arc<DocumentState>,
        _workspace: tempfile::TempDir,
        use_text: String,
        use_uris: Vec<String>,
    }

    impl IndexedTypeNavigationFixture {
        fn source_position(&self) -> Position {
            let column = self
                .source_text
                .find("my_instance")
                .expect("source contains the type instance") as u32;
            Position::new(0, column + 2)
        }

        fn references_params(&self, include_declaration: bool) -> ReferenceParams {
            ReferenceParams {
                text_document_position: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier {
                        uri: self.source_uri.clone(),
                    },
                    position: self.source_position(),
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                context: ReferenceContext {
                    include_declaration,
                },
            }
        }

        fn rename_params(&self) -> RenameParams {
            RenameParams {
                text_document_position: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier {
                        uri: self.source_uri.clone(),
                    },
                    position: self.source_position(),
                },
                new_name: "renamed_instance".to_string(),
                work_done_progress_params: Default::default(),
            }
        }

        fn one_closed_file_budget(&self) -> usize {
            let definition_len = std::fs::metadata(
                Url::parse(&self.definition_uri)
                    .expect("definition URI")
                    .to_file_path()
                    .expect("definition path"),
            )
            .expect("definition metadata")
            .len() as usize;
            let use_len = self.use_text.len();
            self.source_text.len() + (definition_len.max(use_len) + 1) * 5
        }
    }

    fn indexed_type_navigation_fixture(closed_use_count: usize) -> IndexedTypeNavigationFixture {
        use crate::navigation::test_rules::type_ref_ruleset;
        use cwtools_parser::parser::parse_string;

        let (backend, state) = backend();
        let workspace = tempfile::TempDir::new().expect("tmpdir");
        let events = workspace.path().join("events");
        std::fs::create_dir(&events).expect("events directory");
        let uri_of = |path: &std::path::Path| {
            Url::from_file_path(path)
                .expect("absolute path")
                .to_string()
        };
        let definition_path = events.join("definition.txt");
        let definition_uri = uri_of(&definition_path);
        let definition_text =
            "my_type = { id = my_instance kind = alpha active = yes name = title }\n";
        std::fs::write(&definition_path, definition_text).unwrap();
        let use_text = "my_type = { base = my_instance }\n".to_string();
        let use_uris = (0..closed_use_count)
            .map(|idx| {
                let path = events.join(format!("use-{idx}.txt"));
                std::fs::write(&path, &use_text).unwrap();
                uri_of(&path)
            })
            .collect::<Vec<_>>();
        let source_path = events.join("query.txt");
        let source_uri = Url::parse(&uri_of(&source_path)).expect("source URI");
        let source_text = "my_type = { base = my_instance }\n".to_string();
        let source_ast = Arc::new(parse_string(&source_text, &state.string_table));
        let mut rules = type_ref_ruleset();
        {
            let body = rules
                .root_rules
                .iter_mut()
                .find_map(|root| match root {
                    cwtools_rules::rules_types::RootRule::TypeRule(
                        name,
                        (cwtools_rules::rules_types::RuleType::NodeRule { rules, .. }, _),
                    ) if name == "my_type" => Some(rules),
                    _ => None,
                })
                .expect("my_type root rule exists");
            let mut children = body.to_vec();
            children.push((
                cwtools_rules::rules_types::RuleType::LeafRule {
                    left: cwtools_rules::rules_types::NewField::SpecificField("base".to_string()),
                    right: cwtools_rules::rules_types::NewField::TypeField(
                        cwtools_rules::rules_types::TypeType::Simple("my_type".to_string()),
                    ),
                },
                cwtools_rules::rules_types::Options::default(),
            ));
            *body = children.into();
        }
        rules.reindex();
        state.rules.write().ruleset = Some(Arc::new(rules.clone()));
        let root = std::fs::canonicalize(workspace.path()).expect("canonical root");
        let workspace_uri = Url::from_directory_path(workspace.path()).expect("workspace URI");
        {
            let mut config = state.config.write();
            config.authorized_roots = Arc::from([root.clone()]);
            config.editable_roots = Arc::from([root.clone()]);
            config.workspace_roots = vec![root];
            config.workspace_prefix =
                Some(crate::paths::workspace_prefix_of(workspace_uri.as_str()));
        }
        {
            let mut info = state.info_service.write();
            let definition = parse_string(definition_text, &state.string_table);
            info.index_file_with_path(
                &definition_uri,
                &definition,
                &state.string_table,
                &rules,
                "events/definition.txt",
            );
            for (idx, uri) in use_uris.iter().enumerate() {
                let source = parse_string(&use_text, &state.string_table);
                info.index_file_with_path(
                    uri,
                    &source,
                    &state.string_table,
                    &rules,
                    &format!("events/use-{idx}.txt"),
                );
            }
        }
        state
            .documents
            .lock()
            .open(
                source_uri.to_string(),
                ParsedDoc {
                    version: 1,
                    text: Arc::from(source_text.as_str()),
                    ast: Some(source_ast),
                    ast_version: Some(1),
                    ast_source_bytes: source_text.len(),
                    loc_cache: None,
                },
            )
            .expect("source document opens");

        IndexedTypeNavigationFixture {
            backend,
            definition_uri,
            source_text,
            source_uri,
            state,
            _workspace: workspace,
            use_text,
            use_uris,
        }
    }

    #[test]
    fn complete_use_site_collection_stays_complete_alongside_bounded_graph_path() {
        use crate::navigation::test_rules::type_ref_ruleset;
        use cwtools_parser::parser::parse_string;

        let (backend, state) = backend();
        let rules = type_ref_ruleset();
        state.rules.write().ruleset = Some(Arc::new(rules.clone()));
        {
            let mut info = state.info_service.write();
            let definition = parse_string(
                "my_type = { id = my_instance kind = alpha active = yes name = title }\n",
                &state.string_table,
            );
            info.index_file_with_path(
                "file:///definition.txt",
                &definition,
                &state.string_table,
                &rules,
                "events/definition.txt",
            );
            for idx in 0..12 {
                let source = parse_string("foo = { base = my_instance }\n", &state.string_table);
                info.index_file_with_path(
                    &format!("file:///closed-{idx}.txt"),
                    &source,
                    &state.string_table,
                    &rules,
                    "events/caller.txt",
                );
            }
        }

        let open_uri = "file:///events/open.txt";
        let open_text: Arc<str> = Arc::from("foo = { base = my_instance }\n");
        let open_ast = Arc::new(parse_string(&open_text, &state.string_table));
        state
            .documents
            .lock()
            .open(
                open_uri.to_string(),
                ParsedDoc {
                    version: 1,
                    text: open_text,
                    ast: Some(open_ast),
                    ast_version: Some(1),
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .expect("the open fixture is accepted");

        let complete = backend.collect_use_sites("my_type", "my_instance");
        let prefix = state.config.read().workspace_prefix.clone();
        let prepared = backend.prepare_graph_sites(&rules, &prefix);
        let (bounded, omitted) =
            backend.collect_use_sites_bounded(&prepared, "my_type", "my_instance", 3);

        assert_eq!(complete.len(), 13, "references/rename must remain complete");
        assert_eq!(bounded.len(), 3);
        assert_eq!(omitted, 10);
        assert_eq!(bounded[0].file.as_ref(), open_uri);
        assert_eq!(bounded[1].file.as_ref(), "file:///closed-0.txt");
    }

    /// The open-document path must be a refcount bump. `code_action`,
    /// `inlay_hint`, `code_lens` and the semantic-token fast paths all call
    /// this on a cursor move, so a copy here is a document-sized allocation
    /// per request; pointer identity is the proof there isn't one (#473).
    #[tokio::test(flavor = "multi_thread")]
    async fn file_text_for_open_doc_shares_the_buffer() {
        let (backend, state) = backend();
        let stored: Arc<str> = Arc::from("focus_tree = {\n\tid = tree\n}\n");
        state
            .documents
            .lock()
            .open(
                DOC_URI.to_string(),
                ParsedDoc {
                    version: 1,
                    text: stored.clone(),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .expect("the store accepts one small doc");

        // A cursor-move burst: every request must hand back the same buffer.
        for _ in 0..32 {
            let text = backend
                .file_text_for(DOC_URI)
                .await
                .expect("the doc is open");
            assert!(
                Arc::ptr_eq(&stored, &text),
                "file_text_for copied the open buffer instead of sharing it"
            );
        }

        // The store's handle and ours, and nothing left over from the burst.
        assert_eq!(Arc::strong_count(&stored), 2);
    }

    /// The closed-file path still reads through the access boundary, and a
    /// path outside every authorized root still reads as absent.
    #[tokio::test(flavor = "multi_thread")]
    async fn file_text_for_reads_a_closed_file_under_an_authorized_root() {
        let (backend, state) = backend();
        let ws = tempfile::TempDir::new().expect("tmpdir");
        let file = ws.path().join("a.txt");
        std::fs::write(&file, "foo = { }\n").unwrap();
        let uri = Url::from_file_path(&file)
            .expect("absolute path")
            .to_string();
        let outside = tempfile::TempDir::new().expect("tmpdir");
        let stray = outside.path().join("b.txt");
        std::fs::write(&stray, "bar = { }\n").unwrap();
        let stray_uri = Url::from_file_path(&stray)
            .expect("absolute path")
            .to_string();

        state.config.write().authorized_roots =
            Arc::from([std::fs::canonicalize(ws.path()).expect("canonical root")]);

        assert_eq!(
            backend.file_text_for(&uri).await.as_deref(),
            Some("foo = { }\n")
        );
        assert_eq!(backend.file_text_for(&stray_uri).await, None);
    }

    /// The streamed scan sees an open buffer as the editor has it, a closed
    /// file as it is on disk, and nothing outside the access boundary; each
    /// hit names the file it came from (#474).
    #[tokio::test(flavor = "multi_thread")]
    async fn scan_workspace_texts_covers_open_and_closed_files() {
        let (backend, state) = backend();
        let ws = tempfile::TempDir::new().expect("tmpdir");
        let on_disk = ws.path().join("closed.txt");
        std::fs::write(&on_disk, "closed = needle\n").unwrap();
        let open_path = ws.path().join("open.txt");
        std::fs::write(&open_path, "stale = needle\n").unwrap();
        let outside = tempfile::TempDir::new().expect("tmpdir");
        let stray = outside.path().join("stray.txt");
        std::fs::write(&stray, "stray = needle\n").unwrap();
        let uri_of = |path: &std::path::Path| {
            Url::from_file_path(path)
                .expect("absolute path")
                .to_string()
        };
        state.config.write().authorized_roots =
            Arc::from([std::fs::canonicalize(ws.path()).expect("canonical root")]);
        state
            .documents
            .lock()
            .open(
                uri_of(&open_path),
                ParsedDoc {
                    version: 2,
                    text: Arc::from("edited = needle\n"),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .expect("the store accepts one small doc");

        let mut hits = backend
            .scan_workspace_texts(vec![uri_of(&on_disk), uri_of(&open_path)], |uri, text| {
                text.lines()
                    .filter(|line| line.contains("needle"))
                    .map(|line| format!("{}:{}", uri.rsplit('/').next().unwrap(), line))
                    .collect()
            })
            .await
            .expect("open and authorized closed files are scanned");
        hits.sort();
        assert_eq!(
            hits,
            vec![
                "closed.txt:closed = needle".to_string(),
                "open.txt:edited = needle".to_string(),
            ]
        );
        let error = backend
            .scan_workspace_texts(vec![uri_of(&stray)], |_, _| Vec::<String>::new())
            .await
            .expect_err("an unauthorized scan target must not become a partial result");
        assert_eq!(
            error.code,
            tower_lsp::jsonrpc::ErrorCode::ServerError(REQUEST_FAILED)
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn workspace_text_scan_streams_over_peak_budget_and_refuses_quota_exhaustion() {
        let (backend, state) = backend();
        let ws = tempfile::TempDir::new().expect("tmpdir");
        let uri_of = |path: &std::path::Path| {
            Url::from_file_path(path)
                .expect("absolute path")
                .to_string()
        };
        let open_path = ws.path().join("open.txt");
        let open_uri = uri_of(&open_path);
        let open_text = "o=1\n";
        let closed_text = "c=1\n";
        let closed_uris = (0..100)
            .map(|idx| {
                let path = ws.path().join(format!("closed-{idx}.txt"));
                std::fs::write(&path, closed_text).unwrap();
                uri_of(&path)
            })
            .collect::<Vec<_>>();
        state.config.write().authorized_roots =
            Arc::from([std::fs::canonicalize(ws.path()).expect("canonical root")]);
        state
            .documents
            .lock()
            .open(
                open_uri.clone(),
                ParsedDoc {
                    version: 1,
                    text: Arc::from(open_text),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .expect("the store accepts the open buffer");
        let limit = crate::access::scan_peak_bytes(closed_text.len());
        *state.navigation_snapshot_budget_override.lock() = Some(limit);

        let mut all_uris = vec![open_uri.clone()];
        all_uris.extend(closed_uris.iter().cloned());
        let hits = backend
            .scan_workspace_texts(all_uris, |uri, text| vec![format!("{uri}:{}", text.trim())])
            .await
            .expect("files are scanned one at a time under the peak cap");
        assert_eq!(hits.len(), 101);
        assert!(open_text.len() + 100 * closed_text.len() > limit);

        *state.navigation_snapshot_budget_override.lock() = Some(limit - 1);
        let error = backend
            .scan_workspace_texts(vec![open_uri, closed_uris[0].clone()], |_, text| {
                vec![text.to_string()]
            })
            .await
            .expect_err("a file that cannot reserve its peak must fail closed");
        assert!(error.message.contains("total text read budget exceeded"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn workspace_text_scan_releases_multibyte_reservations() {
        let (backend, state) = backend();
        let ws = tempfile::TempDir::new().expect("tmpdir");
        let uri_of = |path: &std::path::Path| Url::from_file_path(path).unwrap().to_string();
        let closed = ws.path().join("closed.txt");
        std::fs::write(&closed, [0xff, b'\n']).unwrap();
        let open = ws.path().join("open.txt");
        let open_uri = uri_of(&open);
        let closed_uri = uri_of(&closed);
        let open_text = "😀\n";
        state.config.write().authorized_roots =
            Arc::from([std::fs::canonicalize(ws.path()).expect("canonical root")]);
        state
            .documents
            .lock()
            .open(
                open_uri.clone(),
                ParsedDoc {
                    version: 1,
                    text: Arc::from(open_text),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .unwrap();
        let limit = crate::access::scan_peak_bytes(open_text.len());
        *state.navigation_snapshot_budget_override.lock() = Some(limit);
        let mut texts = backend
            .scan_workspace_texts(vec![open_uri, closed_uri], |_, text| vec![text.to_string()])
            .await
            .expect("decoded multibyte and replacement text fit sequentially");
        texts.sort();
        assert_eq!(texts, vec!["ÿ\n", "😀\n"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn reference_result_walk_releases_async_worker() {
        let fixture = indexed_type_navigation_fixture(2);
        let backend = fixture.backend.clone();
        let params = fixture.references_params(false);
        let request = async move {
            backend.references_impl(params).await.unwrap();
        };
        crate::testing::assert_walk_releases_worker(
            &fixture.backend,
            crate::state::HoldPoint::ReferencesResultWalk,
            request,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn references_impl_returns_complete_results_or_budget_error() {
        let fixture = indexed_type_navigation_fixture(20);
        let logical_path = crate::paths::logical_path_from_uri(
            fixture.source_uri.as_str(),
            &fixture.state.config.read().workspace_prefix,
        );
        assert!(
            fixture
                .backend
                .resolve_at_cursor(
                    fixture.source_uri.as_str(),
                    fixture.source_position(),
                    &logical_path,
                )
                .is_some(),
            "cursor resolution must find the indexed open document at {logical_path}"
        );
        let hint = fixture
            .backend
            .rule_info_at_cursor(
                fixture.source_uri.as_str(),
                fixture.source_position(),
                &logical_path,
            )
            .expect("cursor resolves to a rule context")
            .hint;
        assert!(
            matches!(hint, ReferenceHint::TypeRef { .. }),
            "source must produce a type-reference hint, got {hint:?}"
        );
        let params = fixture.references_params(false);
        let complete = fixture
            .backend
            .references_impl(params.clone())
            .await
            .expect("under-cap references succeed")
            .expect("the indexed type reference resolves");
        let mut expected_uris = fixture.use_uris.iter().cloned().collect::<HashSet<_>>();
        expected_uris.insert(fixture.source_uri.to_string());
        assert_eq!(complete.len(), expected_uris.len());
        assert_eq!(
            complete
                .iter()
                .map(|location| location.uri.to_string())
                .collect::<HashSet<_>>(),
            expected_uris,
            "the result contains the open reference and every indexed closed reference"
        );

        let limit = fixture.one_closed_file_budget();
        *fixture.state.navigation_snapshot_budget_override.lock() = Some(limit);
        let one_site = fixture
            .backend
            .file_text_snapshots_for_navigation(&[
                fixture.source_uri.to_string(),
                fixture.use_uris[0].clone(),
            ])
            .await
            .expect("one closed indexed reference fits after the open buffer");
        assert_eq!(one_site.len(), 2);

        let error = fixture
            .backend
            .references_impl(params)
            .await
            .expect_err("multiple valid indexed references exceed the cumulative budget");
        assert_eq!(
            error.code,
            tower_lsp::jsonrpc::ErrorCode::ServerError(-32803)
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rename_scans_only_matching_open_text_once_per_reference_type() {
        use crate::navigation::{ast_leaf_visits, reset_ast_leaf_visits};
        use cwtools_parser::parser::parse_string;

        let fixture = indexed_type_navigation_fixture(3);
        let state = &fixture.state;
        let rules = r#"
            types = { type[my_type] = {
                path = "game/events"
                name_field = id
                subtype[alpha] = { kind = alpha }
            } }
            my_type = { id = scalar kind = scalar base = <my_type> child = <my_type.alpha> }
        "#;
        let rules = cwtools_rules::rules_converter::ast_to_ruleset(
            &parse_string(rules, &state.string_table),
            &state.string_table,
        );
        assert_eq!(rules.types[0].subtypes.len(), 1);
        state.rules.write().ruleset = Some(Arc::new(rules));
        for (uri, text) in fixture.use_uris.iter().zip([
            "my_type = { base = removed }\n",
            "my_type = { child = \"my_instance\" }\n",
        ]) {
            let stale = parse_string(&fixture.use_text, &state.string_table);
            state
                .documents
                .lock()
                .open(
                    uri.clone(),
                    ParsedDoc {
                        version: 2,
                        text: Arc::from(text),
                        ast: Some(Arc::new(stale)),
                        ast_version: Some(1),
                        ast_source_bytes: fixture.use_text.len(),
                        loc_cache: None,
                    },
                )
                .unwrap();
        }

        reset_ast_leaf_visits();
        let changes = fixture
            .backend
            .rename_impl(fixture.rename_params())
            .await
            .unwrap()
            .expect("rename resolves")
            .changes
            .unwrap();
        let edit = |start, end| {
            vec![TextEdit::new(
                Range::new(Position::new(0, start), Position::new(0, end)),
                "renamed_instance".to_string(),
            )]
        };
        assert_eq!(
            changes,
            HashMap::from([
                (fixture.source_uri, edit(19, 30)),
                (Url::parse(&fixture.definition_uri).unwrap(), edit(17, 28)),
                (Url::parse(&fixture.use_uris[1]).unwrap(), edit(20, 33)),
                (Url::parse(&fixture.use_uris[2]).unwrap(), edit(19, 30)),
            ])
        );
        // Two matching buffers, two leaves each, base type and one subtype.
        assert_eq!(ast_leaf_visits(), 8);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rename_skips_non_script_text_without_references_when_budgeting() {
        let fixture = indexed_type_navigation_fixture(0);
        let state = &fixture.state;
        let budget = fixture.one_closed_file_budget();
        *state.navigation_snapshot_budget_override.lock() = Some(budget);
        let text = format!("# my_instance {}", "x".repeat(budget));
        let ast = cwtools_parser::parser::parse_string(&text, &state.string_table);
        let uri = fixture.source_uri.join("notes.cwt").unwrap();
        crate::testing::open_document(&fixture.backend, uri.as_str(), &text);
        assert!(
            state
                .documents
                .lock()
                .set_ast(uri.as_str(), 1, Arc::new(ast))
        );
        let edit = fixture
            .backend
            .rename_impl(fixture.rename_params())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(edit.changes.unwrap().len(), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rename_impl_returns_complete_edits_or_budget_error() {
        let fixture = indexed_type_navigation_fixture(20);
        let edit = fixture
            .backend
            .rename_impl(fixture.rename_params())
            .await
            .expect("under-cap rename succeeds")
            .expect("the indexed type instance is renameable");
        let changes = edit.changes.expect("legacy workspace edits are enabled");
        let mut expected_uris = fixture.use_uris.iter().cloned().collect::<HashSet<_>>();
        expected_uris.insert(fixture.source_uri.to_string());
        expected_uris.insert(fixture.definition_uri.clone());
        assert_eq!(changes.len(), expected_uris.len());
        assert_eq!(
            changes.keys().map(Url::to_string).collect::<HashSet<_>>(),
            expected_uris,
            "the rename includes the definition and every indexed use"
        );
        assert_eq!(
            changes.values().map(Vec::len).sum::<usize>(),
            expected_uris.len()
        );
        assert!(
            changes
                .values()
                .flatten()
                .all(|edit| edit.new_text == "renamed_instance")
        );

        let limit = fixture.one_closed_file_budget();
        *fixture.state.navigation_snapshot_budget_override.lock() = Some(limit);
        for uri in [&fixture.definition_uri, &fixture.use_uris[0]] {
            let one_site = fixture
                .backend
                .file_text_snapshots_for_navigation(&[fixture.source_uri.to_string(), uri.clone()])
                .await
                .expect("an individual indexed rename target fits");
            assert_eq!(one_site.len(), 2);
        }
        let error = fixture
            .backend
            .rename_impl(fixture.rename_params())
            .await
            .expect_err("rename refuses exhaustion rather than returning a partial edit");
        assert_eq!(
            error.code,
            tower_lsp::jsonrpc::ErrorCode::ServerError(-32803)
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rename_impl_refuses_unresolvable_references_with_request_failed() {
        let fixture = indexed_type_navigation_fixture(1);
        let use_path = Url::parse(&fixture.use_uris[0])
            .expect("use URI")
            .to_file_path()
            .expect("use path");
        std::fs::remove_file(&use_path).expect("the closed use file is removed");
        let error = fixture
            .backend
            .rename_impl(fixture.rename_params())
            .await
            .expect_err("a rename whose references are unresolvable in text is refused");
        assert_eq!(
            error.code,
            tower_lsp::jsonrpc::ErrorCode::ServerError(-32803)
        );
        assert!(
            error
                .message
                .contains("reference(s) to 'my_instance' could not be located in text"),
            "got {:?}",
            error.message
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rename_impl_refuses_edits_outside_the_editable_roots_with_request_failed() {
        let fixture = indexed_type_navigation_fixture(1);
        fixture.state.config.write().editable_roots = Arc::from([]);
        let error = fixture
            .backend
            .rename_impl(fixture.rename_params())
            .await
            .expect_err("a rename touching files outside the editable roots is refused");
        assert_eq!(
            error.code,
            tower_lsp::jsonrpc::ErrorCode::ServerError(-32803)
        );
        assert!(
            error
                .message
                .contains("cwtools only edits files in the workspace folders"),
            "got {:?}",
            error.message
        );
    }

    #[test]
    fn navigation_snapshot_read_error_is_request_failed() {
        assert_eq!(
            navigation_snapshot_read_error().code,
            tower_lsp::jsonrpc::ErrorCode::ServerError(-32803)
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn navigation_snapshots_deduplicate_and_allow_exact_budget_boundary() {
        let (backend, state) = backend();
        let ws = tempfile::TempDir::new().expect("tmpdir");
        let open_path = ws.path().join("open.txt");
        let second_open_path = ws.path().join("second-open.txt");
        let closed_path = ws.path().join("closed.txt");
        std::fs::write(&closed_path, "c").unwrap();
        let uri_of = |path: &std::path::Path| {
            Url::from_file_path(path)
                .expect("absolute path")
                .to_string()
        };
        let open_uri = uri_of(&open_path);
        let second_open_uri = uri_of(&second_open_path);
        let closed_uri = uri_of(&closed_path);
        state.config.write().authorized_roots =
            Arc::from([std::fs::canonicalize(ws.path()).expect("canonical root")]);
        state
            .documents
            .lock()
            .open(
                open_uri.clone(),
                ParsedDoc {
                    version: 1,
                    text: Arc::from("open"),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .expect("the store accepts one small doc");
        state
            .documents
            .lock()
            .open(
                second_open_uri.clone(),
                ParsedDoc {
                    version: 1,
                    text: Arc::from("more"),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .expect("the store accepts another small doc");

        let uris = vec![
            open_uri.clone(),
            open_uri.clone(),
            closed_uri.clone(),
            closed_uri.clone(),
        ];
        let snapshots = backend
            .file_text_snapshots_for_navigation_with_limit(&uris, 14)
            .await
            .expect("4 open bytes + 10 bytes peak closed-read allowance");
        assert_eq!(snapshots.len(), 2, "duplicate URIs get one snapshot");
        assert_eq!(&*snapshots[&open_uri].text, "open");
        assert_eq!(&*snapshots[&closed_uri].text, "c");

        let error = backend
            .file_text_snapshots_for_navigation_with_limit(&uris, 13)
            .await
            .err()
            .expect("one byte below the required peak must refuse the request");
        assert!(error.message.contains("total text read budget exceeded"));

        let open_uris = vec![
            open_uri.clone(),
            open_uri.clone(),
            second_open_uri.clone(),
            second_open_uri.clone(),
        ];
        let open_snapshots = backend
            .file_text_snapshots_for_navigation_with_limit(&open_uris, 8)
            .await
            .expect("the two unique four-byte open buffers fit exactly");
        assert_eq!(open_snapshots.len(), 2);
        assert!(
            backend
                .file_text_snapshots_for_navigation_with_limit(&open_uris, 7)
                .await
                .is_err()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn open_snapshots_share_the_buffer_and_take_the_stored_hash() {
        use cwtools_cache::workspace::content_hash;

        let (backend, state) = backend();
        let ws = tempfile::TempDir::new().expect("tmpdir");
        let open_uri = Url::from_file_path(ws.path().join("open.txt"))
            .expect("absolute path")
            .to_string();
        let first: Arc<str> = Arc::from("open");
        state
            .documents
            .lock()
            .open(
                open_uri.clone(),
                ParsedDoc {
                    version: 3,
                    text: first.clone(),
                    ast: None,
                    ast_version: None,
                    ast_source_bytes: 0,
                    loc_cache: None,
                },
            )
            .expect("the store accepts one small doc");
        let stored = state.documents.lock().text_of(&open_uri).expect("open doc");
        let uris = [open_uri.clone()];

        let navigation = backend
            .file_text_snapshots_for_navigation_with_limit(&uris, 4)
            .await
            .expect("the open buffer fits its own length");
        let general = backend.file_text_snapshots_for(&uris).await;
        for snapshot in [&navigation[&open_uri], &general[&open_uri]] {
            assert!(Arc::ptr_eq(&snapshot.text, &stored), "the buffer is shared");
            assert_eq!(snapshot.content_hash, content_hash(&first));
            assert_eq!(snapshot.version, Some(3));
        }

        let second: Arc<str> = Arc::from("changed");
        state
            .documents
            .lock()
            .change(&open_uri, 4, second.clone())
            .expect("the open doc accepts the change");
        let after = backend.file_text_snapshots_for(&uris).await;
        let snapshot = &after[&open_uri];
        assert!(Arc::ptr_eq(&snapshot.text, &second));
        assert_eq!(snapshot.content_hash, content_hash(&second));
        assert_ne!(snapshot.content_hash, content_hash(&first));
        assert_eq!(snapshot.version, Some(4));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn navigation_snapshot_budget_covers_many_closed_files() {
        let (backend, state) = backend();
        let ws = tempfile::TempDir::new().expect("tmpdir");
        state.config.write().authorized_roots =
            Arc::from([std::fs::canonicalize(ws.path()).expect("canonical root")]);
        let uris = (0..10)
            .map(|idx| {
                let path = ws.path().join(format!("{idx}.txt"));
                std::fs::write(&path, "0123456789").unwrap();
                Url::from_file_path(path)
                    .expect("absolute path")
                    .to_string()
            })
            .collect::<Vec<_>>();

        let single = backend
            .file_text_snapshots_for_navigation_with_limit(&uris[..1], 55)
            .await
            .expect("one ten-byte file fits its 55-byte peak reservation");
        assert_eq!(single.len(), 1);

        let snapshots = backend
            .file_text_snapshots_for_navigation_with_limit(&uris, 550)
            .await
            .expect("all ten peak reservations fit");
        assert_eq!(snapshots.len(), 10);
        assert!(
            backend
                .file_text_snapshots_for_navigation_with_limit(&uris, 55)
                .await
                .is_err()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn navigation_snapshot_budget_does_not_refuse_overlapping_reads_that_fit_in_turn() {
        let (backend, state) = backend();
        let ws = tempfile::TempDir::new().expect("tmpdir");
        state.config.write().authorized_roots =
            Arc::from([std::fs::canonicalize(ws.path()).expect("canonical root")]);
        let file_bytes = 64 * 1024;
        let count = rayon::current_num_threads() * 4;
        let uris = (0..count)
            .map(|idx| {
                let path = ws.path().join(format!("{idx}.txt"));
                std::fs::write(&path, "x".repeat(file_bytes)).unwrap();
                Url::from_file_path(path)
                    .expect("absolute path")
                    .to_string()
            })
            .collect::<Vec<_>>();
        // Read one at a time, the last file's peak lands on the rest retained.
        let retained = file_bytes + 1;
        let limit = (count - 1) * retained + 5 * retained;

        let snapshots = backend
            .file_text_snapshots_for_navigation_with_limit(&uris, limit)
            .await
            .expect("more files than rayon threads still fit when read in turn");
        assert_eq!(snapshots.len(), count);
    }
}
