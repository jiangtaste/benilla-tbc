//! Print the validated 2.4.3 Data directory. The shared-engine test script explicitly
//! requests the older install resolver with `--legacy`.

use std::path::PathBuf;

use anyhow::{Context, Result};
use benilla_formats::Chain;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let data = match (args.next().as_deref(), args.next()) {
        (None, None) => {
            let data = std::env::var_os("BENILLA_TBC_LOCAL_DATA")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .context("Set BENILLA_TBC_LOCAL_DATA to a 2.4.3 (8606) Data directory")?;
            let locale = std::env::var("BENILLA_TBC_LOCALE").unwrap_or_else(|_| "enUS".into());
            Chain::resolve_tbc_locale(&data, &locale)?;
            data
        }
        (Some("--legacy"), None) => benilla_formats::wow_data().with_context(|| {
            format!(
                "No legacy installation found in {:?}. Set WOW_DATA to its Data directory.",
                benilla_formats::candidates()
            )
        })?,
        _ => anyhow::bail!("usage: where [--legacy]"),
    };
    println!("{}", data.display());
    Ok(())
}
