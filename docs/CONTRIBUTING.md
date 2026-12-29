# 参与 Benilla TBC

请说明问题出现时的 macOS 版本、芯片型号、游戏数据语言和程序版本。报告可复现的问题时，列出操作步骤、预期行为与实际结果。请先从日志中移除账号、角色名和本机路径。

提交改动前，请在仓库根目录运行以下检查。

```sh
cargo fmt --all -- --check
cargo check --locked -p benilla --bin benilla
python3 -B scripts/test_qa_macos.py
```

涉及交互或画面的修改，请补充在 2.4.3（8606）上的验证步骤和结果。请勿提交游戏安装文件、账号配置、测试录像或构建产物。具体要求见[测试说明](METHOD.md)。
