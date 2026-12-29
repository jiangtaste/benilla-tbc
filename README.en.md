# Benilla TBC

[简体中文](README.md) · **English**

Benilla TBC is an experimental client for **The Burning Crusade 2.4.3 (build 8606)** on Apple silicon Macs. It uses Rust, Bevy and Metal and supports a Simplified Chinese interface.

Local testing has covered login, character creation, world entry, movement and melee combat. Some interface and gameplay features remain incomplete. This repository contains source code only. Bring your own game data and local test server.

## Quick start

Install Rust and the Xcode Command Line Tools. From the repository root, set the path to your 2.4.3 `Data` directory, the installed locale and the local login port.

```sh
export BENILLA_TBC_LOCAL_DATA="/path/to/TBC/Data"
export BENILLA_TBC_LOCALE=enUS
export WOW_HOST=127.0.0.1:3724
unset BENILLA_TBC_CHARACTER
cargo run --locked -p benilla --bin benilla
```

The first run compiles the dependencies. Sign in with a local test account when the login screen appears. Both the login server and the world server must use numeric loopback addresses with explicit ports.

[Setup and troubleshooting](docs/README.en.md) · [Development](docs/CONTRIBUTING.en.md) · [Test checklist](docs/METHOD.en.md)

## Credits and license

Thanks to the [Benilla](https://github.com/benilla-dev/benilla) team for the Rust engine and to [Onixaz and the benilla-wotlk contributors](https://github.com/Onixaz/benilla-wotlk) for [their port](https://github.com/Onixaz/benilla-wotlk/tree/792fa613e6a947f6ba4db9ad5dcda2c6ee904a18).

Licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE). See [third_party](third_party) for component licenses. This project is independent of Blizzard Entertainment.
