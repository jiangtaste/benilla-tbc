# Benilla TBC

**简体中文** · [English](README.en.md)

Benilla TBC 是为 Apple 芯片 Mac 开发的《燃烧的远征》**2.4.3（8606）** 实验性客户端，使用 Rust、Bevy 和 Metal，支持简体中文界面。

已在本机测试服验证登录、创建角色、进入世界、移动和近战。部分界面和玩法仍在适配。仓库仅提供源码，游戏数据和服务器需自行准备。

## 快速开始

准备好 Rust、Xcode 命令行工具、2.4.3 的 `Data` 目录和可通过回环地址连接的测试服。在仓库根目录执行以下命令，按实际情况修改路径和语言。

```sh
export BENILLA_TBC_LOCAL_DATA="/path/to/TBC/Data"
export BENILLA_TBC_LOCALE=zhCN
unset BENILLA_TBC_CHARACTER
cargo run --locked -p benilla --bin benilla
```

默认构建和无人值守测试都需要 `BENILLA_TBC_LOCAL_DATA`。客户端不会从 `WOW_DATA` 或 `WOW_INSTALL` 自动选择其他版本。当前仅保留 [Warden 接口](docs/README.md#warden)，请使用无需 Warden 验证的测试服。

首次运行需要编译依赖。登录服默认使用 `127.0.0.1:3724`，世界服使用服务器列表返回的端口，缺省时用 `8085`。通过 SSH 隧道连接时，可用 `BENILLA_TBC_AUTH_PORT` 和 `BENILLA_TBC_WORLD_PORT` 指定本地转发端口。两者都只接受数字回环地址。

[配置与排错](docs/README.md) · [开发指南](docs/CONTRIBUTING.md) · [测试清单](docs/METHOD.md)

## 致谢与许可

感谢 [Benilla](https://github.com/benilla-dev/benilla) 团队提供 Rust 引擎基础，感谢 [Onixaz 和 benilla-wotlk 贡献者](https://github.com/Onixaz/benilla-wotlk) 的[移植工作](https://github.com/Onixaz/benilla-wotlk/tree/792fa613e6a947f6ba4db9ad5dcda2c6ee904a18)。2.4.3 协议参考了 [CMaNGOS TBC](https://github.com/cmangos/mangos-tbc)。

代码采用 [MIT](LICENSE-MIT) 或 [Apache-2.0](LICENSE-APACHE) 许可。第三方组件见 [third_party](third_party)。本项目与暴雪娱乐无关联。
