use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;

use cwtools_parser::{
    ast::{Child, ParsedFile, Value},
    unquote,
};
use cwtools_rules::rules_types::{NewField, Options, RuleSet, RuleType};
use cwtools_string_table::string_table::StringTable;
use cwtools_validation::Prepared;
use cwtools_validation::position::RuleBodyMatcher;

use crate::Backend;
use crate::lines::DocLines;
use crate::navigation::{value_col_in_line, value_start_after_eq};
use crate::semantic::{block_rules_for, node_bodies, valueclause_bodies};

const MAX_LINKS: usize = 200;

struct LinkCandidate {
    key_line: u32,
    key_col: u16,
    raw_value: String,
    rel_path: String,
}

impl Backend {
    pub(crate) async fn document_link_impl(
        &self,
        params: DocumentLinkParams,
    ) -> Result<Option<Vec<DocumentLink>>> {
        let uri = params.text_document.uri.to_string();
        if crate::paths::is_loc_file(&uri) || crate::paths::is_cwt_file(&uri) {
            return Ok(None);
        }
        let Some(ast) = self.ast_for(&uri) else {
            return Ok(None);
        };
        let Some(text) = self.file_text_for(&uri).await else {
            return Ok(None);
        };
        let (game, scope_checks, var_checks, encoding, ws_prefix) = {
            let cfg = self.state.config.read();
            (
                cfg.game(),
                cfg.scope_checks,
                cfg.var_checks,
                cfg.position_encoding.clone(),
                cfg.workspace_prefix.clone(),
            )
        };
        let logical_path = crate::paths::logical_path_from_uri(&uri, &ws_prefix);
        let (ruleset, modifier_keys, scope_registry) = {
            let rules = self.state.rules.read();
            (
                rules.ruleset.clone(),
                rules.modifier_keys.clone(),
                rules.scope_registry.clone(),
            )
        };
        let Some(ruleset) = ruleset else {
            return Ok(None);
        };

        let table = self.table_for(&ast);
        let fallback = &params.text_document.uri;
        // The rule walk and the column search are synchronous work over the whole
        // file, so they stay off the async workers.
        let (ranges, rels) = tokio::task::block_in_place(|| {
            let candidates = {
                let info = self.state.info_service.read();
                let inline_guard = self.state.inline_scripts.read();
                let prepared = crate::validate::make_prepared(
                    &ruleset,
                    &table,
                    game,
                    &info.type_index,
                    &modifier_keys,
                    None,
                    None,
                    Some(&inline_guard),
                    scope_registry.as_ref(),
                    scope_checks,
                    var_checks,
                );
                let mut out = Vec::new();
                let walk = LinkWalk {
                    ast: &ast,
                    table: &table,
                    prepared: &prepared,
                    ruleset: &ruleset,
                    logical_path: &logical_path,
                };
                walk.collect(&ast.root_children, None, &mut out);
                out
            };
            let lines = DocLines::new(&text, encoding);
            let mut ranges = Vec::new();
            let mut rels = Vec::new();
            for c in candidates {
                let value = unquote(&c.raw_value);
                let line0 = c.key_line.saturating_sub(1);
                let line = lines.line(line0);
                let Some(from) = value_start_after_eq(line, c.key_col as u32) else {
                    continue;
                };
                let Some(col) = value_col_in_line(line, value, from) else {
                    continue;
                };
                ranges.push(lines.token_range(line0, col, value));
                rels.push(std::path::PathBuf::from(
                    c.rel_path.trim_start_matches(['/', '\\']),
                ));
            }
            (ranges, rels)
        });

        // Contained before it is probed: a leaf value is mod content that must not
        // reach outside the roots (#176).
        let roots = self.search_roots();
        let targets = crate::access::contained_search_paths(&roots, rels).await;
        let links: Vec<DocumentLink> = ranges
            .into_iter()
            .zip(targets)
            .filter_map(|(range, target)| {
                Some(DocumentLink {
                    range,
                    target: Some(crate::paths::parse_uri(
                        crate::paths::path_to_uri(&target?),
                        fallback,
                    )),
                    tooltip: None,
                    data: None,
                })
            })
            .collect();
        if links.is_empty() {
            Ok(None)
        } else {
            Ok(Some(links))
        }
    }
}

/// Immutable context shared while collecting document links for one parsed file.
struct LinkWalk<'a> {
    ast: &'a ParsedFile,
    table: &'a StringTable,
    prepared: &'a Prepared<'a>,
    ruleset: &'a RuleSet,
    logical_path: &'a str,
}

impl LinkWalk<'_> {
    fn collect(
        &self,
        children: &[Child],
        block_rules: Option<&[(RuleType, Options)]>,
        out: &mut Vec<LinkCandidate>,
    ) {
        let matcher = block_rules.map(|rules| RuleBodyMatcher::new(rules, self.ruleset));
        for child in children {
            // Count candidates before range and target filtering, including missing files.
            if out.len() >= MAX_LINKS {
                return;
            }
            match child {
                Child::Comment(_) | Child::ConditionalParam(_) => {}
                Child::LeafValue(idx) => {
                    let lv = &self.ast.arena.leaf_values[*idx as usize];
                    if let Value::Clause(inner) = &lv.value {
                        let inner_rules = block_rules.map(valueclause_bodies);
                        self.collect(inner, inner_rules.as_deref(), out);
                    }
                }
                Child::Leaf(idx) => {
                    let leaf = &self.ast.arena.leaves[*idx as usize];
                    let raw_key = self.table.get_string(leaf.key.normal).unwrap_or_default();
                    let key = raw_key.trim_matches('"');
                    let matched = match matcher.as_ref() {
                        Some(matcher) => {
                            matcher.value_rules_for_key(self.ruleset, self.prepared.type_index, key)
                        }
                        None => Vec::new(),
                    };
                    if let Value::Clause(inner) = &leaf.value {
                        let inner_rules = match block_rules {
                            None => {
                                block_rules_for(self.ast, self.prepared, self.logical_path, inner)
                            }
                            Some(_) => Some(node_bodies(&matched)),
                        };
                        self.collect(inner, inner_rules.as_deref(), out);
                        continue;
                    }
                    let raw_value = match &leaf.value {
                        Value::String(t) | Value::QString(t) => {
                            self.table.get_string(t.normal).unwrap_or_default()
                        }
                        _ => continue,
                    };
                    let value = unquote(&raw_value);
                    let Some(rel_path) = matched.iter().find_map(|(rt, _)| {
                        let RuleType::LeafRule { right, .. } = rt else {
                            return None;
                        };
                        match right {
                            NewField::FilepathField { prefix, extension } => {
                                filepath_link_candidate(
                                    prefix.as_deref(),
                                    extension.as_deref(),
                                    value,
                                )
                            }
                            NewField::IconField(folder) => icon_link_candidate(folder, value),
                            _ => None,
                        }
                    }) else {
                        continue;
                    };
                    out.push(LinkCandidate {
                        key_line: leaf.pos.start.line,
                        key_col: leaf.pos.start.col,
                        raw_value,
                        rel_path,
                    });
                }
            }
        }
    }
}

fn filepath_link_candidate(
    prefix: Option<&str>,
    extension: Option<&str>,
    value: &str,
) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.contains('$') || value.contains('[') || value.contains('<') {
        return None;
    }
    let mut rel = value.to_string();
    if let Some(ext) = extension
        && !ext.is_empty()
        && !rel
            .to_ascii_lowercase()
            .ends_with(&ext.to_ascii_lowercase())
    {
        rel.push_str(ext);
    }
    match prefix {
        Some(p)
            if !value
                .to_ascii_lowercase()
                .starts_with(&p.to_ascii_lowercase()) =>
        {
            Some(format!("{}{}", p, rel))
        }
        _ => Some(rel),
    }
}

fn icon_link_candidate(folder: &str, value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.contains('$') || value.contains('[') || value.contains('<') {
        return None;
    }
    Some(format!("{}/{}.dds", folder.trim_end_matches('/'), value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_blocks_share_one_candidate_limit() {
        use cwtools_parser::parser::parse_string;
        let table = StringTable::new();
        let rules = cwtools_rules::rules_converter::ast_to_ruleset(
            &parse_string(
                r#"types = { type[decision] = { path = "game/common/decisions" } }
                decision = { nested = { picture = filepath[gfx/,.dds] } }"#,
                &table,
            ),
            &table,
        );
        let text = format!(
            "item = {{ nested = {{ {} }} }}\n",
            "picture = pic\n".repeat(100)
        )
        .repeat(50);
        let ast = parse_string(&text, &table);
        let index = cwtools_info::TypeIndex::new();
        let keys = Default::default();
        let prepared = crate::validate::make_prepared(
            &rules, &table, None, &index, &keys, None, None, None, None, false, false,
        );
        let walk = LinkWalk {
            ast: &ast,
            table: &table,
            prepared: &prepared,
            ruleset: &rules,
            logical_path: "common/decisions/d.txt",
        };
        let mut out = Vec::new();
        walk.collect(&ast.root_children, None, &mut out);
        assert_eq!(out.len(), MAX_LINKS);
    }

    #[test]
    fn filepath_candidate_applies_prefix_and_extension() {
        assert_eq!(
            filepath_link_candidate(Some("gfx/"), Some(".dds"), "pic"),
            Some("gfx/pic.dds".to_string())
        );
        assert_eq!(
            filepath_link_candidate(Some("gfx/"), Some(".dds"), "pic.dds"),
            Some("gfx/pic.dds".to_string())
        );
        assert_eq!(
            filepath_link_candidate(Some("gfx/"), Some(".dds"), "gfx/pic.dds"),
            Some("gfx/pic.dds".to_string())
        );
        assert_eq!(
            filepath_link_candidate(None, None, "gfx/pic.dds"),
            Some("gfx/pic.dds".to_string())
        );
        assert_eq!(filepath_link_candidate(None, None, "gfx/$NAME$.dds"), None);
        assert_eq!(filepath_link_candidate(None, None, ""), None);
    }

    /// (#176).
    #[tokio::test]
    async fn a_candidate_that_climbs_out_of_the_roots_links_to_nothing() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let root = tmp.path().join("mod");
        std::fs::create_dir_all(root.join("gfx")).unwrap();
        std::fs::write(root.join("gfx/pic.dds"), "x").unwrap();
        std::fs::write(tmp.path().join("secret.dds"), "secret").unwrap();
        let roots = vec![root.clone()];

        let escaping = filepath_link_candidate(Some("gfx/"), Some(".dds"), "gfx/../../secret")
            .expect("a candidate");
        assert_eq!(probe(&roots, &escaping).await, None);

        let inside = filepath_link_candidate(Some("gfx/"), Some(".dds"), "pic").expect("candidate");
        assert_eq!(probe(&roots, &inside).await, Some(root.join("gfx/pic.dds")));
    }

    async fn probe(roots: &[std::path::PathBuf], rel_path: &str) -> Option<std::path::PathBuf> {
        let rel = std::path::Path::new(rel_path.trim_start_matches(['/', '\\']));
        crate::access::contained_search_path(roots, rel).await
    }

    #[test]
    fn icon_candidate_joins_folder_and_dds() {
        assert_eq!(
            icon_link_candidate("gfx/interface", "myicon"),
            Some("gfx/interface/myicon.dds".to_string())
        );
        assert_eq!(icon_link_candidate("gfx/interface", ""), None);
    }
}
