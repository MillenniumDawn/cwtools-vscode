//! Names a game creates from other definitions instead of declaring them.

use rustc_hash::FxHashMap;
use std::sync::Arc;

use crate::{
    SourceLocation, TypeInstance, base_type_name, is_subtype_key, strip_prefix_ignore_case,
};

/// `name` is a member of `subtype` (`type.subtype`) when `via_name` is an
/// instance of `via_type`. HOI4 equipment is `naval_equip` through
/// `archetype = <equipment.naval_equip>`, which collection cannot check before
/// the index exists.
#[derive(Debug, Clone)]
pub struct InheritedSubtype {
    pub subtype: String,
    pub name: String,
    pub location: SourceLocation,
    pub via_type: String,
    pub via_name: String,
}

/// An entry of HOI4's `duplicate_archetypes` block: `name` copies the archetype
/// `source`, and the game renames every variant of `source` to match, so
/// `medium_tank_chassis_1` also exists as `medium_tank_artillery_chassis_1`.
#[derive(Debug, Clone)]
pub struct DuplicateArchetype {
    pub type_name: String,
    pub name: String,
    pub source: String,
    pub location: SourceLocation,
}

/// What one file contributes to derived names.
#[derive(Debug, Clone, Default)]
pub struct DerivedNames {
    pub inherited: Vec<InheritedSubtype>,
    pub duplicates: Vec<DuplicateArchetype>,
}

impl DerivedNames {
    pub fn is_empty(&self) -> bool {
        self.inherited.is_empty() && self.duplicates.is_empty()
    }
}

#[derive(Debug, Clone)]
struct Inherited {
    uri: Arc<str>,
    name: String,
    location: SourceLocation,
    via_type: String,
    via_lower: String,
}

#[derive(Debug, Clone)]
struct Duplicate {
    uri: Arc<str>,
    name: String,
    source_lower: String,
    location: SourceLocation,
}

/// A name the game derives, or one it derives a name from, and where it is defined.
#[derive(Debug, Clone)]
pub struct NameOrigin {
    pub name: String,
    pub uri: Arc<str>,
    pub location: SourceLocation,
}

/// Every file's [`DerivedNames`], keyed for lookup on a [`crate::TypeIndex`]
/// miss. Resolving at lookup keeps a derived name in step with the definitions
/// it comes from, whichever file changes.
#[derive(Debug, Clone, Default)]
pub(crate) struct DerivedIndex {
    /// Subtype key, then lowercased member name.
    inherited: FxHashMap<String, FxHashMap<String, Vec<Inherited>>>,
    /// Base type name.
    duplicates: FxHashMap<String, Vec<Duplicate>>,
}

impl DerivedIndex {
    pub(crate) fn is_empty(&self) -> bool {
        self.inherited.is_empty() && self.duplicates.is_empty()
    }

    pub(crate) fn merge(&mut self, uri: &str, names: DerivedNames) {
        if names.is_empty() {
            return;
        }
        let uri: Arc<str> = Arc::from(uri);
        for record in names.inherited {
            self.inherited
                .entry(record.subtype)
                .or_default()
                .entry(record.name.to_ascii_lowercase())
                .or_default()
                .push(Inherited {
                    uri: Arc::clone(&uri),
                    name: record.name,
                    location: record.location,
                    via_type: record.via_type,
                    via_lower: record.via_name.to_ascii_lowercase(),
                });
        }
        for record in names.duplicates {
            self.duplicates
                .entry(record.type_name)
                .or_default()
                .push(Duplicate {
                    uri: Arc::clone(&uri),
                    name: record.name,
                    source_lower: record.source.to_ascii_lowercase(),
                    location: record.location,
                });
        }
    }

    pub(crate) fn remove_files(&mut self, removed: impl Fn(&str) -> bool) {
        if self.is_empty() {
            return;
        }
        for by_name in self.inherited.values_mut() {
            for records in by_name.values_mut() {
                records.retain(|r| !removed(&r.uri));
            }
            by_name.retain(|_, records| !records.is_empty());
        }
        self.inherited.retain(|_, by_name| !by_name.is_empty());
        for records in self.duplicates.values_mut() {
            records.retain(|r| !removed(&r.uri));
        }
        self.duplicates.retain(|_, records| !records.is_empty());
    }

    /// Whether lowercased `name` belongs to `type_name` through a derivation,
    /// given `known` to test the name each derivation depends on.
    pub(crate) fn contains(
        &self,
        type_name: &str,
        name: &str,
        known: impl Fn(&str, &str) -> bool,
    ) -> bool {
        let inherited = self
            .inherited
            .get(type_name)
            .and_then(|by_name| by_name.get(name))
            .is_some_and(|records| records.iter().any(|r| known(&r.via_type, &r.via_lower)));
        inherited
            || self
                .duplicate_sources(type_name, name)
                .any(|(_, source)| known(type_name, &source))
    }

    fn duplicates_of(&self, type_name: &str) -> impl Iterator<Item = &Duplicate> {
        let base = base_type_name(type_name);
        self.duplicates.get(base).into_iter().flatten()
    }

    /// Each duplicate that lowercased `name` could come from, with the name it was renamed
    /// from. For a subtype that includes the duplicate itself: it takes whatever it leaves
    /// out, such as `is_archetype`, from its source.
    fn duplicate_sources(
        &self,
        type_name: &str,
        name: &str,
    ) -> impl Iterator<Item = (&Duplicate, String)> {
        let of_subtype = is_subtype_key(type_name);
        self.duplicates_of(type_name).filter_map(move |d| {
            let rest = strip_prefix_ignore_case(name, &d.name)?;
            (of_subtype || !rest.is_empty()).then(|| (d, format!("{}{rest}", d.source_lower)))
        })
    }

    /// The `duplicate_archetypes` entries that lowercased `name` could come from, each with
    /// the name it was renamed from.
    pub(crate) fn duplicate_entries(
        &self,
        type_name: &str,
        name: &str,
    ) -> impl Iterator<Item = (NameOrigin, String)> {
        self.duplicate_sources(type_name, name)
            .filter(|(d, _)| !d.name.eq_ignore_ascii_case(name))
            .map(|(d, source)| (d.origin(d.name.clone()), source))
    }

    /// The names that `duplicate_archetypes` entries make out of `name`, given the declared
    /// instances of the type: `name` is the entry, the archetype it copies, or a variant.
    pub(crate) fn copies_of(
        &self,
        type_name: &str,
        name: &str,
        declared: &[(Arc<str>, TypeInstance)],
    ) -> impl Iterator<Item = String> {
        self.duplicates_of(type_name).flat_map(move |d| {
            let of_all =
                d.name.eq_ignore_ascii_case(name) || d.source_lower.eq_ignore_ascii_case(name);
            declared.iter().filter_map(move |(_, variant)| {
                let rest = strip_prefix_ignore_case(&variant.name, &d.source_lower)?;
                let is_copied = of_all || variant.name.eq_ignore_ascii_case(name);
                (is_copied && !rest.is_empty()).then(|| format!("{}{rest}", d.name))
            })
        })
    }

    /// The subtypes that have inherited members.
    pub(crate) fn inherited_subtypes(&self) -> impl Iterator<Item = &str> {
        self.inherited.keys().map(String::as_str)
    }

    /// Every name a derivation could add to `type_name`, given the declared instances of its
    /// base type. The caller checks each one with [`Self::contains`].
    pub(crate) fn candidates(
        &self,
        type_name: &str,
        declared: &[(Arc<str>, TypeInstance)],
    ) -> impl Iterator<Item = NameOrigin> {
        let inherited = self.inherited.get(type_name).into_iter();
        let inherited = inherited.flat_map(FxHashMap::values).flatten();
        let of_subtype = is_subtype_key(type_name);
        let renamed = self.duplicates_of(type_name).flat_map(move |d| {
            declared.iter().filter_map(move |(_, source)| {
                let rest = strip_prefix_ignore_case(&source.name, &d.source_lower)?;
                (of_subtype || !rest.is_empty()).then(|| d.origin(format!("{}{rest}", d.name)))
            })
        });
        inherited
            .map(|r| NameOrigin {
                name: r.name.clone(),
                uri: Arc::clone(&r.uri),
                location: r.location,
            })
            .chain(renamed)
    }
}

impl Duplicate {
    fn origin(&self, name: String) -> NameOrigin {
        NameOrigin {
            name,
            uri: Arc::clone(&self.uri),
            location: self.location,
        }
    }
}
