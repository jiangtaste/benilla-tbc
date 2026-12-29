//! Read a file through the runtime's patch chain. A path deleted by a newer patch exits 2.

use std::path::PathBuf;

use anyhow::{Context, Result};
use benilla_formats::Chain;
use clap::Parser;

/// Extract a file from a 2.4.3 (8606) Data directory or MPQ.
#[derive(Parser)]
struct Cli {
    /// Override BENILLA_TBC_LOCALE for this 2.4.3 Data directory.
    #[arg(long, value_name = "LOCALE", conflicts_with = "legacy")]
    tbc: Option<String>,
    /// Use the shared engine's build 12340 archive order for legacy fixtures.
    #[arg(long)]
    legacy: bool,
    data: PathBuf,
    virtual_path: String,
    out: PathBuf,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let chain = if cli.legacy {
        Chain::open(&cli.data)?
    } else if let Some(locale) = cli.tbc {
        Chain::open_tbc(&cli.data, &locale)?
    } else {
        Chain::open_tbc_data(Some(&cli.data))?
    };
    let vpath = cli.virtual_path;
    let out = cli.out;
    match chain.read(&vpath) {
        Ok(bytes) => {
            std::fs::write(&out, &bytes).with_context(|| format!("writing {}", out.display()))?;
            let from = chain
                .find_file_archive(&vpath)
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            println!(
                "{} -> {} ({} bytes, from {})",
                vpath,
                out.display(),
                bytes.len(),
                from
            );
            Ok(())
        }
        // `Chain::read` names a delete-marked path in its error message.
        Err(e) if e.to_string().contains("deleted from patch chain") => {
            eprintln!("{e} — the client does not load this path");
            std::process::exit(2);
        }
        Err(e) => Err(e),
    }
}
