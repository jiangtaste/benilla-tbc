//! `SpellFocusObject.dbc`: the object a spell must be cast near (Anvil, Forge, …), named by the
//! crafting book's "Requires:" line from `Spell.dbc` `RequiresSpellFocus`. The server does the
//! proximity check (`Spell::CheckCast`); the client only names it.

use std::collections::HashMap;

use anyhow::{Context, Result};
use benilla_dbc::{FieldType, Schema, SchemaField};

use crate::dbc::{localized_str, parse, u32_at};
use crate::Chain;

const SPELL_FOCUS_OBJECT: &str = "DBFilesClient\\SpellFocusObject.dbc";
/// `ID`, then the name over sixteen locales and a mask.
const SPELL_FOCUS_FIELDS: usize = 18;
const COL_NAME_ENUS: usize = 1;

/// `SpellFocusObject` id → its localized name.
pub struct SpellFocusCatalog {
    names: HashMap<u32, String>,
}

impl SpellFocusCatalog {
    /// The name for a `RequiresSpellFocus` id; `None` for 0, which draws no requirement line.
    pub fn name(&self, focus_id: u32) -> Option<&str> {
        self.names.get(&focus_id).map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

pub(crate) fn schema() -> Schema {
    let mut s = Schema::new("SpellFocusObject");
    for i in 0..SPELL_FOCUS_FIELDS {
        let ty = if (COL_NAME_ENUS..COL_NAME_ENUS + 16).contains(&i) {
            FieldType::String
        } else {
            FieldType::UInt32
        };
        s.add_field(SchemaField::new(format!("F{i}"), ty));
    }
    s
}

/// Load SpellFocusObject.dbc from the patch chain into a [`SpellFocusCatalog`].
pub fn load_spell_focus_catalog(chain: &mut Chain) -> Result<SpellFocusCatalog> {
    let bytes = chain
        .read_file(SPELL_FOCUS_OBJECT)
        .with_context(|| format!("reading {SPELL_FOCUS_OBJECT}"))?;
    let rs = parse(&bytes, schema(), "SpellFocusObject.dbc")?;
    let mut names = HashMap::new();
    for r in rs.records() {
        let Some(id) = u32_at(r, 0) else { continue };
        if let Some(name) = localized_str(chain, &rs, r, COL_NAME_ENUS) {
            names.insert(id, name);
        }
    }
    Ok(SpellFocusCatalog { names })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_spell_focus_names_the_profession_objects() {
        let data = crate::wow_data_or_skip!();
        let mut chain = crate::open_chain(&data).expect("open chain");
        let cat = load_spell_focus_catalog(&mut chain).expect("load SpellFocusObject.dbc");

        assert_eq!(cat.name(1), Some("Anvil"));
        assert_eq!(cat.name(3), Some("Forge"));
        assert_eq!(cat.name(4), Some("Cooking Fire"));
        assert_eq!(cat.name(0), None, "0 = no requirement");
        assert_eq!(cat.len(), 379, "the 12340 file's full row count");
    }

    #[test]
    #[ignore = "requires 8606 zhCN archives in BENILLA_TBC_LOCAL_DATA"]
    fn tbc_zhcn_spell_focus_names() {
        let data = std::env::var_os("BENILLA_TBC_LOCAL_DATA").unwrap();
        let mut chain = Chain::open_tbc(std::path::Path::new(&data), "zhCN").unwrap();
        let cat = load_spell_focus_catalog(&mut chain).unwrap();
        assert_eq!(cat.name(0), None);
        assert_eq!(cat.name(1), Some("铁砧"));
        assert_eq!(cat.name(3), Some("熔炉"));
        assert_eq!(cat.name(4), Some("烹饪用火"));
    }
}
