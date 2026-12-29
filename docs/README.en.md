# Setup and troubleshooting

[Project home](../README.en.md) · [简体中文](README.md) · **English**

## Data directory

Point `BENILLA_TBC_LOCAL_DATA` at the `Data` directory of a 2.4.3 installation. An English (US) installation should contain the following files. Keep the rest of the installation’s patches and language packs in place.

```text
Data/
├── common.MPQ
├── expansion.MPQ
└── enUS/
    └── locale-enUS.MPQ
```

`BENILLA_TBC_LOCALE` selects the preferred language. If it is unavailable, the client tries other installed locales. Use the shell from [Quick start](../README.en.md) to check which locale and archives the tool finds, in order of increasing priority.

```sh
cargo run --locked -p benilla-formats --example which_archive
```

## Login and ports

Leave `BENILLA_TBC_CHARACTER` unset to open the login screen. Both login modes use the same settings.

| Service | Default | Environment override |
| --- | --- | --- |
| Login | `127.0.0.1:3724` | `BENILLA_TBC_AUTH_PORT` sets the port on `127.0.0.1`. It takes precedence over `WOW_HOST`, which accepts a numeric loopback IP and an optional port. |
| World | The realm list supplies the address. A missing port defaults to `8085`. | `BENILLA_TBC_WORLD_PORT` replaces only the port. The IP must still be loopback. |

For SSH tunnels, use the **local** ports. Overrides apply to this process only and must be decimal integers from 1 to 65535. Run `unset WOW_HOST BENILLA_TBC_AUTH_PORT BENILLA_TBC_WORLD_PORT` to restore defaults.

## Auto-login

**Auto-login selects the first realm and tries to create the named character if it does not exist.** Use a dedicated test account. This zsh example inherits your data path and locale. The password you enter stays in the subshell and its child processes.

```zsh
cargo build --locked -p benilla --bin benilla && (
  export BENILLA_TBC_USER="test-account"
  export BENILLA_TBC_CHARACTER="Testchar"
  read -rs 'BENILLA_TBC_PASS?Test server password: ' || exit 1
  echo
  export BENILLA_TBC_PASS
  ./target/debug/benilla
)
```

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| Missing locale or archive | Point the path at `Data` and check the locale archive. The 2.4.3 loader rejects directories containing `lichking.MPQ` or `alternate.MPQ`. |
| Login fails | Check the login port and tunnel. Use a numeric IP such as `127.0.0.1` in `WOW_HOST`. |
| Realm selection fails after login | Check the world address returned in the realm list. Check the world port separately from the login port. |
| The login screen is skipped | Run `unset BENILLA_TBC_CHARACTER` and restart. An empty string still selects auto-login. |

[Development](CONTRIBUTING.en.md) · [Test checklist](METHOD.en.md)
