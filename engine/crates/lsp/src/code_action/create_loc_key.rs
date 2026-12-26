//! The quick fix that adds a missing localisation key, one at a time or all of a file's.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use tower_lsp::lsp_types::*;

use cwtools_localization::Lang;

use crate::Backend;
use crate::paths::source_column_to_lsp;

use super::payload::fix_from_data;

#[derive(Debug, Clone, PartialEq)]
pub(super) enum LocInsertTarget {
    ExistingFileAfterKey { uri: Url, key: String },
    ExistingFileAppend { uri: Url },
    NewFile { uri: Url },
}

fn sibling_loc_keys(
    defs: &[cwtools_rules::rules_types::TypeLocalisation],
    instance_name: &str,
    create_loc_key: &str,
) -> Vec<String> {
    defs.iter()
        .filter(|loc| loc.is_required_name_derived())
        .map(|loc| loc.derived_key(instance_name))
        .filter(|k| k != create_loc_key)
        .collect()
}

fn resolve_sibling_site(
    siblings: &[String],
    loc_locations: &crate::LocLocations,
    edit_roots: &[PathBuf],
    lang: Lang,
) -> Option<(std::sync::Arc<str>, String)> {
    let marker = format!("l_{lang}").to_ascii_lowercase();
    siblings.iter().find_map(|sib| {
        let (uri, _) = loc_locations.get(sib.to_ascii_lowercase().as_str())?;
        let fname = uri.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
        if !fname.contains(&marker) {
            return None;
        }
        crate::access::editable_path(uri, edit_roots).ok()?;
        Some((std::sync::Arc::clone(uri), sib.clone()))
    })
}

fn pick_lang_file(discovered: &[PathBuf], lang: Lang, edit_roots: &[PathBuf]) -> Option<PathBuf> {
    #[cfg(test)]
    tests::FALLBACK_SORTS.with(|n| n.set(n.get() + 1));
    let marker = format!("l_{lang}").to_ascii_lowercase();
    let mut matches: Vec<&PathBuf> = discovered
        .iter()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.to_ascii_lowercase().contains(&marker))
        })
        .collect();
    matches.sort();
    matches
        .into_iter()
        .find(|p| crate::access::editable_target(p, edit_roots).is_ok())
        .cloned()
}

fn generated_loc_file_path(workspace_root: &Path, lang: Lang) -> PathBuf {
    workspace_root
        .join("localisation")
        .join(format!("cwtools_generated_l_{lang}.yml"))
}

/// The per-language fallback tiers (an existing file, else the generated one), resolved on first
/// use and shared by every diagnostic of one request. Siblings stay specific to each key.
struct FallbackTargets<'r> {
    edit_roots: &'r [PathBuf],
    discovered: &'r [PathBuf],
    workspace_root: &'r Path,
    resolved: HashMap<Lang, Option<LocInsertTarget>>,
}

impl<'r> FallbackTargets<'r> {
    fn new(edit_roots: &'r [PathBuf], discovered: &'r [PathBuf], workspace_root: &'r Path) -> Self {
        Self {
            edit_roots,
            discovered,
            workspace_root,
            resolved: HashMap::new(),
        }
    }

    fn get(&mut self, lang: Lang) -> Option<LocInsertTarget> {
        let Self {
            edit_roots,
            discovered,
            workspace_root,
            resolved,
        } = self;
        resolved
            .entry(lang)
            .or_insert_with(|| fallback_target(lang, discovered, edit_roots, workspace_root))
            .clone()
    }
}

fn fallback_target(
    lang: Lang,
    discovered: &[PathBuf],
    edit_roots: &[PathBuf],
    workspace_root: &Path,
) -> Option<LocInsertTarget> {
    if let Some(path) = pick_lang_file(discovered, lang, edit_roots) {
        return Some(LocInsertTarget::ExistingFileAppend {
            uri: Url::from_file_path(&path).ok()?,
        });
    }
    let new_path = generated_loc_file_path(workspace_root, lang);
    crate::access::editable_target(&new_path, edit_roots).ok()?;
    Some(LocInsertTarget::NewFile {
        uri: Url::from_file_path(new_path).ok()?,
    })
}

/// Check each insertion tier against editable roots so a refused target falls through (#160).
fn resolve_loc_insert_target(
    lang: Lang,
    siblings: &[String],
    loc_locations: &crate::LocLocations,
    fallbacks: &mut FallbackTargets<'_>,
) -> Option<LocInsertTarget> {
    if let Some((uri, key)) =
        resolve_sibling_site(siblings, loc_locations, fallbacks.edit_roots, lang)
    {
        return Some(LocInsertTarget::ExistingFileAfterKey {
            uri: Url::parse(&uri).ok()?,
            key,
        });
    }
    fallbacks.get(lang)
}

fn stub_line(key: &str) -> String {
    format!(" {key}:0 \"TODO\"")
}

/// What one target snapshot answers for every insertion in a request: its line facts and, for
/// anchored insertions, where each key first appears.
struct TargetText<'t> {
    text: &'t str,
    eol: &'static str,
    ends_with_nl: bool,
    line_count: u32,
    last_line: &'t str,
    /// Lowercased key to the 0-based line of its first entry; `None` when the file does not parse.
    anchors: OnceCell<Option<HashMap<String, u32>>>,
}

impl<'t> TargetText<'t> {
    fn new(text: &'t str) -> Self {
        Self {
            text,
            eol: if text.contains("\r\n") { "\r\n" } else { "\n" },
            ends_with_nl: text.ends_with('\n'),
            line_count: text.lines().count() as u32,
            last_line: text.lines().last().unwrap_or(""),
            anchors: OnceCell::new(),
        }
    }

    /// The 0-based line of the first entry named `key`, ignoring ASCII case.
    fn anchor_line(&self, uri: &Url, key: &str) -> Option<u32> {
        let anchors = self.anchors.get_or_init(|| {
            let parsed = cwtools_localization::parse_loc_text(self.text, uri.as_str()).ok()?;
            let mut lines = HashMap::with_capacity(parsed.entries.len());
            for entry in &parsed.entries {
                lines
                    .entry(entry.key.to_ascii_lowercase())
                    .or_insert(entry.position.line.saturating_sub(1) as u32);
            }
            Some(lines)
        });
        anchors.as_ref()?.get(&key.to_ascii_lowercase()).copied()
    }

    /// Position and text to insert `stub` as a new line after 0-based line `after_line0`. A file
    /// with no trailing newline anchors at the end of its last line and prepends the EOL; an
    /// empty file has nothing to anchor on.
    fn insert_stub_after_line(
        &self,
        after_line0: u32,
        stub: &str,
        encoding: &PositionEncodingKind,
    ) -> (Position, String) {
        let eol = self.eol;
        if self.text.is_empty() {
            return (Position::new(0, 0), format!("{stub}{eol}"));
        }
        let next_line_exists = after_line0 + 1 < self.line_count
            || (after_line0 + 1 == self.line_count && self.ends_with_nl);
        if next_line_exists {
            (Position::new(after_line0 + 1, 0), format!("{stub}{eol}"))
        } else {
            let line_text = if after_line0 + 1 == self.line_count {
                self.last_line
            } else {
                ""
            };
            let col = source_column_to_lsp(line_text, line_text.chars().count() as u32, encoding);
            (Position::new(after_line0, col), format!("{eol}{stub}"))
        }
    }
}

/// A BOM is not `is_whitespace`, so BOM-only and whitespace-only files still count as empty (#1255).
fn is_effectively_empty(text: &str) -> bool {
    text.chars().all(|c| c == '\u{FEFF}' || c.is_whitespace())
}

fn insert_edit_op(
    uri: Url,
    version: Option<i32>,
    pos: Position,
    new_text: String,
) -> DocumentChangeOperation {
    range_edit_op(uri, version, Range::new(pos, pos), new_text)
}

fn range_edit_op(
    uri: Url,
    version: Option<i32>,
    range: Range,
    new_text: String,
) -> DocumentChangeOperation {
    DocumentChangeOperation::Edit(TextDocumentEdit {
        text_document: OptionalVersionedTextDocumentIdentifier { uri, version },
        edits: vec![OneOf::Left(TextEdit { range, new_text })],
    })
}

struct LocKeyCandidate<'d> {
    diag: &'d Diagnostic,
    title: String,
    key: String,
    targets: Vec<(Lang, LocInsertTarget)>,
}

/// The first candidate (batch order) needing a not-yet-existing loc file, per language.
/// A later candidate needing the same new file folds into it instead of re-creating the
/// file (#142): two `NewFile` targets from one discovery snapshot would duplicate the header.
fn new_file_owners<'a>(
    all_targets: impl IntoIterator<Item = &'a [(Lang, LocInsertTarget)]>,
) -> HashMap<Lang, usize> {
    let mut owners = HashMap::new();
    for (idx, targets) in all_targets.into_iter().enumerate() {
        for (lang, target) in targets {
            if matches!(target, LocInsertTarget::NewFile { .. }) {
                owners.entry(*lang).or_insert(idx);
            }
        }
    }
    owners
}

fn candidate_operations(
    cand: &LocKeyCandidate<'_>,
    owners: &HashMap<Lang, usize>,
    self_idx: usize,
    headed: &mut HashSet<(Lang, String)>,
    empty_targets: &HashSet<(Lang, String)>,
    existing_file_ops: &mut impl FnMut(
        &LocInsertTarget,
        Lang,
        bool,
        &str,
    ) -> Option<Vec<DocumentChangeOperation>>,
) -> Option<Vec<DocumentChangeOperation>> {
    let stub = stub_line(&cand.key);
    let mut operations = Vec::new();
    // Failed candidates must not reserve headers their discarded edits never insert.
    let mut headed_here = HashSet::new();
    for (lang, target) in &cand.targets {
        let ops = match target {
            LocInsertTarget::NewFile { uri } if owners.get(lang) == Some(&self_idx) => Some(vec![
                DocumentChangeOperation::Op(ResourceOp::Create(CreateFile {
                    uri: uri.clone(),
                    options: Some(CreateFileOptions {
                        overwrite: Some(false),
                        ignore_if_exists: Some(true),
                    }),
                    annotation_id: None,
                })),
                insert_edit_op(
                    uri.clone(),
                    None,
                    Position::new(0, 0),
                    format!("\u{FEFF}l_{lang}:\n{stub}\n"),
                ),
            ]),
            LocInsertTarget::NewFile { uri } => Some(vec![insert_edit_op(
                uri.clone(),
                None,
                Position::new(0, 0),
                format!("{stub}\n"),
            )]),
            other => {
                let site = match other {
                    LocInsertTarget::ExistingFileAppend { uri } => Some((*lang, uri.to_string())),
                    _ => None,
                };
                let write_header = site.as_ref().is_some_and(|site| {
                    empty_targets.contains(site)
                        && !headed.contains(site)
                        && !headed_here.contains(site)
                });
                let ops = existing_file_ops(other, *lang, write_header, &stub)?;
                if let Some(site) = write_header.then_some(site).flatten() {
                    headed_here.insert(site);
                }
                Some(ops)
            }
        };
        operations.extend(ops?);
    }
    headed.extend(headed_here);
    Some(operations)
}

fn merge_operations(
    into: &mut Vec<DocumentChangeOperation>,
    new_ops: Vec<DocumentChangeOperation>,
) {
    for new_op in new_ops {
        let DocumentChangeOperation::Edit(new_edit) = new_op else {
            into.push(new_op);
            continue;
        };
        let existing = into.iter_mut().find_map(|op| match op {
            DocumentChangeOperation::Edit(e)
                if e.text_document.uri == new_edit.text_document.uri =>
            {
                Some(e)
            }
            _ => None,
        });
        match existing {
            Some(e) => e.edits.extend(new_edit.edits),
            None => into.push(DocumentChangeOperation::Edit(new_edit)),
        }
    }
}

/// Initialize each empty target once per returned action.
fn build_create_loc_key_batch<'d>(
    candidates: &[LocKeyCandidate<'d>],
    empty_targets: &HashSet<(Lang, String)>,
    mut existing_file_ops: impl FnMut(
        &LocInsertTarget,
        Lang,
        bool,
        &str,
    ) -> Option<Vec<DocumentChangeOperation>>,
) -> Vec<CodeAction> {
    let owners = new_file_owners(candidates.iter().map(|c| c.targets.as_slice()));
    let fold_into: Vec<Option<usize>> = candidates
        .iter()
        .enumerate()
        .map(|(idx, cand)| {
            cand.targets.iter().find_map(|(lang, target)| {
                if !matches!(target, LocInsertTarget::NewFile { .. }) {
                    return None;
                }
                let &owner_idx = owners.get(lang)?;
                (owner_idx != idx).then_some(owner_idx)
            })
        })
        .collect();

    let mut actions: Vec<CodeAction> = Vec::new();
    let mut built_index: Vec<Option<usize>> = vec![None; candidates.len()];
    let mut headed_by_action: Vec<HashSet<(Lang, String)>> = Vec::new();

    for (idx, cand) in candidates.iter().enumerate() {
        if fold_into[idx].is_some() {
            continue;
        }
        let mut headed = HashSet::new();
        let Some(operations) = candidate_operations(
            cand,
            &owners,
            idx,
            &mut headed,
            empty_targets,
            &mut existing_file_ops,
        ) else {
            continue;
        };
        built_index[idx] = Some(actions.len());
        headed_by_action.push(headed);
        actions.push(CodeAction {
            title: cand.title.clone(),
            kind: Some(CodeActionKind::QUICKFIX),
            diagnostics: Some(vec![cand.diag.clone()]),
            edit: Some(WorkspaceEdit {
                changes: None,
                document_changes: Some(DocumentChanges::Operations(operations)),
                change_annotations: None,
            }),
            ..Default::default()
        });
    }

    for (idx, cand) in candidates.iter().enumerate() {
        let Some(owner_idx) = fold_into[idx] else {
            continue;
        };
        let Some(owner_pos) = built_index[owner_idx] else {
            continue; // the owner's own action failed to build; drop this too
        };
        let Some(folded_ops) = candidate_operations(
            cand,
            &owners,
            idx,
            &mut headed_by_action[owner_pos],
            empty_targets,
            &mut existing_file_ops,
        ) else {
            continue; // this candidate's own languages didn't all build
        };
        let Some(owner_action) = actions.get_mut(owner_pos) else {
            continue;
        };
        if let Some(WorkspaceEdit {
            document_changes: Some(DocumentChanges::Operations(ops)),
            ..
        }) = owner_action.edit.as_mut()
        {
            merge_operations(ops, folded_ops);
        }
        match owner_action.diagnostics.as_mut() {
            Some(diags) => diags.push(cand.diag.clone()),
            None => owner_action.diagnostics = Some(vec![cand.diag.clone()]),
        }
    }

    for action in &mut actions {
        if let Some(DocumentChanges::Operations(ops)) = action
            .edit
            .as_ref()
            .and_then(|edit| edit.document_changes.as_ref())
        {
            let versions: Vec<_> = ops
                .iter()
                .filter_map(|op| match op {
                    DocumentChangeOperation::Edit(edit) => Some(&edit.text_document),
                    DocumentChangeOperation::Op(_) => None,
                })
                .collect();
            action.data = Some(serde_json::json!({ "cwtoolsDocumentVersions": versions }));
        }
    }
    actions
}

impl Backend {
    /// Build the "Create localisation key" action for every context diagnostic carrying a
    /// `create_loc_key` fix payload (CW100). Two keys landing in the same not-yet-existing file
    /// share one header instead of each inserting their own (#142).
    pub(super) async fn create_loc_key_actions(
        &self,
        uri: &Url,
        diagnostics: &[Diagnostic],
        encoding: &PositionEncodingKind,
    ) -> Vec<CodeActionOrCommand> {
        let candidates: Vec<(&Diagnostic, String, String)> = diagnostics
            .iter()
            .filter_map(|d| {
                let payload = d.data.as_ref().and_then(fix_from_data)?;
                let key = payload.create_loc_key?;
                Some((d, payload.title, key))
            })
            .collect();
        if candidates.is_empty() {
            return Vec::new();
        }
        let (workspace_root, edit_roots, ignore_files, ignore_dirs) = {
            let cfg = self.state.config.read();
            let Some(ws_uri) = cfg.workspace_uri.clone() else {
                return Vec::new();
            };
            let Some(root) = crate::access::file_uri_to_path(&ws_uri) else {
                return Vec::new();
            };
            (
                root,
                cfg.editable_roots.clone(),
                cfg.ignore_file_patterns.clone(),
                cfg.ignore_dir_patterns.clone(),
            )
        };
        let langs: Vec<Lang> = {
            let cfg = self.state.config.read();
            cfg.loc_languages
                .clone()
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| vec![Lang::English])
        };
        // Cache discovery because code-action requests also fire on cursor movement (#134).
        let discovered = {
            let cur_sig = *self.state.last_loc_signature.lock();
            let cached = self.state.loc_discovery_cache.lock().clone();
            match cached {
                Some((root, files, sig)) if root == workspace_root && sig == cur_sig => files,
                _ => {
                    let discovered_root = workspace_root.clone();
                    let files = match tokio::task::spawn_blocking(move || {
                        cwtools_driver::discover_localisation_files(
                            &[discovered_root],
                            &ignore_files,
                            &ignore_dirs,
                            cwtools_driver::DiscoveryPolicy::Workspace,
                        )
                    })
                    .await
                    {
                        Ok(Ok(discovery)) => {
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
                        Ok(Err(error)) => {
                            tracing::warn!(error = %error, "localisation discovery failed");
                            Vec::new()
                        }
                        Err(error) => {
                            tracing::warn!(error = %error, "localisation discovery task failed");
                            Vec::new()
                        }
                    };
                    *self.state.loc_discovery_cache.lock() =
                        Some((workspace_root.clone(), files.clone(), cur_sig));
                    files
                }
            }
        };

        // Hold the rules and index locks only for this scope, not the filesystem work below.
        let siblings: Vec<Vec<String>> = {
            let rules = self.state.rules.read();
            let info = self.state.info_service.read();
            match rules.ruleset.as_ref() {
                Some(ruleset) => {
                    let instances = info.type_index.instances_in_file(uri.as_str());
                    candidates
                        .iter()
                        .map(|(diag, _, key)| {
                            sibling_loc_keys_at_line(
                                ruleset,
                                &instances,
                                diag.range.start.line + 1,
                                key,
                            )
                        })
                        .collect()
                }
                None => vec![Vec::new(); candidates.len()],
            }
        };

        let resolved: Vec<LocKeyCandidate<'_>> = {
            let loc_locations = self.state.loc_locations.read();
            let mut fallbacks = FallbackTargets::new(&edit_roots, &discovered, &workspace_root);
            candidates
                .into_iter()
                .zip(&siblings)
                .filter_map(|((diag, title, key), siblings)| {
                    let targets = langs
                        .iter()
                        .map(|&lang| {
                            resolve_loc_insert_target(
                                lang,
                                siblings,
                                &loc_locations,
                                &mut fallbacks,
                            )
                            .map(|target| (lang, target))
                        })
                        .collect::<Option<Vec<_>>>()?;
                    Some(LocKeyCandidate {
                        diag,
                        title,
                        key,
                        targets,
                    })
                })
                .collect()
        };

        let target_uris: Vec<String> = resolved
            .iter()
            .flat_map(|candidate| candidate.targets.iter())
            .map(|(_, target)| match target {
                LocInsertTarget::ExistingFileAfterKey { uri, .. }
                | LocInsertTarget::ExistingFileAppend { uri }
                | LocInsertTarget::NewFile { uri } => uri.to_string(),
            })
            .collect();
        let texts = self.file_text_snapshots_for(&target_uris).await;
        let empty_targets: HashSet<(Lang, String)> = resolved
            .iter()
            .flat_map(|candidate| candidate.targets.iter())
            .filter_map(|(lang, target)| match target {
                LocInsertTarget::ExistingFileAppend { uri }
                    if texts
                        .get(uri.as_str())
                        .is_some_and(|s| is_effectively_empty(&s.text)) =>
                {
                    Some((*lang, uri.to_string()))
                }
                _ => None,
            })
            .collect();

        existing_file_batch(&resolved, &empty_targets, encoding, &texts)
            .into_iter()
            .map(CodeActionOrCommand::CodeAction)
            .collect()
    }
}

/// The sibling keys of the instance defined on `line` that owns `create_loc_key`, from the
/// file's instances collected once per request.
fn sibling_loc_keys_at_line(
    ruleset: &cwtools_rules::rules_types::RuleSet,
    instances: &[(&str, &cwtools_info::TypeInstance)],
    line: u32,
    create_loc_key: &str,
) -> Vec<String> {
    instances
        .iter()
        .find_map(|(type_name, inst)| {
            if inst.location.line != line {
                return None;
            }
            let td = ruleset.types.iter().find(|td| td.name == *type_name)?;
            let owns_key = td.localisation.iter().any(|loc| {
                loc.is_required_name_derived() && loc.derived_key(&inst.name) == create_loc_key
            });
            owns_key.then(|| sibling_loc_keys(&td.localisation, &inst.name, create_loc_key))
        })
        .unwrap_or_default()
}

fn existing_file_batch(
    candidates: &[LocKeyCandidate<'_>],
    empty_targets: &HashSet<(Lang, String)>,
    encoding: &PositionEncodingKind,
    texts: &HashMap<String, crate::FileTextSnapshot>,
) -> Vec<CodeAction> {
    let mut targets = TargetTexts::new(texts);
    build_create_loc_key_batch(
        candidates,
        empty_targets,
        |target, lang, write_header, stub| {
            loc_insert_operations(target, lang, write_header, stub, encoding, &mut targets)
        },
    )
}

/// The snapshots one request edits, each prepared on first use and reused for every key aimed at it.
struct TargetTexts<'t> {
    snapshots: &'t HashMap<String, crate::FileTextSnapshot>,
    prepared: HashMap<&'t str, TargetText<'t>>,
}

impl<'t> TargetTexts<'t> {
    fn new(snapshots: &'t HashMap<String, crate::FileTextSnapshot>) -> Self {
        Self {
            snapshots,
            prepared: HashMap::new(),
        }
    }

    fn get(&mut self, uri: &Url) -> Option<(Option<i32>, &TargetText<'t>)> {
        let (key, snapshot) = self.snapshots.get_key_value(uri.as_str())?;
        let prepared = self
            .prepared
            .entry(key.as_str())
            .or_insert_with(|| TargetText::new(&snapshot.text));
        Some((snapshot.version, prepared))
    }
}

/// One English action per entry of `targets` against a single file, as a request with that many
/// diagnostics builds them: `Some(key)` inserts after that key, `None` appends. For the bench.
pub fn single_file_actions(
    uri: &Url,
    text: &str,
    targets: &[Option<&str>],
    encoding: &PositionEncodingKind,
) -> Vec<CodeAction> {
    let diag = Diagnostic::default();
    let candidates: Vec<LocKeyCandidate<'_>> = targets
        .iter()
        .enumerate()
        .map(|(idx, anchor)| {
            let target = match anchor {
                Some(key) => LocInsertTarget::ExistingFileAfterKey {
                    uri: uri.clone(),
                    key: (*key).to_string(),
                },
                None => LocInsertTarget::ExistingFileAppend { uri: uri.clone() },
            };
            LocKeyCandidate {
                diag: &diag,
                title: format!("Create localisation key new_{idx}"),
                key: format!("new_{idx}"),
                targets: vec![(Lang::English, target)],
            }
        })
        .collect();
    let texts = HashMap::from([(
        uri.to_string(),
        crate::FileTextSnapshot {
            text: text.into(),
            version: Some(1),
            content_hash: 0,
        },
    )]);
    existing_file_batch(&candidates, &HashSet::new(), encoding, &texts)
}

/// The `Edit` operations for the two existing-file `LocInsertTarget` variants.
/// `NewFile` is `None` here: `build_create_loc_key_batch` builds and dedupes it
/// directly instead, since it needs no file read (#142).
fn loc_insert_operations(
    target: &LocInsertTarget,
    lang: Lang,
    write_header: bool,
    stub: &str,
    encoding: &PositionEncodingKind,
    texts: &mut TargetTexts<'_>,
) -> Option<Vec<DocumentChangeOperation>> {
    match target {
        LocInsertTarget::ExistingFileAfterKey { uri, key } => {
            let (version, text) = texts.get(uri)?;
            let anchor_line = text.anchor_line(uri, key)?;
            let (pos, insert_text) = text.insert_stub_after_line(anchor_line, stub, encoding);
            Some(vec![insert_edit_op(uri.clone(), version, pos, insert_text)])
        }
        LocInsertTarget::ExistingFileAppend { uri } => {
            let (version, text) = texts.get(uri)?;
            if is_effectively_empty(text.text) {
                // One header edit replaces the whole body, so a stray BOM is consumed and a folded stub lands past it (#1255).
                let end = crate::lines::DocLines::new(text.text, encoding.clone())
                    .document_end_position();
                let op = if write_header {
                    range_edit_op(
                        uri.clone(),
                        version,
                        Range::new(Position::new(0, 0), end),
                        format!("\u{FEFF}l_{lang}:\n{stub}\n"),
                    )
                } else {
                    range_edit_op(
                        uri.clone(),
                        version,
                        Range::new(end, end),
                        format!("{stub}\n"),
                    )
                };
                return Some(vec![op]);
            }
            let last_line0 = text.line_count.saturating_sub(1);
            let (pos, insert_text) = text.insert_stub_after_line(last_line0, stub, encoding);
            Some(vec![insert_edit_op(uri.clone(), version, pos, insert_text)])
        }
        LocInsertTarget::NewFile { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::path::Path;

    thread_local! {
        /// Counts `pick_lang_file` runs (one filter and sort each) on this test's thread.
        pub(super) static FALLBACK_SORTS: Cell<usize> = const { Cell::new(0) };
    }

    /// One-shot resolution with its own fallback cache, for tests of a single target.
    fn resolve_loc_insert_target(
        lang: Lang,
        siblings: &[String],
        loc_locations: &crate::LocLocations,
        edit_roots: &[PathBuf],
        discovered: &[PathBuf],
        workspace_root: &Path,
    ) -> Option<LocInsertTarget> {
        let mut fallbacks = FallbackTargets::new(edit_roots, discovered, workspace_root);
        super::resolve_loc_insert_target(lang, siblings, loc_locations, &mut fallbacks)
    }

    fn loc_def(
        name: &str,
        prefix: &str,
        suffix: &str,
    ) -> cwtools_rules::rules_types::TypeLocalisation {
        cwtools_rules::rules_types::TypeLocalisation {
            name: name.to_string(),
            prefix: prefix.to_string(),
            suffix: suffix.to_string(),
            required: true,
            optional: false,
            explicit_field: None,
            replace_scopes: None,
            primary: false,
        }
    }

    #[test]
    fn sibling_loc_keys_excludes_self_and_non_required() {
        let mut optional_def = loc_def("desc", "", "_desc");
        optional_def.optional = true;
        let defs = vec![
            loc_def("name", "", ""),
            loc_def("desc", "", "_desc"),
            optional_def,
            loc_def("title", "", "_title"),
        ];
        let siblings = sibling_loc_keys(&defs, "my_thing", "my_thing_desc");
        assert_eq!(siblings, vec!["my_thing", "my_thing_title"]);
    }

    fn loc_locations_with(entries: &[(&str, &str, u32)]) -> crate::LocLocations {
        entries
            .iter()
            .map(|(key, uri, line)| {
                (
                    std::sync::Arc::from(key.to_ascii_lowercase()),
                    (std::sync::Arc::from(*uri), *line),
                )
            })
            .collect()
    }

    fn edit_roots(dirs: [&Path; 1]) -> Vec<PathBuf> {
        dirs.iter()
            .map(|d| std::fs::canonicalize(d).expect("canonical root"))
            .collect()
    }

    fn write_loc_file(root: &Path, rel: &str) -> (PathBuf, String) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("a parent")).unwrap();
        std::fs::write(&path, "l_english:\n my_thing:0 \"Thing\"\n").unwrap();
        let uri = Url::from_file_path(&path)
            .expect("absolute path")
            .to_string();
        (path, uri)
    }

    #[test]
    fn resolve_sibling_site_picks_the_matching_workspace_language_file() {
        let ws = tempfile::tempdir().unwrap();
        let (_, uri) = write_loc_file(ws.path(), "localisation/things_l_english.yml");
        let locs = loc_locations_with(&[("my_thing", &uri, 4)]);
        let siblings = vec!["my_thing".to_string()];
        let hit = resolve_sibling_site(&siblings, &locs, &edit_roots([ws.path()]), Lang::English)
            .expect("a hit");
        assert_eq!(hit.0.as_ref(), uri);
        assert_eq!(hit.1, "my_thing");
    }

    #[test]
    fn resolve_sibling_site_rejects_a_vanilla_definition() {
        let ws = tempfile::tempdir().unwrap();
        let vanilla = tempfile::tempdir().unwrap();
        let (_, uri) = write_loc_file(vanilla.path(), "localisation/things_l_english.yml");
        let locs = loc_locations_with(&[("my_thing", &uri, 4)]);
        let siblings = vec!["my_thing".to_string()];
        assert!(
            resolve_sibling_site(&siblings, &locs, &edit_roots([ws.path()]), Lang::English)
                .is_none()
        );
    }

    /// The reported bug (#160): workspace `…/mod` and base game `…/mod-vanilla`.
    #[test]
    fn resolve_sibling_site_rejects_a_sibling_directory_sharing_a_name_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("mod");
        std::fs::create_dir(&ws).unwrap();
        let (_, uri) = write_loc_file(
            &tmp.path().join("mod-vanilla"),
            "localisation/things_l_english.yml",
        );
        let locs = loc_locations_with(&[("my_thing", &uri, 4)]);
        let siblings = vec!["my_thing".to_string()];
        assert!(
            resolve_sibling_site(&siblings, &locs, &edit_roots([&ws]), Lang::English).is_none(),
            "`mod-vanilla` is not inside `mod`"
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolve_sibling_site_skips_a_symlinked_site_and_falls_through() {
        let ws = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let (target, _) = write_loc_file(outside.path(), "secrets_l_english.yml");
        let link = ws.path().join("localisation/linked_l_english.yml");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let link_uri = Url::from_file_path(&link).unwrap().to_string();
        let (_, real_uri) = write_loc_file(ws.path(), "localisation/real_l_english.yml");

        let locs =
            loc_locations_with(&[("my_thing", &link_uri, 1), ("my_thing_title", &real_uri, 9)]);
        let siblings = vec!["my_thing".to_string(), "my_thing_title".to_string()];
        let hit = resolve_sibling_site(&siblings, &locs, &edit_roots([ws.path()]), Lang::English)
            .expect("falls through to the real site");
        assert_eq!(hit.0.as_ref(), real_uri);
        assert_eq!(hit.1, "my_thing_title");
    }

    #[test]
    fn resolve_sibling_site_rejects_the_wrong_language_file() {
        let ws = tempfile::tempdir().unwrap();
        let (_, uri) = write_loc_file(ws.path(), "localisation/things_l_french.yml");
        let locs = loc_locations_with(&[("my_thing", &uri, 4)]);
        let siblings = vec!["my_thing".to_string()];
        assert!(
            resolve_sibling_site(&siblings, &locs, &edit_roots([ws.path()]), Lang::English)
                .is_none()
        );
    }

    #[test]
    fn resolve_sibling_site_tries_siblings_in_order() {
        let ws = tempfile::tempdir().unwrap();
        let (_, uri) = write_loc_file(ws.path(), "localisation/things_l_english.yml");
        let locs = loc_locations_with(&[("my_thing_title", &uri, 9)]);
        let siblings = vec!["my_thing".to_string(), "my_thing_title".to_string()];
        let hit = resolve_sibling_site(&siblings, &locs, &edit_roots([ws.path()]), Lang::English)
            .expect("a hit");
        assert_eq!(hit.1, "my_thing_title");
    }

    #[test]
    fn pick_lang_file_matches_by_name_and_sorts_for_determinism() {
        let ws = tempfile::tempdir().unwrap();
        let (z, _) = write_loc_file(ws.path(), "localisation/z_l_english.yml");
        let (a, _) = write_loc_file(ws.path(), "localisation/a_l_english.yml");
        let (fr, _) = write_loc_file(ws.path(), "localisation/other_l_french.yml");
        let picked = pick_lang_file(&[z, a.clone(), fr], Lang::English, &edit_roots([ws.path()]))
            .expect("a match");
        assert_eq!(picked, a);
    }

    #[test]
    fn pick_lang_file_none_when_no_file_matches() {
        let ws = tempfile::tempdir().unwrap();
        let (fr, _) = write_loc_file(ws.path(), "localisation/other_l_french.yml");
        assert!(pick_lang_file(&[fr], Lang::English, &edit_roots([ws.path()])).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn pick_lang_file_skips_a_symlinked_candidate() {
        let ws = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let (target, _) = write_loc_file(outside.path(), "secrets_l_english.yml");
        let link = ws.path().join("localisation/a_l_english.yml");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let (real, _) = write_loc_file(ws.path(), "localisation/b_l_english.yml");

        let picked = pick_lang_file(
            &[link, real.clone()],
            Lang::English,
            &edit_roots([ws.path()]),
        )
        .expect("the real file");
        assert_eq!(picked, real);
    }

    #[test]
    fn insert_stub_after_line_mid_file_inserts_on_the_next_line() {
        let text = "l_english:\n my_thing:0 \"Thing\"\n my_thing_title:0 \"Title\"\n";
        let (pos, insert) = TargetText::new(text).insert_stub_after_line(
            1,
            " my_thing_desc:0 \"TODO\"",
            &PositionEncodingKind::UTF16,
        );
        assert_eq!(pos, Position::new(2, 0));
        assert_eq!(insert, " my_thing_desc:0 \"TODO\"\n");
    }

    #[test]
    fn insert_stub_after_line_at_eof_with_trailing_newline() {
        let text = "l_english:\n my_thing:0 \"Thing\"\n";
        let (pos, insert) = TargetText::new(text).insert_stub_after_line(
            1,
            " my_thing_desc:0 \"TODO\"",
            &PositionEncodingKind::UTF16,
        );
        assert_eq!(pos, Position::new(2, 0));
        assert_eq!(insert, " my_thing_desc:0 \"TODO\"\n");
    }

    #[test]
    fn insert_stub_after_line_at_eof_without_trailing_newline() {
        let text = "l_english:\n my_thing:0 \"Thing\"";
        let (pos, insert) = TargetText::new(text).insert_stub_after_line(
            1,
            " my_thing_desc:0 \"TODO\"",
            &PositionEncodingKind::UTF16,
        );
        assert_eq!(
            pos,
            Position::new(1, " my_thing:0 \"Thing\"".chars().count() as u32)
        );
        assert_eq!(insert, "\n my_thing_desc:0 \"TODO\"");
    }

    #[test]
    fn insert_stub_after_line_on_an_empty_file() {
        let (pos, insert) = TargetText::new("").insert_stub_after_line(
            0,
            " my_thing:0 \"TODO\"",
            &PositionEncodingKind::UTF16,
        );
        assert_eq!(pos, Position::new(0, 0));
        assert_eq!(insert, " my_thing:0 \"TODO\"\n");
    }

    #[test]
    fn is_effectively_empty_accepts_only_bom_and_whitespace() {
        for empty in [
            "",
            "\u{FEFF}",
            " \t\n ",
            "\u{FEFF}\u{FEFF} \n",
            "\u{FEFF} \t\n",
        ] {
            assert!(
                is_effectively_empty(empty),
                "expected effectively empty: {empty:?}"
            );
        }
        for content in ["l_english:", " my_key:0 \"x\"", "\nx", "\u{FEFF}l_english:"] {
            assert!(
                !is_effectively_empty(content),
                "expected content: {content:?}"
            );
        }
    }

    #[test]
    fn insert_stub_after_line_uses_the_files_dominant_crlf_eol() {
        let text = "l_english:\r\n my_thing:0 \"Thing\"\r\n";
        let (pos, insert) = TargetText::new(text).insert_stub_after_line(
            1,
            " my_thing_desc:0 \"TODO\"",
            &PositionEncodingKind::UTF16,
        );
        assert_eq!(pos, Position::new(2, 0));
        assert_eq!(insert, " my_thing_desc:0 \"TODO\"\r\n");
    }

    #[test]
    fn insert_stub_after_line_end_column_is_encoding_aware() {
        // A non-BMP char before the anchor column makes the UTF-16 column (3)
        // encoding, since loc lines can carry non-ASCII translations.
        let text = "l_english:\n 😀desc:0 \"x\"";
        let (pos, _) = TargetText::new(text).insert_stub_after_line(
            1,
            " k:0 \"TODO\"",
            &PositionEncodingKind::UTF16,
        );
        assert_eq!(
            pos,
            Position::new(1, " 😀desc:0 \"x\"".encode_utf16().count() as u32)
        );
    }

    #[test]
    fn insert_stub_after_line_degrades_when_the_anchor_line_no_longer_exists() {
        let text = "l_english:\n my_thing:0 \"Thing\"\n";
        let (pos, insert) = TargetText::new(text).insert_stub_after_line(
            10,
            " my_thing_desc:0 \"TODO\"",
            &PositionEncodingKind::UTF16,
        );
        assert_eq!(
            pos,
            Position::new(10, 0),
            "anchors past the real content rather than splicing mid-file"
        );
        assert_eq!(insert, "\n my_thing_desc:0 \"TODO\"");
    }

    #[test]
    fn resolve_loc_insert_target_resolves_independently_per_language() {
        let ws = tempfile::tempdir().unwrap();
        let roots = edit_roots([ws.path()]);
        let (_, uri) = write_loc_file(ws.path(), "localisation/things_l_english.yml");
        let locs = loc_locations_with(&[("my_thing", &uri, 4)]);
        let siblings = vec!["my_thing".to_string()];

        let en = resolve_loc_insert_target(Lang::English, &siblings, &locs, &roots, &[], ws.path())
            .unwrap();
        assert_eq!(
            en,
            LocInsertTarget::ExistingFileAfterKey {
                uri: uri.parse().unwrap(),
                key: "my_thing".into(),
            }
        );

        let fr = resolve_loc_insert_target(Lang::French, &siblings, &locs, &roots, &[], ws.path())
            .unwrap();
        assert_eq!(
            fr,
            LocInsertTarget::NewFile {
                uri: Url::from_file_path(generated_loc_file_path(ws.path(), Lang::French)).unwrap(),
            }
        );
    }

    #[test]
    fn resolve_loc_insert_target_prefers_sibling_over_existing_file_over_new() {
        let ws = tempfile::tempdir().unwrap();
        let roots = edit_roots([ws.path()]);
        let (path, uri) = write_loc_file(ws.path(), "localisation/things_l_english.yml");
        let siblings = vec!["my_thing".to_string()];

        let locs = loc_locations_with(&[("my_thing", &uri, 4)]);
        let target =
            resolve_loc_insert_target(Lang::English, &siblings, &locs, &roots, &[], ws.path())
                .unwrap();
        assert_eq!(
            target,
            LocInsertTarget::ExistingFileAfterKey {
                uri: uri.parse().unwrap(),
                key: "my_thing".into(),
            }
        );

        let empty_locs = crate::LocLocations::default();
        let target = resolve_loc_insert_target(
            Lang::English,
            &siblings,
            &empty_locs,
            &roots,
            std::slice::from_ref(&path),
            ws.path(),
        )
        .unwrap();
        assert_eq!(
            target,
            LocInsertTarget::ExistingFileAppend {
                uri: Url::from_file_path(&path).unwrap(),
            }
        );

        let target = resolve_loc_insert_target(
            Lang::English,
            &siblings,
            &empty_locs,
            &roots,
            &[],
            ws.path(),
        )
        .unwrap();
        assert_eq!(
            target,
            LocInsertTarget::NewFile {
                uri: Url::from_file_path(generated_loc_file_path(ws.path(), Lang::English))
                    .unwrap(),
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolve_loc_insert_target_refuses_a_new_file_under_a_symlinked_loc_dir() {
        let ws = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), ws.path().join("localisation")).unwrap();
        assert_eq!(
            resolve_loc_insert_target(
                Lang::English,
                &[],
                &crate::LocLocations::default(),
                &edit_roots([ws.path()]),
                &[],
                ws.path(),
            ),
            None
        );
    }

    #[test]
    fn a_batch_sorts_the_fallback_files_once_per_language_not_per_key() {
        let ws = tempfile::tempdir().unwrap();
        let roots = edit_roots([ws.path()]);
        let (z, _) = write_loc_file(ws.path(), "localisation/z_l_english.yml");
        let (a, _) = write_loc_file(ws.path(), "localisation/a_l_english.yml");
        let (sib, sib_uri) = write_loc_file(ws.path(), "localisation/sib_l_german.yml");
        let discovered = [z, a.clone(), sib];
        let locs = loc_locations_with(&[("has_sibling", &sib_uri, 3)]);
        let langs = [Lang::English, Lang::French, Lang::German];
        let none: Vec<String> = Vec::new();
        let with_sibling = vec!["has_sibling".to_string()];

        let keys = 6;
        FALLBACK_SORTS.with(|n| n.set(0));
        let mut fallbacks = FallbackTargets::new(&roots, &discovered, ws.path());
        let mut resolved = 0;
        let mut batch = Vec::new();
        for key in 0..keys {
            let siblings = if key == 0 { &with_sibling } else { &none };
            for lang in langs {
                resolved += 1;
                batch.push(super::resolve_loc_insert_target(
                    lang,
                    siblings,
                    &locs,
                    &mut fallbacks,
                ));
            }
        }
        // Before: one sort per fallback resolution, 18 here. After: one per language reached.
        assert_eq!(resolved, 18);
        assert_eq!(FALLBACK_SORTS.with(Cell::get), 3);

        for (idx, got) in batch.iter().enumerate() {
            let lang = langs[idx % 3];
            let siblings = if idx / 3 == 0 { &with_sibling } else { &none };
            let expected =
                resolve_loc_insert_target(lang, siblings, &locs, &roots, &discovered, ws.path());
            assert_eq!(got, &expected, "target {idx}");
        }
        assert_eq!(
            batch[3],
            Some(LocInsertTarget::ExistingFileAppend {
                uri: Url::from_file_path(&a).unwrap(),
            })
        );
        assert!(matches!(batch[4], Some(LocInsertTarget::NewFile { .. })));
        // The sibling-specific key keeps its own anchor in the language that has the sibling.
        assert!(matches!(
            batch[2],
            Some(LocInsertTarget::ExistingFileAfterKey { .. })
        ));
    }

    #[test]
    fn a_new_request_sees_changed_discovery_and_a_refused_path_stays_refused() {
        let ws = tempfile::tempdir().unwrap();
        let roots = edit_roots([ws.path()]);
        let outside = tempfile::tempdir().unwrap();
        let (foreign, _) = write_loc_file(outside.path(), "x_l_english.yml");
        let locs = crate::LocLocations::default();

        let mut first = FallbackTargets::new(&roots, std::slice::from_ref(&foreign), ws.path());
        let refused = super::resolve_loc_insert_target(Lang::English, &[], &locs, &mut first);
        assert_eq!(
            refused,
            Some(LocInsertTarget::NewFile {
                uri: Url::from_file_path(generated_loc_file_path(ws.path(), Lang::English))
                    .unwrap(),
            })
        );

        let (added, _) = write_loc_file(ws.path(), "localisation/new_l_english.yml");
        let discovered = [foreign, added.clone()];
        let mut second = FallbackTargets::new(&roots, &discovered, ws.path());
        let picked = super::resolve_loc_insert_target(Lang::English, &[], &locs, &mut second);
        assert_eq!(
            picked,
            Some(LocInsertTarget::ExistingFileAppend {
                uri: Url::from_file_path(&added).unwrap(),
            })
        );
    }

    #[test]
    fn new_file_owners_assigns_the_first_candidate_per_language() {
        let en_uri: Url = "file:///ws/localisation/cwtools_generated_l_english.yml"
            .parse()
            .unwrap();
        let fr_uri: Url = "file:///ws/localisation/cwtools_generated_l_french.yml"
            .parse()
            .unwrap();
        let targets = [
            vec![(Lang::English, LocInsertTarget::NewFile { uri: en_uri })],
            vec![
                (
                    Lang::English,
                    LocInsertTarget::NewFile {
                        uri: "file:///ws/localisation/cwtools_generated_l_english.yml"
                            .parse()
                            .unwrap(),
                    },
                ),
                (Lang::French, LocInsertTarget::NewFile { uri: fr_uri }),
            ],
        ];
        let owners = new_file_owners(targets.iter().map(Vec::as_slice));
        assert_eq!(
            owners.get(&Lang::English),
            Some(&0),
            "the first candidate claims english"
        );
        assert_eq!(
            owners.get(&Lang::French),
            Some(&1),
            "only the second candidate needs french at all"
        );
    }

    fn edit_texts<'a>(ops: &'a [DocumentChangeOperation], uri: &Url) -> Vec<&'a str> {
        ops.iter()
            .filter_map(|op| match op {
                DocumentChangeOperation::Edit(e) if &e.text_document.uri == uri => Some(e),
                _ => None,
            })
            .flat_map(|e| &e.edits)
            .filter_map(|c| match c {
                OneOf::Left(t) => Some(t.new_text.as_str()),
                OneOf::Right(_) => None,
            })
            .collect()
    }

    #[test]
    fn build_create_loc_key_batch_dedupes_a_shared_new_file() {
        // #142: two candidates resolving to the identical not-yet-existing `NewFile`
        // target must not each carry their own `CreateFile` + header; the merged action
        // opens the file once, with both stubs.
        let uri: Url = "file:///ws/localisation/cwtools_generated_l_english.yml"
            .parse()
            .unwrap();
        let diag_a = super::super::payload::create_loc_key_diag();
        let diag_b = super::super::payload::create_loc_key_diag();
        let candidates = vec![
            LocKeyCandidate {
                diag: &diag_a,
                title: "Create localisation key my_thing_desc".to_string(),
                key: "my_thing_desc".to_string(),
                targets: vec![(Lang::English, LocInsertTarget::NewFile { uri: uri.clone() })],
            },
            LocKeyCandidate {
                diag: &diag_b,
                title: "Create localisation key my_thing_title".to_string(),
                key: "my_thing_title".to_string(),
                targets: vec![(Lang::English, LocInsertTarget::NewFile { uri: uri.clone() })],
            },
        ];

        let actions = build_create_loc_key_batch(&candidates, &HashSet::new(), |_, _, _, _| {
            panic!("no existing-file target in this batch")
        });

        assert_eq!(
            actions.len(),
            1,
            "the second candidate must join the first's action, not get its own"
        );
        assert_eq!(
            actions[0].diagnostics.as_ref().map(Vec::len),
            Some(2),
            "both diagnostics must be attributed to the merged action"
        );

        let Some(WorkspaceEdit {
            document_changes: Some(DocumentChanges::Operations(ops)),
            ..
        }) = &actions[0].edit
        else {
            panic!("expected document_changes operations");
        };
        assert_eq!(
            ops.len(),
            2,
            "one Create plus a SINGLE TextDocumentEdit for the file, not one per key: {ops:?}"
        );
        assert!(matches!(
            ops[0],
            DocumentChangeOperation::Op(ResourceOp::Create(_))
        ));

        let texts = edit_texts(ops, &uri);
        assert_eq!(
            texts.len(),
            2,
            "the header edit and the folded stub, as two edits in one TextDocumentEdit: {texts:?}"
        );
        let combined = texts.concat();
        assert_eq!(
            combined.matches("l_english:").count(),
            1,
            "the header must appear exactly once: {combined:?}"
        );
        assert!(combined.contains(" my_thing_desc:0 "), "got: {combined:?}");
        assert!(combined.contains(" my_thing_title:0 "), "got: {combined:?}");
    }

    #[test]
    fn build_create_loc_key_batch_folds_a_whole_candidate_across_mixed_tiers() {
        // #142 follow-up: English has a loc file but French does not. A candidate whose French
        // half folds into another's action must not keep a separate English action, or
        // applying only one would leave its diagnostic still firing.
        let en_uri: Url = "file:///ws/localisation/things_l_english.yml"
            .parse()
            .unwrap();
        let fr_uri: Url = "file:///ws/localisation/cwtools_generated_l_french.yml"
            .parse()
            .unwrap();
        let diag_a = super::super::payload::create_loc_key_diag();
        let diag_b = super::super::payload::create_loc_key_diag();
        let candidates = vec![
            LocKeyCandidate {
                diag: &diag_a,
                title: "Create localisation key my_thing_desc".to_string(),
                key: "my_thing_desc".to_string(),
                targets: vec![
                    (
                        Lang::English,
                        LocInsertTarget::ExistingFileAppend {
                            uri: en_uri.clone(),
                        },
                    ),
                    (
                        Lang::French,
                        LocInsertTarget::NewFile {
                            uri: fr_uri.clone(),
                        },
                    ),
                ],
            },
            LocKeyCandidate {
                diag: &diag_b,
                title: "Create localisation key my_thing_title".to_string(),
                key: "my_thing_title".to_string(),
                targets: vec![
                    (
                        Lang::English,
                        LocInsertTarget::ExistingFileAppend {
                            uri: en_uri.clone(),
                        },
                    ),
                    (
                        Lang::French,
                        LocInsertTarget::NewFile {
                            uri: fr_uri.clone(),
                        },
                    ),
                ],
            },
        ];

        let actions = build_create_loc_key_batch(
            &candidates,
            &HashSet::new(),
            |target, _lang, write_header, stub| {
                let LocInsertTarget::ExistingFileAppend { uri } = target else {
                    panic!("no other existing-file target in this batch: {target:?}");
                };
                debug_assert!(!write_header);
                Some(vec![insert_edit_op(
                    uri.clone(),
                    Some(7),
                    Position::new(3, 0),
                    format!("{stub}\n"),
                )])
            },
        );

        assert_eq!(
            actions.len(),
            1,
            "the second candidate's whole fix must fold into the first's action, \
             not split across two: got {} actions",
            actions.len()
        );
        assert_eq!(
            actions[0].diagnostics.as_ref().map(Vec::len),
            Some(2),
            "both diagnostics must be attributed to the merged action"
        );

        let Some(WorkspaceEdit {
            document_changes: Some(DocumentChanges::Operations(ops)),
            ..
        }) = &actions[0].edit
        else {
            panic!("expected document_changes operations");
        };
        let creates = ops
            .iter()
            .filter(|op| matches!(op, DocumentChangeOperation::Op(ResourceOp::Create(_))))
            .count();
        assert_eq!(
            creates, 1,
            "exactly one Create for the shared file: {ops:?}"
        );

        let en_texts = edit_texts(ops, &en_uri);
        assert_eq!(
            en_texts.len(),
            2,
            "both candidates' English edits must land in the merged action: {ops:?}"
        );
        assert!(en_texts.iter().any(|t| t.contains(" my_thing_desc:0 ")));
        assert!(en_texts.iter().any(|t| t.contains(" my_thing_title:0 ")));

        let fr_texts = edit_texts(ops, &fr_uri);
        assert_eq!(
            fr_texts.len(),
            2,
            "the header edit and the folded stub, as two edits in one TextDocumentEdit: {fr_texts:?}"
        );
        let fr_combined = fr_texts.concat();
        assert_eq!(
            fr_combined.matches("l_french:").count(),
            1,
            "the French header must appear exactly once: {fr_combined:?}"
        );
        assert!(
            fr_combined.contains(" my_thing_desc:0 "),
            "got: {fr_combined:?}"
        );
        assert!(
            fr_combined.contains(" my_thing_title:0 "),
            "got: {fr_combined:?}"
        );
    }

    #[test]
    fn build_create_loc_key_batch_commits_nothing_when_a_candidate_fails_partway() {
        let en_uri: Url = "file:///ws/localisation/things_l_english.yml"
            .parse()
            .unwrap();
        let fr_uri: Url = "file:///ws/localisation/unreadable_l_german.yml"
            .parse()
            .unwrap();
        let gen_fr_uri: Url = "file:///ws/localisation/cwtools_generated_l_french.yml"
            .parse()
            .unwrap();
        let diag_a = super::super::payload::create_loc_key_diag();
        let diag_b = super::super::payload::create_loc_key_diag();
        let diag_c = super::super::payload::create_loc_key_diag();
        let empty_targets: HashSet<(Lang, String)> =
            [(Lang::English, en_uri.to_string())].into_iter().collect();

        fn candidate<'d>(
            diag: &'d Diagnostic,
            key: &'static str,
            targets: Vec<(Lang, LocInsertTarget)>,
        ) -> LocKeyCandidate<'d> {
            LocKeyCandidate {
                diag,
                title: format!("Create localisation key {key}"),
                key: key.to_string(),
                targets,
            }
        }
        let append = |uri: &Url| LocInsertTarget::ExistingFileAppend { uri: uri.clone() };
        let candidates = vec![
            candidate(
                &diag_a,
                "my_thing",
                vec![(
                    Lang::French,
                    LocInsertTarget::NewFile {
                        uri: gen_fr_uri.clone(),
                    },
                )],
            ),
            candidate(
                &diag_b,
                "my_thing_name",
                vec![
                    (Lang::English, append(&en_uri)),
                    (Lang::German, append(&fr_uri)),
                    (
                        Lang::French,
                        LocInsertTarget::NewFile {
                            uri: gen_fr_uri.clone(),
                        },
                    ),
                ],
            ),
            candidate(
                &diag_c,
                "my_thing_title",
                vec![
                    (Lang::English, append(&en_uri)),
                    (
                        Lang::French,
                        LocInsertTarget::NewFile {
                            uri: gen_fr_uri.clone(),
                        },
                    ),
                ],
            ),
        ];

        let actions = build_create_loc_key_batch(
            &candidates,
            &empty_targets,
            |target, lang, write_header, stub| {
                let LocInsertTarget::ExistingFileAppend { uri } = target else {
                    panic!("the batch must pass only existing-file targets: {target:?}");
                };
                if uri == &fr_uri {
                    return None; // no text snapshot: the candidate cannot build
                }
                let text = if write_header {
                    format!("\u{FEFF}l_{lang}:\n{stub}\n")
                } else {
                    format!("{stub}\n")
                };
                Some(vec![insert_edit_op(
                    uri.clone(),
                    Some(9),
                    Position::new(0, 0),
                    text,
                )])
            },
        );

        assert_eq!(
            actions.len(),
            1,
            "the failing candidate is dropped; the owner action absorbs the third: {actions:?}"
        );
        assert_eq!(
            actions[0].diagnostics.as_ref().map(Vec::len),
            Some(2),
            "the folded candidate's diagnostic lands with the owner's"
        );

        let Some(WorkspaceEdit {
            document_changes: Some(DocumentChanges::Operations(ops)),
            ..
        }) = &actions[0].edit
        else {
            panic!("expected document_changes operations");
        };

        let en_texts = edit_texts(ops, &en_uri);
        assert_eq!(
            en_texts.len(),
            1,
            "successful folded candidate: {en_texts:?}"
        );
        assert!(
            en_texts[0].contains("l_english:") && en_texts[0].contains("\u{FEFF}"),
            "the successful folded candidate initializes the empty file: {en_texts:?}"
        );
        let en_combined = en_texts.concat();
        assert_eq!(
            en_combined.matches("l_english:").count(),
            1,
            "exactly one header across the merged action: {en_combined:?}"
        );
        assert!(
            en_combined.contains(" my_thing_title:0 "),
            "got: {en_combined:?}"
        );
        assert!(
            !en_combined.contains(" my_thing_name:0 "),
            "every op of the failed candidate is discarded: {en_combined:?}"
        );

        let creates = ops
            .iter()
            .filter(|op| matches!(op, DocumentChangeOperation::Op(ResourceOp::Create(_))))
            .count();
        assert_eq!(creates, 1);
        let fr_texts = edit_texts(ops, &gen_fr_uri);
        assert_eq!(fr_texts.len(), 2, "header edit + folded stub: {fr_texts:?}");
        assert_eq!(
            fr_texts.concat().matches("l_french:").count(),
            1,
            "new-file header still exactly once: {fr_texts:?}"
        );
    }

    fn snapshot(text: &str, version: Option<i32>) -> HashMap<String, crate::FileTextSnapshot> {
        HashMap::from([(
            loc_uri().to_string(),
            crate::FileTextSnapshot {
                text: text.into(),
                version,
                content_hash: 0,
            },
        )])
    }

    fn loc_uri() -> Url {
        "file:///ws/localisation/things_l_english.yml"
            .parse()
            .unwrap()
    }

    fn candidates<'d>(
        diag: &'d Diagnostic,
        targets: &[(&str, LocInsertTarget)],
    ) -> Vec<LocKeyCandidate<'d>> {
        targets
            .iter()
            .map(|(key, target)| LocKeyCandidate {
                diag,
                title: format!("Create localisation key {key}"),
                key: (*key).to_string(),
                targets: vec![(Lang::English, target.clone())],
            })
            .collect()
    }

    fn after(key: &str) -> LocInsertTarget {
        LocInsertTarget::ExistingFileAfterKey {
            uri: loc_uri(),
            key: key.to_string(),
        }
    }

    fn append() -> LocInsertTarget {
        LocInsertTarget::ExistingFileAppend { uri: loc_uri() }
    }

    /// Every action as its (document version, range, text) edits, in order.
    type Edits = Vec<(Option<i32>, Range, String)>;

    fn action_edits(actions: &[CodeAction]) -> Vec<Edits> {
        actions
            .iter()
            .map(|action| {
                let Some(WorkspaceEdit {
                    document_changes: Some(DocumentChanges::Operations(ops)),
                    ..
                }) = &action.edit
                else {
                    panic!("expected document_changes operations");
                };
                ops.iter()
                    .filter_map(|op| match op {
                        DocumentChangeOperation::Edit(e) => Some(e),
                        DocumentChangeOperation::Op(_) => None,
                    })
                    .flat_map(|e| {
                        e.edits.iter().map(|c| match c {
                            OneOf::Left(t) => {
                                (e.text_document.version, t.range, t.new_text.clone())
                            }
                            OneOf::Right(_) => panic!("annotated edit"),
                        })
                    })
                    .collect()
            })
            .collect()
    }

    fn run(
        text: &str,
        targets: &[(&str, LocInsertTarget)],
        empty: bool,
        encoding: &PositionEncodingKind,
    ) -> Vec<Edits> {
        let diag = Diagnostic::default();
        let empty_targets: HashSet<(Lang, String)> = if empty {
            [(Lang::English, loc_uri().to_string())]
                .into_iter()
                .collect()
        } else {
            HashSet::new()
        };
        let actions = existing_file_batch(
            &candidates(&diag, targets),
            &empty_targets,
            encoding,
            &snapshot(text, Some(5)),
        );
        action_edits(&actions)
    }

    fn at(line: u32, col: u32, text: &str) -> Edits {
        let pos = Position::new(line, col);
        vec![(Some(5), Range::new(pos, pos), text.to_string())]
    }

    #[test]
    fn many_keys_against_one_file_get_one_action_each_with_the_snapshot_version() {
        let text = "l_english:\n a:0 \"A\"\n b:0 \"B\"\n c:0 \"C\"\n";
        let got = run(
            text,
            &[
                ("k1", after("a")),
                ("k2", after("B")),
                ("k3", after("c")),
                ("k4", append()),
            ],
            false,
            &PositionEncodingKind::UTF16,
        );
        assert_eq!(
            got,
            vec![
                at(2, 0, " k1:0 \"TODO\"\n"),
                at(3, 0, " k2:0 \"TODO\"\n"),
                at(4, 0, " k3:0 \"TODO\"\n"),
                at(4, 0, " k4:0 \"TODO\"\n"),
            ]
        );
    }

    #[test]
    fn a_duplicate_anchor_uses_the_first_definition() {
        let text = "l_english:\n a:0 \"1\"\n b:0 \"2\"\n a:0 \"3\"\n";
        let got = run(
            text,
            &[("k1", after("a"))],
            false,
            &PositionEncodingKind::UTF16,
        );
        assert_eq!(got, vec![at(2, 0, " k1:0 \"TODO\"\n")]);
    }

    #[test]
    fn a_missing_anchor_drops_only_its_own_action() {
        let text = "l_english:\n a:0 \"A\"\n";
        let got = run(
            text,
            &[("k1", after("zzz")), ("k2", after("a")), ("k3", append())],
            false,
            &PositionEncodingKind::UTF16,
        );
        assert_eq!(
            got,
            vec![at(2, 0, " k2:0 \"TODO\"\n"), at(2, 0, " k3:0 \"TODO\"\n")]
        );
    }

    #[test]
    fn crlf_file_without_a_trailing_newline_anchors_at_the_last_line_end() {
        let text = "l_english:\r\n a:0 \"A\"\r\n b:0 \"B\"";
        let end = " b:0 \"B\"".chars().count() as u32;
        let got = run(
            text,
            &[("k1", after("a")), ("k2", after("b")), ("k3", append())],
            false,
            &PositionEncodingKind::UTF16,
        );
        assert_eq!(
            got,
            vec![
                at(2, 0, " k1:0 \"TODO\"\r\n"),
                at(2, end, "\r\n k2:0 \"TODO\""),
                at(2, end, "\r\n k3:0 \"TODO\""),
            ]
        );
    }

    #[test]
    fn unicode_last_line_column_follows_the_encoding() {
        let text = "l_english:\n a:0 \"A\"\n b:0 \"😀\"";
        let targets = [("k1", after("b")), ("k2", append())];
        let utf16 = run(text, &targets, false, &PositionEncodingKind::UTF16);
        let utf32 = run(text, &targets, false, &PositionEncodingKind::UTF32);
        let expect = |col| {
            vec![
                at(2, col, "\n k1:0 \"TODO\""),
                at(2, col, "\n k2:0 \"TODO\""),
            ]
        };
        assert_eq!(utf16, expect(9));
        assert_eq!(utf32, expect(8));
    }

    #[test]
    fn bom_only_file_gets_one_header_per_action_and_one_across_a_folded_action() {
        let text = "\u{FEFF}";
        let got = run(
            text,
            &[("k1", append()), ("k2", append())],
            true,
            &PositionEncodingKind::UTF16,
        );
        let header = |key: &str| {
            vec![(
                Some(5),
                Range::new(Position::new(0, 0), Position::new(0, 1)),
                format!("\u{FEFF}l_english:\n {key}:0 \"TODO\"\n"),
            )]
        };
        assert_eq!(got, vec![header("k1"), header("k2")]);

        // Two candidates sharing a new French file fold into one action: one English header.
        let fr: Url = "file:///ws/localisation/cwtools_generated_l_french.yml"
            .parse()
            .unwrap();
        let diag = Diagnostic::default();
        let folded: Vec<LocKeyCandidate<'_>> = ["k1", "k2"]
            .into_iter()
            .map(|key| LocKeyCandidate {
                diag: &diag,
                title: format!("Create localisation key {key}"),
                key: key.to_string(),
                targets: vec![
                    (Lang::English, append()),
                    (Lang::French, LocInsertTarget::NewFile { uri: fr.clone() }),
                ],
            })
            .collect();
        let empty_targets: HashSet<(Lang, String)> = [(Lang::English, loc_uri().to_string())]
            .into_iter()
            .collect();
        let actions = existing_file_batch(
            &folded,
            &empty_targets,
            &PositionEncodingKind::UTF16,
            &snapshot(text, Some(5)),
        );
        assert_eq!(actions.len(), 1);
        let en: Vec<_> = action_edits(&actions)
            .remove(0)
            .into_iter()
            .filter(|(_, _, text)| !text.contains("l_french"))
            .filter(|(version, _, _)| version.is_some())
            .collect();
        let end = Position::new(0, 1);
        assert_eq!(
            en,
            vec![
                (
                    Some(5),
                    Range::new(Position::new(0, 0), end),
                    "\u{FEFF}l_english:\n k1:0 \"TODO\"\n".to_string()
                ),
                (
                    Some(5),
                    Range::new(end, end),
                    " k2:0 \"TODO\"\n".to_string()
                ),
            ]
        );
    }

    #[test]
    fn one_snapshot_is_prepared_once_for_every_key_aimed_at_it() {
        let texts = snapshot("l_english:\n a:0 \"A\"\n", Some(5));
        let mut targets = TargetTexts::new(&texts);
        for key in ["k1", "k2", "k3"] {
            let ops = loc_insert_operations(
                &after("a"),
                Lang::English,
                false,
                key,
                &PositionEncodingKind::UTF16,
                &mut targets,
            );
            assert!(ops.is_some());
        }
        assert_eq!(targets.prepared.len(), 1);
    }
}
