# Benilla TBC

[简体中文](README.md) · **English**

Benilla TBC is an experimental client for **The Burning Crusade 2.4.3 (build 8606)** on Apple silicon Macs. It uses Rust, Bevy and Metal and supports a Simplified Chinese interface.

Local testing has covered login, character creation, world entry, movement and melee combat. Some interface and gameplay features remain incomplete. This repository contains source code only. Supply your own game data and access to a test realm over loopback.

## Quick start

Install Rust and the Xcode Command Line Tools. From the repository root, set the path to your 2.4.3 `Data` directory and the installed locale.

```sh
export BENILLA_TBC_LOCAL_DATA="/path/to/TBC/Data"
export BENILLA_TBC_LOCALE=enUS
unset BENILLA_TBC_CHARACTER
cargo run --locked -p benilla --bin benilla
```

Set `BENILLA_TBC_LOCAL_DATA` for the default build, including unattended runs. The launcher never picks another version from `WOW_DATA` or `WOW_INSTALL`. This build includes only the [Warden interface](docs/README.en.md#warden). Use a test realm that does not require Warden.

The first run compiles the dependencies. Login defaults to `127.0.0.1:3724`. The client uses the world port in the realm list, or `8085` if omitted. For SSH tunnels, set `BENILLA_TBC_AUTH_PORT` and `BENILLA_TBC_WORLD_PORT` to the local forwarded ports. Both addresses must be numeric loopback addresses.

[Setup and troubleshooting](docs/README.en.md) · [Development](docs/CONTRIBUTING.en.md) · [Test checklist](docs/METHOD.en.md)

## Credits and license

Thanks to the [Benilla](https://github.com/benilla-dev/benilla) team for the Rust engine and to [Onixaz and the benilla-wotlk contributors](https://github.com/Onixaz/benilla-wotlk) for [their port](https://github.com/Onixaz/benilla-wotlk/tree/792fa613e6a947f6ba4db9ad5dcda2c6ee904a18). [CMaNGOS TBC](https://github.com/cmangos/mangos-tbc) served as a reference for the 2.4.3 protocol.

Licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE). See [third_party](third_party) for component licenses. This project is independent of Blizzard Entertainment.
