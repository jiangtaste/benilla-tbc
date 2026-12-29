//! `WorldStateUI.dbc`, the rows behind the always-up PvP readout and the battleground scoreboard's
//! columns (`GetNumWorldStateUI`, `GetWorldStateUIInfo` `0x548d40`). It is client-only: vmangos
//! sends only world-state values, and which are shown, where and with what label is this table's.
//!
//! Layout: 63 fields of 252 bytes in 12340, each localized string seventeen dwords.

use anyhow::{Context, Result};
use benilla_dbc::{FieldType, Schema, SchemaField};

use crate::dbc::{localized_str, parse, str_at, u32_at};
use crate::Chain;

const WORLD_STATE_UI: &str = "DBFilesClient\\WorldStateUI.dbc";

/// One `WorldStateUI.dbc` row.
#[derive(Clone, Debug)]
pub struct WorldStateUiRow {
    /// The row's `Map.dbc` id: a continent for world PvP, else a battleground map.
    pub map_id: u32,
    /// The `AreaTable.dbc` id narrowing the row within its map, a zone or an area, `0` for all of it.
    pub area_id: u32,
    /// `PhaseShift`: the phases the row shows in, `0` for every phase.
    pub phase_shift: u32,
    /// The static icon's texture path (`Interface\WorldStateFrame\AllianceTower`), or empty.
    pub icon: String,
    /// The label: a `%<id>w` world-state format (`"Towers Controlled: %2327w"`), or plain text on
    /// a scoreboard column. The only string the client expands; the rest reach Lua verbatim.
    pub text: String,
    /// The tooltip line (`"Alliance Towers Controlled"`).
    pub tooltip: String,
    /// `StateVariable` (`+0x5c`), the world-state id whose value the client returns as the row's
    /// `uiState`; `0` is no state, which the binding answers as `1.0`.
    pub state_variable: u32,
    /// `Type`: `0`, `1` (the world-PvP rows) and `3` are always up, `2` a scoreboard column.
    pub ui_type: u32,
    /// The icon shown instead while [`Self::state_variable`] is live: the enemy flag on the two
    /// Warsong Gulch rows, crossed swords on ten others.
    pub dynamic_icon: String,
    /// The tooltip that goes with [`Self::dynamic_icon`] (`"Horde flag has been picked up"`).
    pub dynamic_tooltip: String,
    /// A token naming an extra widget the row drives: `"CAPTUREPOINT"`, on ten rows, the first
    /// the Eastern Plaguelands progress row.
    pub extended_ui: String,
    /// The world-state ids that widget reads; the binding answers their values.
    pub extended_ui_state: [u32; 3],
}

/// `WorldStateUI.dbc` rows in file order, with their ids.
pub struct WorldStateUiCatalog {
    rows: Vec<(u32, WorldStateUiRow)>,
}

impl WorldStateUiCatalog {
    /// A catalog over rows given directly, for tests that need a table of known shape.
    pub fn from_rows(rows: Vec<(u32, WorldStateUiRow)>) -> Self {
        Self { rows }
    }

    /// Every row in file order, the order a UI list built from the table is indexed by.
    pub fn rows(&self) -> impl Iterator<Item = (u32, &WorldStateUiRow)> {
        self.rows.iter().map(|(id, row)| (*id, row))
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

pub(crate) fn schema() -> Schema {
    schema_for_build(false)
}

// Both builds have 63 fields. In 8606 the icon precedes the localized
// strings and the extra word is after the tooltip, not a phase mask.
fn schema_for_build(tbc: bool) -> Schema {
    let mut s = Schema::new("WorldStateUI");
    for name in ["ID", "MapID", "AreaID"] {
        s.add_field(SchemaField::new(name, FieldType::UInt32));
    }
    if !tbc {
        s.add_field(SchemaField::new("PhaseShift", FieldType::UInt32));
    }
    s.add_field(SchemaField::new("Icon", FieldType::String));
    let loc = |s: &mut Schema, name: &str| {
        s.add_field(SchemaField::new(name, FieldType::String)); // enUS (locale 0)
        s.add_field(SchemaField::new_array(
            format!("{name}OtherLocales"),
            FieldType::String,
            15,
        ));
        s.add_field(SchemaField::new(format!("{name}Flags"), FieldType::UInt32));
    };
    loc(&mut s, "Text");
    loc(&mut s, "Tooltip");
    if tbc {
        s.add_field(SchemaField::new("Unknown38", FieldType::UInt32));
    }
    for name in ["StateVariable", "Type"] {
        s.add_field(SchemaField::new(name, FieldType::UInt32));
    }
    s.add_field(SchemaField::new("DynamicIcon", FieldType::String));
    loc(&mut s, "DynamicTooltip");
    s.add_field(SchemaField::new("ExtendedUI", FieldType::String));
    s.add_field(SchemaField::new_array(
        "ExtendedUIStateVariable",
        FieldType::UInt32,
        3,
    ));
    s
}

/// Read `WorldStateUI.dbc` off the patch chain.
pub fn load_world_state_ui_catalog(chain: &mut Chain) -> Result<WorldStateUiCatalog> {
    let bytes = chain
        .read_file(WORLD_STATE_UI)
        .context("reading WorldStateUI.dbc")?;
    let tbc = chain.is_tbc();
    let icon = if tbc { 3 } else { 4 };
    let rs = parse(&bytes, schema_for_build(tbc), "WorldStateUI")?;
    let mut rows = Vec::with_capacity(rs.records().len());
    for r in rs.records() {
        let Some(id) = u32_at(r, 0) else { continue };
        let mut text = localized_str(chain, &rs, r, icon + 1).unwrap_or_default();
        // The 8606 Hellfire label copied the Eastern Plaguelands progress
        // variable. Keep it in sync with this row's own capture-point slider.
        if tbc && id == 139 && u32_at(r, 60) == Some(2474) {
            text = text.replace("%2427w", "%2474w");
        }
        rows.push((
            id,
            WorldStateUiRow {
                map_id: u32_at(r, 1).unwrap_or(0),
                area_id: u32_at(r, 2).unwrap_or(0),
                phase_shift: if tbc { 0 } else { u32_at(r, 3).unwrap_or(0) },
                icon: str_at(&rs, r, icon).unwrap_or_default(),
                text,
                tooltip: localized_str(chain, &rs, r, icon + 18).unwrap_or_default(),
                state_variable: u32_at(r, 39).unwrap_or(0),
                ui_type: u32_at(r, 40).unwrap_or(0),
                dynamic_icon: str_at(&rs, r, 41).unwrap_or_default(),
                dynamic_tooltip: localized_str(chain, &rs, r, 42).unwrap_or_default(),
                extended_ui: str_at(&rs, r, 59).unwrap_or_default(),
                extended_ui_state: [
                    u32_at(r, 60).unwrap_or(0),
                    u32_at(r, 61).unwrap_or(0),
                    u32_at(r, 62).unwrap_or(0),
                ],
            },
        ));
    }
    Ok(WorldStateUiCatalog { rows })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires 8606 zhCN archives in BENILLA_TBC_LOCAL_DATA"]
    fn tbc_hellfire_ui_uses_icons_and_localized_state_text() {
        let data = std::env::var_os("BENILLA_TBC_LOCAL_DATA").unwrap();
        let mut chain = Chain::open_tbc(std::path::Path::new(&data), "zhCN").unwrap();
        let rows = load_world_state_ui_catalog(&mut chain).unwrap();
        let (_, tower) = rows.rows().find(|(id, _)| *id == 140).unwrap();
        assert_eq!(
            (tower.map_id, tower.area_id, tower.phase_shift),
            (530, 3483, 0)
        );
        assert!(tower.icon.ends_with("AllianceTower"));
        assert_eq!(tower.text, "已控制：%2476w");
        assert_eq!(tower.tooltip, "控制联盟堡垒");
        assert_eq!(tower.state_variable, 2490);
        let (_, bar) = rows.rows().find(|(id, _)| *id == 139).unwrap();
        assert_eq!(bar.extended_ui, "CAPTUREPOINT");
        assert_eq!(bar.extended_ui_state, [2474, 2475, 0]);
        assert_eq!(bar.text, "进展：%2474w");
        let (_, plague) = rows.rows().find(|(id, _)| *id == 138).unwrap();
        assert_eq!(plague.text, "进展：%2427w");
    }

    #[test]
    fn real_world_state_ui_layout_sanity() {
        let data = crate::wow_data_or_skip!();
        let mut chain = crate::open_chain(&data).expect("open chain");
        let cat = load_world_state_ui_catalog(&mut chain).expect("load WorldStateUI");
        assert_eq!(cat.len(), 153, "all 153 rows load");

        let by_id = |id: u32| {
            cat.rows()
                .find(|(r, _)| *r == id)
                .map(|(_, row)| row)
                .unwrap_or_else(|| panic!("row {id}"))
        };

        // ── The Eastern Plaguelands pair.
        let alliance = by_id(136);
        assert_eq!((alliance.map_id, alliance.area_id), (0, 139));
        assert_eq!(alliance.icon, "Interface\\WorldStateFrame\\AllianceTower");
        assert_eq!(alliance.text, "Controlled: %2327w");
        assert_eq!(alliance.tooltip, "Alliance Towers Controlled");
        assert_eq!(alliance.ui_type, 1);
        let horde = by_id(137);
        assert_eq!(horde.icon, "Interface\\WorldStateFrame\\HordeTower");
        assert_eq!(horde.text, "Controlled: %2328w");
        assert_eq!((alliance.ui_type, horde.ui_type), (1, 1));
        assert_eq!(
            (alliance.state_variable, horde.state_variable),
            (0, 0),
            "no uiState of their own — the binding answers 1.0"
        );

        // ── The first extended-UI row, a user of the trailing id array.
        let progress = by_id(138);
        assert_eq!(progress.extended_ui, "CAPTUREPOINT");
        assert_eq!(progress.extended_ui_state, [2427, 2428, 0]);
        assert_eq!(progress.state_variable, 2426);
        assert_eq!(progress.text, "Progress: %2427w");

        // ── Warsong Gulch: the dynamic-icon columns, the enemy flag.
        let ws_alliance = by_id(2);
        assert_eq!((ws_alliance.map_id, ws_alliance.area_id), (489, 3277));
        assert_eq!(ws_alliance.state_variable, 2339);
        assert_eq!(
            ws_alliance.dynamic_icon,
            "Interface\\WorldStateFrame\\HordeFlag"
        );
        assert_eq!(ws_alliance.dynamic_tooltip, "Horde flag has been picked up");
        assert_eq!(ws_alliance.text, "%1581w/%1601w");
        assert_eq!(ws_alliance.ui_type, 0, "unconditional always-up");

        // ── An Alterac Valley scoreboard column: type 2, plain text rather than a format.
        let graveyards = by_id(63);
        assert_eq!(graveyards.map_id, 30);
        assert_eq!(graveyards.ui_type, 2);
        assert_eq!(graveyards.text, "Graveyards Assaulted");
        assert!(!graveyards.text.contains('%'));

        // ── Whole-table shape.
        let mut with_area = 0;
        let mut with_macro = 0;
        let mut unlabelled = 0;
        for (_, row) in cat.rows() {
            assert!(
                matches!(row.ui_type, 0..=3),
                "Type is a small enum: {}",
                row.ui_type
            );
            assert!(
                row.state_variable == 0 || (2000..6000).contains(&row.state_variable),
                "StateVariable lands in the live world-state id band: {}",
                row.state_variable
            );
            if row.text.is_empty() {
                unlabelled += 1;
            }
            assert_ne!(
                row.map_id,
                u32::MAX,
                "the MapID -1 wildcard has no shipped row — every row names a real map"
            );
            assert!(
                row.icon.is_empty() || row.icon.starts_with("Interface\\"),
                "Icon is a texture path or nothing: {:?}",
                row.icon
            );
            if row.area_id != 0 {
                with_area += 1;
            }
            if row.text.contains('%') {
                with_macro += 1;
            }
        }
        assert_eq!(unlabelled, 4, "all but four rows are labelled");
        assert_eq!(with_area, 60, "the rows that narrow by area");
        assert_eq!(
            with_macro, 86,
            "the always-up rows read the world-state table"
        );
    }
}
