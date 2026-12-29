# 共用引擎回归资料 · Shared engine fixtures

[12340](12340) 仅供共用代码的回归测试和消息表生成使用。2.4.3 的验证步骤见 [8606 测试清单](../docs/METHOD.md)。

The [12340 fixtures](12340) preserve the shared engine’s earlier data formats. For TBC validation, use the [8606 checklist](../docs/METHOD.en.md).

| 文件 · Files | 用途 · Purpose |
| --- | --- |
| [dbc.tsv](12340/dbc.tsv) | 数据表宽度 · DBC layout checks |
| [globals.tsv](12340/globals.tsv) · [shapes.tsv](12340/shapes.tsv) | 界面脚本接口 · UI globals and method signatures |
| [events.tsv](12340/events.tsv) · [glue-events.tsv](12340/glue-events.tsv) · [verb-events.tsv](12340/verb-events.tsv) | 事件检查 · Event regression tests |
| [opcodes.tsv](12340/opcodes.tsv) · [DEVIATIONS.md](12340/DEVIATIONS.md) | 协议和界面测试 · Protocol and UI expectations |
| [message-catalog.tsv](12340/message-catalog.tsv) | [消息表生成工具 · Catalog generator](../scripts/gen-message-catalog.py) |

[原始资料 · Source](https://github.com/Onixaz/benilla-wotlk/tree/792fa613e6a947f6ba4db9ad5dcda2c6ee904a18/reference)
