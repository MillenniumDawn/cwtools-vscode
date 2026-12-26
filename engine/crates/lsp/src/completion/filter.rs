use tower_lsp::lsp_types::*;

use crate::paths::encoded_position_len;

/// The sort-text prefix that puts `kind` in its ranking bucket.
pub(crate) fn kind_prefix(kind: CompletionItemKind) -> &'static str {
    match kind {
        CompletionItemKind::FIELD => "1_",  // specific leaf key (concrete)
        CompletionItemKind::STRUCT => "2_", // specific node key + type def
        CompletionItemKind::KEYWORD => "3_", // alias, bool yes/no
        CompletionItemKind::ENUM_MEMBER => "4_", // enum value
        CompletionItemKind::VALUE => "5_",  // scope name (value side)
        CompletionItemKind::REFERENCE => "6_", // type instance reference
        CompletionItemKind::CONSTANT => "7_", // variable, value set member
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

/// [`anchor_items`] for a script, where `typed` is the name that ends at `end`: each item
/// replaces the part of it that it completes.
pub(crate) fn anchor_names(
    items: &mut [CompletionItem],
    typed: &str,
    end: Position,
    encoding: &PositionEncodingKind,
) {
    for it in items {
        let part = after_scope(typed, |separator| hay(it).contains(separator));
        let start = end.character - encoded_position_len(part, encoding);
        let range = Range::new(Position::new(end.line, start), end);
        anchor_items(std::slice::from_mut(it), range);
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

/// The part of the `typed` name that a label completes: what follows the last `.`, `:`, `@` or `^`
/// that the label does not have itself. `treasury` completes the `trea` of `ROOT.trea`, while
/// `belarus.1` completes all of `belarus.`.
pub(crate) fn after_scope(typed: &str, label_has: impl Fn(char) -> bool) -> &str {
    let scope_end = typed
        .bytes()
        .rposition(|b| matches!(b, b'.' | b':' | b'@' | b'^') && !label_has(b.into()));
    match scope_end {
        // The `@` in front of a constant belongs to its name.
        Some(at) if at > 0 && !is_global(&typed[..at]) => &typed[at + 1..],
        _ => typed,
    }
}

/// Whether what follows `scope` keeps it in its name: `global.treasury` is not the `treasury` that
/// every country has.
pub(crate) fn is_global(scope: &str) -> bool {
    let last = scope.rsplit([':', '@']).next().unwrap_or(scope);
    last.eq_ignore_ascii_case("global")
}

/// How well a label fits what is typed, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Fit {
    /// The label starts with it.
    Start,
    /// A later word of the label does: `olenga` in `leaders/Francois_Olenga.dds`.
    Word,
    /// The label has it in the middle of a word.
    Inside,
    /// The label only has the letters in that order.
    Letters,
}

impl Fit {
    /// The fit of a `label` that has the letters of `part` in order.
    pub(crate) fn of(label: &str, part: &str) -> Self {
        let part = part.as_bytes();
        let Some(first) = part.first() else {
            return Self::Start;
        };
        let mut fit = Self::Letters;
        for (at, text) in label.as_bytes().windows(part.len()).enumerate() {
            if !text[0].eq_ignore_ascii_case(first) || !text.eq_ignore_ascii_case(part) {
                continue;
            }
            if at == 0 {
                return Self::Start;
            }
            if !label[..at].ends_with(char::is_alphanumeric) {
                return Self::Word;
            }
            fit = Self::Inside;
        }
        fit
    }
}

/// How a label matches, best first: the one that fits better, then the one that completes more of
/// the typed name, then an exact match.
pub(crate) type MatchRank = (Fit, usize, bool);

/// The rank of a matching `label` that completes `part` of the `typed` name.
fn match_rank(label: &str, typed: &str, part: &str) -> MatchRank {
    let fit = Fit::of(label, part);
    let exact = part.is_empty() || (fit == Fit::Start && label.len() == part.len());
    (fit, typed.len() - part.len(), !exact)
}

/// The rank of `label` for the `typed` name, or `None` when it does not match.
fn name_match_rank(label: &str, typed: &str) -> Option<MatchRank> {
    let part = after_scope(typed, |separator| label.contains(separator));
    subsequence_match(label, part).then(|| match_rank(label, typed, part))
}

fn hay(it: &CompletionItem) -> &str {
    it.filter_text.as_deref().unwrap_or(it.label.as_str())
}

fn sort_key(it: &CompletionItem) -> &str {
    it.sort_text.as_deref().unwrap_or(it.label.as_str())
}

/// The items that `rank` takes, best first.
fn ranked(
    items: Vec<CompletionItem>,
    rank: impl Fn(&str) -> Option<MatchRank>,
) -> Vec<CompletionItem> {
    let mut ranked: Vec<(MatchRank, CompletionItem)> = items
        .into_iter()
        .filter_map(|it| Some((rank(hay(&it))?, it)))
        .collect();
    ranked.sort_by(|(a, x), (b, y)| (a, sort_key(x)).cmp(&(b, sort_key(y))));
    ranked.into_iter().map(|(_, it)| it).collect()
}

/// Drop every item whose `filter_text` (or `label`) doesn't subsequence-match `token`, then
/// sort by match quality so a later truncation keeps an exact match for the typed token
/// instead of truncating it away behind better-bucketed items (#94).
pub(crate) fn filter_by_token(items: Vec<CompletionItem>, token: &str) -> Vec<CompletionItem> {
    ranked(items, |hay| {
        subsequence_match(hay, token).then(|| match_rank(hay, token, token))
    })
}

/// The order of [`ranked`] as a key, so a completion can be ranked before its item exists: match
/// quality, then the sort text split after its two-byte bucket prefix.
pub(crate) type RankKey<'a> = (MatchRank, &'a str, &'a str);

/// The key of an unbuilt completion whose sort text will be `prefix` followed by `label`, one
/// that matches the `typed` name.
pub(crate) fn rank_key<'a>(prefix: &'a str, label: &'a str, typed: &str) -> RankKey<'a> {
    let part = after_scope(typed, |separator| label.contains(separator));
    (match_rank(label, typed, part), prefix, label)
}

/// The key of a built item, or `None` when `typed` filters it out.
pub(crate) fn item_rank_key<'a>(it: &'a CompletionItem, typed: &str) -> Option<RankKey<'a>> {
    let rank = name_match_rank(hay(it), typed)?;
    let text = sort_key(it);
    let (prefix, rest) = text.split_at_checked(2).unwrap_or((text, ""));
    Some((rank, prefix, rest))
}

/// The first `cap` items that match the `typed` name, in the order of [`filter_and_cap`]. Only
/// those are cloned, so a large list costs a selection rather than a full clone and sort.
pub(crate) fn best_matches(
    items: &[CompletionItem],
    typed: &str,
    cap: usize,
) -> Vec<CompletionItem> {
    let mut matches: Vec<(MatchRank, &str, &CompletionItem)> = items
        .iter()
        .filter_map(|it| Some((name_match_rank(hay(it), typed)?, sort_key(it), it)))
        .collect();
    if matches.len() > cap {
        matches.select_nth_unstable_by_key(cap, |&(rank, text, _)| (rank, text));
        matches.truncate(cap);
    }
    matches.sort_by_key(|&(rank, text, _)| (rank, text));
    matches.into_iter().map(|(.., it)| it.clone()).collect()
}

pub(crate) fn filter_and_cap(
    items: Vec<CompletionItem>,
    typed: &str,
    cap: usize,
) -> (Vec<CompletionItem>, bool) {
    let total = items.len();
    let mut filtered = ranked(items, |hay| name_match_rank(hay, typed));
    let dropped = filtered.len() < total || filtered.len() > cap;
    filtered.truncate(cap);
    (filtered, dropped)
}

pub fn prepare_context_items(
    items: Vec<CompletionItem>,
    built_dropped: usize,
    typed: &str,
    ast_clean: bool,
    complete_threshold: usize,
    cap: usize,
) -> (Vec<CompletionItem>, bool, &'static str) {
    if built_dropped == 0 && ast_clean && items.len() <= complete_threshold {
        return (items, false, "complete");
    }
    let (items, _) = filter_and_cap(items, typed, cap);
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
        for token in ["", "a", "ga", "beta_1", "ROOT.beta_1", "zzz"] {
            for cap in [0, 1, 7, 100, 1000] {
                let (expected, _) = filter_and_cap(items.clone(), token, cap);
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
    fn a_label_completes_what_follows_the_scope_it_lacks() {
        for (typed, label, part) in [
            ("ROOT.trea", "treasury", "trea"),
            ("belarus.1", "belarus.10", "belarus.1"),
            ("var:global.EU", "global.EU_member", "global.EU"),
            ("root.var:my", "var:my_name", "var:my"),
            ("event_target:ho", "event_target:home", "event_target:ho"),
            ("event_target:home.", "capital", ""),
            ("opinion@var:tar", "target", "tar"),
            ("opinion@GE", "GER", "GE"),
            ("opinion@GE", "opinion@GER", "opinion@GE"),
            ("ROOT.opinion@GE", "opinion@GER", "opinion@GE"),
            ("my_array^i", "index", "i"),
            ("my_arr", "my_array^", "my_arr"),
            ("@cap", "capital", "@cap"),
            ("global.trea", "treasury", "global.trea"),
            ("var:global.trea", "treasury", "var:global.trea"),
        ] {
            let got = after_scope(typed, |separator| label.contains(separator));
            assert_eq!(got, part, "{label} after {typed}");
        }
    }

    fn matches<'a>(typed: &str, labels: &[&'a str]) -> Vec<&'a str> {
        let items = labels.iter().map(|label| item(label)).collect();
        let (found, _) = filter_and_cap(items, typed, labels.len());
        found
            .iter()
            .filter_map(|it| labels.iter().find(|label| **label == it.label).copied())
            .collect()
    }

    #[test]
    fn a_typed_dot_keeps_out_the_names_of_other_scopes() {
        let events = ["armenia.1", "belarus.1", "belarus_LTB.1", "belgium.5"];
        assert_eq!(matches("belarus.", &events), ["belarus.1", "belarus_LTB.1"]);
        let variables = ["global.treasury", "treasury"];
        assert_eq!(matches("ROOT.trea", &variables), ["treasury"]);
        assert_eq!(matches("global.trea", &variables), ["global.treasury"]);
    }

    #[test]
    fn an_at_sign_starts_a_constant_or_ends_the_name_of_a_variable() {
        let names = ["GER", "my_count", "@my_const", "opinion@GER"];
        assert_eq!(matches("@my_c", &names), ["@my_const"]);
        assert_eq!(matches("opinion@GE", &names), ["opinion@GER", "GER"]);
    }

    #[test]
    fn a_name_that_starts_like_the_typed_one_ranks_before_scattered_letters() {
        let names = ["ROOT.old_treaty", "a_trade", "treasury", "tre"];
        assert_eq!(
            matches("ROOT.tre", &names),
            ["tre", "treasury", "ROOT.old_treaty", "a_trade"]
        );
    }

    #[test]
    fn a_name_that_contains_the_typed_text_ranks_before_scattered_letters() {
        for (label, part, fit) in [
            ("Olenga_small.dds", "olenga", Fit::Start),
            ("gfx/DRC/Francois_Olenga.dds", "olenga", Fit::Word),
            ("DRC_abolengan_Olenga", "olenga", Fit::Word),
            ("DRC_abolengan", "OLENGA", Fit::Inside),
            ("DRC_\u{e9}olenga", "olenga", Fit::Inside),
            ("eng_ol_eng_ammo", "olenga", Fit::Letters),
            ("\u{d6}l_\u{d6}lpreis", "\u{d6}lp", Fit::Word),
            ("olenga", "", Fit::Start),
            ("ol", "olenga", Fit::Letters),
        ] {
            assert_eq!(Fit::of(label, part), fit, "{part:?} in {label:?}");
        }
        let names = ["a_strict_art", "a_strategy", "heart", "artist", "state_art"];
        assert_eq!(
            matches("art", &names),
            ["artist", "a_strict_art", "state_art", "heart", "a_strategy"]
        );
    }

    #[test]
    fn each_name_replaces_the_part_it_completes() {
        let typed = "home.\u{10400}";
        for encoding in [PositionEncodingKind::UTF16, PositionEncodingKind::UTF32] {
            let width = |text| encoded_position_len(text, &encoding);
            let end = Position::new(4, 2 + width(typed));
            let mut items = vec![item("home.\u{10400}1"), item("\u{10400}2")];
            anchor_names(&mut items, typed, end, &encoding);
            for (it, column) in items.iter().zip([2, 2 + width("home.")]) {
                let Some(CompletionTextEdit::Edit(edit)) = &it.text_edit else {
                    panic!("{} has no text edit", it.label);
                };
                assert_eq!(edit.range, Range::new(Position::new(4, column), end));
            }
        }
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
    fn prepare_context_items_marks_small_clean_list_complete() {
        let items = vec![item("a"), item("b")];
        let (out, incomplete, strategy) = prepare_context_items(items, 0, "a", true, 10, 10);
        assert!(!incomplete);
        assert_eq!(strategy, "complete");
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn prepare_context_items_marks_dirty_list_incomplete() {
        let items = vec![item("a")];
        let (_, incomplete, strategy) = prepare_context_items(items, 0, "a", false, 10, 10);
        assert!(incomplete);
        assert_eq!(strategy, "filtered");
    }

    #[test]
    fn prepare_context_items_filters_and_caps_large_list() {
        let items = (0..20).map(|i| item(&format!("a{i}"))).collect();
        let (out, incomplete, strategy) = prepare_context_items(items, 0, "a", true, 5, 3);
        assert!(incomplete);
        assert_eq!(strategy, "filtered");
        assert_eq!(out.len(), 3);
    }
}
