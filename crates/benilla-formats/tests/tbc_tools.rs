//! The resource tools must select build 8606 even when a legacy install is configured.
//! A directory with no locale archives fails before any MPQ can be read or output written.

use std::path::Path;
use std::process::Command;

fn check_layout(binary: &str, flags: &[&str], args: &[&str], expected: &str) {
    let empty = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let output = Command::new(binary)
        .args(flags)
        .arg(&empty)
        .args(args)
        .env("WOW_DATA", &empty)
        .env("BENILLA_TBC_LOCAL_DATA", "ignored-when-path-supplied")
        .output()
        .expect("run archive tool");
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains(expected), "{binary} {flags:?}: {error}");
    assert!(error.contains("no locale folder"), "{error}");
}

#[test]
fn tbc_inspectors_require_an_explicit_legacy_choice() {
    let mpqx = env!("CARGO_BIN_EXE_mpqx");
    let extract = env!("CARGO_BIN_EXE_benilla-extract");
    for (flags, expected) in [
        (&[][..], "2.4.3 (8606)"),
        (&["--legacy"][..], "3.3.5a (12340)"),
    ] {
        check_layout(mpqx, flags, &["missing.dbc", "unused.out"], expected);
        check_layout(extract, flags, &["list"], expected);
    }
    check_layout(
        mpqx,
        &["--tbc", "zhCN"],
        &["missing.dbc", "unused.out"],
        "2.4.3 (8606)",
    );
}

#[test]
fn tbc_extraction_rejects_conflicting_builds() {
    let output = Command::new(env!("CARGO_BIN_EXE_mpqx"))
        .args([
            "--legacy",
            "--tbc",
            "zhCN",
            ".",
            "missing.dbc",
            "unused.out",
        ])
        .output()
        .expect("run mpqx");
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(
        error.contains("--legacy") && error.contains("--tbc"),
        "{error}"
    );
}
