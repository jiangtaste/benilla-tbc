# 2.4.3 参考表 · Build 8606 reference

[中文测试清单](../docs/METHOD.md) · [English checklist](../docs/METHOD.en.md)

| 文件 · File | 内容 · Contents |
| --- | --- |
| [8606/dbc.tsv](8606/dbc.tsv) | 185 张 DBC 表的名称、列数和行宽 · Names, column counts and row sizes for 185 DBC tables |
| [8606/messages.tsv](8606/messages.tsv) | 620 个 `ERR_*` 标识及显示与声音设置 · 620 error keys with display and sound settings |

表中不含游戏文本或 DBC 数据行。581 个共用标识沿用引擎设置，其余 39 个暂按无声错误提示处理。消息表行号仅用于本地查询，不能作为协议编号。

The tables contain no localized strings or DBC records. The 581 shared keys reuse engine settings. The other 39 currently use error text without a sound. Local row numbers are independent of wire IDs.

```sh
cargo run --locked -p benilla-formats --example tbc_inventory -- --check
python3 -B scripts/gen-message-catalog.py --check
```

## 兼容测试 · Compatibility tests

[12340](12340) 保留共用引擎的回归资料。[message-order.tsv](12340/message-order.tsv) 保存旧版顺序和独有条目。[生成工具](../scripts/gen-message-catalog.py)从 8606 表复用共用条目。

The [12340 fixtures](12340) preserve regression coverage for the shared engine. The [legacy index](12340/message-order.tsv) stores the earlier order and unique entries. The [generator](../scripts/gen-message-catalog.py) takes shared entries from the 8606 table.

[引擎资料来源 · Engine fixtures](https://github.com/Onixaz/benilla-wotlk/tree/792fa613e6a947f6ba4db9ad5dcda2c6ee904a18/reference) · [协议参考 · Protocol reference](https://github.com/cmangos/mangos-tbc)
