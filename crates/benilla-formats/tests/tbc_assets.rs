use std::path::PathBuf;

use benilla_formats::{blp_to_rgba, parse_m2_animations, parse_m2_render_submeshes, read_m2};
use benilla_formats::{
    load_map_catalog, load_tile_mesh_with, Chain, LightCatalog, MapTiles, TerrainLiquid,
};
use benilla_m2::{parse_tbc_animation, parse_tbc_geometry};

// The older test-only setting remains an explicit override for separate zhCN fixtures.
fn tbc_data() -> Option<PathBuf> {
    let data = std::env::var_os("BENILLA_TBC_DATA")
        .or_else(|| std::env::var_os("BENILLA_TBC_LOCAL_DATA"))
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    if data.is_none() {
        eprintln!("Skipping 8606 asset test: set BENILLA_TBC_LOCAL_DATA to a zhCN Data folder.");
    }
    data
}

#[test]
fn tbc_chinese_map_and_model_data() {
    let Some(data) = tbc_data() else { return };
    let mut chain = Chain::open_tbc(&data, "zhCN").expect("open 8606 patch chain");
    let maps = load_map_catalog(&mut chain).expect("parse 8606 Map.dbc");
    assert_eq!(maps.len(), 83);
    assert_eq!(maps.directory(0), Some("Azeroth"));
    assert_eq!(maps.name(0), Some("东部王国"));
    assert_eq!(maps.loading_screen_id(0), Some(4));
    assert_eq!(maps.directory(530), Some("Expansion01"));
    assert_eq!(maps.name(530), Some("外域"));
    assert_eq!(maps.expansion(530), 1);
    assert_eq!(maps.max_players(489), 10);
    assert!(!maps.has_dynamic_difficulty(489));
    let azeroth = maps.directory(0).unwrap();
    let tiles = MapTiles::load(&mut chain, azeroth).expect("read Azeroth's WDT");
    let [(x, y)] = tiles.existing_in_radius(-8949.0, -132.0, 0)[..] else {
        panic!("Northshire should occupy an existing terrain tile");
    };
    let terrain = load_tile_mesh_with(&mut chain, &TerrainLiquid::default(), azeroth, x, y)
        .expect("mesh Northshire terrain geometry");
    assert!(terrain.vertex_count() > 0);

    let creatures =
        benilla_formats::load_creature_catalog(&mut chain).expect("8606 creature displays");
    let human = creatures.model(49).expect("human display model");
    assert!(human
        .model_path
        .to_ascii_lowercase()
        .ends_with("humanmale.mdx"));
    assert!(human.collision_height > 0.0);
    let objects =
        benilla_formats::load_gameobject_catalog(&mut chain).expect("8606 object displays");
    let sign = objects.model_path(22).expect("wooden signpost model");
    assert!(sign
        .to_ascii_lowercase()
        .ends_with("woodsignpointerworn01.mdx"));
    assert!(objects.geo_boxes().contains_key(&22));
    let sections = benilla_formats::CharSections::load(&mut chain).expect("8606 character skins");
    let skin = sections.skin_texture(1, 0, 0).expect("human base skin");
    assert!(skin.ends_with("HumanMaleSkin00_00.blp"), "{skin}");
    assert!(chain.read(skin).is_ok());

    let lights = LightCatalog::load(&mut chain).expect("read the complete 8606 lighting catalog");
    for (map, position) in [(0, [-8949.0, -132.0, 83.5]), (530, [-248.0, 965.0, 84.0])] {
        let noon = lights.sample(map, position, 1440, false);
        let midnight = lights.sample(map, position, 0, false);
        if map == 0 {
            assert_ne!(
                noon.sun_diffuse, midnight.sun_diffuse,
                "Elwynn's day/night cycle"
            );
        }
        assert_ne!(
            noon.sun_diffuse,
            benilla_formats::Atmosphere::DEFAULT.sun_diffuse
        );
        assert!(noon.fog_end.is_finite() && noon.fog_end > 0.0, "map {map}");
    }

    for path in [
        "Character/Human/Male/HumanMale.m2",
        "Character/Orc/Female/OrcFemale.m2",
        "Character/Draenei/Male/DraeneiMale.m2",
    ] {
        let bytes = chain.read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let model = parse_tbc_geometry(&bytes).unwrap_or_else(|e| panic!("{path}: {e}"));
        assert!(!model.vertices.is_empty(), "{path}");
        assert!(!model.skin.triangles().is_empty(), "{path}");
        assert!(!model.skin.batches().is_empty(), "{path}");
        assert!(
            model.vertices.iter().all(|vertex| {
                let p = vertex.position;
                p.x.is_finite() && p.y.is_finite() && p.z.is_finite()
            }),
            "{path}"
        );
        assert!(parse_tbc_geometry(&bytes[..80]).is_err(), "{path}");
        let animation = parse_tbc_animation(&bytes).unwrap_or_else(|e| panic!("{path}: {e}"));
        assert!(animation
            .sequences
            .iter()
            .any(|sequence| sequence.end > sequence.start));
        assert!(animation
            .bones
            .iter()
            .any(|bone| !bone.rotation.keys.is_empty()));
    }
    let human =
        read_m2(&chain, "Character/Human/Male/HumanMale.m2").expect("load the 8606 human model");
    assert_eq!(human.sequences[human.sequence_slot(5).unwrap()].id, 5);
    let clips = parse_m2_animations(&human);
    assert!(clips
        .iter()
        .any(|clip| clip.anim_id == 5 && !clip.bones.is_empty()));
    assert!(human
        .event_markers
        .iter()
        .any(|marker| &marker.ident == b"$HIT"));
    let model =
        read_m2(&chain, "Creature/VoidWalker/VoidWalker.m2").expect("load the 8606 voidwalker");
    let parts = parse_m2_render_submeshes(&model, "", &[]).expect("prepare draw batches");
    assert!(parts.iter().any(|part| !part.indices.is_empty()));
    assert!(parts.iter().any(|part| part.texture.is_some()));
    assert!(parts.iter().any(|part| part.alpha_anim.is_some()));
    let texture_path = parts
        .iter()
        .find_map(|part| part.texture.as_deref())
        .unwrap();
    let texture = chain
        .read(texture_path)
        .expect("load a material texture through the 8606 MPQs");
    let (width, height, rgba) = blp_to_rgba(&texture).expect("decode the 8606 material texture");
    assert_eq!(rgba.len(), width as usize * height as usize * 4);

    let path = "World/Generic/Human/Passive Doodads/Braziers/HumanBrazierMagic.m2";
    let fire = read_m2(&chain, path).expect("load a 8606 brazier particle model");
    let emitters = benilla_formats::parse_m2_particle_emitters(&fire).expect("read 8606 emitters");
    assert_eq!(emitters.len(), 2);
    let flame = &emitters[0];
    assert!(flame.timing.emitting(None, 0.0, 0.0));
    assert!(flame.timing.rate(None, 0.0, 0.0) > 0.0);
    assert!(chain.read(flame.texture.as_ref().unwrap()).is_ok());
    let newborn = flame.over_life.sample(0.0);
    let fading = flame.over_life.sample(0.95);
    assert!(newborn.color[3] > fading.color[3]);
    assert!(newborn.size[0] > fading.size[0]);

    for path in [
        "Creature/Wolf/Wolf.m2",
        "World/Azeroth/Elwynn/Buildings/Bridges/ElwynnFootbridge.m2",
    ] {
        let model = read_m2(&chain, path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let parts = parse_m2_render_submeshes(&model, "", &[]).expect("prepare draw batches");
        assert!(parts.iter().any(|part| !part.indices.is_empty()), "{path}");
    }
    let flyby = read_m2(&chain, "Cameras/FlyByDwarf.m2").expect("load a 8606 flyby camera");
    let track = &flyby.cameras[0].positions;
    assert_eq!(track.interp, 2);
    assert_eq!(track.keys.len(), 28);
    let pose = track
        .sample_ms(track.keys[0].0 + 1)
        .expect("sample a camera pose");
    assert!(pose.into_iter().all(f32::is_finite));
}

#[test]
fn tbc_chinese_spell_and_skill_catalogs() {
    let Some(data) = tbc_data() else { return };
    let mut chain = Chain::open_tbc(&data, "zhCN").expect("open 8606 patch chain");
    let spells = benilla_formats::load_spell_catalog(&mut chain).expect("8606 Spell.dbc");
    let heal = spells.get(635).expect("Holy Light");
    assert_eq!(heal.name, "圣光术");
    assert!(heal.icon.as_ref().is_some_and(|i| !i.is_empty()));
    assert!(heal.casting_time_index > 0);
    let visuals =
        benilla_formats::load_spell_visual_catalog(&mut chain).expect("8606 spell visuals");
    let stages = visuals.stages(heal.visual).expect("Holy Light stages");
    for kit_id in [stages.precast, stages.cast] {
        let kit = visuals.kit(kit_id).expect("Holy Light animation kit");
        assert!(kit.anim_id.is_some(), "kit {kit_id}");
    }
    let animations =
        benilla_formats::load_anim_data_catalog(&mut chain).expect("8606 AnimationData");
    assert!(animations.name(51).is_some());
    let languages =
        benilla_formats::load_default_languages(&mut chain).expect("8606 race languages");
    assert_eq!(languages.id(1), 7, "human Common");
    assert_eq!(languages.id(2), 1, "orc Orcish");
    let ranges = benilla_formats::load_spell_ranges(&mut chain).expect("8606 SpellRange.dbc");
    assert!(!ranges.is_empty());
    let skills = benilla_formats::load_skill_line_catalog(&mut chain).expect("8606 skill lines");
    let retribution = skills.line(184).expect("Retribution");
    assert_eq!(retribution.name, "惩戒");
    let weapon = skills.line(43).expect("Swords");
    assert!(skills.category(weapon.category_id).is_some());
    assert!(skills.race_class(43, 1, 2).is_some());
}

#[test]
fn tbc_backpack_items_resolve_their_icons() {
    let Some(data) = tbc_data() else { return };
    let mut chain = Chain::open_tbc(&data, "zhCN").expect("open 8606 patch chain");
    let items = benilla_formats::load_item_dbc(&mut chain).expect("8606 Item.dbc");
    let art = benilla_formats::load_item_display_catalog(&mut chain).expect("8606 item art");
    for (entry, display) in [(6948, 6418), (7073, 6002), (4865, 7086)] {
        assert_eq!(items[&entry].display, display);
        let icon = art
            .get(display)
            .and_then(|d| d.inventory_icon(false))
            .expect("item icon");
        let icon = format!("{icon}.blp");
        assert!(chain.read_file(&icon).is_ok(), "missing texture {icon}");
    }
}

#[test]
fn tbc_world_map_resolves_northshire_to_elwynn() {
    let Some(data) = tbc_data() else { return };
    let mut chain = Chain::open_tbc(&data, "zhCN").expect("open 8606 patch chain");
    let areas = benilla_formats::load_area_table_catalog(&mut chain).expect("8606 areas");
    let zone = areas.top_zone(9).expect("Northshire has a zone");
    assert_eq!(zone, 12);
    assert_eq!(areas.name(zone), Some("艾尔文森林"));
    let wma = benilla_formats::load_world_map_area_catalog(&mut chain).expect("8606 map areas");
    assert!(wma
        .iter()
        .any(|(_, map)| map.area_id == zone && map.name == "Elwynn"));
    let wmc =
        benilla_formats::load_world_map_continent_catalog(&mut chain).expect("8606 continents");
    assert!(wmc.get(0).is_some());
    benilla_formats::load_world_map_overlay_catalog(&mut chain).expect("8606 overlays");
    let transforms =
        benilla_formats::load_world_map_transform_catalog(&mut chain).expect("8606 transforms");
    let nodes = benilla_formats::load_taxi_nodes(&mut chain).expect("8606 taxi nodes");
    for (id, expected_map) in [(82, 0), (94, 1), (128, 530)] {
        let node = nodes.get(id).expect("flight point");
        let (map, _, _, floor) =
            transforms.transform_position(node.map_id, node.pos[0], node.pos[1]);
        assert_eq!((map, floor), (expected_map, 0), "flight point {id}");
    }
}

#[test]
fn tbc_installed_locales_load_death_and_taxi_interface_data() {
    let Some(data) = tbc_data() else { return };
    let probe = Chain::open_tbc(&data, "enUS").expect("mount an installed 8606 locale");
    let installed = &probe.locale().existing;
    assert!(
        !installed.is_empty(),
        "test requires a localized Data archive"
    );
    for &name in installed {
        let mut chain = Chain::open_tbc(&data, name)
            .unwrap_or_else(|err| panic!("failed to mount {name}: {err:#}"));
        assert_eq!(chain.locale().folder, name);
        let globals = chain
            .read(r"Interface\FrameXML\GlobalStrings.lua")
            .unwrap_or_else(|err| panic!("missing localized strings for {name}: {err:#}"));
        let globals = String::from_utf8_lossy(&globals);
        for key in ["DEATH_RELEASE", "RESURRECT", "ERR_NEWTAXIPATH"] {
            assert!(globals.contains(key), "{name} does not provide {key}");
        }
        let nodes =
            benilla_formats::load_taxi_nodes(&mut chain).expect("load localized taxi nodes");
        let stormwind = &nodes.get(2).expect("node 2 is Stormwind").name;
        assert!(
            !stormwind.is_empty(),
            "{name} has an empty Stormwind node name"
        );
        if name == "zhCN" {
            assert_eq!(stormwind, "暴风城，艾尔文森林");
        }
    }

    let fallback = Chain::open_tbc(&data, "xxXX").expect("fall back to an installed locale");
    assert!(installed.contains(&fallback.locale().folder.as_str()));
}

#[test]
fn tbc_realm_tabs_and_indoor_areas_use_the_installed_locale() {
    let Some(data) = tbc_data() else { return };
    let probe = Chain::open_tbc(&data, "zhCN").expect("mount an installed 8606 locale");
    for &locale in &probe.locale().existing {
        let mut chain = Chain::open_tbc(&data, locale).expect("mount locale");
        let categories = benilla_formats::load_realm_categories(&mut chain).expect("realm tabs");
        let tab = categories
            .iter()
            .find(|row| row.id == 1)
            .expect("category 1");
        let areas = benilla_formats::load_wmo_area_catalog(&mut chain).expect("indoor areas");
        let inn = areas.default_row(53, 2).expect("Goldshire inn");
        let hall = areas.group_row(59, 1, 1934).expect("abbey main hall");
        assert!(!tab.name.is_empty(), "{locale} has an empty realm tab");
        assert!(!inn.name.is_empty(), "{locale} has an empty inn name");
        assert_eq!(hall.area_table_id, 24);
        if locale == "zhCN" {
            assert_eq!(tab.name, "开发");
            assert_eq!(inn.name, "狮王之傲旅店");
            assert_eq!(hall.name, "主厅");
            assert!(areas
                .group_row(59, 1, 1935)
                .expect("unnamed room")
                .name
                .is_empty());
        }
    }
}

#[test]
fn tbc_liquids_and_pet_loyalty_use_the_8606_layouts() {
    let Some(data) = tbc_data() else { return };
    let mut chain = Chain::open_tbc(&data, "zhCN").expect("open 8606 patch chain");
    let liquids = benilla_formats::load_liquid_types(&chain).expect("8606 LiquidType");
    assert!(liquids.get(1).is_some());
    let ranks = benilla_formats::load_pet_loyalty_names(&mut chain).expect("8606 PetLoyalty");
    // The zhCN table includes a seventh localized entry and an unused English fallback.
    // The pet UI looks up each rank by its server ID.
    for id in 1..=7 {
        assert!(ranks[&id].contains(&format!("等级 {id}")), "rank {id}");
    }
    assert!(ranks[&8].ends_with("Unused"));
}

#[test]
fn tbc_lfg_activities_use_the_mounted_locale() {
    let Some(data) = tbc_data() else { return };
    let chain = Chain::open_tbc(&data, "zhCN").expect("open 8606 patch chain");
    let entries = benilla_formats::load_tbc_lfg_entries(&chain).expect("parse 8606 LFG activities");
    assert!(entries.contains(&(1, "哀嚎洞穴".to_owned(), 1)));
    assert!(entries.iter().any(|(kind, _, _)| *kind == 5));
}

#[test]
fn tbc_sound_catalogs_resolve_northshire() {
    let Some(data) = tbc_data() else { return };
    let mut chain = Chain::open_tbc(&data, "zhCN").expect("open 8606 patch chain");
    let sounds = benilla_formats::load_sound_kit_catalog(&mut chain).expect("8606 sound entries");
    let zones = benilla_formats::load_area_sound_catalog(&mut chain).expect("8606 zone audio");
    let northshire = zones.resolve(9).expect("Northshire Valley");
    assert_eq!(northshire.area_name, "北郡山谷");
    assert_eq!(northshire.music.unwrap().sounds, [2523, 2523]);
    assert_eq!(northshire.ambience.unwrap().kits, [4183, 4184]);

    let ui = sounds
        .by_name("igMiniMapZoomIn")
        .expect("the minimap zoom kit");
    assert_eq!(ui.id, 823);
    assert_eq!(ui.advanced_id, 0);

    let voices = benilla_formats::load_creature_voice_catalog(&mut chain).expect("8606 voices");
    let human = voices
        .for_display(49)
        .expect("human voice via creature model");
    assert_eq!(human.footstep_class, 7);
    let footsteps = benilla_formats::load_footstep_catalog(&mut chain).expect("8606 ground sounds");
    let (step, _) = footsteps
        .resolve(human.footstep_class, Some(6664))
        .expect("a human footstep from an 8606 ground-effect row");
    assert_eq!(step, 562);
    let greetings =
        benilla_formats::load_npc_greeting_catalog(&mut chain).expect("8606 NPC greetings");
    let greeting = greetings.for_display(89).expect("NPC greeting via display");
    assert_eq!(greeting.hello, 7094);

    for id in [ui.id, 2523, 4183, step, greeting.hello] {
        let kit = sounds.get(id).expect("referenced sound kit");
        let (file, _) = kit.files.first().expect("kit variation");
        let bytes = chain
            .read(file)
            .unwrap_or_else(|error| panic!("{file}: {error}"));
        assert!(bytes.len() > 1024, "{file} is a playable audio asset");
    }
}

#[test]
fn tbc_versioned_gameplay_catalogs_load() {
    let Some(data) = tbc_data() else { return };
    use benilla_formats as f;
    let mut chain = f::Chain::open_tbc(&data, "zhCN").expect("open 8606 patch chain");
    let gt = f::load_game_tables(&mut chain).expect("8606 character stat tables");
    assert!(gt.lookup(f::GameTableId::CombatRatings, 69, 5) > 0.0);
    assert_eq!(gt.rows(f::GameTableId::BarberShopCostBase), 0);
    let talents = f::load_talent_catalog(&mut chain).expect("8606 talent tables");
    let tabs = talents.tabs_for_class(1, 1);
    assert_eq!(tabs.len(), 3);
    assert!(tabs
        .iter()
        .all(|tab| !tab.name.is_ascii() && !tab.background.is_empty()));
    assert!(tabs
        .iter()
        .all(|tab| !talents.talents_in_tab(tab.id).is_empty()));

    let pois = f::load_area_poi_catalog(&mut chain).expect("8606 landmarks");
    assert!(pois
        .rows()
        .any(|(_, poi)| poi.continent_id == 530 && !poi.name.is_ascii()));
    let quests = f::load_quest_header_names(&mut chain).expect("8606 quest headings");
    assert!(quests.resolve(3703).is_some_and(|name| !name.is_ascii()));
    let battlegrounds = f::load_battlemaster_catalog(&mut chain).expect("8606 battleground list");
    assert!(battlegrounds
        .get(2)
        .is_some_and(|bg| bg.map_ids[0] == 489 && !bg.name.is_empty()));
    assert!(!f::load_weather_catalog(&mut chain)
        .expect("8606 weather")
        .is_empty());
    assert!(!f::load_pet_personalities(&mut chain)
        .expect("8606 pet happiness")
        .is_empty());
    assert!(f::load_creature_families(&mut chain)
        .expect("8606 creature families")
        .name(1)
        .is_some());
    assert!(
        f::CharacterGeosets::load(&mut chain)
            .expect("8606 facial hair")
            .facial_hair_styles(1, 0)
            > 0
    );
    assert!(
        f::load_enchant_catalog(&mut chain)
            .expect("8606 enchantments")
            .name_count()
            > 0
    );
    assert!(!f::load_item_extended_costs(&mut chain)
        .expect("8606 vendor costs")
        .is_empty());
    assert!(!f::load_ground_effect_catalog(&mut chain)
        .expect("8606 ground effects")
        .is_empty());
}

#[test]
fn tbc_chinese_pet_food_uses_its_locale_column() {
    let Some(data) = tbc_data() else { return };
    let mut chain = Chain::open_tbc(&data, "zhCN").expect("open 8606 patch chain");
    let families = benilla_formats::load_creature_families(&mut chain).expect("load pet families");
    let foods = benilla_formats::load_pet_food_names(&mut chain).expect("load pet foods");
    let personalities =
        benilla_formats::load_pet_personalities(&mut chain).expect("load pet personality");
    let standard = personalities.for_pet(None).expect("default personality");
    assert_eq!(standard.loyalty_rate, [-10.0, 5.0, 20.0]);
    let boar = families.get(5).expect("boar family");
    assert_eq!(boar.name, "野猪");
    assert_eq!(
        foods.for_mask(boar.pet_food_mask),
        ["肉", "鱼", "奶酪", "面包", "蘑菇", "水果"]
    );
}
