// stripped to WHY-only — see git history for full docs (shard/cache-line notes kept in code structure)
use parking_lot::{RwLock, RwLockReadGuard};
use rustc_hash::FxHashMap;
use std::sync::{Arc, Weak};

const SHARD_BITS: u32 = 6;
const SHARD_COUNT: usize = 1 << SHARD_BITS;
const SLOT_BITS: u32 = u32::BITS - SHARD_BITS;
const SLOT_MASK: u32 = (1 << SLOT_BITS) - 1;
// `rustc-hash`'s odd multiplier, for the shard hash.
const HASH_MULTIPLIER: u64 = 0xf135_7aea_2e62_a9c5;

// Overlay ids are tagged with the top bit of the slot field. Base `push` keeps
// slots below it, so the tag is unambiguous whatever a base id's shard bits are.
const OVERLAY_BIT: u32 = 1 << (SLOT_BITS - 1);
// An overlay id carries no shard, so those 6 bits become the generation. The
// remaining 25 slot bits split into region index and entry index. 256 regions
// covers the LSP's 128 open documents plus its speculative-parse slot, and 128K
// entries is far above the few hundred strings a document has that the base
// table has never seen. Both limits fall back to base interning on overflow.
const OVERLAY_GEN_SHIFT: u32 = SLOT_BITS;
const OVERLAY_GEN_MASK: u32 = (1 << (u32::BITS - SLOT_BITS)) - 1;
const OVERLAY_REGION_BITS: u32 = 8;
const OVERLAY_INDEX_BITS: u32 = SLOT_BITS - 1 - OVERLAY_REGION_BITS;
const OVERLAY_INDEX_MASK: u32 = (1 << OVERLAY_INDEX_BITS) - 1;
const OVERLAY_REGION_MASK: u32 = (1 << OVERLAY_REGION_BITS) - 1;
const MAX_OVERLAY_REGIONS: usize = 1 << OVERLAY_REGION_BITS;
const MAX_OVERLAY_ENTRIES: usize = 1 << OVERLAY_INDEX_BITS;

#[inline]
fn is_overlay(id: StringId) -> bool {
    id.0 & OVERLAY_BIT != 0
}

#[inline]
fn split_overlay_id(id: StringId) -> (u32, u32, usize) {
    (
        (id.0 >> OVERLAY_GEN_SHIFT) & OVERLAY_GEN_MASK,
        (id.0 >> OVERLAY_INDEX_BITS) & OVERLAY_REGION_MASK,
        (id.0 & OVERLAY_INDEX_MASK) as usize,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct StringId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StringTokens {
    pub lower: StringId,
    pub normal: StringId,
}

const EMPTY_TOKENS: StringTokens = StringTokens {
    lower: StringId(0),
    normal: StringId(0),
};

#[inline]
fn split_id(id: StringId) -> (usize, usize) {
    ((id.0 >> SLOT_BITS) as usize, (id.0 & SLOT_MASK) as usize)
}

#[inline]
fn shard_of(s: &str) -> usize {
    // The top bits: a multiply only carries upwards, so they see every input bit.
    (shard_hash(s) >> (u64::BITS - SHARD_BITS)) as usize
}

/// Equal for strings with the same `str::to_lowercase`, so a word and its
/// lowercase share a shard.
#[inline]
fn shard_hash(s: &str) -> u64 {
    if s.is_ascii() {
        return shard_hash_ascii(s);
    }
    let lower = s.to_lowercase();
    if lower.is_ascii() {
        // The Kelvin sign gets here. It must hash as the `k` it lowercases to.
        shard_hash_ascii(&lower)
    } else {
        // Non-ASCII words are rare, so a byte at a time is enough.
        lower.bytes().fold(0, |hash, b| mix(hash, b.into()))
    }
}

/// Lowercases and hashes eight bytes at a time. The last word is zero-padded and
/// tagged with the length.
#[inline]
fn shard_hash_ascii(s: &str) -> u64 {
    let (words, tail) = s.as_bytes().as_chunks();
    let hash = words.iter().fold(0, |hash, &word| {
        mix(hash, lower_ascii_word(u64::from_le_bytes(word)))
    });
    mix(
        hash,
        lower_ascii_word(tail_word(tail)) | (s.len() as u64) << 56,
    )
}

#[inline]
fn mix(hash: u64, word: u64) -> u64 {
    (hash ^ word).wrapping_mul(HASH_MULTIPLIER)
}

/// `bytes`, fewer than eight of them, as a zero-padded little-endian word.
#[inline]
fn tail_word(bytes: &[u8]) -> u64 {
    let len = bytes.len();
    if let (Some(&first), Some(&last)) = (bytes.first_chunk(), bytes.last_chunk()) {
        // Two overlapping halves. The shared bytes are equal, so `|` keeps them.
        u64::from(u32::from_le_bytes(first))
            | u64::from(u32::from_le_bytes(last)) << (8 * (len - 4))
    } else if len > 0 {
        let at = |i: usize| u64::from(bytes[i]) << (8 * i);
        at(0) | at(len / 2) | at(len - 1)
    } else {
        0
    }
}

/// Lowercases eight ASCII bytes at once. Every byte must be below 0x80, which
/// keeps each addition from carrying into the next byte.
#[inline]
fn lower_ascii_word(word: u64) -> u64 {
    const EACH: u64 = 0x0101_0101_0101_0101;
    // A byte's top bit is set from `A` upwards, and from past `Z` upwards.
    let from_a = word + EACH * u64::from(0x80 - b'A');
    let past_z = word + EACH * u64::from(0x80 - b'Z' - 1);
    word | (from_a & !past_z & (EACH * 0x80)) >> 2
}

/// The lowercase spelling of `s`, or `None` when `s` is already lowercase.
/// Non-ASCII input always goes through `to_lowercase`: some characters fold
/// without being uppercase.
fn lowered(s: &str) -> Option<String> {
    if s.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
        return None;
    }
    let lower = s.to_lowercase();
    (lower != s).then_some(lower)
}

// `exact_map` also holds each word's lowercase form as `{id, id}`, so a
// lowercase word costs one slot and one entry.
#[repr(align(64))]
struct Shard {
    exact_map: FxHashMap<Arc<str>, StringTokens>,
    id_to_string: Vec<Arc<str>>,
}

impl Shard {
    fn new(empty: &Arc<str>) -> Self {
        Self {
            exact_map: FxHashMap::default(),
            id_to_string: vec![Arc::clone(empty)],
        }
    }

    fn push(&mut self, shard: usize, text: &Arc<str>) -> StringId {
        let slot = self.id_to_string.len() as u32;
        // Hard assert, not debug: overflowing now sets the overlay tag, so a
        // release build would alias a live region instead of merely corrupting
        // the shard bits. One compare on the cold intern path.
        assert!(
            slot < OVERLAY_BIT,
            "StringTable shard id space exhausted (the top slot bit tags overlay ids)"
        );
        self.id_to_string.push(Arc::clone(text));
        StringId(((shard as u32) << SLOT_BITS) | slot)
    }
}

/// A per-parse interner for strings the base table has never seen. Dropping the
/// last handle frees every entry, which is what keeps half-typed identifiers from
/// accumulating for the process lifetime (#475).
struct OverlayRegion {
    region: u32,
    generation: u32,
    inner: RwLock<OverlayInner>,
}

#[derive(Default)]
struct OverlayInner {
    exact_map: FxHashMap<Arc<str>, StringTokens>,
    id_to_string: Vec<Arc<str>>,
}

impl OverlayRegion {
    fn push(&self, inner: &mut OverlayInner, text: &Arc<str>) -> StringId {
        let index = inner.id_to_string.len() as u32;
        inner.id_to_string.push(Arc::clone(text));
        StringId(
            OVERLAY_BIT
                | (self.generation << OVERLAY_GEN_SHIFT)
                | (self.region << OVERLAY_INDEX_BITS)
                | index,
        )
    }

    /// Mirrors `intern_locked`, except the canonical lower id comes from the base
    /// table when it already knows this spelling case-folded — otherwise every
    /// casing of a word would stop sharing one `lower` id. `lower_key` is `None`
    /// for a lowercase `s`. `None` back means the region is full and the caller
    /// should fall back to the base table.
    fn intern(
        &self,
        s: &str,
        lower_key: Option<&str>,
        base_lower: Option<StringId>,
    ) -> Option<StringTokens> {
        let mut inner = self.inner.write();
        if let Some(&existing) = inner.exact_map.get(s) {
            return Some(existing);
        }

        let known_lower = base_lower.or_else(|| {
            lower_key
                .and_then(|key| inner.exact_map.get(key))
                .map(|t| t.lower)
        });
        let needs_lower = lower_key.is_some() && known_lower.is_none();
        let needed = if needs_lower { 2 } else { 1 };
        if inner.id_to_string.len() + needed > MAX_OVERLAY_ENTRIES {
            return None;
        }

        let normal_arc: Arc<str> = Arc::from(s);
        let normal_id = self.push(&mut inner, &normal_arc);

        let lower_id = match (lower_key, known_lower) {
            (None, _) => normal_id,
            (Some(_), Some(id)) => id,
            (Some(lower_key), None) => {
                let lower_arc: Arc<str> = Arc::from(lower_key);
                let id = self.push(&mut inner, &lower_arc);
                inner.exact_map.insert(
                    lower_arc,
                    StringTokens {
                        lower: id,
                        normal: id,
                    },
                );
                id
            }
        };

        let token = StringTokens {
            lower: lower_id,
            normal: normal_id,
        };
        inner.exact_map.insert(normal_arc, token);
        Some(token)
    }
}

struct OverlaySlot {
    generation: u32,
    region: Weak<OverlayRegion>,
}

/// Keeps an overlay region alive. A parsed AST holds one so its ids stay
/// resolvable for exactly as long as the AST itself.
#[derive(Clone)]
pub struct OverlayGuard(Arc<OverlayRegion>);

impl OverlayGuard {
    /// How many strings this region holds that the base table did not already have.
    pub fn entries(&self) -> usize {
        self.0.inner.read().id_to_string.len()
    }
}

/// LOCK ORDER: shard, then the overlay slab, then a region. `with_overlay` takes
/// only the slab, so it cannot invert. Interning inside a `with_read` closure
/// still self-deadlocks on the shard guards.
pub struct StringTable {
    shards: Arc<[RwLock<Shard>; SHARD_COUNT]>,
    overlays: Arc<RwLock<Vec<OverlaySlot>>>,
    overlay: Option<Arc<OverlayRegion>>,
}

impl Clone for StringTable {
    fn clone(&self) -> Self {
        Self {
            shards: Arc::clone(&self.shards),
            overlays: Arc::clone(&self.overlays),
            overlay: self.overlay.clone(),
        }
    }
}

impl Default for StringTable {
    fn default() -> Self {
        Self::new()
    }
}

impl StringTable {
    pub fn new() -> Self {
        let empty: Arc<str> = Arc::from("");
        Self {
            shards: Arc::new(std::array::from_fn(|_| RwLock::new(Shard::new(&empty)))),
            overlays: Arc::new(RwLock::new(Vec::new())),
            overlay: None,
        }
    }

    /// A handle over the same base table whose *new* strings land in a private
    /// region instead of growing the base table. Ids from either side resolve
    /// through any handle, so only the parse site needs this one; hold the
    /// [`OverlayGuard`] for as long as the ids are in use. Falls back to a plain
    /// handle when every region slot is taken.
    pub fn with_overlay(&self) -> Self {
        let mut slab = self.overlays.write();
        let free = slab.iter().position(|s| s.region.strong_count() == 0);
        let index = match free {
            Some(i) => {
                slab[i].generation = (slab[i].generation + 1) & OVERLAY_GEN_MASK;
                i
            }
            None => {
                if slab.len() >= MAX_OVERLAY_REGIONS {
                    drop(slab);
                    return Self {
                        shards: Arc::clone(&self.shards),
                        overlays: Arc::clone(&self.overlays),
                        overlay: None,
                    };
                }
                slab.push(OverlaySlot {
                    generation: 0,
                    region: Weak::new(),
                });
                slab.len() - 1
            }
        };
        let region = Arc::new(OverlayRegion {
            region: index as u32,
            generation: slab[index].generation,
            inner: RwLock::new(OverlayInner::default()),
        });
        slab[index].region = Arc::downgrade(&region);
        drop(slab);
        Self {
            shards: Arc::clone(&self.shards),
            overlays: Arc::clone(&self.overlays),
            overlay: Some(region),
        }
    }

    /// The guard for this handle's region, to be stored alongside anything holding
    /// ids it interned. `None` for a plain handle.
    pub fn overlay_guard(&self) -> Option<OverlayGuard> {
        self.overlay.as_ref().map(|r| OverlayGuard(Arc::clone(r)))
    }

    /// This table's base storage bound to `guard`'s region, so strings interned
    /// while working on an AST land in the same space as that AST's own ids
    /// instead of growing the base table.
    pub fn rebound(&self, guard: Option<&OverlayGuard>) -> Self {
        Self {
            shards: Arc::clone(&self.shards),
            overlays: Arc::clone(&self.overlays),
            overlay: guard.map(|g| Arc::clone(&g.0)),
        }
    }

    pub fn intern(&self, s: &str) -> StringTokens {
        if s.is_empty() {
            return EMPTY_TOKENS;
        }

        let idx = shard_of(s);
        let shard = &self.shards[idx];

        {
            let guard = shard.read();
            if let Some(&existing) = guard.exact_map.get(s) {
                return existing;
            }
        }

        let lower_key = lowered(s);
        if let Some(region) = &self.overlay {
            let base_lower = lower_key.as_deref().and_then(|key| {
                let guard = shard.read();
                guard.exact_map.get(key).map(|t| t.lower)
            });
            if let Some(tokens) = region.intern(s, lower_key.as_deref(), base_lower) {
                return tokens;
            }
        }

        let normal_arc = Arc::from(s);
        let lower_arc = lower_key.map(Arc::from);
        let mut guard = shard.write();
        intern_locked(&mut guard, idx, normal_arc, lower_arc)
    }

    fn overlay_region(&self, id: StringId) -> Option<Arc<OverlayRegion>> {
        let (generation, region, _) = split_overlay_id(id);
        if let Some(own) = &self.overlay
            && own.region == region
            && own.generation == generation
        {
            return Some(Arc::clone(own));
        }
        let slab = self.overlays.read();
        let slot = slab.get(region as usize)?;
        if slot.generation != generation {
            return None;
        }
        slot.region.upgrade()
    }

    pub fn intern_batch<'a, I>(&self, it: I) -> Vec<StringTokens>
    where
        I: IntoIterator<Item = &'a str>,
    {
        it.into_iter().map(|s| self.intern(s)).collect()
    }

    pub fn with_read<R>(&self, f: impl FnOnce(StringResolver<'_>) -> R) -> R {
        // Snapshotting the live regions' `Arc<str>` handles keeps the resolver's
        // borrows tied to itself rather than to a region lock. It costs nothing
        // when no overlay exists, which is every batch (CLI/scan) caller.
        let overlays = {
            let slab = self.overlays.read();
            slab.iter()
                .map(|slot| {
                    slot.region
                        .upgrade()
                        .map(|r| (slot.generation, r.inner.read().id_to_string.clone()))
                })
                .collect()
        };
        f(StringResolver {
            guards: std::array::from_fn(|i| self.shards[i].read()),
            overlays,
        })
    }

    pub fn get_string(&self, id: StringId) -> Option<String> {
        self.with_string(id, str::to_string)
    }

    pub fn with_string<R>(&self, id: StringId, f: impl FnOnce(&str) -> R) -> Option<R> {
        if is_overlay(id) {
            let region = self.overlay_region(id)?;
            let (_, _, index) = split_overlay_id(id);
            let inner = region.inner.read();
            return inner.id_to_string.get(index).map(|s| f(s.as_ref()));
        }
        let (idx, slot) = split_id(id);
        let shard = self.shards[idx].read();
        shard.id_to_string.get(slot).map(|s| f(s.as_ref()))
    }

    pub fn len(&self) -> usize {
        self.shards
            .iter()
            .map(|s| {
                let shard = s.read();
                shard
                    .exact_map
                    .values()
                    .filter(|t| t.lower == t.normal)
                    .count()
            })
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Base-table figures only; `overlay_*` covers the live regions separately so
    /// a growing entry count still means the permanent table is growing.
    pub fn stats(&self) -> StringTableStats {
        let mut out = StringTableStats::default();
        for shard in self.shards.iter() {
            let shard = shard.read();
            out.entries += shard.id_to_string.len();
            out.id_to_string_bytes += shard.id_to_string.iter().map(|s| s.len()).sum::<usize>();
            out.map_key_bytes += shard.exact_map.keys().map(|s| s.len()).sum::<usize>();
        }
        for slot in self.overlays.read().iter() {
            if let Some(region) = slot.region.upgrade() {
                out.overlay_regions += 1;
                out.overlay_entries += region.inner.read().id_to_string.len();
            }
        }
        out
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct StringTableStats {
    pub entries: usize,
    pub id_to_string_bytes: usize,
    pub map_key_bytes: usize,
    pub overlay_regions: usize,
    pub overlay_entries: usize,
}

impl StringTableStats {
    pub fn total_bytes(&self) -> usize {
        self.id_to_string_bytes + self.map_key_bytes
    }
}

pub struct StringResolver<'a> {
    guards: [RwLockReadGuard<'a, Shard>; SHARD_COUNT],
    overlays: Vec<Option<(u32, Vec<Arc<str>>)>>,
}

impl StringResolver<'_> {
    pub fn get(&self, id: StringId) -> Option<&str> {
        if is_overlay(id) {
            let (generation, region, index) = split_overlay_id(id);
            let (live_generation, entries) = self.overlays.get(region as usize)?.as_ref()?;
            if *live_generation != generation {
                return None;
            }
            return entries.get(index).map(|s| s.as_ref());
        }
        let (idx, slot) = split_id(id);
        self.guards[idx].id_to_string.get(slot).map(|s| s.as_ref())
    }
}

fn intern_locked(
    shard: &mut Shard,
    idx: usize,
    normal_arc: Arc<str>,
    lower_arc: Option<Arc<str>>,
) -> StringTokens {
    // Another writer may have interned either spelling since the read miss.
    if let Some(&existing) = shard.exact_map.get(normal_arc.as_ref()) {
        return existing;
    }

    let normal_id = shard.push(idx, &normal_arc);
    let lower_id = match lower_arc {
        None => normal_id,
        Some(lower_arc) => match shard.exact_map.get(lower_arc.as_ref()) {
            Some(known) => known.lower,
            None => {
                let id = shard.push(idx, &lower_arc);
                shard.exact_map.insert(
                    lower_arc,
                    StringTokens {
                        lower: id,
                        normal: id,
                    },
                );
                id
            }
        },
    };
    let token = StringTokens {
        lower: lower_id,
        normal: normal_id,
    };
    shard.exact_map.insert(normal_arc, token);
    token
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    #[test]
    fn basic_interning() {
        let table = StringTable::new();
        let a = table.intern("hello");
        let b = table.intern("HELLO");
        let c = table.intern("hello");

        assert_eq!(a, c);
        assert_eq!(a.lower, b.lower);
        assert_ne!(a.normal, b.normal);

        assert_eq!(table.get_string(a.normal), Some("hello".to_string()));
        assert_eq!(table.get_string(b.normal), Some("HELLO".to_string()));
        assert_eq!(table.get_string(a.lower), Some("hello".to_string()));
    }

    #[test]
    fn lower_id_is_canonical_for_every_casing() {
        let table = StringTable::new();
        let a = table.intern("NOT");
        let b = table.intern("not");
        let c = table.intern("Not");
        let d = table.intern("nOt");

        assert_eq!(a.lower, b.lower);
        assert_eq!(a.lower, c.lower);
        assert_eq!(a.lower, d.lower);
        assert_eq!(table.get_string(a.lower).as_deref(), Some("not"));

        let normals: HashSet<_> = [a.normal, b.normal, c.normal, d.normal].into();
        assert_eq!(normals.len(), 4);

        let t2 = StringTable::new();
        let e = t2.intern("else_if");
        let f = t2.intern("ELSE_IF");
        let g = t2.intern("Else_If");
        assert_eq!(e.lower, f.lower);
        assert_eq!(e.lower, g.lower);
        assert_eq!(t2.get_string(e.lower).as_deref(), Some("else_if"));
    }

    #[test]
    fn lower_id_is_canonical_across_shards() {
        let table = StringTable::new();
        let mut shards = HashSet::new();
        for i in 0..2000 {
            let lower = format!("some_key_{i}_suffix");
            let upper = lower.to_uppercase();
            let mixed = format!("Some_Key_{i}_Suffix");

            let a = table.intern(&lower);
            let b = table.intern(&upper);
            let c = table.intern(&mixed);
            assert_eq!(a.lower, b.lower, "{lower}");
            assert_eq!(a.lower, c.lower, "{lower}");
            assert_eq!(table.get_string(a.lower).as_deref(), Some(lower.as_str()));

            shards.insert(split_id(a.lower).0);
            assert_eq!(split_id(b.normal).0, split_id(a.lower).0);
            assert_eq!(split_id(c.normal).0, split_id(a.lower).0);
        }
        assert_eq!(shards.len(), SHARD_COUNT, "ids clustered into few shards");
    }

    #[test]
    fn non_ascii_case_folding_shares_one_lower_id() {
        let table = StringTable::new();

        assert_eq!(table.intern("\u{212A}").lower, table.intern("k").lower);
        assert_eq!(
            table.get_string(table.intern("\u{212A}").lower).as_deref(),
            Some("k")
        );

        assert_eq!(table.intern("ΑΣ").lower, table.intern("ας").lower);

        assert_eq!(table.intern("ÉCOLE").lower, table.intern("école").lower);
        assert_eq!(table.intern("Straße").lower, table.intern("STRAßE").lower);
    }

    #[test]
    fn every_ascii_slice_hashes_like_its_lowercase() {
        // Every ASCII byte, at every place in a word and every tail length.
        let ascii: String = (0..0x80_u8).map(char::from).collect();
        for start in 0..ascii.len() {
            for end in start + 1..=ascii.len().min(start + 24) {
                let s = &ascii[start..end];
                let lower = s.to_ascii_lowercase();
                assert_eq!(shard_hash(s), shard_hash(&lower), "{s:?}");
            }
        }
    }

    #[test]
    fn case_variants_hash_alike_at_every_tail_length() {
        for len in 1..=33 {
            let mixed: String = "Key_".chars().cycle().take(len).collect();
            let lower = mixed.to_ascii_lowercase();
            // Not ASCII, yet it lowercases to the ASCII `lower`.
            let kelvin = mixed.replace('K', "\u{212A}");
            let want = shard_hash(&lower);
            for s in [&mixed, &lower.to_uppercase(), &kelvin] {
                assert_eq!(s.to_lowercase(), lower);
                assert_eq!(shard_hash(s), want, "{s}");
            }

            // A two-byte char that straddles two words at some lengths.
            let accented = format!("{}É", &mixed[1..]);
            assert_eq!(
                shard_hash(&accented),
                shard_hash(&accented.to_lowercase()),
                "{accented}"
            );
        }
    }

    #[test]
    fn every_char_hashes_like_its_lowercase() {
        for c in '\0'..=char::MAX {
            // Whether this Σ lowercases to σ or ς depends on `c`.
            let s = format!("AΣ{c}");
            assert_eq!(shard_hash(&s), shard_hash(&s.to_lowercase()), "{c:?}");
        }
    }

    #[test]
    fn numbered_keys_spread_over_the_shards() {
        // The affixes move the digits to different places in a hashed word.
        let affixes = [
            ("", ""),
            ("id_", ""),
            ("GER_", ""),
            ("idea_", ""),
            ("focus_", ""),
            ("event.", ""),
            ("news_event_", ""),
            ("generic_focus_", ""),
            ("", "_desc"),
            ("GER_", "_tt"),
        ];
        let even = 10_000 / SHARD_COUNT;
        for (prefix, suffix) in affixes {
            let mut counts = [0; SHARD_COUNT];
            for i in 0..10_000 {
                counts[shard_of(&format!("{prefix}{i:04}{suffix}"))] += 1;
            }
            assert!(
                counts.iter().all(|n| (even / 2..even * 2).contains(n)),
                "{prefix}NNNN{suffix}: {counts:?}"
            );
        }
    }

    #[test]
    fn concurrent_intern_is_idempotent() {
        const THREADS: usize = 16;
        const WORDS: usize = 400;

        let words: Vec<String> = (0..WORDS).map(|i| format!("shared_key_{i}")).collect();
        let inputs: Vec<String> = words
            .iter()
            .flat_map(|w| {
                [
                    w.clone(),
                    w.to_uppercase(),
                    format!("{}{}", w[..1].to_uppercase(), &w[1..]),
                ]
            })
            .collect();
        let n = inputs.len();

        let table = StringTable::new();
        let stride = 37;
        let results: Vec<Vec<StringTokens>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|t| {
                    let table = table.clone();
                    let inputs = &inputs;
                    scope.spawn(move || {
                        (0..n)
                            .map(|i| table.intern(&inputs[(i + t * stride) % n]))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });

        let mut normal_of: HashMap<&str, StringId> = HashMap::new();
        let mut lower_of: HashMap<String, StringId> = HashMap::new();
        for (t, tokens) in results.iter().enumerate() {
            for (i, tok) in tokens.iter().enumerate() {
                let s = &inputs[(i + t * stride) % n];
                assert_eq!(
                    *normal_of.entry(s.as_str()).or_insert(tok.normal),
                    tok.normal,
                    "two normal ids for {s}"
                );
                assert_eq!(
                    *lower_of.entry(s.to_lowercase()).or_insert(tok.lower),
                    tok.lower,
                    "two lower ids for {s}"
                );
                assert_eq!(table.get_string(tok.normal).as_deref(), Some(s.as_str()));
                assert_eq!(
                    table.get_string(tok.lower),
                    Some(s.to_lowercase()),
                    "lower text for {s}"
                );
            }
        }
        assert_eq!(normal_of.len(), n);
        assert_eq!(lower_of.len(), WORDS);
        assert_eq!(table.len(), WORDS);
    }

    #[test]
    fn empty_string_owns_id_zero() {
        let table = StringTable::new();
        assert_eq!(table.intern(""), EMPTY_TOKENS);
        assert_eq!(table.get_string(StringId(0)).as_deref(), Some(""));
        for i in 0..500 {
            let t = table.intern(&format!("key_{i}"));
            assert_ne!(t.normal, StringId(0));
            assert_ne!(t.lower, StringId(0));
        }
    }

    #[test]
    fn out_of_range_ids_resolve_to_none() {
        let table = StringTable::new();
        for i in 0..500 {
            table.intern(&format!("key_{i}"));
        }
        for id in [
            StringId(9_999),
            StringId(SLOT_MASK),
            StringId(u32::MAX),
            StringId(u32::MAX - 1),
        ] {
            assert_eq!(table.with_string(id, |_| true), None, "{id:?}");
            assert_eq!(table.get_string(id), None, "{id:?}");
            table.with_read(|r| assert_eq!(r.get(id), None, "{id:?}"));
        }
    }

    #[test]
    fn with_string_borrows_without_clone() {
        let table = StringTable::new();
        let a = table.intern("NOT");
        assert_eq!(table.with_string(a.normal, |s| s == "NOT"), Some(true));
        assert_eq!(
            table.with_string(a.lower, |s| s.eq_ignore_ascii_case("not")),
            Some(true)
        );
        assert_eq!(table.with_string(StringId(9_999), |_| true), None);
        assert_eq!(
            table.with_string(a.normal, |s| s.to_string()),
            table.get_string(a.normal)
        );
    }

    #[test]
    fn intern_batch_matches_per_string() {
        let inputs = [
            "foo", "FOO", "foo", "bar", "Bar", "", "\"q\"", "baz", "FOO", "bar",
        ];

        let single = StringTable::new();
        let want: Vec<_> = inputs.iter().map(|s| single.intern(s)).collect();

        let batch = StringTable::new();
        let got = batch.intern_batch(inputs.iter().copied());

        assert_eq!(want, got);
        for (a, b) in want.iter().zip(got.iter()) {
            assert_eq!(single.get_string(a.normal), batch.get_string(b.normal));
            assert_eq!(single.get_string(a.lower), batch.get_string(b.lower));
        }
    }

    #[test]
    fn intern_batch_concurrent_hits_and_misses_are_canonical() {
        const THREADS: usize = 8;
        let table = StringTable::new();
        let warm = table.intern("Mixed");
        let inputs = ["Mixed", "FRESH", "fresh", "", "İ", "i\u{307}"];
        let start = std::sync::Barrier::new(THREADS);
        std::thread::scope(|scope| {
            for _ in 0..THREADS {
                scope.spawn(|| {
                    start.wait();
                    let batch = table.intern_batch(inputs);
                    assert_eq!(batch[0], warm);
                    assert_eq!(batch[1].lower, batch[2].lower);
                    assert_eq!(batch[3], EMPTY_TOKENS);
                    assert_eq!(batch[4].lower, batch[5].normal);
                    for (tokens, s) in batch.into_iter().zip(inputs) {
                        assert_eq!(tokens, table.intern(s));
                        assert_eq!(table.get_string(tokens.normal).as_deref(), Some(s));
                    }
                });
            }
        });
        assert_eq!(table.stats().entries, SHARD_COUNT + 6, "three casing pairs");
    }

    #[test]
    fn id_assignment_is_reproducible_across_tables() {
        let inputs: Vec<String> = (0..1000)
            .flat_map(|i| [format!("word_{i}"), format!("WORD_{i}")])
            .collect();

        let a = StringTable::new();
        let b = StringTable::new();
        let want: Vec<_> = inputs.iter().map(|s| a.intern(s)).collect();
        let got: Vec<_> = inputs.iter().map(|s| b.intern(s)).collect();
        assert_eq!(want, got);
    }

    #[test]
    fn with_read_resolves_without_per_call_lock() {
        let table = StringTable::new();
        let a = table.intern("hello");
        let b = table.intern("WORLD");
        table.with_read(|r| {
            assert_eq!(r.get(a.normal), Some("hello"));
            assert_eq!(r.get(b.normal), Some("WORLD"));
            assert_eq!(r.get(StringId(9_999)), None);
        });
    }

    #[test]
    fn shared_table() {
        let table = StringTable::new();
        let a = table.intern("hello");

        let table2 = table.clone();
        let b = table2.intern("hello");

        assert_eq!(a, b);
    }

    #[test]
    fn independent_tables_do_not_share_entries() {
        let a = StringTable::new();
        let token = a.intern("only_in_a");
        assert_eq!(a.len(), 1);

        let b = StringTable::new();
        assert!(b.is_empty());
        assert_eq!(b.get_string(token.normal), None);

        b.intern("only_in_b");
        assert_eq!(a.len(), 1);
        assert_eq!(b.len(), 1);
        assert_eq!(a.get_string(token.normal).as_deref(), Some("only_in_a"));
    }

    #[test]
    fn cloned_handle_does_not_leak_into_a_fresh_table() {
        let a = StringTable::new();
        let shared = a.clone();
        shared.intern("via_clone");
        assert_eq!(a.len(), 1);

        let fresh = StringTable::new();
        assert!(fresh.is_empty());
    }

    #[test]
    fn overlay_reuses_base_ids_and_keeps_new_strings_out_of_base() {
        let table = StringTable::new();
        let known = table.intern("known_key");
        let base_entries = table.stats().entries;

        let scratch = table.with_overlay();
        assert_eq!(scratch.intern("known_key"), known, "base hit must win");

        let novel = scratch.intern("half_typed_ident");
        assert!(
            is_overlay(novel.normal),
            "novel string must land in the overlay"
        );
        assert_eq!(
            table.stats().entries,
            base_entries,
            "the overlay must not grow the base table"
        );
        assert_eq!(table.stats().overlay_regions, 1);

        // Resolvable through the plain handle, not just the overlay handle.
        assert_eq!(
            table.get_string(novel.normal).as_deref(),
            Some("half_typed_ident")
        );
        table.with_read(|r| assert_eq!(r.get(novel.normal), Some("half_typed_ident")));
    }

    #[test]
    fn overlay_shares_one_lower_id_with_the_base_table() {
        let table = StringTable::new();
        let base = table.intern("SomeKey");
        let scratch = table.with_overlay();

        // A casing the base table has never seen still has to fold to the base
        // lower id, or `.lower` stops being canonical identity.
        let other = scratch.intern("SOMEKEY");
        assert_eq!(other.lower, base.lower);
        assert_ne!(other.normal, base.normal);
        assert!(is_overlay(other.normal));
        assert!(!is_overlay(other.lower));

        // Two casings that are both novel share one overlay lower id.
        let a = scratch.intern("BrandNew");
        let b = scratch.intern("brandnew");
        assert_eq!(a.lower, b.lower);
        assert_eq!(scratch.get_string(a.lower).as_deref(), Some("brandnew"));
    }

    #[test]
    fn dropping_the_last_handle_reclaims_the_region() {
        let table = StringTable::new();
        let base_entries = table.stats().entries;

        let novel = {
            let scratch = table.with_overlay();
            let novel = scratch.intern("only_while_open");
            let guard = scratch.overlay_guard().expect("overlay handle has a guard");
            assert_eq!(guard.entries(), 1, "a lowercase word shares one id");
            assert_eq!(
                table.get_string(novel.normal).as_deref(),
                Some("only_while_open")
            );
            novel
        };

        assert_eq!(
            table.stats().overlay_regions,
            0,
            "region freed with its handle"
        );
        assert_eq!(
            table.stats().entries,
            base_entries,
            "and nothing leaked to base"
        );
        assert_eq!(table.get_string(novel.normal), None);
        table.with_read(|r| assert_eq!(r.get(novel.normal), None));
    }

    #[test]
    fn a_guard_keeps_the_region_alive_after_its_handle_drops() {
        let table = StringTable::new();
        let (novel, guard) = {
            let scratch = table.with_overlay();
            (
                scratch.intern("held_by_guard"),
                scratch.overlay_guard().unwrap(),
            )
        };
        assert_eq!(
            table.get_string(novel.normal).as_deref(),
            Some("held_by_guard")
        );
        drop(guard);
        assert_eq!(table.get_string(novel.normal), None);
    }

    #[test]
    fn a_recycled_region_slot_does_not_alias_stale_ids() {
        let table = StringTable::new();
        let stale = {
            let scratch = table.with_overlay();
            scratch.intern("first_tenant")
        };
        assert_eq!(table.get_string(stale.normal), None);

        let scratch = table.with_overlay();
        let fresh = scratch.intern("second_tenant");
        assert_eq!(
            split_overlay_id(stale.normal).1,
            split_overlay_id(fresh.normal).1,
            "the slot should have been recycled"
        );
        assert_ne!(stale.normal, fresh.normal, "but the generation must differ");
        assert_eq!(table.get_string(stale.normal), None);
        assert_eq!(
            table.get_string(fresh.normal).as_deref(),
            Some("second_tenant")
        );
    }

    #[test]
    fn overlays_are_isolated_from_each_other() {
        let table = StringTable::new();
        let a = table.with_overlay();
        let b = table.with_overlay();

        let in_a = a.intern("only_in_a");
        let in_b = b.intern("only_in_b");
        assert_ne!(in_a.normal, in_b.normal);

        // Each handle resolves the other's ids through the shared slab.
        assert_eq!(a.get_string(in_b.normal).as_deref(), Some("only_in_b"));
        assert_eq!(b.get_string(in_a.normal).as_deref(), Some("only_in_a"));
        assert_eq!(table.stats().overlay_regions, 2);
    }

    #[test]
    fn slab_exhaustion_falls_back_to_the_base_table() {
        let table = StringTable::new();
        let held: Vec<StringTable> = (0..MAX_OVERLAY_REGIONS)
            .map(|_| table.with_overlay())
            .collect();
        assert!(held.iter().all(|t| t.overlay_guard().is_some()));

        let spilled = table.with_overlay();
        assert!(spilled.overlay_guard().is_none(), "no region left to claim");
        let tokens = spilled.intern("spills_into_base");
        assert!(!is_overlay(tokens.normal));
        assert_eq!(
            table.get_string(tokens.normal).as_deref(),
            Some("spills_into_base")
        );
    }

    #[test]
    fn a_full_region_falls_back_to_the_base_table() {
        let table = StringTable::new();
        let scratch = table.with_overlay();
        let region = scratch.overlay.as_ref().unwrap();

        // Fill the region to its last slot rather than interning 128K strings.
        {
            let mut inner = region.inner.write();
            let filler: Arc<str> = Arc::from("filler");
            inner
                .id_to_string
                .resize(MAX_OVERLAY_ENTRIES - 1, Arc::clone(&filler));
        }

        let batch = scratch.intern_batch(["Does_Not_Fit", "does_not_fit", "fits_in_the_last_slot"]);
        let tokens = batch[0];
        assert_eq!(tokens.lower, batch[1].normal);
        assert_eq!(tokens, table.intern("Does_Not_Fit"));
        assert!(
            !is_overlay(tokens.normal),
            "a novel string needing two slots must fall back to base"
        );
        assert_eq!(
            table.get_string(tokens.normal).as_deref(),
            Some("Does_Not_Fit")
        );

        let last = batch[2];
        assert!(is_overlay(last.normal), "a lowercase word needs one slot");
    }

    #[test]
    fn overlay_interning_is_idempotent() {
        let table = StringTable::new();
        let scratch = table.with_overlay();
        let a = scratch.intern("repeated");
        let b = scratch.intern("repeated");
        assert_eq!(a, b);
        assert_eq!(scratch.overlay_guard().unwrap().entries(), 1);
        assert_eq!(scratch.intern_batch(["repeated"]), vec![a]);
        assert_eq!(scratch.overlay_guard().unwrap().entries(), 1);
    }

    #[test]
    fn stats_cover_every_shard() {
        let table = StringTable::new();
        for i in 0..2000 {
            table.intern(&format!("stats_key_{i}"));
        }
        let stats = table.stats();
        assert_eq!(table.len(), 2000);
        assert_eq!(stats.entries, 2000 + SHARD_COUNT);
        assert!(stats.total_bytes() > 0);
    }

    #[test]
    fn lowercase_words_take_one_slot_and_one_entry() {
        let table = StringTable::new();
        let entries = || table.stats().entries;
        assert_eq!(entries(), SHARD_COUNT, "only the empty slot per shard");

        for i in 0..500 {
            let token = table.intern(&format!("plain_key_{i}"));
            assert_eq!(token.lower, token.normal);
        }
        assert_eq!(entries(), SHARD_COUNT + 500);
        let key_bytes = table.stats().map_key_bytes;
        assert_eq!(key_bytes, table.stats().id_to_string_bytes);

        let accented = table.intern("école");
        assert_eq!(accented.lower, accented.normal);
        assert_eq!(entries(), SHARD_COUNT + 501);

        let known = table.intern("plain_key_0");
        let cased = table.intern("Plain_Key_0");
        assert_eq!(cased.lower, known.normal);
        assert_ne!(cased.normal, known.normal);
        assert_eq!(entries(), SHARD_COUNT + 502, "a casing adds only its slot");

        let mixed = table.intern("Fresh_Word");
        assert_ne!(mixed.normal, mixed.lower);
        assert_eq!(entries(), SHARD_COUNT + 504, "its slot plus its lowercase");

        let lower = table.intern("fresh_word");
        assert_eq!(lower.normal, mixed.lower);
        assert_eq!(lower.lower, mixed.lower);
        assert_eq!(entries(), SHARD_COUNT + 504, "the lowercase already exists");

        assert_eq!(table.len(), 502);
    }

    #[test]
    fn overlay_lowercase_words_take_one_slot() {
        let table = StringTable::new();
        let base = table.intern("known_word");
        let scratch = table.with_overlay();
        let guard = scratch.overlay_guard().unwrap();

        let plain = scratch.intern("novel_word");
        assert!(is_overlay(plain.normal));
        assert_eq!(plain.lower, plain.normal);
        assert_eq!(guard.entries(), 1);

        let mixed = scratch.intern("Other_Word");
        assert_ne!(mixed.normal, mixed.lower);
        assert_eq!(guard.entries(), 3, "its slot plus its lowercase");

        let lower = scratch.intern("other_word");
        assert_eq!(lower.normal, mixed.lower);
        assert_eq!(lower.lower, mixed.lower);
        assert_eq!(guard.entries(), 3, "the lowercase already exists");

        let cased = scratch.intern("Known_Word");
        assert_eq!(cased.lower, base.lower);
        assert!(is_overlay(cased.normal));
        assert_eq!(guard.entries(), 4, "the base table supplies the lowercase");
    }
}
