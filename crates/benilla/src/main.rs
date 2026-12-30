//! The `benilla` launcher: a shim that carries the build stamp, so a new commit recompiles these
//! few lines and relinks instead of rebuilding `benilla-app`.

use benilla_app::BuildId;

#[cfg(target_os = "macos")]
mod integrity;

// A dev build reads the source tree's install and keeps its state there; a drop-in reads and
// writes the install it sits in. One binary cannot be both.
#[cfg(all(feature = "dev", feature = "standalone"))]
compile_error!("`standalone` is the player's drop-in build: build it with `--no-default-features`");

fn main() -> benilla_app::AppExit {
    // Both interactive and automatic login pass this point before handling
    // credentials, mounting archives, or opening the realm connection.
    let verify_only = std::env::args_os()
        .skip(1)
        .any(|arg| arg == "--verify-integrity");
    #[cfg(target_os = "macos")]
    match integrity::verify() {
        Ok(startup) => {
            let image = startup.image;
            let status = if image.build_pinned {
                "running and on-disk signatures valid, build pin matched"
            } else {
                "running and on-disk signatures valid, no build pin"
            };
            if verify_only || std::env::var_os("BENILLA_TBC_EXISTING_ONLY").is_some() {
                eprintln!("8606 local integrity: {status}");
            }
            if verify_only {
                let digest = image
                    .cdhash
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>();
                eprintln!("8606 local CDHash: {digest}");
                return benilla_app::AppExit::Success;
            }
            if let Err(reason) = integrity::register(startup) {
                eprintln!("8606 local integrity failed: {reason}");
                return benilla_app::AppExit::error();
            }
        }
        Err(reason) => {
            eprintln!("8606 local integrity failed: {reason}");
            return benilla_app::AppExit::error();
        }
    }
    #[cfg(not(target_os = "macos"))]
    if verify_only || std::env::var_os("BENILLA_TBC_EXPECTED_CDHASH").is_some() {
        eprintln!("8606 local integrity verification requires macOS");
        return benilla_app::AppExit::error();
    }
    benilla_app::run(BuildId {
        version: env!("CARGO_PKG_VERSION"),
        describe: env!("BENILLA_GIT_DESCRIBE"),
        sha: env!("BENILLA_GIT_SHA"),
        short: env!("BENILLA_GIT_SHORT"),
        date: env!("BENILLA_GIT_DATE"),
        profile: env!("BENILLA_PROFILE"),
        project_dir: env!("BENILLA_PROJECT_DIR"),
        standalone: cfg!(feature = "standalone"),
        ..Default::default()
    })
}
