# Benilla TBC · macOS

Benilla TBC 是面向 Apple 芯片 Mac 的《燃烧的远征》2.4.3（build 8606）实验性客户端。项目使用 Rust 和 Bevy，通过 Metal 渲染，支持简体中文界面。

本仓库只提供源码。请自行准备合法取得的 2.4.3 游戏数据和可用的测试服务器。项目与暴雪娱乐无关联。

## 快速开始

在安装了 Rust 和 Xcode 命令行工具的 Mac 上，进入仓库根目录执行以下命令。首次编译会下载依赖，调试构建需要较多磁盘空间。

```zsh
cargo build --locked -p benilla --bin benilla
export BENILLA_TBC_LOCAL_DATA="/你的游戏目录/Data"
export BENILLA_TBC_LOCALE=zhCN
unset BENILLA_TBC_CHARACTER
./target/debug/benilla
```

请将路径改为实际的 `Data` 目录，语言应与本机安装的数据匹配。未指定角色名时，客户端打开交互式登录界面。需要查看 Metal 性能指标时，可用 `MTL_HUD_ENABLED=1 ./target/debug/benilla` 启动。

## 本地测试服

如需自动登录本机 CMaNGOS 2.4.3 测试服，先设置上面的数据路径和语言，再在 zsh 中运行以下命令。只使用专用测试账号。程序会选择第一个可用服务器，若指定角色不存在，会尝试创建该角色。

```zsh
(
  export BENILLA_TBC_USER="测试账号"
  export BENILLA_TBC_CHARACTER="测试角色"
  export BENILLA_TBC_AUTH_PORT=3724
  read -rs 'BENILLA_TBC_PASS?本机测试服密码：' || exit 1
  echo
  export BENILLA_TBC_PASS
  ./target/debug/benilla
)
```

自动登录连接 `127.0.0.1`。请按本机服务配置修改端口，示例使用 3724，省略变量时程序默认使用 13724。密码仅在子 shell 中设置。

## 兼容性与开发

本地测试曾覆盖登录、创建角色、进入世界、移动和近战。部分界面与玩法仍在适配。

| 目录 | 内容 |
| --- | --- |
| [crates](crates) | 客户端、协议、数据读取、界面与渲染模块 |
| [scripts](scripts) | 开发工具与 macOS 测试脚本 |
| [third_party](third_party) | 随仓库维护的第三方依赖和补丁 |
| [docs](docs/CONTRIBUTING.md) | 开发与测试约定 |

```zsh
cargo fmt --all -- --check
cargo check --locked -p benilla --bin benilla
python3 -B scripts/test_qa_macos.py
```

多次调试后，可用 `du -sh target/debug` 查看构建目录大小。停止运行调试程序和构建任务后，`cargo clean --profile dev` 可清理调试构建，下次启动前需要重新编译。

## 致谢

- 感谢 [Benilla](https://github.com/benilla-dev/benilla) 团队以 Rust 和 Bevy 实现开源客户端，为本项目提供了引擎基础。
- 感谢 [Onixaz 和 benilla-wotlk 贡献者](https://github.com/Onixaz/benilla-wotlk) 的移植工作。Benilla TBC 从[这一版源码](https://github.com/Onixaz/benilla-wotlk/tree/792fa613e6a947f6ba4db9ad5dcda2c6ee904a18)开始适配 2.4.3。

## 许可

项目代码沿用 [MIT](LICENSE-MIT) 或 [Apache-2.0](LICENSE-APACHE) 许可。第三方组件的许可见各自目录。
