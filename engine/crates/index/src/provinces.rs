//! The provinces of a HOI4 map, as `map/definition.csv` lists them.

use std::collections::BTreeMap;

/// The complex enum whose members the province map supplies.
pub const PROVINCES_ENUM: &str = "provinces";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProvinceKind {
    Land,
    Sea,
    Lake,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Province {
    /// The ID as text, for completion to borrow.
    name: Box<str>,
    kind: ProvinceKind,
    /// The file line of the row, from 1.
    line: u32,
}

/// Every province on the map, by ID. Holds at least one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvinceTable {
    by_id: BTreeMap<u32, Province>,
}

impl ProvinceTable {
    /// Read the `id;r;g;b;kind;...` rows of the `text`, skipping malformed ones. `None` when no
    /// row or most rows are malformed, so the file cannot be taken for the map.
    pub fn parse(text: &str) -> Option<Self> {
        let mut by_id = BTreeMap::new();
        let mut malformed = 0_usize;
        let mut parsed = 0_usize;
        for (number, line) in (1..).zip(text.trim_start_matches('\u{feff}').lines()) {
            if line.trim().is_empty() {
                continue;
            }
            match parse_row(line, number) {
                Some((id, province)) => {
                    by_id.insert(id, province);
                    parsed += 1;
                }
                None => malformed += 1,
            }
        }
        (parsed > malformed).then_some(Self { by_id })
    }

    /// Whether the `value` may name a province. Only a whole number is judged, as a variable,
    /// scope or `$PARAM$` resolves in game. Province 0 is always valid.
    pub fn allows(&self, value: &str) -> bool {
        value.parse::<i64>().map_or(true, |id| {
            id == 0 || u32::try_from(id).is_ok_and(|id| self.by_id.contains_key(&id))
        })
    }

    /// Each province's ID and kind, by ascending ID.
    pub fn iter(&self) -> impl Iterator<Item = (u32, ProvinceKind)> {
        self.by_id.iter().map(|(&id, province)| (id, province.kind))
    }

    /// The kind of province `id`, `None` when the map has no such province.
    pub fn kind(&self, id: u32) -> Option<ProvinceKind> {
        self.by_id.get(&id).map(|province| province.kind)
    }

    /// The line of the row for province `id`, from 1.
    pub fn line(&self, id: u32) -> Option<u32> {
        self.by_id.get(&id).map(|province| province.line)
    }

    /// Each province's ID as text.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.by_id.values().map(|province| &*province.name)
    }
}

fn parse_row(row: &str, line: u32) -> Option<(u32, Province)> {
    let mut fields = row.split(';').map(str::trim);
    let id: u32 = fields.next()?.parse().ok()?;
    let kind = match fields.nth(3)? {
        kind if kind.eq_ignore_ascii_case("land") => ProvinceKind::Land,
        kind if kind.eq_ignore_ascii_case("sea") => ProvinceKind::Sea,
        kind if kind.eq_ignore_ascii_case("lake") => ProvinceKind::Lake,
        _ => return None,
    };
    let name = id.to_string().into_boxed_str();
    Some((id, Province { name, kind, line }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_give_each_province_its_id_and_kind() {
        let map = ProvinceTable::parse(
            "\u{feff}0;0;0;0;land;false;unknown;0\r\n\
             7;1;2;3;SEA;true;ocean;0\r\n\
             \r\n\
             3;4;5;6;lake;false;lakes;0\r\n",
        )
        .unwrap();

        assert_eq!(
            map.iter().collect::<Vec<_>>(),
            [
                (0, ProvinceKind::Land),
                (3, ProvinceKind::Lake),
                (7, ProvinceKind::Sea),
            ]
        );
        assert_eq!(map.names().collect::<Vec<_>>(), ["0", "3", "7"]);
    }

    #[test]
    fn malformed_rows_are_skipped_until_they_are_most_of_the_file() {
        let good = "1;0;0;0;land\n2;0;0;0;sea\n";
        let bad = "x;0;0;0;land\n3;0;0\n";

        let tie = format!("{good}{bad}");
        assert_eq!(ProvinceTable::parse(&tie), None);
        let mostly_good = format!("{good}4;0;0;0;lake\n{bad}");
        let map = ProvinceTable::parse(&mostly_good).unwrap();
        assert_eq!(map.names().collect::<Vec<_>>(), ["1", "2", "4"]);
        for unusable in ["", "\n\n", "not a province map\n", "1;0;0;0;swamp\n"] {
            assert_eq!(ProvinceTable::parse(unusable), None, "{unusable:?}");
        }
    }

    #[test]
    fn only_a_whole_number_off_the_map_is_refused() {
        let map = ProvinceTable::parse("5;0;0;0;land\n").unwrap();

        for value in ["0", "5", "var:target", "PREV", "$P$", "5.5", ""] {
            assert!(map.allows(value), "{value:?}");
        }
        for value in ["6", "-1", "4294967301"] {
            assert!(!map.allows(value), "{value:?}");
        }
    }
}
