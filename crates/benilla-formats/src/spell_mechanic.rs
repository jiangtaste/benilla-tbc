//! `SpellMechanic.dbc`: the `%s` of `SPELL_FAILED_PREVENTED_BY_MECHANIC` ("Can't do that while
//! %s"), naming the blocking aura's mechanic. The reference reads this table, its `0x8d` argument
//! arm.

use std::collections::HashMap;

use anyhow::{Context, Result};
use benilla_dbc::{FieldType, Schema, SchemaField};

use crate::dbc::{localized_str, parse, u32_at};
use crate::Chain;

const SPELL_MECHANIC: &str = "DBFilesClient\\SpellMechanic.dbc";
/// `ID`, then the name over sixteen locales and a mask.
const SPELL_MECHANIC_FIELDS: usize = 18;
const COL_NAME: usize = 1;

/// Mechanic id → name, lower-case in the data ("stunned") and left so, as the reference does.
pub struct SpellMechanicCatalog {
    names: HashMap<u32, String>,
}

impl SpellMechanicCatalog {
    /// A catalog of `(id, state name)` rows, for a host without the install.
    pub fn from_names(rows: impl IntoIterator<Item = (u32, String)>) -> Self {
        Self {
            names: rows.into_iter().collect(),
        }
    }

    /// The name for a mechanic id; `None` for 0, where the refusal falls back to its own reason.
    pub fn name(&self, mechanic_id: u32) -> Option<&str> {
        self.names.get(&mechanic_id).map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

pub(crate) fn schema() -> Schema {
    let mut s = Schema::new("SpellMechanic");
    for i in 0..SPELL_MECHANIC_FIELDS {
        let ty = if (COL_NAME..COL_NAME + 16).contains(&i) {
            FieldType::String
        } else {
            FieldType::UInt32
        };
        s.add_field(SchemaField::new(format!("F{i}"), ty));
    }
    s
}

/// Load SpellMechanic.dbc from the patch chain into a [`SpellMechanicCatalog`].
pub fn load_spell_mechanic_catalog(chain: &mut Chain) -> Result<SpellMechanicCatalog> {
    let bytes = chain
        .read_file(SPELL_MECHANIC)
        .with_context(|| format!("reading {SPELL_MECHANIC}"))?;
    let rs = parse(&bytes, schema(), "SpellMechanic.dbc")?;
    let mut names = HashMap::new();
    for r in rs.records() {
        let Some(id) = u32_at(r, 0) else { continue };
        if let Some(name) = localized_str(chain, &rs, r, COL_NAME) {
            names.insert(id, name);
        }
    }
    Ok(SpellMechanicCatalog { names })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fear's `Mechanic` is 5, Frost Nova's `EffectMechanic[1]` 7, Polymorph's 17.
    #[test]
    fn real_spell_mechanic_names_the_crowd_control_rows() {
        let data = crate::wow_data_or_skip!();
        let mut chain =
            if data.join("expansion.MPQ").exists() && !data.join("lichking.MPQ").exists() {
                Chain::open_tbc(&data, "zhCN")
            } else {
                crate::open_chain(&data)
            }
            .expect("open chain");
        let cat = load_spell_mechanic_catalog(&mut chain).expect("load SpellMechanic.dbc");

        if chain.is_tbc() && chain.locale().index == 4 {
            assert_eq!(cat.name(5), Some("逃跑"));
            assert_eq!(cat.name(7), Some("被定身"));
            assert_eq!(cat.name(11), Some("被纠缠"));
            assert_eq!(cat.name(12), Some("昏迷"));
            assert_eq!(cat.name(17), Some("被变形"));
            assert_eq!(cat.len(), 30);
            return;
        }
        assert_eq!(cat.name(5), Some("fleeing"));
        assert_eq!(cat.name(7), Some("rooted"));
        assert_eq!(cat.name(11), Some("snared"));
        assert_eq!(cat.name(12), Some("stunned"));
        assert_eq!(cat.name(17), Some("polymorphed"));
        assert_eq!(cat.name(0), None, "0 = no mechanic, and no line to fill");
        assert_eq!(cat.name(999), None);
        assert_eq!(cat.len(), if chain.is_tbc() { 30 } else { 31 });
    }
}
