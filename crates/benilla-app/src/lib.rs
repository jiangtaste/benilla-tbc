//! Benilla TBC for macOS. [`run`] mounts the 2.4.3 (8606) archives from
//! `BENILLA_TBC_LOCAL_DATA` and opens the login screen. Setting `BENILLA_TBC_CHARACTER`
//! selects the local test workflow instead. The shared engine loads the world on entry
//! and releases it on logout.

// A player build's dead code is the seam working: with `--no-default-features` every symbol and
// re-export only an instrument uses goes unused, and a `cfg` per item would spread seam knowledge
// into gameplay modules. Dev builds warn normally.
#![cfg_attr(not(feature = "dev"), allow(dead_code, unused_imports))]

/// The realtime-audio allocation tripwire: in the dev build an allocation inside `sound::output`'s
/// `no_alloc` scopes (the output IO callback, the render pass) aborts the process; release builds
/// carry no wrapper. Not under `doctest`: rustdoc collects a `--release` run's doctests with debug
/// assertions on, against a release `assert_no_alloc` whose default `disable_release` drops the type.
#[cfg(all(debug_assertions, not(doctest)))]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

/// The release allocator, mimalloc: the frame's allocation churn (command queues, extract
/// buffers, per-system scratch) runs through thread-local heaps instead of the OS heap's
/// lock. `WOW_SYS_ALLOC` is not a switch: an allocator is chosen at link time.
#[cfg(all(not(debug_assertions), not(doctest)))]
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The main thread's stack reserve on Windows, which `crates/benilla/build.rs` links: the VM runs
/// there, and a self-pressing macro must end in Lua's C-call error, as 12340's does, before the
/// native stack does (it needs about 0.75 MiB at that limit; the PE default is 1 MiB).
pub const MAIN_THREAD_STACK: usize = 8 << 20;

mod account_data;
pub mod addon_harness;
mod area;
mod area_poi;
mod area_trigger;
#[cfg(feature = "dev")]
mod asset_churn;
mod aura_visual;
mod auto_combat;
mod bindings;
mod blob_shadow;
mod bowstring;
mod camera_shake;
#[cfg(feature = "dev")]
mod capture;
mod char_select;
mod chat_bubble;
mod chr_classes;
mod cinematic;
mod client_logs;
mod combat_log;
mod combat_text;
mod console;
mod crash;
mod creature_anim;
mod creature_type;
mod cursor;
mod cvars;
mod death;
#[cfg(feature = "dev")]
mod debug_panel;
/// The dev/player seam: the instrument groups and the boundary rule. Always compiled; what it holds
/// is not.
mod dev;
mod doodad_events;
mod entities;
mod fishing_line;
mod footprints;
mod fps_limit;
mod game_loop;
mod game_plugins;
mod go_anim;
mod go_difficulty;
mod go_templates;
#[cfg(feature = "dev")]
mod hover_log;
mod items;
mod loading_screen;
mod local_state;
mod locale_names;
mod login;
mod minimap;
mod nameplates;
mod names;
mod net;
mod npc_text;
mod pending_item_ops;
/// Ships in part (the FPS journal and the clocks it reads); the rest is `dev`.
mod perf;
mod pipe_warm;
mod player;
mod poi_marker;
mod portrait;
#[cfg(feature = "dev")]
mod preflight;
#[cfg(feature = "dev")]
mod probe_shield;
mod query_cache;
mod quest_markers;
mod raid_marks;
mod ranged_flex;
mod realm_select;
mod realmlist;
mod run_mode;
mod screen_fade;
mod screenshot;
mod script_calls;
mod shaders;

mod game_tip;
mod item_names;
mod opaque2d;
/// Where "the client is going down" is observed, in `Last`; every system that persists state on the
/// way out registers through it.
mod shutdown;
mod smart_rect;
mod sound;
/// The two talent spell-modifier tables (`SMSG_SET_FLAT_/PCT_SPELL_MODIFIER`) and the read that
/// puts them on a number.
mod spell;
/// The melee swing refusal's latch + 4 s repeat (`SMSG_ATTACKSWING_*`).
mod swing_refusal;
mod target;
#[cfg(test)]
pub(crate) mod test_support;
mod text_filter;
mod text_reshape;
mod textinput;
/// The scripted session, `WOW_TRAIN`: in a dev build and the PGO training build
/// (`scripts/pgo-train.sh`), never a player build.
#[cfg(any(feature = "dev", pgo_train))]
mod train;
mod transport;
mod tutorial;
mod ui_achievement;
mod ui_action;
mod ui_arena;
mod ui_arena_team;
mod ui_auction;
mod ui_aura;
mod ui_bank;
mod ui_barber;
mod ui_battlefield;
mod ui_battlefield_positions;
mod ui_battlefield_score;
mod ui_bind_confirm;
mod ui_binder;
mod ui_calendar;
mod ui_cast;
mod ui_char;
mod ui_chat;
mod ui_companion;
mod ui_currency;
mod ui_dialog_verbs;
mod ui_dressup;
mod ui_duel;
mod ui_focus;
mod ui_follow;
mod ui_gamma;
mod ui_glyph;
mod ui_gm_ticket;
mod ui_gossip;
mod ui_guild;
mod ui_guild_bank;
mod ui_honor;
mod ui_inspect;
mod ui_instance;
mod ui_item_text;
mod ui_items;
mod ui_layout;
mod ui_lfg;
mod ui_logout;
mod ui_loot;
mod ui_loot_roll;
mod ui_macro;
mod ui_mail;
mod ui_merchant;
mod ui_mirror;
mod ui_models;
mod ui_movie;
mod ui_notices;
mod ui_party;
mod ui_pass;
mod ui_pass_render;
mod ui_pet;
mod ui_pet_book;
mod ui_pet_doll;
mod ui_pet_stats;
mod ui_petition;
mod ui_quest;
mod ui_quest_log;
mod ui_quest_share;
mod ui_quest_watch;
mod ui_reputation;
mod ui_rune;
mod ui_saved;
mod ui_script;
mod ui_session;
mod ui_shapeshift;
mod ui_social;
mod ui_socket;
mod ui_spell_info;
mod ui_spellbook;
mod ui_stable;
mod ui_summon;
mod ui_tabard;
mod ui_talent;
mod ui_talent_wipe;
mod ui_taxi;
mod ui_text;
mod ui_threat;
mod ui_title;
mod ui_tooltip;
mod ui_totem;
mod ui_trade;
mod ui_tradeskill;
mod ui_trainer;
mod ui_transfer;
mod ui_unit;
mod ui_world_map;
mod unit_auras;
mod vehicle;
mod video;
mod vplates;
mod wdb;
mod weapon_trail;
mod world_backdrop;
mod world_state;
mod world_state_ui;

use bevy::prelude::*;

// A launcher stamps the build id at compile time and hands it to [`run`] or [`run_with`];
// re-exported so the `benilla` shim needs no bevy dependency of its own.
pub use benilla_world::build_id::BuildId;
/// The world viewer's entry point, the engine with no game attached, called by the
/// `benilla-worldview` shim.
pub use benilla_world::worldview::run as run_worldview;
pub use bevy::app::AppExit;
// A crate on top of benilla reads objects and interacts through these, with no protocol dependency.
pub use benilla_protocol::{messages::ObjectType, ObjectFields};
pub use net::Objects;
pub use target::Interact;

pub use benilla_protocol::world::{
    TbcImageCheck, TbcIntegrityFailed, TbcVerifiedImage, TbcWardenProvider, TbcWardenRefused,
    TbcWardenSession,
};

static TBC_IMAGE_CHECK: std::sync::OnceLock<Option<TbcImageCheck>> = std::sync::OnceLock::new();

/// Register the local image verifier before the first world connection.
pub fn install_tbc_image_check(check: TbcImageCheck) -> anyhow::Result<()> {
    TBC_IMAGE_CHECK
        .set(Some(check))
        .map_err(|_| anyhow::anyhow!("8606 image verifier selection is already locked"))
}

static TBC_WARDEN: std::sync::OnceLock<Option<Box<dyn TbcWardenProvider>>> =
    std::sync::OnceLock::new();

/// Register an authorized, statically linked 8606 provider before calling [`run`].
/// Once a world connection starts, the provider cannot be added or replaced.
/// Each subsequent connection obtains a fresh session from the same provider.
pub fn install_tbc_warden(provider: Box<dyn TbcWardenProvider>) -> anyhow::Result<()> {
    TBC_WARDEN
        .set(Some(provider))
        .map_err(|_| anyhow::anyhow!("8606 Warden provider selection is already locked"))
}

/// Builds and runs the client app. `build` is the launcher's compile-time git stamp, passed in as
/// data so the sha lives in the shim's fingerprint and a commit does not recompile this crate.
pub fn run(build: BuildId) -> AppExit {
    // The drop-in build always validates its own adjacent Data as 8606.
    let data_dir = if build.standalone {
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|root| root.join("Data")))
    } else {
        std::env::var_os("BENILLA_TBC_LOCAL_DATA")
            .filter(|path| !path.is_empty())
            .map(std::path::PathBuf::from)
    };
    if let Some(data_dir) = data_dir.as_deref() {
        let locale = std::env::var("BENILLA_TBC_LOCALE")
            .ok()
            .or_else(|| cvars::boot_cvar("locale"))
            .unwrap_or_else(|| "enUS".into());
        // The realm localizes NPC and item replies using the login locale.
        // Match the archive fallback even before the UI has been mounted.
        let locale = match benilla_formats::Chain::resolve_tbc_locale(data_dir, &locale) {
            Ok(installed) => installed,
            Err(err) => {
                eprintln!("Benilla TBC: check BENILLA_TBC_LOCAL_DATA ({err:#})");
                return AppExit::error();
            }
        };
        // A glue capture needs the 8606 assets and VM, without the auto-login world transition.
        if run_mode::dev_affordances() && std::env::var_os("WOW_PROBE_GLUE_SHOT").is_some() {
            return launch(
                build,
                None,
                Some(TbcStartup {
                    data_dir,
                    locale,
                    connection: None,
                    realm: None,
                    login: None,
                }),
            );
        }
        let login = match net::io::LocalTbcLogin::from_env() {
            Ok(login) => login,
            Err(err) => {
                eprintln!("8606 network configuration: {err:#}");
                return AppExit::error();
            }
        };
        if std::env::var_os("BENILLA_TBC_CHARACTER").is_none() {
            return launch(
                build,
                None,
                Some(TbcStartup {
                    data_dir,
                    locale,
                    connection: None,
                    realm: None,
                    login: Some(login),
                }),
            );
        }
        return match tbc_local_connection(login, locale) {
            Ok((connection, realm)) => launch(
                build,
                None,
                Some(TbcStartup {
                    data_dir,
                    locale,
                    connection: Some(connection),
                    realm: Some(realm),
                    login: None,
                }),
            ),
            Err(err) => {
                if let Some(reason) = net::io::warden_message(&err, locale) {
                    eprintln!("8606 local login: {reason}");
                } else {
                    eprintln!("8606 local login: {err:#}");
                }
                AppExit::error()
            }
        };
    }
    launch(build, None, None)
}

/// Connect to the configured 8606 realm with the same provider as the login screen.
fn tbc_local_connection(
    login: net::io::LocalTbcLogin,
    locale: &str,
) -> anyhow::Result<(TbcSceneConnection, benilla_protocol::RealmInfo)> {
    use anyhow::{ensure, Context};
    use benilla_protocol::messages;
    let user = std::env::var("BENILLA_TBC_USER").context("missing local test account")?;
    let pass = std::env::var("BENILLA_TBC_PASS").context("missing local test password")?;
    let name = std::env::var("BENILLA_TBC_CHARACTER").context("missing local test character")?;
    let existing_only = std::env::var_os("BENILLA_TBC_EXISTING_ONLY").is_some();
    let logon = benilla_protocol::logon_tbc(
        &login.auth.to_string(),
        &user,
        &pass,
        benilla_formats::packed_locale(locale),
        |_, _| Ok([0; 20]),
    )?;
    let realm = logon
        .realms
        .first()
        .context("local test realm list is empty")?;
    if existing_only {
        eprintln!("8606: account authenticated, realm list received");
    }
    let mut session = login
        .world(
            realm,
            &user,
            &logon.session_key,
            &mut |event| {
                use benilla_protocol::WorldConnectEvent;
                match event {
                    WorldConnectEvent::Connected if existing_only => {
                        eprintln!("8606: connected to world server")
                    }
                    WorldConnectEvent::Queued(Some(position)) => {
                        eprintln!("8606: login queue position {position}")
                    }
                    _ => {}
                }
            },
            &|| false,
        )
        .context("8606 world authentication")?;
    if existing_only {
        eprintln!("8606: world authenticated, requesting character list");
    }
    let mut roster = session.characters().context("8606 character list")?;
    if !roster.iter().any(|c| c.name.eq_ignore_ascii_case(&name)) {
        ensure!(
            !existing_only,
            "character not found, automatic creation disabled"
        );
        let reply = session.create_character(&messages::CharCreateReq {
            name: name.clone(),
            race: 1,
            class: 1,
            gender: 0,
            skin: 0,
            face: 0,
            hair_style: 0,
            hair_color: 0,
            facial_hair: 0,
        })?;
        roster = session.characters()?;
        ensure!(
            roster.iter().any(|c| c.name.eq_ignore_ascii_case(&name)),
            "8606 character creation returned {reply:#04x}"
        );
    }
    let character = roster
        .into_iter()
        .find(|c| c.name.eq_ignore_ascii_case(&name))
        .context("test character missing from roster")?;
    if existing_only {
        eprintln!("8606: existing character selected");
    }
    local_state::set_account(&user);
    Ok((TbcSceneConnection { session, character }, realm.clone()))
}

/// Start the shared engine with a plugin extension (`examples/extended_launcher.rs`).
/// Use [`run`] for the TBC login flow.
/// `extend` gets the client fully built and runs before the probe fleet, which sees what it adds.
pub fn run_with(build: BuildId, extend: impl FnOnce(&mut App)) -> AppExit {
    launch(build, Some(Box::new(extend)), None)
}

/// An authenticated 8606 session and the selected character for the world scene.
#[derive(Resource)]
pub struct TbcSceneConnection {
    pub session: benilla_protocol::world::TbcWorldEntry,
    pub character: benilla_protocol::Character,
}

struct TbcStartup<'a> {
    data_dir: &'a std::path::Path,
    locale: &'a str,
    connection: Option<TbcSceneConnection>,
    realm: Option<benilla_protocol::RealmInfo>,
    login: Option<net::io::LocalTbcLogin>,
}

/// Start the game scene with 8606 object updates and basic movement and melee commands.
/// The caller authenticates and selects a character first.
pub fn run_tbc_scene(
    build: BuildId,
    data_dir: &std::path::Path,
    locale: &str,
    connection: TbcSceneConnection,
) -> AppExit {
    launch(
        build,
        None,
        Some(TbcStartup {
            data_dir,
            locale,
            connection: Some(connection),
            realm: None,
            login: None,
        }),
    )
}

/// The state folder, `benilla-config/`, where a crate on top keeps its own files. `None` when
/// persistence is off (a capture run, or no executable path), and it may not exist yet. A dev
/// build resolves it from the launcher's folder, which [`run_with`] sets, so ask from `extend` or
/// a system, never before.
pub fn config_dir() -> Option<std::path::PathBuf> {
    local_state::home()
}

/// The addon folder, `Interface\AddOns\` under `benilla-config/` (or the install, for the drop-in
/// `Wow.exe`), where benilla finds addons and their art and fonts: an addon a crate on top ships
/// is written here. `None` and timing as [`config_dir`].
pub fn addons_dir() -> Option<std::path::PathBuf> {
    local_state::addons_dir()
}

/// What a crate on top of benilla adds to the built app ([`run_with`]).
type Extension<'a> = Box<dyn FnOnce(&mut App) + 'a>;

/// The one body behind [`run`] and [`run_with`], not generic, so a launcher compiles none of it.
fn launch(build: BuildId, extend: Option<Extension<'_>>, tbc: Option<TbcStartup<'_>>) -> AppExit {
    // `WOW_HOVER_LOG_REPORT=<csv>` and `WOW_CAPTURE=list` print and exit before any setup.
    if let Ok(path) = std::env::var("WOW_HOVER_LOG_REPORT") {
        dev::report_recorded_hover_log(&path);
        return AppExit::Success;
    }
    if std::env::var("WOW_CAPTURE").as_deref() == Ok("list") {
        dev::print_scenario_names();
        return AppExit::Success;
    }
    // `WOW_PROBE=list` likewise prints the probe environment registry.
    if std::env::var("WOW_PROBE").as_deref() == Ok("list") {
        dev::print_probe_vars();
        return AppExit::Success;
    }

    // Only run_with extensions own their installation lookup. Unattended
    // launches need 8606 assets too, except for the reports above.
    if tbc.is_none() && extend.is_none() {
        eprintln!("Benilla TBC: set BENILLA_TBC_LOCAL_DATA to your 2.4.3 (8606) Data directory.");
        return AppExit::error();
    }

    // Every line that names the build says whether a crate on top extended it.
    let build = BuildId {
        extended: extend.is_some() || tbc.is_some(),
        ..build
    };

    // A dev build's install, state folder and probe identity resolve from the launcher's folder,
    // so a crate on top of benilla keeps them in its own and not in cargo's checkout of benilla.
    benilla_formats::set_project_folder(build.project_dir);

    // A drop-in `Wow.exe` is its install's own client: it reads `<exe dir>/Data` and nothing else,
    // and refuses to start without one rather than run on some other install.
    if build.standalone {
        let root = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(std::path::Path::to_path_buf));
        let Some(root) = root.filter(|r| r.join("Data").is_dir()) else {
            eprintln!(
                "benilla: this is the standalone build, which replaces Wow.exe: put it in the WoW \
                 folder, beside Data/ (no Data/ next to {:?})",
                std::env::current_exe().ok()
            );
            return AppExit::error();
        };
        benilla_formats::set_drop_in_install(&root);
    }

    // From here a panic leaves `Errors\<YYYY-MM-DD HH.MM.SS> Crash.txt`; armed before the
    // `App` exists, so a panic while plugins build is reported too.
    crash::install(build);
    client_logs::write_cpu_log();

    let mut app = App::new();
    // The panel footer and the build banner read the stamp back.
    app.insert_resource(build);
    // Static-scene transform tracking pinned on: the default threshold re-decides every frame with
    // two full scans of the rows the tracking exists to skip, and this scene is static-heavy. It
    // costs more only when most rows move in one frame (a load burst into a near-empty world).
    app.insert_resource(bevy::transform::systems::StaticTransformOptimizations::enabled());
    // Update runs single-threaded: most per-frame Update systems are non-Send (mlua's `UiScript`,
    // kira's audio handles) and serialize through the multi-threaded executor anyway, so its
    // dispatch is pure overhead (measured faster, tails flat). `WOW_MT_UPDATE=1` restores it.
    if std::env::var_os("WOW_MT_UPDATE").is_none() {
        app.edit_schedule(Update, |s| {
            s.set_executor_kind(bevy::ecs::schedule::ExecutorKind::SingleThreaded);
        });
    }
    // PostUpdate stays multi-threaded by default: in dense cities (e.g. Dalaran, ~13k entities)
    // parallel transform/visibility/rig propagation cuts PostUpdate from ~2.75 ms to ~2.25 ms.
    // `WOW_ST_POSTUPDATE=1` forces single-threaded PostUpdate for diagnostics.
    if std::env::var_os("WOW_ST_POSTUPDATE").is_some() {
        app.edit_schedule(PostUpdate, |s| {
            s.set_executor_kind(bevy::ecs::schedule::ExecutorKind::SingleThreaded);
        });
        println!("executor: PostUpdate -> single-threaded (WOW_ST_POSTUPDATE=1)");
    }
    // PreUpdate as well: its systems sum to ~0.01 ms a frame at Northshire Abbey, under ~0.2 ms of
    // multi-threaded dispatch; single-threaded measured 0.22 -> 0.13 ms, and the frame 6.8 -> 6.3 ms
    // in interleaved runs. `WOW_MT_PREUPDATE=1` restores it.
    if std::env::var_os("WOW_MT_PREUPDATE").is_none() {
        app.edit_schedule(PreUpdate, |s| {
            s.set_executor_kind(bevy::ecs::schedule::ExecutorKind::SingleThreaded);
        });
    }
    if std::env::var_os("WOW_MT_FIXED").is_none() {
        let single = |s: &mut Schedule| {
            s.set_executor_kind(bevy::ecs::schedule::ExecutorKind::SingleThreaded);
        };
        app.edit_schedule(FixedFirst, single)
            .edit_schedule(FixedPreUpdate, single)
            .edit_schedule(FixedUpdate, single)
            .edit_schedule(FixedPostUpdate, single)
            .edit_schedule(FixedLast, single);
    }
    // The build banner ships in every build: which build produced a log is the first thing a report
    // from another machine must establish.
    app.add_systems(Startup, benilla_world::build_id::banner);

    // With `$WOW_CAPTURE` set the app runs a deterministic, server-less capture (net off, so no
    // NPCs stream in) and exits.
    let capturing = run_mode::scenario_active();
    // Every instrumented run, captures and live probes, opens in the background so it never takes
    // over a person's screen; `WOW_BG` overrides.
    let background = benilla_world::bgwin::background_run();
    if capturing {
        // Ground clutter scatters with per-run randomness, so captures turn it off for byte-stable
        // baselines; set before plugins build so `ClutterConfig::from_env` reads it. The frame
        // clock, frozen in `capture`, is the other source of drift.
        std::env::set_var("WOW_CLUTTER_DENSITY", "0");
        // Anim-LOD park/wake (`creature_anim::lod::gate_rig_animation`) hangs on asset-load timing,
        // which the frozen clock does not control, so captures turn it off unless overridden. A rig
        // in frame should never be parked, so the shot keeps its subject.
        if std::env::var("WOW_NO_ANIM_LOD").is_err() {
            std::env::set_var("WOW_NO_ANIM_LOD", "1");
        }
    }

    // The `mpq://` source must be registered before `AssetPlugin` (in `DefaultPlugins`) builds. The
    // TBC launcher supplies the validated Data directory. Engine tools use their own resolver.
    let tbc_assets = tbc.is_some();
    let tbc_scene = tbc
        .as_ref()
        .is_some_and(|startup| startup.connection.is_some());
    if let Some(TbcStartup {
        data_dir,
        locale,
        connection,
        realm,
        login,
    }) = tbc
    {
        if let Err(e) = benilla_assets::register_tbc_mpq_source(&mut app, data_dir, locale) {
            eprintln!("benilla-assets: 8606 source unavailable ({e:#})");
            return AppExit::error();
        }
        let chain = app
            .world()
            .resource::<benilla_assets::SharedChain>()
            .0
            .clone();
        let locale = benilla_formats::boot_mounted_locale(chain.locale());
        benilla_ui::locale::set(locale.index, &locale.existing);
        locale_names::boot(locale, Some(&chain));
        ui_script::set_tbc_reference_chain(chain, data_dir);
        if let Some(login) = login.filter(|_| !capturing) {
            app.insert_resource(realmlist::Realmlist::pinned(login.auth.to_string()));
            app.insert_resource(login);
        }
        let mut data = account_data::AccountData::local_files_only();
        if let Some(connection) = connection {
            app.add_systems(PreStartup, ui_script::initialize_preselected_game);
            app.insert_resource(char_select::Roster::preselected(
                connection.character.clone(),
                realm,
            ));
            // The 8606 session has no account-data exchange with the UI. Make the
            // bindings and other locally stored settings available at world entry.
            let account_dir = local_state::account().and_then(|a| local_state::account_dir(&a));
            data.initialize(true, account_dir);
            app.insert_resource(connection);
        }
        app.insert_resource(data);
    } else {
        // The locale CVar has to be set before the default archive source opens.
        let locale = benilla_formats::boot_locale(cvars::boot_cvar("locale").as_deref());
        benilla_ui::locale::set(locale.index, &locale.existing);
        locale_names::boot(locale, None);
        match benilla_formats::wow_data() {
            Some(data_dir) => {
                if let Err(e) = benilla_assets::register_mpq_source(&mut app, &data_dir) {
                    eprintln!("benilla-assets: mpq:// source unavailable ({e:#})");
                }
            }
            None => eprintln!(
                "benilla: no WoW install found — looked in {:?}",
                benilla_formats::candidates()
            ),
        }
    }

    // No `game://` source: the five UI shaders are compiled in by `crate::shaders`
    // (`embedded://benilla_app/shaders/…`), so no build-machine path reaches the binary.

    app.add_plugins(benilla_world::boot::tuned_default_plugins(Window {
        title: if tbc_assets {
            "World of Warcraft".into()
        } else {
            "benilla".into()
        },
        // Born in the player's display mode (`gxWindow` read straight off `Config.wtf`) rather
        // than flipped into it at `Startup`, which would flash on every launch and, under
        // gamescope, spend the first second in the input state fullscreen is meant to end.
        // Instrumented runs stay windowed (`video::windowed_env`).
        mode: video::boot_window_mode(),
        resolution: video::at_requested_dpi(
            // `$WOW_WIN=WxH` (logical px) overrides the size. FFXGlow's blur is pinned in
            // texels, so thin bright features self-amplify at high resolution; matching the
            // reference's pixel density (`WOW_WIN=512x288` on a 2× display is 1024×576)
            // isolates that term.
            video::requested_window_size()
                // A run that reads no pixels gets a small window: it is held `AlwaysOnTop`
                // against the occlusion throttle (`capture::ProbeFocusPlugin`), and small and
                // cornered keeps it out of the way. Pixel runs keep the full size.
                .unwrap_or(if benilla_world::bgwin::no_pixel_run() {
                    UVec2::new(640, 360)
                } else {
                    // The player's `gxResolution`; `bevy_winit` ignores it while fullscreen.
                    video::boot_windowed_size()
                })
                .into(),
        ),
        // `$WOW_NOVSYNC=1` uncaps presentation from boot so a headless FPS-journal run measures
        // frame cost, not the vsync ceiling; otherwise the player's `gxVSync` takes over from
        // `Startup` ([`crate::video`]).
        present_mode: video::present_mode(!video::novsync_env()),
        // `gxTripleBuffer`'s frames in flight from birth; `video` re-asserts it at each restart.
        desired_maximum_frame_latency: video::boot_frame_latency(),
        // A background run opens unfocused, so it cannot take keystrokes meant for another app, and
        // is born `AlwaysOnBottom` (`kCGNormalWindowLevel - 1`), so winit's two raises before the
        // first frame cannot flash it on top. `BgWinPlugin` promotes it to Normal once the launch
        // settles, so it can still be raised.
        focused: !background,
        // Shown once fitted to the monitor (`video::BootReveal`), never at the OS's default spot
        // and size, unpainted.
        visible: false,
        window_level: if background {
            bevy::window::WindowLevel::AlwaysOnBottom
        } else {
            bevy::window::WindowLevel::Normal
        },
        ..default()
    }))
    .add_plugins(benilla_world::thread_qos::ThreadQosPlugin)
    // Undoes winit's forced macOS app activation for background runs; the window-side half is the
    // `Window` above.
    .add_plugins(benilla_world::bgwin::BgWinPlugin)
    // macOS `Cmd+Q` goes straight to `terminate:`, which never runs another frame, so the session
    // was never written; re-pointed at the window close, which [`shutdown`] sees.
    .add_plugins(benilla_world::mac_quit::MacQuitPlugin)
    // The engine as one group; `world_plugins.rs` has its load-bearing ordering edges and what it
    // leaves out (`pipe_warm`).
    .add_plugins(benilla_world::world_plugins::WorldPlugins)
    // The instruments, which the engine group does not carry; `--no-default-features` compiles them
    // all out (see `dev.rs`).
    .add_plugins(dev::DevToolsPlugin)
    // The FPS journal ships: `/console fpsJournal 1` appends a per-second row of position, frame
    // cost and the GPU's per-pass split to `benilla-config/Diagnostics/fps-journal.csv`;
    // `WOW_FPS_JOURNAL=<csv>` is the harness lever.
    .add_plugins(perf::FpsJournalPlugin)
    // The game as one group on top of the engine; `game_plugins.rs` has its members, its
    // load-bearing ordering edges and the test that builds it headless.
    .add_plugins(game_plugins::GamePlugins {
        connect: !capturing && !tbc_assets,
        start: if tbc_scene {
            char_select::ClientState::InWorld
        } else {
            run_mode::start_state()
        },
    });

    // benilla-assets' loaders go into the live `AssetServer`, so they register after `AssetPlugin`.
    benilla_assets::register_asset_loaders(&mut app);

    // The frame's four other schedules as well: `First`, `StateTransition`, `SpawnScene` and `Last`
    // hold a few dozen systems of a few µs each, and the main thread parked while the pool ran
    // them. Single-threaded measured 3.66 -> 3.55 ms of main thread on an empty map and 7.52 -> 7.41
    // at Dalaran.
    // `WOW_MT_FRAME_EDGES=1` restores it. Set here, once the plugins that own the schedules have
    // built.
    if std::env::var_os("WOW_MT_FRAME_EDGES").is_none() {
        let single = |s: &mut Schedule| {
            s.set_executor_kind(bevy::ecs::schedule::ExecutorKind::SingleThreaded);
        };
        app.edit_schedule(First, single)
            .edit_schedule(StateTransition, single)
            .edit_schedule(bevy::app::SpawnScene, single)
            .edit_schedule(Last, single);
    }

    // `ExtractSchedule` runs single-threaded on non-Windows where single-threaded measured faster
    // (`WOW_MT_EXTRACT=1` restores MT). On Windows, multi-threaded `ExtractSchedule` measured
    // ~0.25 ms/f faster in crowded Dalaran (`WOW_ST_EXTRACT=1` forces ST).
    //
    // `Render` stays multi-threaded: under pipelined rendering that executor is also bevy's route
    // for non-Send systems to the main thread, and `create_surfaces` needs it because macOS makes a
    // Metal layer only on the UI thread (the single-threaded executor panics at startup).
    //
    // Set here because the render sub-app exists only once the plugin chain has built.
    let single_extract = if cfg!(target_os = "windows") {
        std::env::var_os("WOW_ST_EXTRACT").is_some()
    } else {
        std::env::var_os("WOW_MT_EXTRACT").is_none()
    };
    if single_extract {
        if let Some(render_app) = app.get_sub_app_mut(bevy::render::RenderApp) {
            render_app.edit_schedule(bevy::render::ExtractSchedule, |s| {
                s.set_executor_kind(bevy::ecs::schedule::ExecutorKind::SingleThreaded);
            });
            println!("executor: ExtractSchedule -> single-threaded (WOW_MT_EXTRACT=1 for MT)");
        } else {
            // A missing sub-app would silently flip nothing.
            eprintln!("executor: no render app — ExtractSchedule flip NOT applied");
        }
    }

    // A crate on top of benilla adds its plugins here ([`run_with`]).
    if let Some(extend) = extend {
        extend(&mut app);
    }

    // The probe fleet, last so it observes the fully-built app; compiled out by
    // `--no-default-features`.
    app.add_plugins(dev::DevProbesPlugin);

    // Returns the app's exit status: a failed capture sets `AppExit::error()`
    // (`capture::drive_capture`), which must not exit 0 with no PNG on disk.
    app.run()
}
