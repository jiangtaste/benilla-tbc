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

`BENILLA_TBC_LOCALE` 指定首选语言。客户端找不到对应语言包时，会尝试其他已安装的语言。可在[快速开始](../README.md)设置的终端环境里检查实际加载的语言和档案顺序。

```sh
cargo run --locked -p benilla-formats --example which_archive
```

## 两种登录方式

| 方式 | 触发条件 | 登录地址 |
| --- | --- | --- |
| 登录界面 | 未设置 `BENILLA_TBC_CHARACTER` | 用 `WOW_HOST` 指定，例如 `127.0.0.1:3724` |
| 本机自动登录 | 设置了 `BENILLA_TBC_CHARACTER` | 固定为 `127.0.0.1`，端口由 `BENILLA_TBC_AUTH_PORT` 指定，默认 `13724` |

**自动登录会选取服务器列表中的第一项。指定角色不存在时，程序会尝试创建角色。** 仅使用专用测试账号。以下命令适用于 zsh，沿用前面设置的数据目录和语言，子 shell 退出后不保留本次输入的密码。

```zsh
cargo build --locked -p benilla --bin benilla && (
  export BENILLA_TBC_AUTH_PORT=3724
  export BENILLA_TBC_USER="test-account"
  export BENILLA_TBC_CHARACTER="Testchar"
  read -rs 'BENILLA_TBC_PASS?测试服密码：' || exit 1
  echo
  export BENILLA_TBC_PASS
  ./target/debug/benilla
)
```

## 常见问题

| 现象 | 检查项 |
| --- | --- |
| 找不到语言或档案 | 确认路径末尾是 `Data`，目录内有对应语言包。请使用独立的 2.4.3 数据目录，混入 `lichking.MPQ` 或 `alternate.MPQ` 会导致加载失败。 |
| 无法登录 | 核对登录方式和相应的端口变量。交互登录请写完整的 `127.0.0.1:端口`，避免使用 `localhost`。 |
| 登录成功但选服失败 | 检查服务器列表返回的世界服地址。它也必须是带端口的数字回环地址。 |
| 意外跳过登录界面 | 执行 `unset BENILLA_TBC_CHARACTER` 后重启。将变量设为空字符串仍会触发自动登录。 |

[开发指南](CONTRIBUTING.md) · [测试清单](METHOD.md)
