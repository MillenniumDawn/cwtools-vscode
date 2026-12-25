use crate::commands::{Lang, LocEntry, LocFile};
use crate::service::LocService;
use rayon::iter::{IntoParallelIterator, IntoParallelRefIterator, ParallelIterator};
use rustc_hash::{FxHashMap, FxHashSet};
use std::cmp::Reverse;
use std::sync::Arc;

pub type LocKey = Arc<str>;
pub type LocKeySet = FxHashSet<LocKey>;

#[derive(Debug, Clone, Default)]
pub struct LocIndex {
    per_language: FxHashMap<Lang, LocKeySet>,
    union: LocKeySet,
    languages_with_data: Vec<Lang>,
    entries: FxHashMap<LocKey, LocEntry>,
}

impl LocIndex {
    pub fn build(service: &LocService) -> Self {
        Self::build_scoped(service, None)
    }

    pub fn build_scoped(service: &LocService, langs: Option<&[Lang]>) -> Self {
        let mut index = Self::build_keys(service);
        index.entries = Self::index_entries(
            service.files(),
            &index.union,
            index.per_language.get(&Lang::English),
        );
        if let Some(set) = langs {
            index.languages_with_data.retain(|l| set.contains(l));
        }
        index
    }

    /// The keys without any text, for the base game: a mod cannot fix a command in one of
    /// its texts, so those are not checked where the mod uses them.
    pub fn build_keys(service: &LocService) -> Self {
        let languages_with_data = service.languages();
        let (union, per_language) = Self::index_keys(service.files(), &languages_with_data);
        Self {
            per_language,
            union,
            languages_with_data,
            entries: FxHashMap::default(),
        }
    }

    /// The union of all lowercased keys and each language's share of it, one `Arc` per key.
    ///
    /// The language with the most entries seeds the union. The others look their keys up in
    /// it in parallel and only the few it lacks are interned afterwards, in language order,
    /// so nothing here depends on thread timing.
    fn index_keys(
        files: &[LocFile],
        languages: &[Lang],
    ) -> (LocKeySet, FxHashMap<Lang, LocKeySet>) {
        let mut groups: Vec<(Lang, Vec<&LocFile>)> = languages
            .iter()
            .map(|&lang| {
                let files = files.iter().filter(|file| file.lang == Some(lang));
                (lang, files.collect())
            })
            .collect();
        let Some(seed) = (0..groups.len()).min_by_key(|&i| Reverse(entry_count(&groups[i].1)))
        else {
            return Default::default();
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
        let mut union = LocKeySet::with_capacity_and_hasher(
            seed_keys.iter().map(Vec::len).sum(),
            Default::default(),
        );
        for key in seed_keys.into_iter().flatten() {
            union.insert(key);
        }

        let (seed_set, others) = rayon::join(
            || union.clone(),
            || {
                groups
                    .par_iter()
                    .map(|(lang, files)| {
                        let capacity = entry_count(files).min(union.len());
                        let mut set =
                            LocKeySet::with_capacity_and_hasher(capacity, Default::default());
                        let mut missing = Vec::new();
                        let mut buf = String::new();
                        for entry in files.iter().flat_map(|file| &file.entries) {
                            match union.get(lowercase(&entry.key, &mut buf)) {
                                Some(key) => {
                                    set.insert(Arc::clone(key));
                                }
                                None => missing.push(entry.key.as_str()),
                            }
                        }
                        (*lang, set, missing)
                    })
                    .collect::<Vec<_>>()
            },
        );

        let mut per_language = FxHashMap::from_iter([(seed_lang, seed_set)]);
        let mut buf = String::new();
        for (lang, mut set, missing) in others {
            for raw in missing {
                set.insert(Self::intern_key(&mut union, lowercase(raw, &mut buf)));
            }
            per_language.insert(lang, set);
        }
        (union, per_language)
    }

    /// One command-bearing entry per key: the last English one, or when English does not
    /// define the key, the first from another language. Both follow file order.
    fn index_entries(
        files: &[LocFile],
        union: &LocKeySet,
        english: Option<&LocKeySet>,
    ) -> FxHashMap<LocKey, LocEntry> {
        let candidates: Vec<Vec<(&LocKey, &LocEntry)>> = files
            .par_iter()
            .map(|file| {
                let Some(lang) = file.lang else {
                    return Vec::new();
                };
                let mut buf = String::new();
                file.entries
                    .iter()
                    .filter(|entry| !entry.commands.is_empty() || !entry.jomini_commands.is_empty())
                    .filter_map(|entry| {
                        let key = union.get(lowercase(&entry.key, &mut buf))?;
                        let defined_in_english = english.is_some_and(|set| set.contains(key));
                        (lang == Lang::English || !defined_in_english).then_some((key, entry))
                    })
                    .collect()
            })
            .collect();

        let mut winners: FxHashMap<&LocKey, &LocEntry> = FxHashMap::default();
        for (file, candidates) in files.iter().zip(candidates) {
            for (key, entry) in candidates {
                if file.lang == Some(Lang::English) {
                    winners.insert(key, entry);
                } else {
                    winners.entry(key).or_insert(entry);
                }
            }
        }
        winners
            .into_par_iter()
            .map(|(key, entry)| (Arc::clone(key), entry.clone()))
            .collect()
    }

    fn intern_key(union: &mut LocKeySet, key: &str) -> LocKey {
        if let Some(existing) = union.get(key) {
            Arc::clone(existing)
        } else {
            let key: LocKey = Arc::from(key);
            union.insert(Arc::clone(&key));
            key
        }
    }

    pub fn merge_cached_keys(
        &mut self,
        per_language: Vec<(Lang, Vec<String>)>,
        langs: Option<&[Lang]>,
    ) {
        for (lang, keys) in per_language {
            let set = self.per_language.entry(lang).or_default();
            for key in keys {
                let key = Self::intern_key(&mut self.union, &key);
                set.insert(key);
            }
            let allowed = langs.map(|ls| ls.contains(&lang)).unwrap_or(true);
            if allowed && !self.languages_with_data.contains(&lang) {
                self.languages_with_data.push(lang);
            }
        }
    }

    pub fn merge_from(&mut self, other: &LocIndex, langs: Option<&[Lang]>) {
        for (key, entry) in &other.entries {
            if self
                .per_language
                .get(&Lang::English)
                .is_some_and(|s| s.contains(key))
            {
                continue;
            }
            self.entries
                .entry(Arc::clone(key))
                .or_insert_with(|| entry.clone());
        }
        for lang in &other.languages_with_data {
            let Some(keys) = other.per_language.get(lang) else {
                continue;
            };
            let set = self.per_language.entry(*lang).or_default();
            for key in keys {
                let key = match self.union.get(&**key) {
                    Some(existing) => Arc::clone(existing),
                    None => {
                        self.union.insert(Arc::clone(key));
                        Arc::clone(key)
                    }
                };
                set.insert(key);
            }
            let allowed = langs.map(|ls| ls.contains(lang)).unwrap_or(true);
            if allowed && !self.languages_with_data.contains(lang) {
                self.languages_with_data.push(*lang);
            }
        }
    }

    pub fn exists_any(&self, key_lower: &str) -> bool {
        self.union.contains(key_lower)
    }

    pub fn missing_synced_languages(&self, key_lower: &str) -> Vec<Lang> {
        self.languages_with_data
            .iter()
            .copied()
            .filter(|lang| {
                self.per_language
                    .get(lang)
                    .map(|set| !set.contains(key_lower))
                    .unwrap_or(true)
            })
            .collect()
    }

    pub fn entry(&self, key_lower: &str) -> Option<&LocEntry> {
        self.entries.get(key_lower)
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
    let mut per: FxHashMap<Lang, LocKeySet> = FxHashMap::default();
    for file in service.files() {
        let Some(lang) = file.lang else { continue };
        let set = per.entry(lang).or_default();
        for entry in &file.entries {
            set.insert(entry.key.to_lowercase().into());
        }
    }
    per.into_iter()
        .map(|(lang, keys)| {
            (
                lang.to_string(),
                keys.into_iter().map(|key| key.to_string()).collect(),
            )
        })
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
    fn indexed_keys_share_one_allocation() {
        let svc = service_from(&[
            ("a_l_english.yml", "l_english:\n shared_key: \"a\"\n"),
            ("a_l_german.yml", "l_german:\n shared_key: \"b\"\n"),
        ]);
        let idx = LocIndex::build(&svc);
        let union = idx.union.get("shared_key").unwrap();
        let english = idx
            .per_language
            .get(&Lang::English)
            .unwrap()
            .get("shared_key")
            .unwrap();
        let german = idx
            .per_language
            .get(&Lang::German)
            .unwrap()
            .get("shared_key")
            .unwrap();
        assert!(Arc::ptr_eq(union, english));
        assert!(Arc::ptr_eq(union, german));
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
        assert_eq!(idx.entry("ä_key").unwrap().desc, "\"[Last]\"");
        assert_eq!(idx.entry("i\u{307}tem").unwrap().key, "İTEM");
        for lang in [Lang::English, Lang::German, Lang::French] {
            assert!(Arc::ptr_eq(
                idx.union.get("ä_key").unwrap(),
                idx.per_language[&lang].get("ä_key").unwrap(),
            ));
        }
        assert!(Arc::ptr_eq(
            idx.union.get("ä_key").unwrap(),
            idx.entries.get_key_value("ä_key").unwrap().0,
        ));
        assert!(Arc::ptr_eq(
            idx.union.get("i\u{307}tem").unwrap(),
            idx.per_language[&Lang::German].get("i\u{307}tem").unwrap(),
        ));
        let english_only = LocIndex::build(&service_from(&[english]));
        assert_eq!(english_only.union, idx.union);
        assert_eq!(english_only.entries, idx.entries);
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
            "l_english:\n shared: \"mod [ROOT.GetName]\"\n ws_only: \"w\"\n",
        )]));
        let vanilla = LocIndex::build(&service_from(&[
            (
                "v_l_english.yml",
                "l_english:\n shared: \"base [ROOT.GetName]\"\n base_only: \"base [ROOT.GetFlag]\"\n",
            ),
            ("v_l_german.yml", "l_german:\n base_only: \"b\"\n"),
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
        assert!(merged.entry("shared").unwrap().desc.contains("mod"));
        assert!(merged.entry("base_only").is_some());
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
                idx.entry("shared").is_none(),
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
            let desc = &idx_entry(&service_from(&files)).desc;
            assert!(
                desc.contains("ROOT.GetName"),
                "expected English commands, got {desc:?}, order={files:?}"
            );
        }
    }

    fn idx_entry(svc: &LocService) -> LocEntry {
        LocIndex::build(svc)
            .entry("shared")
            .cloned()
            .expect("command-bearing representative")
    }

    #[test]
    fn no_english_keeps_first_command_bearing() {
        let braz = ("b_l_braz_por.yml", "l_braz_por:\n shared: \"[Grecia]\"\n");
        let pol = (
            "c_l_polish.yml",
            "l_polish:\n shared: \"[GRE.GetNameWithFlag]\"\n",
        );
        assert!(
            idx_entry(&service_from(&[braz, pol]))
                .desc
                .contains("Grecia")
        );
        assert!(
            idx_entry(&service_from(&[pol, braz]))
                .desc
                .contains("GetNameWithFlag")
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
            merged.entry("shared").is_none(),
            "workspace English without commands must not pick up vanilla's"
        );
    }

    #[test]
    fn clone_snapshot_is_independent() {
        let idx = LocIndex::build(&service_from(&[(
            "a_l_english.yml",
            "l_english:\n a_key: \"hi\"\n",
        )]));
        let snap = idx.clone();
        let other = LocIndex::build(&service_from(&[(
            "b_l_english.yml",
            "l_english:\n b_key: \"hi\"\n",
        )]));
        let mut mutated = snap.clone();
        mutated.merge_from(&other, None);
        assert!(mutated.exists_any("b_key"));
        assert!(
            !snap.exists_any("b_key"),
            "snapshot must not see merged key"
        );
        assert!(!idx.exists_any("b_key"), "original must not see merged key");
        assert!(snap.exists_any("a_key"));
    }

    /// Today's serial build, kept verbatim as the reference the parallel build must match.
    fn serial_reference(service: &LocService, langs: Option<&[Lang]>) -> LocIndex {
        let mut per_language: FxHashMap<Lang, LocKeySet> = FxHashMap::default();
        let mut union = LocKeySet::default();
        let mut entries: FxHashMap<LocKey, LocEntry> = FxHashMap::default();
        let mut languages_with_data = service.languages();
        let mut normalized =
            (languages_with_data.len() > 1).then(FxHashMap::<&str, LocKey>::default);

        for file in service.files() {
            let Some(lang) = file.lang else { continue };
            let set = per_language.entry(lang).or_default();
            for entry in &file.entries {
                let lower = match normalized.as_mut() {
                    Some(cache) => Arc::clone(cache.entry(&entry.key).or_insert_with(|| {
                        LocIndex::intern_key(&mut union, &entry.key.to_lowercase())
                    })),
                    None => LocIndex::intern_key(&mut union, &entry.key.to_lowercase()),
                };
                set.insert(lower);
            }
        }
        let english = per_language.get(&Lang::English);
        for file in service.files() {
            let Some(lang) = file.lang else { continue };
            for entry in &file.entries {
                if entry.commands.is_empty() && entry.jomini_commands.is_empty() {
                    continue;
                }
                let lower = match normalized.as_ref() {
                    Some(cache) => cache.get(entry.key.as_str()).cloned(),
                    None => union.get(entry.key.to_lowercase().as_str()).cloned(),
                };
                let Some(lower) = lower else { continue };
                if lang != Lang::English && english.is_some_and(|s| s.contains(&lower)) {
                    continue;
                }
                match entries.get(&lower) {
                    Some(_) if lang != Lang::English => {}
                    _ => {
                        entries.insert(lower, entry.clone());
                    }
                }
            }
        }

        if let Some(set) = langs {
            languages_with_data.retain(|l| set.contains(l));
        }
        LocIndex {
            per_language,
            union,
            languages_with_data,
            entries,
        }
    }

    fn assert_matches_reference(service: &LocService, langs: Option<&[Lang]>, label: &str) {
        let built = LocIndex::build_scoped(service, langs);
        let reference = serial_reference(service, langs);
        assert_eq!(
            built.languages_with_data, reference.languages_with_data,
            "{label}"
        );
        assert!(built.union == reference.union, "{label}: union differs");
        assert!(
            built.per_language == reference.per_language,
            "{label}: per_language differs"
        );
        assert!(
            built.entries == reference.entries,
            "{label}: entries differ"
        );
        // One shared allocation per key, and no owner beyond the ones the reference has.
        for key in &built.union {
            let counterpart = reference.union.get(key).unwrap();
            assert_eq!(
                Arc::strong_count(key),
                Arc::strong_count(counterpart),
                "{label}: owners of {key:?}"
            );
        }
        for set in built.per_language.values() {
            for key in set {
                assert!(Arc::ptr_eq(key, built.union.get(key).unwrap()), "{label}");
            }
        }
        for key in built.entries.keys() {
            assert!(Arc::ptr_eq(key, built.union.get(key).unwrap()), "{label}");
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
            .entries
            .values()
            .filter(|entry| entry.position.stream_name.starts_with("english"))
            .count();
        assert!(english_winners > 0 && english_winners < sample.entries.len());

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
    fn a_language_with_only_a_header_still_gets_an_empty_set() {
        let svc = service_from(&[
            ("a_l_english.yml", "l_english:\n key: \"a\"\n"),
            ("b_l_german.yml", "l_german:\n"),
        ]);
        let idx = LocIndex::build(&svc);
        assert_eq!(idx.languages_with_data(), &[Lang::English, Lang::German]);
        assert!(idx.per_language[&Lang::German].is_empty());
        assert_eq!(idx.missing_synced_languages("key"), vec![Lang::German]);
    }
}
