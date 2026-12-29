# Development

[Project home](../README.en.md) · [Setup](README.en.md) · [简体中文](CONTRIBUTING.md) · **English**

## Where to start

The target is 2.4.3 (build 8606). Follow the [quick start](../README.en.md), then choose an entry point.

| Area | Source |
| --- | --- |
| Startup and login | [Launch flow](../crates/benilla-app/src/lib.rs) · [Local login](../crates/benilla-app/src/net/io/tbc.rs) |
| Locales and load order | [Archive chain](../crates/benilla-formats/src/chain.rs) · [Asset tests](../crates/benilla-formats/tests/tbc_assets.rs) |
| Assets and interface | [Model reader](../crates/benilla-m2/src/tbc.rs) · [UI scripts](../crates/benilla-ui/src/script) |
| World sessions | [8606 messages](../crates/benilla-protocol/src/tbc.rs) · [World entry](../crates/benilla-protocol/src/world/tbc_entry.rs) |

## Before submitting

Run these checks from the repository root. They need no game data or server.

```sh
cargo fmt --all -- --check
cargo check --locked -p benilla --bin benilla
python3 -B scripts/gen-message-catalog.py --check
python3 -B scripts/test_qa_macos.py
```

For asset, protocol or interface changes, follow the relevant steps in the [test checklist](METHOD.en.md). Include the commit, macOS version, chip, locale, reproduction steps and observed result in a bug report. Remove account names, character names and local paths from logs.

## Data for build 8606

[Reference tables](../reference/README.md) contain DBC layouts and message identifiers. Resource tools use `BENILLA_TBC_LOCAL_DATA` and `BENILLA_TBC_LOCALE`. The archive tools `mpqx` and `benilla-extract` require `--legacy` for the older layout. With 8606 data mounted, `cargo run --locked -p benilla-app --example addon_harness -- --surface` inspects the TBC Lua environment. Query caches stay in memory for the session.

## Disk usage

Check build size with `du -sh target/debug`. For one-off checks, use `CARGO_INCREMENTAL=0 cargo check --locked -p benilla`. After stopping builds and debug sessions, `cargo clean --profile dev` removes both debug caches and executables. Rebuild before launching again.

## Running it unattended

Start with the [8606 checklist](METHOD.en.md). Shared engine scripts set `WOW_UNATTENDED=1`. Setting `WOW_CAPTURE` or `WOW_RIG` also enables unattended mode. Some [probes](../crates/benilla-app/src/capture/probe_env.rs) change character state. Verify version support and use an isolated test account.

## Building on top

The [plugin example](../crates/benilla-app/examples/extended_launcher.rs) uses `run_with` to extend the shared engine. The 2.4.3 client calls `run` for the local login flow.

[Regression fixtures](../reference) document historical engine behavior. Preserve their formats and version labels when changing shared code, and verify build 8606 separately. Keep game data, installed interface files, credentials and local test records out of commits.
