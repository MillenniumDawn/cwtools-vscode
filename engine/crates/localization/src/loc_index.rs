use crate::commands::{Lang, LocElements, LocFile};
use crate::service::LocService;
use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use rustc_hash::{FxHashMap, FxHashSet};
use std::cmp::Reverse;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};

pub type LocKey = Arc<str>;

/// Languages, one bit each. Atomic because the index build marks the keys of several
/// languages at the same time.
#[derive(Debug, Default)]
struct LangSet(AtomicU16);

const _: () = assert!((Lang::Default as u32) < u16::BITS);

impl LangSet {
    fn of(langs: &[Lang]) -> Self {
        Self(
            langs
                .iter()
                .fold(0, |bits, &lang| bits | Self::bit(lang))
                .into(),
        )
    }

    fn bit(lang: Lang) -> u16 {
        1 << lang as u16
    }

    fn bits(&self) -> u16 {
        self.0.load(Ordering::Relaxed)
    }

    fn contains(&self, lang: Lang) -> bool {
        self.bits() & Self::bit(lang) != 0
    }

    fn add(&self, bits: u16) {
        if self.bits() & bits != bits {
            self.0.fetch_or(bits, Ordering::Relaxed);
        }
    }
}

/// Lowercased localisation keys, each with the languages that define it.
#[derive(Debug, Default)]
pub struct LocKeySet(FxHashMap<LocKey, LangSet>);

impl LocKeySet {
    pub fn contains(&self, key_lower: &str) -> bool {
        self.0.contains_key(key_lower)
    }

    pub fn get(&self, key_lower: &str) -> Option<&LocKey> {
        self.0.get_key_value(key_lower).map(|(key, _)| key)
    }

    pub fn iter(&self) -> impl Iterator<Item = &LocKey> {
        self.0.keys()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn contains_in(&self, key_lower: &str, lang: Lang) -> bool {
        self.0
            .get(key_lower)
            .is_some_and(|langs| langs.contains(lang))
    }

    /// Mark `key_lower` as defined in the languages `bits`, adding it when it is new.
    fn add(&mut self, key_lower: &str, bits: u16, new_key: impl FnOnce() -> LocKey) {
        match self.0.get(key_lower) {
            Some(langs) => langs.add(bits),
            None => {
                self.0.insert(new_key(), LangSet(bits.into()));
            }
        }
    }
}

/// Keys whose language is not known.
impl FromIterator<LocKey> for LocKeySet {
    fn from_iter<I: IntoIterator<Item = LocKey>>(keys: I) -> Self {
        Self(
            keys.into_iter()
                .map(|key| (key, LangSet::default()))
                .collect(),
        )
    }
}

#[derive(Debug, Default)]
pub struct LocIndex {
    union: LocKeySet,
    languages_with_data: Vec<Lang>,
    /// The values that hold commands, shared with the entries they were parsed into.
    commands: FxHashMap<LocKey, Arc<LocElements>>,
}

impl LocIndex {
    pub fn build(service: &LocService) -> Self {
        Self::build_scoped(service, None)
    }

    pub fn build_scoped(service: &LocService, langs: Option<&[Lang]>) -> Self {
        let mut index = Self::build_keys(service);
        index.commands = Self::index_commands(service.files(), &index.union);
        if let Some(set) = langs {
            index.languages_with_data.retain(|l| set.contains(l));
        }
        index
    }

    /// The keys without any text, for the base game: a mod cannot fix a command in one of
    /// its texts, so those are not checked where the mod uses them.
    pub fn build_keys(service: &LocService) -> Self {
        let languages_with_data = service.languages();
        Self {
            union: Self::index_keys(service.files(), &languages_with_data),
            languages_with_data,
            commands: FxHashMap::default(),
        }
    }

    /// All lowercased keys with their languages, one `Arc` per key.
    ///
    /// The language with the most entries comes first. The others look their keys up in
    /// parallel and only the few it lacks are added afterwards, in language order, so
    /// nothing here depends on thread timing.
    fn index_keys(files: &[LocFile], languages: &[Lang]) -> LocKeySet {
        let mut groups: Vec<(Lang, Vec<&LocFile>)> = languages
            .iter()
            .map(|&lang| {
                let files = files.iter().filter(|file| file.lang == Some(lang));
                (lang, files.collect())
            })
            .collect();
        let Some(seed) = (0..groups.len()).min_by_key(|&i| Reverse(entry_count(&groups[i].1)))
        else {
            return LocKeySet::default();
        };
        let (seed_lang, seed_files) = groups.remove(seed);

        // Allocate the seed's keys in parallel; inserting them is the serial part, and a
        // repeated key keeps the first `Arc`.
        let seed_keys: Vec<Vec<LocKey>> = seed_files
            .par_iter()
            .map(|file| {
                let mut buf = String::new();
                file.entries
                    .iter()
                    .map(|entry| LocKey::from(lowercase(&entry.key, &mut buf)))
                    .collect()
            })
            .collect();
        let mut keys = LocKeySet(FxHashMap::with_capacity_and_hasher(
            seed_keys.iter().map(Vec::len).sum(),
            Default::default(),
        ));
        for key in seed_keys.into_iter().flatten() {
            keys.0.insert(key, LangSet::of(&[seed_lang]));
        }

        let others: Vec<(u16, &LocFile)> = groups
            .iter()
            .flat_map(|(lang, files)| files.iter().map(|&file| (LangSet::bit(*lang), file)))
            .collect();
        let missing: Vec<Vec<&str>> = others
            .par_iter()
            .map(|&(lang, file)| {
                let mut buf = String::new();
                let mut missing = Vec::new();
                for entry in &file.entries {
                    match keys.0.get(lowercase(&entry.key, &mut buf)) {
                        Some(langs) => langs.add(lang),
                        None => missing.push(entry.key.as_str()),
                    }
                }
                missing
            })
            .collect();
        let mut buf = String::new();
        for (&(lang, _), missing) in others.iter().zip(missing) {
            for raw in missing {
                let key = lowercase(raw, &mut buf);
                keys.add(key, lang, || key.into());
            }
        }
        keys
    }

    /// The commands of one entry per key: the last English one that has any, or when
    /// English does not define the key, the first from another language. Both follow file
    /// order.
    fn index_commands(files: &[LocFile], union: &LocKeySet) -> FxHashMap<LocKey, Arc<LocElements>> {
        let candidates: Vec<Vec<(&LocKey, &Arc<LocElements>)>> = files
            .par_iter()
            .map(|file| {
                let Some(lang) = file.lang else {
                    return Vec::new();
                };
                let mut buf = String::new();
                file.entries
                    .iter()
                    .filter_map(|entry| {
                        let value = entry.elements.as_ref()?;
                        if !value.has_commands() {
                            return None;
                        }
                        let (key, langs) =
                            union.0.get_key_value(lowercase(&entry.key, &mut buf))?;
                        (lang == Lang::English || !langs.contains(Lang::English))
                            .then_some((key, value))
                    })
                    .collect()
            })
            .collect();

        let mut commands = FxHashMap::default();
        for (file, candidates) in files.iter().zip(candidates) {
            for (key, value) in candidates {
                if file.lang == Some(Lang::English) {
                    commands.insert(Arc::clone(key), Arc::clone(value));
                } else {
                    commands
                        .entry(Arc::clone(key))
                        .or_insert_with(|| Arc::clone(value));
                }
            }
        }
        commands
    }

    pub fn merge_cached_keys(
        &mut self,
        per_language: Vec<(Lang, Vec<String>)>,
        langs: Option<&[Lang]>,
    ) {
        for (lang, keys) in per_language {
            for key in keys {
                self.union
                    .add(&key, LangSet::bit(lang), || key.as_str().into());
            }
            self.add_language(lang, langs);
        }
    }

    pub fn merge_from(&mut self, other: &LocIndex, langs: Option<&[Lang]>) {
        for (key, value) in &other.commands {
            if !self.union.contains_in(key, Lang::English) {
                self.commands
                    .entry(Arc::clone(key))
                    .or_insert_with(|| Arc::clone(value));
            }
        }
        let merged = LangSet::of(&other.languages_with_data).bits();
        for (key, langs) in &other.union.0 {
            let bits = langs.bits() & merged;
            if bits != 0 {
                self.union.add(key, bits, || Arc::clone(key));
            }
        }
        for &lang in &other.languages_with_data {
            self.add_language(lang, langs);
        }
    }

    /// Count `lang` as one with data, unless `langs` leaves it out.
    fn add_language(&mut self, lang: Lang, langs: Option<&[Lang]>) {
        if langs.is_none_or(|langs| langs.contains(&lang))
            && !self.languages_with_data.contains(&lang)
        {
            self.languages_with_data.push(lang);
        }
    }

    pub fn exists_any(&self, key_lower: &str) -> bool {
        self.union.contains(key_lower)
    }

    pub fn missing_synced_languages(&self, key_lower: &str) -> Vec<Lang> {
        self.languages_with_data
            .iter()
            .copied()
            .filter(|&lang| !self.union.contains_in(key_lower, lang))
            .collect()
    }

    /// The value of `key_lower` when it holds commands.
    pub fn commands(&self, key_lower: &str) -> Option<&LocElements> {
        self.commands.get(key_lower).map(Arc::as_ref)
    }

    pub fn languages_with_data(&self) -> &[Lang] {
        &self.languages_with_data
    }

    pub fn union(&self) -> &LocKeySet {
        &self.union
    }

    pub fn key(&self, key: &str) -> Option<LocKey> {
        self.key_reusing(key, &mut String::new())
    }

    /// `key`, lowercasing an ASCII key into `lower` instead of a new string. Other keys
    /// keep `str::to_lowercase`, so Unicode case handling is unchanged.
    pub fn key_reusing(&self, key: &str, lower: &mut String) -> Option<LocKey> {
        self.union.get(lowercase(key, lower)).cloned()
    }
}

/// `key` lowercased as `str::to_lowercase` does, using `lower` instead of a new string
/// for an ASCII key and borrowing `key` itself when it has nothing to change.
fn lowercase<'a>(key: &'a str, lower: &'a mut String) -> &'a str {
    if !key.is_ascii() {
        *lower = key.to_lowercase();
    } else if key.bytes().any(|byte| byte.is_ascii_uppercase()) {
        lower.clear();
        lower.push_str(key);
        lower.make_ascii_lowercase();
    } else {
        return key;
    }
    lower
}

fn entry_count(files: &[&LocFile]) -> usize {
    files.iter().map(|file| file.entries.len()).sum()
}

pub fn per_language_keys(service: &LocService) -> Vec<(String, Vec<String>)> {
    let mut per: FxHashMap<Lang, FxHashSet<String>> = FxHashMap::default();
    for file in service.files() {
        let Some(lang) = file.lang else { continue };
        let set = per.entry(lang).or_default();
        for entry in &file.entries {
            set.insert(entry.key.to_lowercase());
        }
    }
    per.into_iter()
        .map(|(lang, keys)| (lang.to_string(), keys.into_iter().collect()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::LocService;

    fn service_from(files: &[(&str, &str)]) -> LocService {
        LocService::from_files(
            files
                .iter()
                .map(|(p, t)| (p.to_string(), t.to_string()))
                .collect(),
        )
    }

    /// The commands kept for `key` as they are written, without the brackets.
    fn command_text(idx: &LocIndex, key: &str) -> Option<String> {
        let value = idx.commands(key)?;
        let chains = value.jomini_commands.iter().map(|chain| {
            let names: Vec<&str> = chain.iter().map(|command| command.key.as_str()).collect();
            names.join(".")
        });
        let texts: Vec<String> = value.commands.iter().cloned().chain(chains).collect();
        Some(texts.join(" "))
    }

    #[test]
    fn exists_any_is_case_insensitive() {
        let svc = service_from(&[("a_l_english.yml", "l_english:\n MY_Key: \"hi\"\n")]);
        let idx = LocIndex::build(&svc);
        assert!(idx.exists_any("my_key"));
        assert!(!idx.exists_any("absent"));
    }

    #[test]
    fn key_lookup_keeps_ascii_and_unicode_normalization() {
        let svc = service_from(&[(
            "a_l_english.yml",
            "l_english:\n Shared_Key2: \"ascii\"\n Ä_Key: \"unicode\"\n İTEM: \"expanded\"\n",
        )]);
        let idx = LocIndex::build(&svc);

        for (query, canonical) in [
            ("shared_key2", "shared_key2"),
            ("SHARED_KEY2", "shared_key2"),
            ("Ä_KEY", "ä_key"),
            ("ä_key", "ä_key"),
            ("İTEM", "i\u{307}tem"),
        ] {
            assert!(Arc::ptr_eq(
                &idx.key(query).unwrap(),
                idx.union.get(canonical).unwrap()
            ));
        }
        assert!(idx.key("absent_key").is_none());
        // One buffer across lookups, as the display pass uses it: a longer earlier key
        // must not leak into a shorter later one.
        let mut lower = String::new();
        for (query, canonical) in [
            ("SHARED_KEY2", "shared_key2"),
            ("Ä_KEY", "ä_key"),
            ("Shared_Key2", "shared_key2"),
            ("İTEM", "i\u{307}tem"),
        ] {
            assert!(Arc::ptr_eq(
                &idx.key_reusing(query, &mut lower).unwrap(),
                idx.union.get(canonical).unwrap()
            ));
        }
        assert!(idx.key_reusing("ABSENT", &mut lower).is_none());
    }

    #[test]
    fn a_key_of_two_languages_is_kept_once() {
        let svc = service_from(&[
            ("a_l_english.yml", "l_english:\n shared_key: \"a\"\n"),
            ("a_l_german.yml", "l_german:\n shared_key: \"b\"\n"),
        ]);
        let idx = LocIndex::build(&svc);
        assert_eq!(idx.union.iter().count(), 1);
        for (lang, defined) in [
            (Lang::English, true),
            (Lang::German, true),
            (Lang::French, false),
        ] {
            assert_eq!(idx.union.contains_in("shared_key", lang), defined);
        }
    }

    #[test]
    fn commands_are_shared_with_the_parsed_entry() {
        let svc = service_from(&[(
            "a_l_english.yml",
            "l_english:\n plain: \"a $ref$\"\n key: \"b [GetName]\"\n",
        )]);
        let idx = LocIndex::build(&svc);
        assert!(idx.commands("plain").is_none());
        assert!(Arc::ptr_eq(
            &idx.commands["key"],
            svc.files()[0].entries[1].elements.as_ref().unwrap()
        ));
    }

    #[test]
    fn unicode_case_variants_share_keys_and_keep_english_duplicate_precedence() {
        let english = (
            "b_l_english.yml",
            "l_english:\n Ä_Key: \"[First]\"\n ä_KEY: \"[Last]\"\n İTEM: \"[ROOT.GetName]\"\n",
        );
        let svc = service_from(&[
            ("unknown.yml", "l_unknown:\n ignored: \"[Ignored]\"\n"),
            ("a_l_french.yml", "l_french:\n Ä_KEY: \"[French]\"\n"),
            english,
            (
                "c_l_german.yml",
                "l_german:\n ä_KEY: \"[German]\"\n i\u{307}tem: \"[German]\"\n",
            ),
        ]);
        let idx = LocIndex::build(&svc);
        assert_eq!(idx.union.len(), 2);
        assert!(!idx.exists_any("ignored"));
        assert_eq!(command_text(&idx, "ä_key").unwrap(), "Last");
        assert_eq!(command_text(&idx, "i\u{307}tem").unwrap(), "ROOT.GetName");
        for lang in [Lang::English, Lang::German, Lang::French] {
            assert!(idx.union.contains_in("ä_key", lang));
        }
        assert!(Arc::ptr_eq(
            idx.union.get("ä_key").unwrap(),
            idx.commands.get_key_value("ä_key").unwrap().0,
        ));
        assert!(idx.union.contains_in("i\u{307}tem", Lang::German));
        let english_only = LocIndex::build(&service_from(&[english]));
        assert!(
            english_only.union.len() == idx.union.len()
                && english_only.union.iter().all(|key| idx.exists_any(key))
        );
        assert_eq!(english_only.commands, idx.commands);
        assert_eq!(english_only.languages_with_data(), &[Lang::English]);
    }

    #[test]
    fn synced_only_flags_languages_with_data() {
        let svc = service_from(&[
            (
                "a_l_english.yml",
                "l_english:\n key_a: \"a\"\n key_b: \"b\"\n",
            ),
            ("a_l_german.yml", "l_german:\n key_a: \"a\"\n"),
        ]);
        let idx = LocIndex::build(&svc);
        assert!(idx.missing_synced_languages("key_a").is_empty());
        let missing = idx.missing_synced_languages("key_b");
        assert_eq!(missing, vec![Lang::German]);
        assert!(!missing.contains(&Lang::French));
    }

    #[test]
    fn merge_from_folds_a_second_index_under_this_one() {
        let workspace = LocIndex::build(&service_from(&[(
            "ws_l_english.yml",
            "l_english:\n shared: \"mod [ROOT.GetMod]\"\n ws_only: \"w\"\n",
        )]));
        let vanilla = LocIndex::build(&service_from(&[
            (
                "v_l_english.yml",
                "l_english:\n shared: \"base [ROOT.GetName]\"\n base_only: \"base [ROOT.GetFlag]\"\n",
            ),
            (
                "v_l_german.yml",
                "l_german:\n shared: \"b\"\n base_only: \"b\"\n",
            ),
        ]));
        let mut merged = workspace;
        merged.merge_from(&vanilla, None);

        assert!(merged.exists_any("ws_only"));
        assert!(merged.exists_any("base_only"));
        assert_eq!(
            merged.languages_with_data(),
            &[Lang::English, Lang::German],
            "base-game-only languages must join, in the order the merge saw them"
        );
        assert_eq!(
            merged.missing_synced_languages("ws_only"),
            vec![Lang::German]
        );
        assert!(merged.missing_synced_languages("shared").is_empty());
        assert_eq!(command_text(&merged, "shared").unwrap(), "ROOT.GetMod");
        assert_eq!(command_text(&merged, "base_only").unwrap(), "ROOT.GetFlag");
        assert!(Arc::ptr_eq(
            merged.union.get("base_only").unwrap(),
            vanilla.union.get("base_only").unwrap()
        ));
    }

    #[test]
    fn merge_from_scopes_languages_like_the_cached_merge() {
        let mut english_only = LocIndex::build_scoped(
            &service_from(&[("ws_l_english.yml", "l_english:\n ws_only: \"w\"\n")]),
            Some(&[Lang::English]),
        );
        let vanilla = LocIndex::build(&service_from(&[(
            "v_l_german.yml",
            "l_german:\n base_only: \"b\"\n",
        )]));
        english_only.merge_from(&vanilla, Some(&[Lang::English]));
        assert_eq!(english_only.languages_with_data(), &[Lang::English]);
        assert!(english_only.exists_any("base_only"));
    }

    #[test]
    fn merge_from_skips_keys_of_languages_the_other_index_leaves_out() {
        let mut merged = LocIndex::build(&service_from(&[(
            "ws_l_english.yml",
            "l_english:\n ws_only: \"w\"\n",
        )]));
        let base = LocIndex::build_scoped(
            &service_from(&[
                ("v_l_english.yml", "l_english:\n base_only: \"b\"\n"),
                ("v_l_german.yml", "l_german:\n german_only: \"b\"\n"),
            ]),
            Some(&[Lang::English]),
        );
        merged.merge_from(&base, None);
        assert!(merged.exists_any("base_only"));
        assert!(!merged.exists_any("german_only"));
    }

    #[test]
    fn cached_keys_count_for_their_language() {
        let mut idx = LocIndex::build(&service_from(&[(
            "ws_l_english.yml",
            "l_english:\n both: \"x\"\n english: \"x\"\n",
        )]));
        let german = vec!["both".to_string(), "german".to_string()];
        idx.merge_cached_keys(vec![(Lang::German, german)], None);
        assert!(idx.missing_synced_languages("both").is_empty());
        assert_eq!(idx.missing_synced_languages("english"), [Lang::German]);
        assert_eq!(idx.missing_synced_languages("german"), [Lang::English]);
    }

    #[test]
    fn build_scoped_restricts_missing_check_to_chosen_languages() {
        let svc = service_from(&[
            (
                "a_l_english.yml",
                "l_english:\n key_a: \"a\"\n key_b: \"b\"\n",
            ),
            ("a_l_german.yml", "l_german:\n key_a: \"a\"\n"),
        ]);
        let idx = LocIndex::build_scoped(&svc, Some(&[Lang::English]));
        assert!(idx.missing_synced_languages("key_b").is_empty());
        assert_eq!(idx.languages_with_data(), &[Lang::English]);
        assert!(idx.exists_any("key_a"));
    }

    #[test]
    fn english_without_commands_blocks_other_languages() {
        let braz = ("b_l_braz_por.yml", "l_braz_por:\n shared: \"[Grecia]\"\n");
        let eng = ("a_l_english.yml", "l_english:\n shared: \"plain\"\n");
        for files in [[braz, eng], [eng, braz]] {
            let idx = LocIndex::build(&service_from(&files));
            assert!(idx.exists_any("shared"));
            assert!(
                idx.commands("shared").is_none(),
                "English without commands must not keep another language's, order={files:?}"
            );
        }
    }

    #[test]
    fn english_with_commands_wins_over_other_languages() {
        let braz = ("b_l_braz_por.yml", "l_braz_por:\n shared: \"[Grecia]\"\n");
        let eng = (
            "a_l_english.yml",
            "l_english:\n shared: \"[ROOT.GetName]\"\n",
        );
        for files in [[braz, eng], [eng, braz]] {
            assert_eq!(
                shared_commands(&files).as_deref(),
                Some("ROOT.GetName"),
                "expected English commands, order={files:?}"
            );
        }
    }

    fn shared_commands(files: &[(&str, &str)]) -> Option<String> {
        command_text(&LocIndex::build(&service_from(files)), "shared")
    }

    #[test]
    fn no_english_keeps_first_command_bearing() {
        let braz = ("b_l_braz_por.yml", "l_braz_por:\n shared: \"[Grecia]\"\n");
        let pol = (
            "c_l_polish.yml",
            "l_polish:\n shared: \"[GRE.GetNameWithFlag]\"\n",
        );
        assert_eq!(shared_commands(&[braz, pol]).unwrap(), "Grecia");
        assert_eq!(
            shared_commands(&[pol, braz]).unwrap(),
            "GRE.GetNameWithFlag"
        );
    }

    #[test]
    fn merge_from_does_not_adopt_vanilla_commands_when_workspace_has_english() {
        let workspace = LocIndex::build(&service_from(&[(
            "ws_l_english.yml",
            "l_english:\n shared: \"plain\"\n",
        )]));
        let vanilla = LocIndex::build(&service_from(&[(
            "v_l_german.yml",
            "l_german:\n shared: \"[GetName]\"\n",
        )]));
        let mut merged = workspace;
        merged.merge_from(&vanilla, None);
        assert!(merged.exists_any("shared"));
        assert!(
            merged.commands("shared").is_none(),
            "workspace English without commands must not pick up vanilla's"
        );
    }

    #[test]
    fn merge_from_adopts_commands_when_only_another_language_has_the_key() {
        let mut merged = LocIndex::build(&service_from(&[(
            "ws_l_german.yml",
            "l_german:\n shared: \"plain\"\n",
        )]));
        merged.merge_from(
            &LocIndex::build(&service_from(&[(
                "v_l_english.yml",
                "l_english:\n shared: \"[ROOT.GetName]\"\n",
            )])),
            None,
        );
        assert_eq!(command_text(&merged, "shared").unwrap(), "ROOT.GetName");
    }

    /// What the build must find, worked out one entry after the other in plain sets.
    struct Reference {
        languages_with_data: Vec<Lang>,
        keys: FxHashMap<String, FxHashSet<Lang>>,
        commands: FxHashMap<String, Arc<LocElements>>,
    }

    fn serial_reference(service: &LocService, langs: Option<&[Lang]>) -> Reference {
        let entries = || {
            service.files().iter().flat_map(|file| {
                let entries = file.lang.map(|lang| (lang, &file.entries));
                entries.into_iter().flat_map(|(lang, entries)| {
                    entries
                        .iter()
                        .map(move |entry| (lang, entry.key.to_lowercase(), entry))
                })
            })
        };
        let mut keys: FxHashMap<String, FxHashSet<Lang>> = FxHashMap::default();
        for (lang, key, _) in entries() {
            keys.entry(key).or_default().insert(lang);
        }
        let mut commands = FxHashMap::default();
        for (lang, key, entry) in entries() {
            let Some(value) = entry.elements.as_ref().filter(|value| value.has_commands()) else {
                continue;
            };
            if lang == Lang::English {
                commands.insert(key, Arc::clone(value));
            } else if !keys[&key].contains(&Lang::English) {
                commands.entry(key).or_insert_with(|| Arc::clone(value));
            }
        }
        let mut languages_with_data = service.languages();
        if let Some(set) = langs {
            languages_with_data.retain(|l| set.contains(l));
        }
        Reference {
            languages_with_data,
            keys,
            commands,
        }
    }

    fn assert_matches_reference(service: &LocService, langs: Option<&[Lang]>, label: &str) {
        let built = LocIndex::build_scoped(service, langs);
        let reference = serial_reference(service, langs);
        assert_eq!(
            built.languages_with_data, reference.languages_with_data,
            "{label}"
        );
        assert_eq!(built.union.len(), reference.keys.len(), "{label}");
        for (key, langs) in &reference.keys {
            let langs: Vec<Lang> = langs.iter().copied().collect();
            let built = built.union.0[key.as_str()].bits();
            assert_eq!(built, LangSet::of(&langs).bits(), "{label}: {key}");
        }
        assert_eq!(built.commands.len(), reference.commands.len(), "{label}");
        for (key, value) in &built.commands {
            assert!(
                Arc::ptr_eq(value, &reference.commands[key.as_ref()]),
                "{label}: another value for {key}"
            );
            assert!(
                Arc::ptr_eq(key, built.union.get(key).unwrap()),
                "{label}: {key} is kept twice"
            );
        }
        for key in built.union.iter() {
            let owners = 1 + usize::from(built.commands.contains_key(key));
            assert_eq!(Arc::strong_count(key), owners, "{label}: owners of {key}");
        }
    }

    /// Deterministic pseudo-random numbers, so a failure reproduces.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self, below: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % below as u64) as usize
        }
    }

    /// Languages that mostly share keys but spell them in different cases, plus keys of
    /// their own, so that every branch of the build runs.
    fn generated_files() -> Vec<(String, String)> {
        const SPELLINGS: [&str; 6] = [
            "key_{i}",
            "Key_{i}",
            "KEY_{i}",
            "\u{c4}_key_{i}",
            "\u{130}tem_{i}",
            "\u{212a}ey_{i}",
        ];
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let mut files = Vec::new();
        let plans = [
            ("english", 3, 2500),
            ("french", 2, 2000),
            ("german", 2, 1800),
            ("braz_por", 1, 900),
            ("russian", 1, 2200),
        ];
        for (language, file_count, per_file) in plans {
            for file in 0..file_count {
                let mut text = format!("l_{language}:\n");
                for n in 0..per_file {
                    let i = rng.next(3000);
                    let key = if rng.next(10) == 0 {
                        format!("only_{language}_{i}")
                    } else {
                        SPELLINGS[rng.next(SPELLINGS.len())].replace("{i}", &i.to_string())
                    };
                    let value = if rng.next(4) == 0 {
                        format!("\"[Root.Get{language}{file}_{n}]\"")
                    } else {
                        format!("\"plain {language} {file} {n}\"")
                    };
                    text.push_str(&format!(" {key}:0 {value}\n"));
                }
                files.push((format!("{language}_{file}_l_{language}.yml"), text));
            }
        }
        let header_only = ("empty_l_french.yml", "l_french:\n");
        let unknown = (
            "unknown.yml",
            "l_unknown:\n key_1: \"[Ignored]\"\n only_unknown: \"x\"\n",
        );
        let csv = (
            "names.csv",
            "#CODE;English;French;German\nKey_1;Hello [GetName];Bonjour [GetName];Hallo\nCSV_ONLY;a;b;c\n",
        );
        files.extend(
            [header_only, unknown, csv].map(|(path, text)| (path.to_string(), text.to_string())),
        );
        files
    }

    #[test]
    fn build_matches_the_serial_reference_in_any_file_order() {
        let files = generated_files();
        let mut reversed = files.clone();
        reversed.reverse();
        let interleaved: Vec<_> = files
            .iter()
            .step_by(2)
            .chain(files.iter().skip(1).step_by(2))
            .cloned()
            .collect();
        let (english, others): (Vec<_>, Vec<_>) = files
            .iter()
            .cloned()
            .partition(|(path, _)| path.starts_with("english"));
        let english_last = [others, english].concat();

        // Both kinds of representative must occur, or the comparison proves little.
        let sample = serial_reference(&LocService::from_files(files.clone()), None);
        let english_winners = sample
            .commands
            .values()
            .filter(|value| value.jomini_commands[0][1].key.starts_with("Getenglish"))
            .count();
        assert!(english_winners > 0 && english_winners < sample.commands.len());

        for (label, order) in [
            ("forward", files),
            ("reversed", reversed),
            ("interleaved", interleaved),
            ("english last", english_last),
        ] {
            let service = LocService::from_files(order);
            assert!(service.errors().is_empty(), "{:?}", service.errors());
            assert!(service.languages().len() > 2, "{label}");
            assert_matches_reference(&service, None, label);
            assert_matches_reference(
                &service,
                Some(&[Lang::German, Lang::English]),
                &format!("{label}, scoped"),
            );
        }
    }

    #[test]
    fn build_matches_the_serial_reference_for_one_language() {
        let english: Vec<_> = generated_files()
            .into_iter()
            .filter(|(path, _)| path.starts_with("english"))
            .collect();
        let service = LocService::from_files(english);
        assert_eq!(service.languages(), [Lang::English]);
        assert_matches_reference(&service, None, "english only");
        assert_matches_reference(&LocService::from_files(Vec::new()), None, "no files");
    }

    #[test]
    fn a_language_with_only_a_header_still_counts_as_one_with_data() {
        let svc = service_from(&[
            ("a_l_english.yml", "l_english:\n key: \"a\"\n"),
            ("b_l_german.yml", "l_german:\n"),
        ]);
        let idx = LocIndex::build(&svc);
        assert_eq!(idx.languages_with_data(), &[Lang::English, Lang::German]);
        assert_eq!(idx.missing_synced_languages("key"), vec![Lang::German]);
    }
}
