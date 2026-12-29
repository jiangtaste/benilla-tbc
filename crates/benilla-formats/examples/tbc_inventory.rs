//! Print only table names and DBC header widths from an 8606 install, never row data.
//! With `--check`, compare the mounted files with the tracked 8606 baseline.
use anyhow::{bail, ensure, Context, Result};
use benilla_formats::Chain;
use std::collections::BTreeMap;

fn main() -> Result<()> {
    let check = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [arg] if arg == "--check" => true,
        _ => bail!("usage: tbc_inventory [--check]"),
    };
    let chain = Chain::open_tbc_data(None)?;
    let mut tables = BTreeMap::new();
    for entry in chain.list()? {
        let path = entry.name.replace('/', "\\");
        let Some((dir, file)) = path.rsplit_once('\\') else {
            continue;
        };
        let Some((stem, ext)) = file.rsplit_once('.') else {
            continue;
        };
        if !dir.eq_ignore_ascii_case("DBFilesClient") || !ext.eq_ignore_ascii_case("dbc") {
            continue;
        }
        let bytes = chain.read(&path).with_context(|| path.clone())?;
        ensure!(
            bytes.starts_with(b"WDBC") && bytes.len() >= 20,
            "invalid DBC header: {path}"
        );
        let word = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
        tables.insert(stem.to_owned(), (word(8), word(12)));
    }
    let mut report = String::from("table\tcolumns\trow_size\n");
    for (table, (columns, size)) in &tables {
        report.push_str(&format!("{table}\t{columns}\t{size}\n"));
    }
    if check {
        let baseline = include_str!("../../../reference/8606/dbc.tsv");
        ensure!(report == baseline, "8606 DBC inventory differs from reference/8606/dbc.tsv. Run without --check and compare the tables.");
        println!("8606 DBC headers verified: {}", tables.len());
    } else {
        print!("{report}");
    }
    Ok(())
}
