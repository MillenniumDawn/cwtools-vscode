use tower_lsp::lsp_types::*;

/// The sort-text prefix that puts `kind` in its ranking bucket.
pub(crate) fn kind_prefix(kind: CompletionItemKind) -> &'static str {
    match kind {
        CompletionItemKind::FIELD => "1_",  // specific leaf key (concrete)
        CompletionItemKind::STRUCT => "2_", // specific node key + type def
        CompletionItemKind::KEYWORD => "3_", // alias, bool yes/no
        CompletionItemKind::ENUM_MEMBER => "4_", // enum value
        CompletionItemKind::VALUE => "5_",  // scope name (value side)
        CompletionItemKind::CONSTANT => "6_", // variable, value set member
        CompletionItemKind::REFERENCE => "7_", // type instance reference
        CompletionItemKind::FUNCTION => "8_", // scope command ([GetName])
        CompletionItemKind::TEXT => "9_",   // loc key, generic text
        _ => "9_",
    }
}

pub(crate) fn sort_for_kind(kind: Option<CompletionItemKind>, label: &str) -> Option<String> {
    let prefix = kind_prefix(kind?);
    Some(format!("{prefix}{label}"))
}

pub(crate) fn anchor_items(items: &mut [CompletionItem], range: Range) {
    for it in items.iter_mut() {
        if it.text_edit.is_some() {
            continue;
        }
        let new_text = it.insert_text.take().unwrap_or_else(|| it.label.clone());
        if it.filter_text.is_none() {
            it.filter_text = Some(it.label.clone());
        }
        it.text_edit = Some(CompletionTextEdit::Edit(TextEdit { range, new_text }));
    }
}

pub const CONTEXT_COMPLETE_THRESHOLD: usize = 750;
pub const CONTEXT_CAP: usize = 1000;

pub(crate) fn subsequence_match(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.is_ascii() && haystack.is_ascii() {
        let needle = needle.as_bytes();
        let mut want = 0;
        for byte in haystack.as_bytes() {
            if byte.eq_ignore_ascii_case(&needle[want]) {
                want += 1;
                if want == needle.len() {
                    return true;
                }
            }
        }
        return false;
    }
    let mut needle_it = needle.chars().flat_map(char::to_lowercase).peekable();
    for c in haystack.chars().flat_map(char::to_lowercase) {
        let Some(&want) = needle_it.peek() else {
            return true;
        };
        if want == c {
            needle_it.next();
        }
    }
    needle_it.peek().is_none()
}

/// How well `hay` matches the typed `token`, lower first. With nothing typed all tie.
fn token_match_rank(hay: &str, token: &str) -> u8 {
    if token.is_empty() || hay.eq_ignore_ascii_case(token) {
        0
    } else if hay
        .get(..token.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(token))
    {
        1
    } else {
        2
    }
}

/// Drop every item whose `filter_text` (or `label`) doesn't subsequence-match `token`, then
/// sort by match quality so a later truncation keeps an exact match for the typed token
/// instead of truncating it away behind better-bucketed items (#94).
pub(crate) fn filter_by_token(items: Vec<CompletionItem>, token: &str) -> Vec<CompletionItem> {
    let mut items = items;
    items.retain(|it| token_matches(it, token));
    sort_by_token(&mut items, token);
    items
}

fn hay(it: &CompletionItem) -> &str {
    it.filter_text.as_deref().unwrap_or(it.label.as_str())
}

fn token_matches(it: &CompletionItem, token: &str) -> bool {
    token.is_empty() || subsequence_match(hay(it), token)
}

fn token_order(a: &CompletionItem, b: &CompletionItem, token: &str) -> std::cmp::Ordering {
    let ra = token_match_rank(hay(a), token);
    let rb = token_match_rank(hay(b), token);
    if ra != rb {
        return ra.cmp(&rb);
    }
    let ka = a.sort_text.as_deref().unwrap_or(a.label.as_str());
    let kb = b.sort_text.as_deref().unwrap_or(b.label.as_str());
    ka.cmp(kb)
}

fn sort_by_token(items: &mut [CompletionItem], token: &str) {
    items.sort_by(|a, b| token_order(a, b, token));
}

/// `token_order` as a key, so a completion can be ranked before its item exists: match quality,
/// then the sort text split after its two-byte bucket prefix.
pub(crate) type RankKey<'a> = (u8, &'a str, &'a str);

/// The key of an unbuilt completion whose sort text will be `prefix` followed by `label`.
pub(crate) fn rank_key<'a>(prefix: &'a str, label: &'a str, token: &str) -> RankKey<'a> {
    (token_match_rank(label, token), prefix, label)
}

/// The key of a built item, or `None` when `token` filters it out.
pub(crate) fn item_rank_key<'a>(it: &'a CompletionItem, token: &str) -> Option<RankKey<'a>> {
    if !token_matches(it, token) {
        return None;
    }
    let text = it.sort_text.as_deref().unwrap_or(it.label.as_str());
    let (prefix, rest) = text.split_at_checked(2).unwrap_or((text, ""));
    Some((token_match_rank(hay(it), token), prefix, rest))
}

/// The first `cap` items that match `token`, in `sort_by_token` order. Only those are cloned,
/// so a large list costs a selection rather than a full clone and sort.
pub(crate) fn best_matches(
    items: &[CompletionItem],
    token: &str,
    cap: usize,
) -> Vec<CompletionItem> {
    let mut matches: Vec<&CompletionItem> =
        items.iter().filter(|it| token_matches(it, token)).collect();
    if matches.len() > cap {
        matches.select_nth_unstable_by(cap, |a, b| token_order(a, b, token));
        matches.truncate(cap);
    }
    matches.sort_by(|a, b| token_order(a, b, token));
    matches.into_iter().cloned().collect()
}

pub(crate) fn filter_and_cap(
    items: Vec<CompletionItem>,
    token: &str,
    cap: usize,
) -> (Vec<CompletionItem>, bool) {
    let total = items.len();
    let mut filtered = filter_by_token(items, token);
    let dropped = filtered.len() < total || filtered.len() > cap;
    filtered.truncate(cap);
    (filtered, dropped)
}

pub fn prepare_context_items(
    items: Vec<CompletionItem>,
    built_dropped: usize,
    token: &str,
    ast_clean: bool,
    ast_current: bool,
    complete_threshold: usize,
    cap: usize,
) -> (Vec<CompletionItem>, bool, &'static str) {
    if built_dropped == 0 && ast_clean && ast_current && items.len() <= complete_threshold {
        return (items, false, "complete");
    }
    let (items, _) = filter_and_cap(items, token, cap);
    (items, true, "filtered")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str) -> CompletionItem {
        CompletionItem {
            label: label.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn best_matches_is_the_head_of_the_filtered_sorted_list() {
        let items: Vec<CompletionItem> = (0..500)
            .map(|i| item(&format!("{}_{i:03}", ["alpha", "beta", "gamma"][i % 3])))
            .collect();
        for token in ["", "a", "ga", "beta_1", "zzz"] {
            for cap in [0, 1, 7, 100, 1000] {
                let mut expected = filter_by_token(items.clone(), token);
                expected.truncate(cap);
                let labels = |list: &[CompletionItem]| {
                    list.iter().map(|it| it.label.clone()).collect::<Vec<_>>()
                };
                assert_eq!(
                    labels(&best_matches(&items, token, cap)),
                    labels(&expected),
                    "token {token:?}, cap {cap}"
                );
            }
        }
    }

    #[test]
    fn subsequence_match_matches_in_order_non_contiguous() {
        assert!(subsequence_match("create_equipment_variant", "cev"));
        assert!(!subsequence_match("create_equipment_variant", "vec"));
    }

    #[test]
    fn subsequence_match_is_case_insensitive() {
        assert!(subsequence_match("CreateEquipment", "create"));
    }

    #[test]
    fn subsequence_match_empty_needle_matches_everything() {
        assert!(subsequence_match("anything", ""));
        assert!(subsequence_match("", ""));
    }

    #[test]
    fn filter_and_cap_empty_token_is_passthrough_but_sorted() {
        let items = vec![item("b"), item("a")];
        let (out, dropped) = filter_and_cap(items, "", 10);
        assert!(!dropped);
        assert_eq!(
            out.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
    }

    #[test]
    fn filter_and_cap_drops_non_matching_items_and_flags_truncated() {
        let items = vec![item("has_completed_focus"), item("xyz_unrelated")];
        let (out, dropped) = filter_and_cap(items, "hcf", 10);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].label, "has_completed_focus");
        assert!(dropped, "dropping a non-matching item must flag truncated");
    }

    #[test]
    fn filter_and_cap_enforces_cap_and_flags_truncated() {
        let items = vec![item("aa"), item("ab"), item("ac")];
        let (out, dropped) = filter_and_cap(items, "a", 2);
        assert!(dropped);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn filter_and_cap_no_drop_no_truncate() {
        let items = vec![item("aa"), item("ab")];
        let (out, dropped) = filter_and_cap(items, "a", 10);
        assert!(!dropped);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn prepare_context_items_marks_small_current_clean_list_complete() {
        let items = vec![item("a"), item("b")];
        let (out, incomplete, strategy) = prepare_context_items(items, 0, "a", true, true, 10, 10);
        assert!(!incomplete);
        assert_eq!(strategy, "complete");
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn prepare_context_items_marks_small_stale_list_incomplete() {
        let items = vec![item("a")];
        let (_, incomplete, strategy) = prepare_context_items(items, 0, "a", true, false, 10, 10);
        assert!(incomplete);
        assert_eq!(strategy, "filtered");
    }

    #[test]
    fn prepare_context_items_marks_dirty_list_incomplete() {
        let items = vec![item("a")];
        let (_, incomplete, strategy) = prepare_context_items(items, 0, "a", false, true, 10, 10);
        assert!(incomplete);
        assert_eq!(strategy, "filtered");
    }

    #[test]
    fn prepare_context_items_filters_and_caps_large_list() {
        let items = (0..20).map(|i| item(&format!("a{i}"))).collect();
        let (out, incomplete, strategy) = prepare_context_items(items, 0, "a", true, true, 5, 3);
        assert!(incomplete);
        assert_eq!(strategy, "filtered");
        assert_eq!(out.len(), 3);
    }
}
