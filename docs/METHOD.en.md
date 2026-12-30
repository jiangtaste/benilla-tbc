# 2.4.3 test checklist

[Project home](../README.en.md) · [Development](CONTRIBUTING.en.md) · [简体中文](METHOD.md) · **English**

## Resuming development

The last verified revision was [`4d0a058c`](https://github.com/jiangtaste/benilla-tbc/commit/4d0a058ca1702d741c7f83b8b2d77c065615d8c0) on 2026-12-30. The test used an Apple silicon Mac, Simplified Chinese build 8606 data and a loopback tunnel to a realm with Warden disabled.

| Scope | Result |
| --- | --- |
| Latest live test | The macOS signatures and build fingerprint matched. Account and world authentication succeeded. Auto-login selected an existing character. The client entered the world, sampled 30 frames and exited normally. The server then showed the character offline. |
| Earlier tests | Character creation, movement and melee combat passed in earlier runs. The latest run did not repeat these checks or cover the full UI. |
| Open limitation | Realms requiring Warden need a compatible 8606 provider. Only the interface is included. Local signature checks cannot satisfy realm verification. |

1. Run the offline checks below from the repository root and rebuild with `Cargo.lock`. An installed binary may predate this revision.
2. Check the data directory, locale and ports in [Setup](README.en.md), then run the asset tests.
3. Repeat login and world entry with an existing character. Use the realm checklist below to verify interactions, logout and reconnection.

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

## Test realm checks

Use a dedicated account and connect over [loopback or an SSH tunnel](README.en.md#login-and-ports). A second login may disconnect an existing session.

| Action | Expected result |
| --- | --- |
| Sign in from the login screen | The realm is selectable, the character list loads and the interface matches the installed locale. |
| Enter the world with a test character | Terrain and models appear. Movement updates the character’s position. |
| Open the map, bags and skills | The current area, item icons and skill names appear. Closing the windows restores control. |
| Log out to the character list and re-enter | The client returns to the list and reconnects without an unexpected disconnect or crash. |

The macOS QA launcher (`scripts/qa-macos.py play`) ignores inherited `WOW_HOST`. Interactive QA uses the standard login port by default. QA auto-login can create a character, so set `BENILLA_TBC_AUTH_PORT` explicitly for the intended test realm. Record which checks you actually ran.
