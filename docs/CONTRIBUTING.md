# 开发指南

[项目首页](../README.md) · [配置与排错](README.md) · **简体中文** · [English](CONTRIBUTING.en.md)

## 从哪里开始

本项目面向 2.4.3（8606）。先用[快速开始](../README.md)启动客户端，再根据问题选择入口。

| 问题 | 代码入口 |
| --- | --- |
| 启动与登录 | [启动流程](../crates/benilla-app/src/lib.rs) · [本机登录](../crates/benilla-app/src/net/io/tbc.rs) |
| 语言包与加载顺序 | [档案加载](../crates/benilla-formats/src/chain.rs) · [资源测试](../crates/benilla-formats/tests/tbc_assets.rs) |
| 数据与界面 | [模型读取](../crates/benilla-m2/src/tbc.rs) · [界面脚本](../crates/benilla-ui/src/script) |
| 世界会话 | [8606 消息](../crates/benilla-protocol/src/tbc.rs) · [进入世界](../crates/benilla-protocol/src/world/tbc_entry.rs) |

## Warden

在启动器中静态链接实现 [TbcWardenProvider](../crates/benilla-protocol/src/world/tbc_warden.rs) 的 8606 授权组件，调用 `benilla_app::run` 前用 `benilla_app::install_tbc_warden` 注册一次。验证由组件执行，日志中不得记录凭据、会话密钥或报文内容。

- 世界服首包有效后创建 `TbcWardenSession`。认证、排队、选角和游戏共用该会话。重连会重新创建会话。
- macOS 启动器通过 `install_tbc_image_check` 注册复检。首次请求触发复检，成功后由 `on_verified_image` 将签名指纹和是否固定构建的信息交给本地组件。该回调不能发送数据或授予登录权限。
- `receive` 返回当前可发送的有序报文。异步任务可用 `next_wakeup` 指定唤醒时间，`on_timer` 返回后需取消定时或设定下一次时间。两个回调均在读取线程执行，不能阻塞。
- 验证失败时返回 `TbcWardenRefused`。空批次仅代表暂无输出。会话销毁时应取消尚未完成的任务。

用 `cargo test --locked -p benilla-protocol --lib tbc_warden` 在回环地址上测试模拟报文的传输。真实校验需要兼容组件及启用 Warden 的服务器。

## 提交前检查

从仓库根目录执行。以下检查无需游戏数据或服务器。

```sh
cargo fmt --all -- --check
cargo check --locked -p benilla --bin benilla
python3 -B scripts/gen-message-catalog.py --check
python3 -B scripts/test_qa_macos.py
```

修改启动器后，按[测试清单](METHOD.md)检查 macOS 签名、构建指纹和启动路径。资源改动测试只操作临时副本。

修改资源、协议或界面后，请按[测试清单](METHOD.md)复测受影响的路径。报告问题时附上提交号、macOS 版本、芯片型号、语言、复现步骤和实际结果。请从日志中移除账号、角色名及本机路径。

## 8606 数据

[参考表](../reference/README.md)记录 DBC 结构和消息标识。资源工具读取 `BENILLA_TBC_LOCAL_DATA` 和 `BENILLA_TBC_LOCALE`。档案工具 `mpqx` 和 `benilla-extract` 需显式传入 `--legacy` 才会使用旧格式。挂载 8606 数据后，可用 `cargo run --locked -p benilla-app --example addon_harness -- --surface` 检查 TBC 的 Lua 接口。查询缓存仅保留在本次会话的内存中。

## 构建空间

多次编译后可用 `du -sh target/debug` 查看占用。临时检查可用 `CARGO_INCREMENTAL=0 cargo check --locked -p benilla`。停止调试和编译后，`cargo clean --profile dev` 会清除调试缓存和可执行文件，下次启动需要重新编译。

## 自动化测试

2.4.3 的本机测试从[测试清单](METHOD.md)开始。共用引擎的脚本通过 `WOW_UNATTENDED=1` 声明无人值守，`WOW_CAPTURE` 和 `WOW_RIG` 也会启用该模式。[探针列表](../crates/benilla-app/src/capture/probe_env.rs)中的操作可能改变角色状态，请逐项核对版本，并使用隔离的测试账号。

## 共用引擎

[插件启动示例](../crates/benilla-app/examples/extended_launcher.rs)演示如何用 `run_with` 扩展引擎。2.4.3 客户端通过 `run` 进入本机登录流程。

[回归资料](../reference)记录了共用引擎的历史行为。修改共享模块时保留原始格式和版本标记，单独验证 8606。不要提交客户端数据、安装目录中的界面文件、账号配置或本机测试记录。
