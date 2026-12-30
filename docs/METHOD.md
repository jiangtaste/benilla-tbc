# 2.4.3 测试清单

[项目首页](../README.md) · [开发指南](CONTRIBUTING.md) · **简体中文** · [English](METHOD.en.md)

## 恢复开发

2026-12-30 验证的代码版本为 [`4d0a058c`](https://github.com/jiangtaste/benilla-tbc/commit/4d0a058ca1702d741c7f83b8b2d77c065615d8c0)。在 Apple 芯片 Mac 上使用 8606 简体中文数据，通过回环隧道连接测试服。服务端未启用 Warden。

| 范围 | 验证结果 |
| --- | --- |
| 本次实测 | macOS 签名和构建指纹匹配。账号及世界服认证通过，自动选择已有角色，进入世界后采样 30 帧，程序正常退出，随后确认角色下线。 |
| 早期测试 | 曾验证创建角色、移动和近战。本次未重测这些操作，也未逐项检查全部界面。 |
| 已知限制 | 启用 Warden 的服务器需要兼容 8606 的组件。客户端仅保留接口，本机签名检查无法完成服务器验证。 |

1. 从仓库根目录执行下方离线检查，按 `Cargo.lock` 重新构建。旧的本机程序可能早于上面的提交。
2. 按[配置说明](README.md)核对游戏数据、语言和端口，运行资源测试。
3. 先用已有角色复测登录和进入世界，再按下方联调清单检查交互、退出和重连。

## 离线检查

检查 8606 档案顺序、混合版本目录和数据表定义。协议测试通过本机回环连接模拟登录和进入世界，无需安装游戏或启动测试服。

```sh
cargo test --locked -p benilla-formats --lib tbc
cargo test --locked -p benilla-formats --test dbc_coverage --test tbc_tools
cargo test --locked -p benilla-protocol --lib tbc
cargo test --locked -p benilla-app --lib endpoint_tests
python3 -B scripts/gen-message-catalog.py --check
```

在 macOS 上检查启动器签名、构建指纹和数据目录设置。移除或留空 `BENILLA_TBC_LOCAL_DATA` 后，普通启动应提示配置路径并退出。

```sh
cargo build --locked -p benilla --bin benilla
python3 -B scripts/test_integrity_macos.py "${CARGO_TARGET_DIR:-target}/debug/benilla"
```

## 简体中文数据测试

使用仅安装 `zhCN` 的 8606 数据目录。以下命令会清除子 shell 中的旧测试路径覆盖，确认档案可读取后，再运行资源测试和默认跳过的本机数据用例。无需连接服务器。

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

确认首行显示 `2.4.3 (8606) zhCN`。资源测试覆盖地图、模型、物品图标、技能、液体类型、宠物忠诚度和声音目录。未提供数据时，部分测试会提前返回，因此请保留档案检查步骤。

## 测试服联调

通过[回环地址或 SSH 隧道](README.md#登录与端口)连接测试服，使用专用账号。重复登录可能中断该账号的原有会话。

| 操作 | 通过标准 |
| --- | --- |
| 从登录界面进入角色列表 | 服务器可选，列表正常显示，界面语言符合安装数据 |
| 用测试角色进入世界 | 地形和模型可见，移动后位置更新 |
| 打开地图、背包和技能窗口 | 所在区域、物品图标和技能文字可见，关闭窗口后仍可操作 |
| 退出角色并重新进入 | 返回角色列表，无异常断开或崩溃 |

macOS 隔离测试工具 `scripts/qa-macos.py play` 会忽略继承的 `WOW_HOST`。手动登录默认使用标准端口。自动登录可能创建角色，因此使用此工具自动登录时须显式设置 `BENILLA_TBC_AUTH_PORT`，指向专用测试服。请记录实测步骤和未验证的项目。
