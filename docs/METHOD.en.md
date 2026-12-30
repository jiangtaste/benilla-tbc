# 2.4.3 test checklist

[Project home](../README.en.md) · [Development](CONTRIBUTING.en.md) · [简体中文](METHOD.md) · **English**

## Offline checks

Check archive order, mixed-version directory rejection and table definitions. The protocol tests simulate login and world entry over loopback. No game installation or running server is required.

```sh
cargo test --locked -p benilla-formats --lib tbc
cargo test --locked -p benilla-formats --test dbc_coverage --test tbc_tools
cargo test --locked -p benilla-protocol --lib tbc
cargo test --locked -p benilla-app --lib endpoint_tests
python3 -B scripts/gen-message-catalog.py --check
```

On macOS, check the launcher signature, build fingerprint and data path. With `BENILLA_TBC_LOCAL_DATA` unset or empty, a normal launch should explain how to configure the path and exit.

```sh
cargo build --locked -p benilla --bin benilla
python3 -B scripts/test_integrity_macos.py "${CARGO_TARGET_DIR:-target}/debug/benilla"
```

## Simplified Chinese data tests

Use a build 8606 installation with only the `zhCN` locale. This subshell clears the older test path override, checks that the archives open and runs the asset suite and opt-in data tests. No server is needed.

```sh
(
  set -e
  unset BENILLA_TBC_DATA
  export BENILLA_TBC_LOCAL_DATA="/path/to/TBC/Data"
  export BENILLA_TBC_LOCALE=zhCN
  cargo run --locked -p benilla-formats --example which_archive
  cargo run --locked -p benilla-formats --example tbc_inventory -- --check
  cargo test --locked -p benilla-formats --test tbc_assets
  cargo test --locked -p benilla-formats --lib tbc -- --include-ignored
  cargo test --locked -p benilla-app --lib tbc -- --include-ignored
  cargo test --locked -p benilla-app --test message_keys tbc -- --ignored
  cargo test --locked -p benilla-app --example addon_harness mounted_tbc_surface -- --ignored
)
```

Check that the archive report starts with `2.4.3 (8606) zhCN`. The asset tests cover maps, models, inventory icons, skills, liquid types, pet loyalty and sound catalogs. Some tests return early without a data path, so keep the archive check in the sequence.

## Local server checks

Use a dedicated account on your [local test server](README.en.md). A second login may disconnect an existing session.

| Action | Expected result |
| --- | --- |
| Sign in from the login screen | The realm is selectable, the character list loads and the interface matches the installed locale. |
| Enter the world with a test character | Terrain and models appear. Movement updates the character’s position. |
| Open the map, bags and skills | The current area, item icons and skill names appear. Closing the windows restores control. |
| Log out to the character list and re-enter | The client returns to the list and reconnects without an unexpected disconnect or crash. |

The macOS QA launcher (`scripts/qa-macos.py play`) ignores inherited `WOW_HOST`. Interactive QA uses the standard login port by default. QA auto-login can create a character, so set `BENILLA_TBC_AUTH_PORT` explicitly for the intended test realm. Record which checks you actually ran.
