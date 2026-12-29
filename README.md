# Benilla TBC

**简体中文** · [English](README.en.md)

Benilla TBC 是为 Apple 芯片 Mac 开发的《燃烧的远征》**2.4.3（8606）** 实验性客户端，使用 Rust、Bevy 和 Metal，支持简体中文界面。

已在本机测试服验证登录、创建角色、进入世界、移动和近战。部分界面和玩法仍在适配。仓库仅提供源码，游戏数据和服务器需自行准备。

## 快速开始

准备好 Rust、Xcode 命令行工具、2.4.3 的 `Data` 目录和本机测试服。在仓库根目录执行以下命令，按实际情况修改路径、语言和登录端口。

```sh
export BENILLA_TBC_LOCAL_DATA="/path/to/TBC/Data"
export BENILLA_TBC_LOCALE=zhCN
export WOW_HOST=127.0.0.1:3724
unset BENILLA_TBC_CHARACTER
cargo run --locked -p benilla --bin benilla
```

首次运行需要编译依赖。看到登录界面后，使用本机测试账号登录。当前仅支持数字回环地址，登录服和世界服都需指定端口。

[配置与排错](docs/README.md) · [开发指南](docs/CONTRIBUTING.md) · [测试清单](docs/METHOD.md)

## 致谢与许可

感谢 [Benilla](https://github.com/benilla-dev/benilla) 团队提供 Rust 引擎基础，感谢 [Onixaz 和 benilla-wotlk 贡献者](https://github.com/Onixaz/benilla-wotlk) 的[移植工作](https://github.com/Onixaz/benilla-wotlk/tree/792fa613e6a947f6ba4db9ad5dcda2c6ee904a18)。

代码采用 [MIT](LICENSE-MIT) 或 [Apache-2.0](LICENSE-APACHE) 许可。第三方组件见 [third_party](third_party)。本项目与暴雪娱乐无关联。
