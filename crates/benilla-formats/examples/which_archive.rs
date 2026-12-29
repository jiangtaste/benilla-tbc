//! The chain's mount order, then the archive each named path resolves to.
//! `cargo run -p benilla-formats --example which_archive -- 'Fonts\FRIZQT__.TTF'`

fn main() -> anyhow::Result<()> {
    let data = std::env::var_os("BENILLA_TBC_LOCAL_DATA")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Set BENILLA_TBC_LOCAL_DATA to a 2.4.3 Data folder"))?;
    let locale = std::env::var("BENILLA_TBC_LOCALE").unwrap_or_else(|_| "enUS".into());
    let chain = benilla_formats::Chain::open_tbc(std::path::Path::new(&data), &locale)?;
    println!(
        "2.4.3 (8606) {} — lowest priority first:",
        chain.locale().folder
    );
    for archive in chain.archive_paths() {
        println!("  {}", archive.display());
    }
    for name in std::env::args().skip(1) {
        match chain.find_file_archive(&name) {
            Some(archive) if chain.contains(&name) => println!("{name}: {}", archive.display()),
            Some(archive) => println!("{name}: deleted by {}", archive.display()),
            None => println!("{name}: not in the chain"),
        }
    }
    Ok(())
}
