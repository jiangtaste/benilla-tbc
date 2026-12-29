//! Check the shared registry against the original 12340 widths. A build 8606 loader
//! may have a different schema for the same filename or use a TBC-only table.
//! Check those labels separately and exercise the loaders in `tests/tbc_assets.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use benilla_formats::{dbc_width, READ_TABLES};

/// Dedicated 8606 schemas, identified by the build prefix on their diagnostic label.
/// Shared schemas with version-dependent fields still use their common table name.
const TBC_SCHEMAS: &[&str] = &["LfgDungeons", "LiquidType", "PetLoyalty"];

/// Tables 12340 reads that benilla does not, each with what it backs in the reference and the
/// open issue that builds it, where one does.
const NOT_READ: &[(&str, &str)] = &[
    ("BannedAddOns", "#245 the addon ban list"),
    ("DanceMoves", "#243 dance studio emotes"),
    ("MailTemplate", "#245 templated mail text: GetInboxText"),
    ("NamesProfanity", "#242 character name checks"),
    ("NamesReserved", "#242 character name checks"),
    (
        "ObjectEffectModifier",
        "#243 object effects: the speed to pitch map",
    ),
    ("ScreenEffect", "#243 screen effects"),
    ("SoundEntriesAdvanced", "#244 sound entry extensions"),
    ("Startup_Strings", "#245 the client's startup error text"),
    ("StringLookups", "#245 string lookups"),
    ("VideoHardware", "#245 graphics defaults by video card"),
    ("WorldChunkSounds", "#244 per-chunk zone sounds"),
    (
        "WorldSafeLocs",
        "#238 graveyards on the map: GetMapLandmarkInfo",
    ),
    ("WorldStateZoneSounds", "#244 world-state zone sounds"),
];

/// Tables benilla reads that 12340 loads and never reads: each is a reader the reference does
/// not have, so each names what reads it here.
const READ_PAST_12340: &[(&str, &str)] = &[];

struct Table {
    columns: usize,
    row_size: usize,
    readers: usize,
}

fn reference() -> BTreeMap<String, Table> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../reference/12340/dbc.tsv");
    let text = std::fs::read_to_string(&path).unwrap();
    let mut lines = text.lines().filter(|l| !l.starts_with('#'));
    let header: Vec<&str> = lines.next().unwrap().split('\t').collect();
    let col = |name: &str| header.iter().position(|h| *h == name).unwrap();
    let (table, columns, row_size, readers) = (
        col("table"),
        col("columns"),
        col("row_size"),
        col("readers"),
    );
    lines
        .map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            let n = |i: usize| f[i].parse::<usize>().unwrap();
            let row = Table {
                columns: n(columns),
                row_size: n(row_size),
                readers: n(readers),
            };
            (f[table].to_owned(), row)
        })
        .collect()
}

#[test]
fn the_reference_is_every_12340_loader() {
    let reference = reference();
    assert_eq!(reference.len(), 241, "12340 has 241 table loaders");
}

#[test]
fn the_install_files_have_the_widths_12340_checks() {
    let data = benilla_formats::wow_data_or_skip!();
    let mut chain = benilla_formats::open_chain(&data).unwrap();
    let mut wrong = Vec::new();
    for (table, r) in reference() {
        let bytes = chain
            .read_file(&format!("DBFilesClient\\{table}.dbc"))
            .unwrap();
        let header = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let file = (header(8), header(12));
        if &bytes[..4] != b"WDBC" || file != (r.columns, r.row_size) {
            wrong.push(format!(
                "{table}: file {file:?}, 12340 checks {:?}",
                (r.columns, r.row_size)
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn every_table_read_is_a_12340_table_at_its_width() {
    let reference = reference();
    let mut wrong = Vec::new();
    for table in READ_TABLES {
        let ours = dbc_width(table).unwrap();
        match reference.get(*table) {
            None => wrong.push(format!("{table}: 12340 has no such table")),
            Some(r) if (r.columns, r.row_size) != ours => wrong.push(format!(
                "{table}: ours {ours:?}, 12340 checks {:?}",
                (r.columns, r.row_size)
            )),
            Some(_) => {}
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn every_table_12340_reads_is_read_or_listed() {
    let reference = reference();
    let read: BTreeSet<&str> = READ_TABLES.iter().copied().collect();
    let listed: BTreeMap<&str, &str> = NOT_READ.iter().copied().collect();
    assert_eq!(listed.len(), NOT_READ.len(), "a table listed twice");
    let unlisted: Vec<_> = reference
        .iter()
        .filter(|(t, r)| {
            r.readers > 0 && !read.contains(t.as_str()) && !listed.contains_key(t.as_str())
        })
        .map(|(t, _)| t)
        .collect();
    assert!(
        unlisted.is_empty(),
        "12340 reads these, benilla does not, and NOT_READ does not say what they back: {unlisted:?}"
    );
    let stale: Vec<_> = listed
        .keys()
        .filter(|t| read.contains(*t) || reference.get(**t).is_none_or(|r| r.readers == 0))
        .collect();
    assert!(
        stale.is_empty(),
        "NOT_READ lists tables now read, never read by 12340, or unknown: {stale:?}"
    );
}

#[test]
fn a_table_12340_never_reads_is_read_only_where_listed() {
    let reference = reference();
    let listed: BTreeMap<&str, &str> = READ_PAST_12340.iter().copied().collect();
    let past: BTreeSet<&str> = READ_TABLES
        .iter()
        .copied()
        .filter(|t| reference.get(*t).is_some_and(|r| r.readers == 0))
        .collect();
    assert_eq!(
        past,
        listed.keys().copied().collect(),
        "the tables benilla reads that 12340 loads and never reads"
    );
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The crate's loader sources, by path under `src/`: all but the `bin/` tools and the `tests.rs`
/// fixture modules, whose synthetic tables build the loader's own constants.
fn loader_sources() -> Vec<(String, String)> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    files
        .into_iter()
        .filter(|f| f.file_name().is_some_and(|n| n != "tests.rs"))
        .filter(|f| !f.strip_prefix(&src).unwrap().starts_with("bin"))
        .map(|f| {
            let at = f.strip_prefix(&src).unwrap().display().to_string();
            (at, std::fs::read_to_string(&f).unwrap())
        })
        .collect()
}

/// The string literal opening `rest`, past leading whitespace.
fn leading_literal(rest: &str) -> Option<&str> {
    let rest = rest.trim_start().strip_prefix('"')?;
    Some(&rest[..rest.find('"')?])
}

/// The tables a source file builds a schema for: the name a `Schema::new` or `…schema(` call
/// opens with.
fn schema_names(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    for (i, m) in text.match_indices("chema(") {
        if let Some(name) = leading_literal(&text[i + m.len()..]) {
            names.push(name.to_owned());
        }
    }
    for (i, m) in text.match_indices("Schema::new(") {
        if let Some(name) = leading_literal(&text[i + m.len()..]) {
            names.push(name.to_owned());
        }
    }
    names
}

/// The tables a source file opens by path: each literal `DBFilesClient\\<table>.dbc` in its code,
/// past its comments and a formatted name.
fn dbc_paths(text: &str) -> Vec<String> {
    const PREFIX: &str = "DBFilesClient\\\\";
    let mut names = Vec::new();
    for line in text.lines() {
        let code = line.split("//").next().unwrap_or("");
        for (i, _) in code.match_indices(PREFIX) {
            let rest = &code[i + PREFIX.len()..];
            let Some(name) = rest.split(".dbc").next() else {
                continue;
            };
            if rest.contains(".dbc")
                && !name.is_empty()
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                names.push(name.to_owned());
            }
        }
    }
    names
}

#[test]
fn the_scan_sees_each_way_a_table_is_named() {
    let src = "Schema::new(\"A\"); n_u32_schema(\n    \"B\", 3); id_name_schema(\"C\", 1, 18)";
    assert_eq!(schema_names(src), ["B", "C", "A"]);
    let src = "read(\"DBFilesClient\\\\D.dbc\"); format!(\"DBFilesClient\\\\{t}.dbc\") // \
               DBFilesClient\\\\E.dbc";
    assert_eq!(dbc_paths(src), ["D"]);
}

#[test]
fn every_schema_is_declared_once_per_build() {
    let mut sites: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (at, text) in loader_sources() {
        for name in schema_names(&text) {
            sites.entry(name).or_default().push(at.clone());
        }
    }
    assert!(sites.len() > 50, "the scan found the schemas: {sites:?}");
    let tbc: BTreeSet<_> = sites
        .keys()
        .filter_map(|name| name.strip_prefix("8606 "))
        .collect();
    assert_eq!(
        tbc,
        TBC_SCHEMAS.iter().copied().collect(),
        "8606 loader schemas"
    );
    let doubled: Vec<_> = sites.iter().filter(|(_, at)| at.len() > 1).collect();
    assert!(
        doubled.is_empty(),
        "tables with more than one schema: {doubled:?}"
    );
}

#[test]
fn the_registry_names_every_table_a_loader_reads() {
    let read: BTreeSet<&str> = READ_TABLES.iter().copied().collect();
    assert_eq!(read.len(), READ_TABLES.len(), "a table registered twice");
    let mut missing = BTreeMap::new();
    for (at, text) in loader_sources() {
        for label in schema_names(&text) {
            let known = match label.strip_prefix("8606 ") {
                Some(name) => TBC_SCHEMAS.contains(&name),
                None => read.contains(label.as_str()),
            };
            if !known {
                missing.insert(label, at.clone());
            }
        }
        for name in dbc_paths(&text) {
            if !read.contains(name.as_str()) && !TBC_SCHEMAS.contains(&name.as_str()) {
                missing.insert(name, at.clone());
            }
        }
    }
    assert!(
        missing.is_empty(),
        "loaders read tables unregistered for their build: {missing:?}"
    );
}

/// These 8606 tables have different widths or no equivalent in later installs.
#[test]
fn tbc_registry_tracks_8606_layouts_independently() {
    let mut widths = BTreeMap::new();
    for row in include_str!("../../../reference/8606/dbc.tsv")
        .lines()
        .skip(1)
    {
        let mut cells = row.split('\t');
        let table = cells.next().unwrap().to_ascii_lowercase();
        let columns: usize = cells.next().unwrap().parse().unwrap();
        let size: usize = cells.next().unwrap().parse().unwrap();
        assert!(cells.next().is_none());
        assert!(widths.insert(table, (columns, size)).is_none());
    }
    assert_eq!(widths.len(), 185);
    for table in TBC_SCHEMAS {
        assert!(widths.contains_key(&table.to_ascii_lowercase()), "{table}");
    }
    for (name, columns) in [
        ("LFGDungeons", 24),
        ("LiquidType", 4),
        ("PetLoyalty", 18),
        ("PetPersonality", 27),
        ("ItemRandomSuffix", 25),
        ("Spell", 216),
        ("Map", 125),
    ] {
        assert_eq!(
            widths[&name.to_ascii_lowercase()],
            (columns, columns * 4),
            "{name}"
        );
    }
    for name in ["achievement", "glyphproperties", "vehicle", "currencytypes"] {
        assert!(!widths.contains_key(name));
    }
}
