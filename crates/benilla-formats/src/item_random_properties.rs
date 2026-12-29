//! Item rolls use a positive `ItemRandomProperties` id or a negative
//! `ItemRandomSuffix` id. Build 8606 stores three enchant/allocation pairs
//! for negative rolls and five enchant ids for positive rolls. Both tables
//! store their names in the installed locale's string slot.

use std::collections::HashMap;

use crate::Chain;
use anyhow::{Context, Result};
use benilla_dbc::{FieldType, Schema, SchemaField};

use crate::dbc::{i32_at, localized_str, parse, u32_at};

const ITEM_RANDOM_PROPERTIES: &str = "DBFilesClient\\ItemRandomProperties.dbc";

/// The enchant slots a row grants, the item's enchant slots 7..11 (`0x6277f0`).
pub const RANDOM_PROPERTY_SLOTS: usize = 5;

/// The item-enchant slot the first random-property enchant lands in: the reference copies the row's
/// five dwords to its link block's slots 7..11.
pub const RANDOM_PROPERTY_FIRST_SLOT: u8 = 7;

/// One `ItemRandomProperties` row: the suffix the name takes, and the enchants the roll grants.
#[derive(Clone, Debug, Default)]
pub struct RandomProperty {
    /// The localized suffix, never empty: a suffix-less row is the formatter's
    /// plain-name exit and is not loaded.
    pub suffix: String,
    /// The five `SpellItemEnchantment` ids for enchant slots 7..11, `0` where the row grants none.
    pub enchants: [u32; RANDOM_PROPERTY_SLOTS],
}

/// `ItemRandomProperties.dbc` keyed by id, for the name suffix and the tooltip's enchants.
pub struct RandomPropertyCatalog {
    rows: HashMap<u32, RandomProperty>,
    /// The 8606 zhCN ITEM_SUFFIX_TEMPLATE puts the modifier before the base name.
    prefix_modifier: bool,
    /// `ItemRandomSuffix.dbc` by row, what a negative id takes.
    suffixes: HashMap<u32, RandomSuffix>,
    /// `RandPropPoints.dbc` keyed by item level (`0x7075a0`).
    rand_prop_points: HashMap<u32, RandPropPointsRow>,
}

/// One `RandPropPoints.dbc` row: stat-point budgets by quality and slot bucket (`0x7075a0`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RandPropPointsRow {
    /// Quality 4 (`[row+0x4..+0x18]`).
    pub epic: [i32; 5],
    /// Quality 3 (`[row+0x18..+0x2c]`).
    pub superior: [i32; 5],
    /// Quality 2 (`[row+0x2c..+0x40]`).
    pub good: [i32; 5],
}

/// One `ItemRandomSuffix` row: the localized name, and the enchants with their budget shares.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RandomSuffix {
    pub name: String,
    pub enchants: [u32; RANDOM_PROPERTY_SLOTS],
    pub allocation: [u32; RANDOM_PROPERTY_SLOTS],
}

impl RandomPropertyCatalog {
    /// The row for a random-property id, taken signed because the reference gates it so: `0`,
    /// negative and unknown ids name none.
    pub fn get(&self, id: i32) -> Option<&RandomProperty> {
        (id > 0).then(|| self.rows.get(&(id as u32)))?
    }

    /// The suffix a random-property id names (`0x706d70`): a positive id's `ItemRandomProperties`
    /// row, a negative id's `ItemRandomSuffix` row by its magnitude. A negative id always takes the
    /// suffix form, an empty suffix for a missing row; `None` is the plain name.
    pub fn suffix(&self, id: i32) -> Option<&str> {
        match id {
            0 => None,
            1.. => self.get(id).map(|r| r.suffix.as_str()),
            _ => Some(
                self.suffixes
                    .get(&id.unsigned_abs())
                    .map_or("", |r| r.name.as_str()),
            ),
        }
    }

    /// The display name for native callers outside the script VM.
    pub fn suffixed_name(&self, name: &str, id: i32) -> String {
        match self.suffix(id) {
            Some(suffix) if self.prefix_modifier => format!("{suffix}{name}"),
            Some(suffix) => format!("{name} {suffix}"),
            None => name.to_string(),
        }
    }

    /// Every random suffix by row, for the whole-table push to the engine.
    pub fn iter_suffixes(&self) -> impl Iterator<Item = (u32, &RandomSuffix)> + '_ {
        self.suffixes.iter().map(|(&id, r)| (id, r))
    }

    /// One `ItemRandomSuffix` row by positive id.
    pub fn suffix_row(&self, id: u32) -> Option<&RandomSuffix> {
        self.suffixes.get(&id)
    }

    /// Every `RandPropPoints` row by item level, for the whole-table push to the engine.
    pub fn iter_rand_prop_points(&self) -> impl Iterator<Item = (u32, &RandPropPointsRow)> + '_ {
        self.rand_prop_points.iter().map(|(&id, r)| (id, r))
    }

    /// Every row as `(id, row)`, for the whole-table push to the engine.
    pub fn iter(&self) -> impl Iterator<Item = (u32, &RandomProperty)> + '_ {
        self.rows.iter().map(|(&id, row)| (id, row))
    }

    /// A catalog from explicit rows, for tests and fixtures.
    pub fn from_rows(rows: HashMap<u32, RandomProperty>) -> Self {
        RandomPropertyCatalog {
            rows,
            prefix_modifier: false,
            suffixes: HashMap::new(),
            rand_prop_points: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

pub(crate) fn item_random_properties_schema() -> Schema {
    let mut s = Schema::new("ItemRandomProperties");
    s.add_field(SchemaField::new("ID", FieldType::UInt32));
    s.add_field(SchemaField::new("Name", FieldType::String));
    for i in 0..RANDOM_PROPERTY_SLOTS {
        s.add_field(SchemaField::new(
            format!("Enchantment{i}"),
            FieldType::UInt32,
        ));
    }
    for i in 0..16 {
        s.add_field(SchemaField::new(format!("Suffix{i}"), FieldType::String));
    }
    s.add_field(SchemaField::new("SuffixFlags", FieldType::UInt32));
    s
}

/// Load `ItemRandomProperties.dbc` off the patch chain, dropping a row with no localized suffix, the
/// formatter's plain-name exit.
pub fn load_random_property_catalog(chain: &mut Chain) -> Result<RandomPropertyCatalog> {
    let bytes = chain
        .read_file(ITEM_RANDOM_PROPERTIES)
        .with_context(|| format!("reading {ITEM_RANDOM_PROPERTIES}"))?;
    let rs = parse(
        &bytes,
        item_random_properties_schema(),
        "ItemRandomProperties",
    )?;
    let mut rows = HashMap::with_capacity(rs.records().len());
    for r in rs.records() {
        let Some(id) = u32_at(r, 0) else { continue };
        let Some(suffix) = localized_str(chain, &rs, r, 7) else {
            continue;
        };
        let mut enchants = [0u32; RANDOM_PROPERTY_SLOTS];
        for (slot, e) in enchants.iter_mut().enumerate() {
            *e = u32_at(r, 2 + slot).unwrap_or(0);
        }
        rows.insert(id, RandomProperty { suffix, enchants });
    }
    Ok(RandomPropertyCatalog {
        rows,
        prefix_modifier: chain.is_tbc() && chain.locale().script_name() == "zhCN",
        suffixes: load_suffixes(chain),
        rand_prop_points: load_rand_prop_points(chain),
    })
}

const ITEM_RANDOM_SUFFIX: &str = "DBFilesClient\\ItemRandomSuffix.dbc";

/// The first enchant column: past the id, the 17-column name and the internal name.
const SUFFIX_ENCHANT: usize = 19;

/// The shared registry describes the five-slot layout.
pub(crate) fn item_random_suffix_schema() -> Schema {
    suffix_layout(RANDOM_PROPERTY_SLOTS)
}

const TBC_SUFFIX_SLOTS: usize = 3;

fn suffix_layout(slots: usize) -> Schema {
    let mut s = Schema::new("ItemRandomSuffix");
    s.add_field(SchemaField::new("ID", FieldType::UInt32));
    for i in 0..16 {
        s.add_field(SchemaField::new(format!("Name{i}"), FieldType::String));
    }
    s.add_field(SchemaField::new("NameFlags", FieldType::UInt32));
    s.add_field(SchemaField::new("InternalName", FieldType::String));
    for group in ["Enchantment", "AllocationPct"] {
        for i in 0..slots {
            s.add_field(SchemaField::new(format!("{group}{i}"), FieldType::UInt32));
        }
    }
    s
}

/// The suffixes by row; an unreadable file names none, so a negative id reads its suffix empty.
fn load_suffixes(chain: &mut Chain) -> HashMap<u32, RandomSuffix> {
    let Ok(bytes) = chain.read_file(ITEM_RANDOM_SUFFIX) else {
        return HashMap::new();
    };
    let slots = if chain.is_tbc() {
        TBC_SUFFIX_SLOTS
    } else {
        RANDOM_PROPERTY_SLOTS
    };
    let Ok(rs) = parse(&bytes, suffix_layout(slots), "ItemRandomSuffix") else {
        return HashMap::new();
    };
    rs.records()
        .iter()
        .filter_map(|r| {
            let at = |base: usize| -> [u32; RANDOM_PROPERTY_SLOTS] {
                // Keep the shared representation, without reading the first allocation
                // as a fourth enchant when the file holds only three slots.
                let mut values = [0; RANDOM_PROPERTY_SLOTS];
                for (i, value) in values[..slots].iter_mut().enumerate() {
                    *value = u32_at(r, base + i).unwrap_or(0);
                }
                values
            };
            Some((
                u32_at(r, 0)?,
                RandomSuffix {
                    // An empty name keeps the row: 12340 still applies its enchants (`0x6277f0`,
                    // `0x61fa20`) and yields an empty suffix in the name builder (`0x706d70`).
                    name: localized_str(chain, &rs, r, 1).unwrap_or_default(),
                    enchants: at(SUFFIX_ENCHANT),
                    allocation: at(SUFFIX_ENCHANT + slots),
                },
            ))
        })
        .collect()
}

const RAND_PROP_POINTS: &str = "DBFilesClient\\RandPropPoints.dbc";

/// `RandPropPoints.dbc`: 16 columns, 64 bytes: item level id, then five budgets each for epic (4),
/// superior (3) and good (2) qualities (`0x7075a0`).
pub(crate) fn rand_prop_points_schema() -> Schema {
    let mut s = Schema::new("RandPropPoints");
    s.add_field(SchemaField::new("ID", FieldType::UInt32));
    for group in ["Epic", "Superior", "Good"] {
        s.add_field(SchemaField::new_array(group, FieldType::Int32, 5));
    }
    s.set_key_field("ID");
    s
}

fn load_rand_prop_points(chain: &mut Chain) -> HashMap<u32, RandPropPointsRow> {
    let Ok(bytes) = chain.read_file(RAND_PROP_POINTS) else {
        return HashMap::new();
    };
    let Ok(rs) = parse(&bytes, rand_prop_points_schema(), "RandPropPoints") else {
        return HashMap::new();
    };
    rs.records()
        .iter()
        .filter_map(|r| {
            let at = |base: usize| -> [i32; 5] {
                std::array::from_fn(|i| i32_at(r, base + i).unwrap_or(0))
            };
            Some((
                u32_at(r, 0)?,
                RandPropPointsRow {
                    epic: at(1),
                    superior: at(6),
                    good: at(11),
                },
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tbc_suffix_layout_has_three_enchant_and_allocation_slots() {
        let tbc = suffix_layout(TBC_SUFFIX_SLOTS);
        assert_eq!((tbc.expanded_len(), tbc.record_width()), (25, 100));
        let legacy = item_random_suffix_schema();
        assert_eq!((legacy.expanded_len(), legacy.record_width()), (29, 116));
    }

    #[test]
    #[ignore = "requires a zhCN 8606 installation in BENILLA_TBC_LOCAL_DATA"]
    fn tbc_rolls_read_localized_names_and_keep_allocations_out_of_enchants() {
        let mut chain = Chain::open_tbc_data(None).unwrap();
        assert_eq!(chain.locale().script_name(), "zhCN");
        let rolls = load_random_property_catalog(&mut chain).unwrap();
        assert_eq!(rolls.iter_suffixes().count(), 62);
        let row = rolls.suffix_row(5).unwrap();
        assert_eq!(row.enchants, [2802, 2803, 0, 0, 0]);
        assert_eq!(row.allocation, [6666, 10000, 0, 0, 0]);
        for id in [5, -5] {
            let modifier = rolls.suffix(id).unwrap();
            assert!(!modifier.is_ascii());
            assert_eq!(rolls.suffixed_name("Blade", id), format!("{modifier}Blade"));
        }
    }

    /// A negative id names its `ItemRandomSuffix` row by magnitude: -5 is "of the Monkey".
    #[test]
    fn a_negative_id_takes_its_random_suffix() {
        let data = crate::wow_data_or_skip!();
        let mut chain = crate::open_chain(&data).expect("open chain");
        let cat = load_random_property_catalog(&mut chain).expect("load");
        assert_eq!(cat.suffix(-5), Some("of the Monkey"));
        assert_eq!(cat.suffixed_name("Blade", -5), "Blade of the Monkey");
        assert_eq!(
            cat.suffix(-99_999),
            Some(""),
            "a missing row still takes the suffix form"
        );
        assert_eq!(cat.suffix(0), None);
    }

    /// Shipped `ItemRandomSuffix.dbc` rows 94..=98 have an empty name and a nonzero enchant +
    /// allocation: 12340 keeps them (`0x6277f0`, `0x61fa20`).
    #[test]
    fn empty_name_random_suffix_rows_still_load_their_enchants() {
        let data = crate::wow_data_or_skip!();
        let mut chain = crate::open_chain(&data).expect("open chain");
        let cat = load_random_property_catalog(&mut chain).expect("load");
        let row = cat.suffix_row(94).expect("row 94 must not be dropped");
        assert_eq!(row.name, "");
        assert!(
            row.enchants.iter().any(|&e| e != 0),
            "row 94 has an enchant"
        );
        assert!(
            row.allocation.iter().any(|&a| a != 0),
            "row 94 has a nonzero allocation"
        );
    }

    /// `RandPropPoints.dbc` loads by item level with epic, superior and good slot budgets.
    #[test]
    fn the_shipped_rand_prop_points_table_loads() {
        let data = crate::wow_data_or_skip!();
        let mut chain = crate::open_chain(&data).expect("open chain");
        let cat = load_random_property_catalog(&mut chain).expect("load");
        let points: HashMap<u32, RandPropPointsRow> = cat
            .iter_rand_prop_points()
            .map(|(id, r)| (id, *r))
            .collect();
        let ilvl60 = points.get(&60).expect("item level 60 row");
        assert!(ilvl60.epic[0] > ilvl60.superior[0]);
        assert!(ilvl60.superior[0] > ilvl60.good[0]);
        assert!(ilvl60.good[0] > 0);
    }

    #[test]
    fn the_shipped_table_loads_with_its_suffixes_and_enchants() {
        let data = crate::wow_data_or_skip!();
        let mut chain = crate::open_chain(&data).expect("open chain");
        let cat = load_random_property_catalog(&mut chain).expect("load");
        assert_eq!(
            cat.len(),
            2012,
            "every shipped row carries a locale-0 suffix"
        );
        let row = cat.get(5).expect("row 5");
        assert_eq!(row.suffix, "of Intellect");
        assert_eq!(row.enchants, [79, 0, 0, 0, 0]);
        // The name join is the client's `ITEM_SUFFIX_TEMPLATE` "%s %s".
        assert_eq!(
            cat.suffixed_name("Chipped Claw", 5),
            "Chipped Claw of Intellect"
        );
        // The formatter's plain-name exit: 0 and a positive id past the table; a negative id always
        // takes the suffix form.
        for id in [0, 999_999] {
            assert_eq!(cat.suffixed_name("Chipped Claw", id), "Chipped Claw");
        }
    }
}
