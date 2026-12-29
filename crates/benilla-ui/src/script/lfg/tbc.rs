//! FrameXML's manual group search for build 8606.

use std::collections::HashMap;

use benilla_protocol::messages::lfg_tbc::{TbcActivity, TbcLfgPacket, TbcLfgRequest, TbcLfgRow};
use mlua::{Lua, MultiValue, Value};

use super::{LfgRequest, TbcLfgEntries};
use crate::script::{NameRecord, ScriptCall, UiScript};

#[derive(Default)]
struct State {
    group: [TbcActivity; 3],
    more: Option<TbcActivity>,
    queued: bool,
    looking_for_group: bool,
    auto_fill: bool,
    comment: String,
    query: Option<(TbcActivity, f64)>,
    results: Option<(TbcActivity, Vec<TbcLfgRow>, u32)>,
    names: HashMap<u64, NameRecord>,
    zones: HashMap<u32, String>,
}

impl TbcLfgEntries {
    fn activity(&self, menu: u32, row: u32) -> Option<TbcActivity> {
        let kind = menu.checked_sub(1)?;
        let index = row.checked_sub(1)? as usize;
        let (_, _, entry) = self.0.iter().filter(|(ty, _, _)| *ty == kind).nth(index)?;
        Some(TbcActivity {
            kind,
            entry: *entry,
        })
    }

    fn menu(&self, activity: TbcActivity) -> (u32, u32) {
        let row = self
            .0
            .iter()
            .filter(|(ty, _, _)| *ty == activity.kind)
            .position(|(_, _, id)| *id == activity.entry);
        row.map_or((1, 0), |row| (activity.kind + 1, row as u32 + 1))
    }

    fn title(&self, activity: TbcActivity) -> Option<&str> {
        self.0
            .iter()
            .find(|(kind, _, id)| *kind == activity.kind && *id == activity.entry)
            .map(|(_, name, _)| name.as_str())
    }
}

fn activity(lua: &Lua, kind: Option<u32>, row: Option<u32>) -> Option<TbcActivity> {
    lua.app_data_ref::<TbcLfgEntries>()?.activity(kind?, row?)
}

fn send(lua: &Lua, request: TbcLfgRequest) {
    crate::script::calls::make(lua, ScriptCall::Lfg(LfgRequest::Tbc(request)));
}

fn flag(value: bool) -> Value {
    if value {
        Value::Integer(1)
    } else {
        Value::Nil
    }
}

fn string(lua: &Lua, value: Option<&str>) -> mlua::Result<Value> {
    value
        .map(|s| lua.create_string(s).map(Value::String))
        .unwrap_or(Ok(Value::Nil))
}

pub(super) fn install(lua: &Lua) -> mlua::Result<()> {
    lua.set_app_data(State::default());
    let globals = lua.globals();
    globals.set(
        "GetLookingForGroup",
        lua.create_function(|lua, ()| {
            let state = lua.app_data_ref::<State>().unwrap();
            let data = lua.app_data_ref::<TbcLfgEntries>();
            let mut values = MultiValue::new();
            for choice in state.group {
                let menu = data.as_ref().map_or((1, 0), |data| data.menu(choice));
                values.push_back(if menu.1 == 0 {
                    Value::Nil
                } else {
                    Value::Integer(menu.0.into())
                });
                values.push_back(Value::Integer(menu.1.into()));
            }
            let more = state
                .more
                .and_then(|choice| Some(data.as_ref()?.menu(choice)))
                .unwrap_or((1, 0));
            values.push_back(Value::Integer(more.0.into()));
            values.push_back(Value::Integer(more.1.into()));
            values.push_back(string(lua, Some(&state.comment))?);
            for value in [
                state.queued,
                state.looking_for_group,
                state.more.is_some(),
                state.auto_fill,
            ] {
                values.push_back(flag(value));
            }
            Ok(values)
        })?,
    )?;

    // These report the dropdown type. The selected activity is sent separately when a name is picked.
    globals.set(
        "SetLFGType",
        lua.create_function(|_, (_slot, _kind): (u32, u32)| Ok(()))?,
    )?;
    globals.set("SetLFMType", lua.create_function(|_, _kind: u32| Ok(()))?)?;
    globals.set(
        "SetLookingForGroup",
        lua.create_function(|lua, (slot, kind, row): (u32, Option<u32>, Option<u32>)| {
            let Some(index) = slot.checked_sub(1).filter(|&index| index < 3) else {
                return Ok(());
            };
            let choice = activity(lua, kind, row).unwrap_or_default();
            let mut state = lua.app_data_mut::<State>().unwrap();
            if state.group[index as usize] == choice {
                return Ok(());
            }
            state.group[index as usize] = choice;
            drop(state);
            send(lua, TbcLfgRequest::Group(index, choice));
            Ok(())
        })?,
    )?;
    globals.set(
        "SetLookingForMore",
        lua.create_function(|lua, (kind, row): (Option<u32>, Option<u32>)| {
            if let Some(choice) = activity(lua, kind, row) {
                let mut state = lua.app_data_mut::<State>().unwrap();
                if state.more != Some(choice) {
                    state.more = Some(choice);
                    drop(state);
                    send(lua, TbcLfgRequest::More(choice));
                }
            }
            Ok(())
        })?,
    )?;
    globals.set(
        "ClearLookingForGroup",
        lua.create_function(|lua, ()| {
            let mut state = lua.app_data_mut::<State>().unwrap();
            if state.looking_for_group || state.group != [TbcActivity::default(); 3] {
                state.group = [TbcActivity::default(); 3];
                drop(state);
                send(lua, TbcLfgRequest::ClearGroup);
            }
            Ok(())
        })?,
    )?;
    globals.set(
        "ClearLookingForMore",
        lua.create_function(|lua, ()| {
            if lua.app_data_mut::<State>().unwrap().more.take().is_some() {
                send(lua, TbcLfgRequest::ClearMore);
            }
            Ok(())
        })?,
    )?;
    globals.set(
        "SetLFGComment",
        lua.create_function(|lua, comment: Option<String>| {
            let comment = comment.unwrap_or_default();
            let mut state = lua.app_data_mut::<State>().unwrap();
            if state.comment != comment {
                state.comment = comment.clone();
                drop(state);
                send(lua, TbcLfgRequest::Comment(comment));
            }
            Ok(())
        })?,
    )?;
    globals.set(
        "CanSendLFGQuery",
        lua.create_function(|lua, (kind, row): (Option<u32>, Option<u32>)| {
            Ok(valid_query(lua, kind, row)?.is_some())
        })?,
    )?;
    globals.set(
        "LFGQuery",
        lua.create_function(|lua, (kind, row): (Option<u32>, Option<u32>)| {
            if let Some((choice, now)) = valid_query(lua, kind, row)? {
                lua.app_data_mut::<State>().unwrap().query = Some((choice, now));
                send(lua, TbcLfgRequest::Query(choice));
            }
            Ok(())
        })?,
    )?;
    globals.set(
        "GetNumLFGResults",
        lua.create_function(|lua, (kind, row): (Option<u32>, Option<u32>)| {
            let choice = activity(lua, kind, row);
            let state = lua.app_data_ref::<State>().unwrap();
            Ok(state
                .results
                .as_ref()
                .filter(|(key, _, _)| Some(*key) == choice)
                .map_or((0, 0), |(_, rows, total)| (rows.len(), *total)))
        })?,
    )?;
    globals.set(
        "GetLFGResults",
        lua.create_function(|lua, (kind, row, index): (Option<u32>, Option<u32>, u32)| {
            let choice = activity(lua, kind, row);
            let state = lua.app_data_ref::<State>().unwrap();
            let Some(row) = result_row(&state, choice, index) else {
                return Ok(MultiValue::new());
            };
            let Some(record) = state.names.get(&row.player.guid) else {
                return Ok(MultiValue::new());
            };
            let data = lua.app_data_ref::<TbcLfgEntries>();
            let mut values = MultiValue::from_vec(vec![
                string(lua, Some(&record.name))?,
                Value::Integer(row.player.level.into()),
                string(lua, state.zones.get(&row.zone).map(String::as_str))?,
                string(lua, Some(record.class.map_or("", |(name, _)| name)))?,
            ]);
            for criterion in row.criteria {
                values.push_back(string(
                    lua,
                    data.as_ref().and_then(|data| data.title(criterion)),
                )?);
            }
            values.push_back(string(lua, Some(&row.comment))?);
            values.push_back(Value::Integer(row.members.len() as i64));
            values.push_back(flag(row.looking_for_more));
            values.push_back(string(lua, record.class.map(|(_, file)| file))?);
            Ok(values)
        })?,
    )?;
    globals.set(
        "GetLFGPartyResults",
        lua.create_function(
            |lua, (kind, row, index, member): (Option<u32>, Option<u32>, u32, u32)| {
                let choice = activity(lua, kind, row);
                let state = lua.app_data_ref::<State>().unwrap();
                let player = member.checked_sub(1).and_then(|member| {
                    result_row(&state, choice, index)?
                        .members
                        .get(member as usize)
                });
                let Some(player) = player else {
                    return Ok(MultiValue::new());
                };
                let Some(record) = state.names.get(&player.guid) else {
                    return Ok(MultiValue::new());
                };
                Ok(MultiValue::from_vec(vec![
                    string(lua, Some(&record.name))?,
                    Value::Integer(player.level.into()),
                    string(lua, Some(record.class.map_or("", |(name, _)| name)))?,
                ]))
            },
        )?,
    )?;
    Ok(())
}

fn valid_query(
    lua: &Lua,
    kind: Option<u32>,
    row: Option<u32>,
) -> mlua::Result<Option<(TbcActivity, f64)>> {
    let Some(choice) = activity(lua, kind, row) else {
        return Ok(None);
    };
    let now = lua
        .globals()
        .get::<mlua::Function>("GetTime")?
        .call::<f64>(())?;
    let state = lua.app_data_ref::<State>().unwrap();
    Ok(state
        .query
        .filter(|(previous, sent)| *previous == choice && now - sent < 1.0)
        .is_none()
        .then_some((choice, now)))
}

fn result_row(state: &State, choice: Option<TbcActivity>, index: u32) -> Option<&TbcLfgRow> {
    let (key, rows, _) = state.results.as_ref()?;
    if choice != Some(*key) {
        return None;
    }
    rows.get(index.checked_sub(1)? as usize)
}

pub(super) fn auto_fill(lua: &Lua, enabled: bool) {
    lua.app_data_mut::<State>().unwrap().auto_fill = enabled;
}

impl UiScript {
    pub fn receive_tbc_lfg(
        &self,
        packet: TbcLfgPacket,
        name: impl Fn(u64) -> Option<NameRecord>,
        zone: impl Fn(u32) -> Option<String>,
    ) -> Option<&'static str> {
        let mut state = self.lua().app_data_mut::<State>()?;
        match packet {
            TbcLfgPacket::Results {
                activity,
                rows,
                total,
            } => {
                if state.query.map(|(choice, _)| choice) != Some(activity) {
                    return None;
                }
                state.names.clear();
                state.zones.clear();
                for row in &rows {
                    if let Some(zone_name) = zone(row.zone) {
                        state.zones.insert(row.zone, zone_name);
                    }
                    for player in std::iter::once(&row.player).chain(&row.members) {
                        if let Some(player_name) = name(player.guid) {
                            state.names.insert(player.guid, player_name);
                        }
                    }
                }
                state.results = Some((activity, rows, total));
                Some("UPDATE_LFG_LIST")
            }
            TbcLfgPacket::Status {
                queued,
                group,
                more,
            } => {
                state.queued = queued;
                state.looking_for_group = group;
                state.more = more;
                Some("LFG_UPDATE")
            }
            TbcLfgPacket::More(more) => {
                state.more = more;
                Some("LFG_UPDATE")
            }
            TbcLfgPacket::Queued(queued) => {
                state.queued = queued;
                Some("LFG_UPDATE")
            }
            TbcLfgPacket::Group(group) => {
                state.group = group;
                Some("LFG_UPDATE")
            }
        }
    }

    pub fn tbc_lfg_name(&self, guid: u64, record: NameRecord) -> bool {
        let Some(mut state) = self.lua().app_data_mut::<State>() else {
            return false;
        };
        let Some((_, rows, _)) = &state.results else {
            return false;
        };
        if !rows.iter().any(|row| {
            row.player.guid == guid || row.members.iter().any(|member| member.guid == guid)
        }) {
            return false;
        }
        state.names.insert(guid, record);
        true
    }
}
