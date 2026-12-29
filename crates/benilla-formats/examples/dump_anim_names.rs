//! `AnimationData.dbc` rows (id, name, weapon flags, fallback), all of them without ids.
//! `cargo run -p benilla-formats --example dump_anim_names -- [Data-dir] [id ...]`

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    let data = args
        .peek()
        .is_some_and(|a| a.parse::<u16>().is_err())
        .then(|| std::path::PathBuf::from(args.next().unwrap()));
    let ids: Vec<u16> = args.map(|a| a.parse()).collect::<Result<_, _>>()?;
    let mut chain = benilla_formats::Chain::open_tbc_data(data.as_deref())?;
    let cat = benilla_formats::load_anim_data_catalog(&mut chain)?;
    for id in 0..u16::try_from(cat.len() + 64).unwrap() {
        if !ids.is_empty() && !ids.contains(&id) {
            continue;
        }
        if let Some(name) = cat.name(id) {
            println!(
                "{id:3} {name:24} wflags {:#04x} fallback {:?}",
                cat.weapon_flags(id),
                cat.fallback(id)
            );
        }
    }
    Ok(())
}
