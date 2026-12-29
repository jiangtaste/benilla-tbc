//! Area triggers: notice the player entering an `AreaTrigger.dbc` volume and send
//! `CMSG_AREATRIGGER`; the server decides what the trigger does.
//!
//! The reference's check (`0x6dbe30`, containment `0x6ce140`) runs on a 100 ms timer: only the
//! current map's rows are candidates (`0x6d2f70`); while the player is still inside the latched
//! trigger nothing is sent; once they leave, the first containing row in file order is latched
//! and sent, a `MSG_MOVE_HEARTBEAT` first; a map change clears the latch. So a portal fires once
//! per entry, and a portal's destination is authored outside the return trigger, so a round trip
//! is not a loop.
//!
//! In TBC a thin door can fit between samples. Check short continuous motion against
//! oriented boxes as well, reporting the live pose before the request. CMaNGOS checks
//! this pose with a 5 yard tolerance.
//!
//! A GM teleport straight into a volume sends this in the same instant as the teleport ack, and
//! the server may test it against the pre-teleport position and ignore it; the latch does not
//! retry. Probe by moving into the volume instead.

use benilla_assets::coords::bevy_to_wow;
use benilla_formats::{AreaTriggerCatalog, AreaTriggerRow};
use bevy::prelude::*;

use crate::net::{ClientCommand, NetCommands};
use crate::player::Player;
use benilla_assets::{AssetSet, LockRecover, WorldAssets};
use benilla_world::schedule::WorldStage;
use benilla_world::world_map::CurrentMap;

/// The `AreaTrigger.dbc` catalog, bucketed by map; absent when the data did not load.
#[derive(Resource)]
pub(crate) struct AreaTriggers(pub(crate) AreaTriggerCatalog);

/// The latched trigger and its map: the reference's current-trigger pointer (`0xc9d330`), cleared
/// on a map change and kept across a same-map reconnect, as the reference does.
#[derive(Resource, Default)]
pub(crate) struct InsideTrigger(Option<(u32, u32)>);

impl InsideTrigger {
    /// One check in the reference's order (`0x6dbe30`): nothing while still inside the latched
    /// volume, else latch and return the first trigger on this map containing `p`.
    fn step(&mut self, triggers: &AreaTriggerCatalog, map_id: u32, p: [f32; 3]) -> Option<u32> {
        if let Some((latched_map, id)) = self.0 {
            let still_in = latched_map == map_id
                && triggers
                    .on_map(map_id)
                    .iter()
                    .find(|t| t.id == id)
                    .is_some_and(|t| t.contains(p));
            if still_in {
                return None;
            }
            self.0 = None;
        }
        let entered = triggers.first_containing(map_id, p)?;
        self.0 = Some((map_id, entered.id));
        Some(entered.id)
    }
}

pub(crate) struct AreaTriggerPlugin;

impl Plugin for AreaTriggerPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<InsideTrigger>()
            .add_systems(Startup, load_area_triggers.after(AssetSet::Open))
            // After Input has moved the avatar, so the position tested is the one the movement
            // stream reports, which the server re-checks the claim against.
            .add_systems(
                Update,
                check_area_triggers
                    .in_set(WorldStage::Stream)
                    .in_set(crate::char_select::InWorldGated),
            );
    }
}

fn load_area_triggers(mut commands: Commands, assets: Option<Res<WorldAssets>>) {
    let Some(assets) = assets else { return };
    let mut chain = assets.chain.lock_recover();
    match benilla_formats::load_area_trigger_catalog(&mut chain) {
        Ok(cat) => {
            info!("area_trigger: {} triggers", cat.len());
            commands.insert_resource(AreaTriggers(cat));
        }
        Err(e) => warn!("area_trigger: AreaTrigger.dbc failed to load: {e:#}"),
    }
}

/// The check's period: the reference re-arms its timer for 100 ms on each run (`0x6dbe42`).
const CHECK_INTERVAL: f32 = 0.1;

/// Intersect the open box with the segment in its local frame. Starting inside
/// means we are leaving, not entering. A tangent never enters the interior.
fn crosses_box(row: &AreaTriggerRow, from: Vec3, to: Vec3) -> bool {
    if row.radius != 0.0 || row.contains(from.to_array()) {
        return false;
    }
    let local = Quat::from_rotation_z(-row.box_yaw);
    let a = local * (from - Vec3::from(row.position));
    let d = local * (to - from);
    let mut enter = 0.0_f32;
    let mut exit = 1.0_f32;
    for axis in 0..3 {
        let half = row.box_size[axis] * 0.5;
        if half <= 0.0 {
            return false;
        }
        if d[axis].abs() < f32::EPSILON {
            if a[axis].abs() >= half {
                return false;
            }
            continue;
        }
        let lo = (-half - a[axis]) / d[axis];
        let hi = (half - a[axis]) / d[axis];
        enter = enter.max(lo.min(hi));
        exit = exit.min(lo.max(hi));
        if enter >= exit {
            return false;
        }
    }
    true
}

/// The 100 ms check (`0x6dbe30`).
fn check_area_triggers(
    triggers: Option<Res<AreaTriggers>>,
    map: Option<Res<CurrentMap>>,
    mut player: ResMut<Player>,
    mut inside: ResMut<InsideTrigger>,
    net: Res<NetCommands>,
    time: Res<Time>,
    mut next_check: Local<f32>,
    mut previous: Local<Option<(u32, f32, Vec3)>>,
) {
    let (Some(triggers), Some(map)) = (triggers, map) else {
        *previous = None;
        return;
    };
    // Before the server has placed us, `pos` is not a server position.
    if !player.active {
        *previous = None;
        return;
    }
    let now = time.elapsed_secs();
    if now < *next_check {
        return;
    }
    *next_check = now + CHECK_INTERVAL;
    let here = bevy_to_wow(player.pos);
    let to = Vec3::from(here);
    let last = previous.replace((map.0, now, to));
    let entered = inside.step(&triggers.0, map.0, here).or_else(|| {
        let (id, time, from) = last?;
        // Never sweep a map change, a long stall or a large relocation.
        if inside.0.is_some() || id != map.0 || now - time > 0.25 || from.distance_squared(to) > 9.0
        {
            return None;
        }
        let row = triggers
            .0
            .on_map(id)
            .iter()
            .find(|row| crosses_box(row, from, to))?;
        inside.0 = Some((id, row.id));
        info!("area_trigger: crossed {} between samples", row.id);
        Some(row.id)
    });
    let Some(trigger_id) = entered else {
        return;
    };
    // The server tests the claim against our last report, so report here first (`0x6dbf8e`).
    crate::player::heartbeat_now(&net.0, &mut player, now);
    let _ = net.0.send(ClientCommand::AreaTrigger { trigger_id });
    // At `info`: entries are rare, and this line tells whether the client saw the volume at all.
    info!(
        "area_trigger: entered {trigger_id} on map {} at [{:.2}, {:.2}, {:.2}]",
        map.0, here[0], here[1], here[2]
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jump_through_rotated_window_between_samples() {
        let window = AreaTriggerRow {
            id: 3528,
            map_id: 0,
            position: [-7510.87, -1035.87, 182.952],
            radius: 0.,
            box_size: [3.833, 0.3611, 2.056],
            box_yaw: 0.7156,
        };
        let a = Vec3::new(-7510.68, -1036.03, 182.55);
        let b = Vec3::new(-7511.04, -1035.61, 182.55);
        assert!(!window.contains(a.to_array()) && !window.contains(b.to_array()));
        assert!(crosses_box(&window, a, b));
        assert!(crosses_box(&window, b, a));
        assert!(!crosses_box(&window, a - Vec3::Z, b - Vec3::Z));
        assert!(!crosses_box(&window, Vec3::from(window.position), b));
        assert!(!crosses_box(&window, a, a));
    }

    fn real_catalog() -> Option<AreaTriggerCatalog> {
        let data = benilla_formats::wow_data_or_skip!(None);
        let mut chain = benilla_formats::open_chain(&data).expect("open chain");
        Some(benilla_formats::load_area_trigger_catalog(&mut chain).expect("AreaTrigger.dbc"))
    }

    /// The state machine over the real table: the Darnassus portal pair and the Southshore inn's
    /// box trigger. Skips without client data.
    #[test]
    fn a_trigger_fires_once_per_entry_and_re_arms_on_leaving() {
        let Some(cat) = real_catalog() else { return };
        let mut inside = InsideTrigger::default();

        // Rut'theran Village's portal (542, a 10 yd sphere).
        let ruttheran = [8799.41, 969.787, 30.2409];
        assert_eq!(inside.step(&cat, 1, ruttheran), Some(542));
        assert_eq!(
            inside.step(&cat, 1, ruttheran),
            None,
            "standing in a portal must not re-report it — that is the teleport loop"
        );

        // The Darnassus landing spot lies outside the return trigger (527, 10 yd), 17.2 yd from
        // its centre: nothing fires and the latch re-arms.
        let darnassus_arrival = [9946.25, 2612.97, 1316.49];
        assert_eq!(inside.step(&cat, 1, darnassus_arrival), None);

        assert_eq!(inside.step(&cat, 1, [9947.48, 2630.04, 1318.6]), Some(527));

        // The Southshore inn's box trigger (708) on map 0 fires while one is latched on map 1.
        assert_eq!(
            inside.step(&cat, 0, [-854.547, -576.314, 18.4659]),
            Some(708)
        );
        assert_eq!(inside.step(&cat, 0, [-854.593, -576.207, 18.5563]), None);

        // The Deadmines entrance (78), an instance portal: a 7 yd sphere on map 0.
        assert_eq!(inside.step(&cat, 0, [-11208.5, 1685.34, 25.7612]), Some(78));
    }

    #[test]
    fn open_ground_and_unknown_maps_are_silent() {
        let Some(cat) = real_catalog() else { return };
        let mut inside = InsideTrigger::default();
        assert_eq!(inside.step(&cat, 0, [0.0, 0.0, 0.0]), None);
        assert_eq!(inside.step(&cat, 9999, [8799.41, 969.787, 30.2409]), None);
    }

    /// The Stockades door (101), a box under 5 yd deep: the frame a run first lands inside it, the
    /// last 500 ms heartbeat is still outside, so the check reports the live pose before the claim
    /// the server tests against it. Skips without client data.
    #[test]
    fn the_stockades_claim_goes_out_behind_a_heartbeat_from_inside_the_door() {
        use bevy::ecs::system::RunSystemOnce;
        let Some(cat) = real_catalog() else { return };

        // A live walk-in: the last scheduled heartbeat and the frame the check fired.
        let last_heartbeat = [-8765.55, 845.69, 87.83];
        let entered = [-8763.73, 847.11, 86.97];
        let door = *cat.get(101).expect("trigger 101 (Stockades entrance)");
        assert!(!door.contains(last_heartbeat), "{door:?}");
        assert!(door.contains(entered), "{door:?}");

        let (tx, rx) = crossbeam_channel::unbounded();
        let mut world = World::new();
        world.insert_resource(AreaTriggers(cat));
        world.insert_resource(CurrentMap(0));
        world.insert_resource(InsideTrigger::default());
        world.insert_resource(NetCommands(tx));
        world.insert_resource(Time::<()>::default());
        let mut player = Player::default();
        player.active = true;
        player.pos = benilla_assets::coords::wow_to_bevy(entered);
        world.insert_resource(player);
        world
            .run_system_once(check_area_triggers)
            .expect("run_system_once");

        match rx.try_recv().expect("a heartbeat goes first") {
            ClientCommand::Move {
                kind: crate::net::MoveKind::Heartbeat,
                pos,
                ..
            } => {
                let d = (0..3)
                    .map(|i| (pos[i] - entered[i]).abs())
                    .fold(0.0, f32::max);
                assert!(d < 1e-3, "the heartbeat reports the live pose: {pos:?}");
            }
            other => panic!("expected a heartbeat, got {other:?}"),
        }
        match rx.try_recv().expect("then the claim") {
            ClientCommand::AreaTrigger { trigger_id } => assert_eq!(trigger_id, 101),
            other => panic!("expected CMSG_AREATRIGGER, got {other:?}"),
        }
        assert!(rx.try_recv().is_err());
    }
}
