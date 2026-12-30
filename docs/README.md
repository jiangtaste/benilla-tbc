# 配置与排错

[项目首页](../README.md) · **简体中文** · [English](README.en.md)

## 数据目录

将 `BENILLA_TBC_LOCAL_DATA` 指向 2.4.3 安装目录下的 `Data`。以简体中文为例，先检查以下文件。保留安装目录中原有的补丁和语言包。

```text
Data/
├── common.MPQ
├── expansion.MPQ
└── zhCN/
    └── locale-zhCN.MPQ
```

默认构建和无人值守测试均使用该目录。仅设置 `WOW_DATA` 或 `WOW_INSTALL` 无法启动 8606 客户端。`standalone` 构建只检查可执行文件旁的 `Data`。两种方式都要求 8606 档案。列出探针或截图场景（`WOW_PROBE=list`、`WOW_CAPTURE=list`）无需指定数据目录。

`BENILLA_TBC_LOCALE` 指定首选语言。客户端找不到对应语言包时，会尝试其他已安装的语言。可在[快速开始](../README.md)设置的终端环境里检查实际加载的语言和档案顺序。

```sh
cargo run --locked -p benilla-formats --example which_archive
```

## 登录与端口

未设置 `BENILLA_TBC_CHARACTER` 时显示登录界面。手动和自动登录共用以下配置。

| 服务 | 默认行为 | 环境变量 |
| --- | --- | --- |
| 登录服 | `127.0.0.1:3724` | `BENILLA_TBC_AUTH_PORT` 指定 `127.0.0.1` 的端口，优先于 `WOW_HOST`。后者接受数字回环地址，可带端口。 |
| 世界服 | 使用服务器列表返回的地址，省略端口时用 `8085` | `BENILLA_TBC_WORLD_PORT` 仅覆盖端口，服务器返回的 IP 仍须是回环地址。 |

使用 SSH 隧道时填写**本地转发端口**。端口变量仅对本次启动生效，取值为 1 到 65535 的十进制整数。执行 `unset WOW_HOST BENILLA_TBC_AUTH_PORT BENILLA_TBC_WORLD_PORT` 可恢复默认配置。

## 自动登录

自动登录会选择服务器列表中的第一项。以下 zsh 示例只登录已有角色，找不到角色时会停止。仅使用专用测试账号。密码随子 shell 退出而清除。

```zsh
cargo build --locked -p benilla --bin benilla && (
  export BENILLA_TBC_USER="test-account"
  export BENILLA_TBC_CHARACTER="Testchar"
  export BENILLA_TBC_EXISTING_ONLY=1
  read -rs 'BENILLA_TBC_PASS?测试服密码：' || exit 1
  echo
  export BENILLA_TBC_PASS
  "${CARGO_TARGET_DIR:-target}/debug/benilla"
)
```

**未设置 `BENILLA_TBC_EXISTING_ONLY` 时，客户端会尝试创建缺失的角色。** 如需测试建角，可在子 shell 中执行 `unset BENILLA_TBC_EXISTING_ONLY`。

## 本机完整性验证

macOS 启动器在登录前验证当前进程和磁盘上的签名内容。检查失败会停止启动。单独运行 `"${CARGO_TARGET_DIR:-target}/debug/benilla" --verify-integrity` 可离线自检，无需游戏数据或账号。

要限定为指定构建，请把可信构建记录中的 40 位十六进制 `CDHash` 设置为 `BENILLA_TBC_EXPECTED_CDHASH`。格式错误或不匹配时启动失败。未设置时仅检查签名完整性，不能证明发布者身份。重新签名后应独立核对新指纹。

离线检查会显示实测的 `CDHash`。每次连接世界服后，第一次收到 Warden 请求时会重新验证签名，并与启动时的指纹比对。复检失败会断开连接。自检不读取其他客户端的数据，不会将本地指纹直接发给服务器。

## Warden

账号认证通过后，世界服仍可能在排队、选角或游戏中要求 Warden 验证。当前版本提供[组件接口](CONTRIBUTING.md#warden)，未附带 8606 授权组件。

登录界面和自动登录都会区分“缺少组件”和“组件无法完成验证”。两种情况均会关闭连接并停止自动重试。正常排队会显示位置，可以随时取消。

## 常见问题

| 现象 | 检查项 |
| --- | --- |
| 找不到语言或档案 | 确认路径末尾是 `Data`，目录内有对应语言包。请使用独立的 2.4.3 数据目录，混入 `lichking.MPQ` 或 `alternate.MPQ` 会导致加载失败。 |
| 无法登录 | 检查登录端口和隧道。使用 `WOW_HOST` 时填写数字回环地址，例如 `127.0.0.1`。 |
| 登录成功但选服失败 | 检查服务器列表返回的世界服地址。单独核对世界服转发端口。 |
| 意外跳过登录界面 | 执行 `unset BENILLA_TBC_CHARACTER` 后重启。将变量设为空字符串仍会触发自动登录。 |

[开发指南](CONTRIBUTING.md) · [测试清单](METHOD.md)
