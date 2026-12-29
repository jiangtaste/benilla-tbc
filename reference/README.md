# 引擎测试参考表

这些 TSV 文件供协议、数据格式和界面回归测试读取。文件名中的版本号表示原始参考版本。保留该版本号可防止将共用引擎的测试结果误作 2.4.3 的验证结果。

例如，`benilla-formats/tests/dbc_coverage.rs` 使用 DBC 字段表，`benilla-protocol/tests/deviations.rs` 使用操作码表，界面测试使用全局变量、方法和事件表。原始表格的来源见[参考资料](https://github.com/Onixaz/benilla-wotlk/tree/792fa613e6a947f6ba4db9ad5dcda2c6ee904a18/reference)。
