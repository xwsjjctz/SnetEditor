# 声明：净室实现、商标与免责

本文件说明发布范围、工程规则和验证边界。README 与 `docs/` 应与本说明一致。

## 1. 独立实现与净室边界

SnetEditor 以独立实现 UWin 互操作功能为目标。贡献者应遵守下列净室规则。
目前可核查的材料包括项目源码、合成测试及部分外部行为对照。**这些材料不足以证明
所有模块在开发时均完成了来源隔离。** 模块状态和待核实事项见
[实现来源与验证边界](docs/implementation-evidence.md)。

- **实现输入**。在有权使用的环境中记录互操作所需的外部接口事实，包括文件字段、
  报文结构、界面输入输出和公开说明。保留版本、观察条件、预期和复核记录。
  不接收来自厂商源码、私有头文件或未获准使用的实现资料的补丁。
- **发布内容**。不提交厂商程序、SDK、固件、安装包、工程原件、帮助文档或现场报文。
  禁止把这些材料作为十六进制、字节数组或压缩内容嵌入代码。文档用自己的语言描述
  必要行为，引用帮助资料时只给章节指引。敏感原件仅由持有人在受控环境保存。
- **外部依赖**。默认协议实现使用 Rust。协议库另有默认关闭的 32 位 Windows
  可选适配器，需由使用者另行提供本机组件。部分工程命令可读取使用者提供的
  System 目录。项目不分发这些外部组件或资源目录。
- **测试与数据**。仓库包含自造输入和部分本机回归的派生统计与摘要。
  完整参考换算表、抓包及实验记录另行保管。合成测试、文件往返和独立软件比对分别记录。
  仅靠测试通过不能认定实现来源或所有版本的兼容性。
- **反馈与贡献**。请只提供可公开的现象、最小合成复现和预期结果。不要在补丁、
  issue 或 PR 中附带受限材料。来源不明时标记待核实，保留内部复核记录。

## 2. 商标

`UWin`、`UWinTech`、`SNet` 及相关产品名、图标归其权利人所有。本仓库提到这些名称
只是为了说明**与哪套系统互操作**（指明互操作对象所必需的指名使用），不表示任何关联、
赞助或背书；本项目不主张任何厂商商标权。

本项目自身的代码与文档以 `AGPL-3.0-only` 发布（见 [LICENSE](LICENSE)）。
`SnetEditor`、`snet`、`snet-write` 是本项目的名字，与厂商产品名无关。

## 3. 使用风险与责任

- **默认只读**：不带写开关时，运行时链路没有写值、下装、强制 I/O 的路径。
- **写方向是 opt-in**：写值台 / 写值服务 / 工程离线改写都必须显式开启，缺令牌、缺显式目标
  或白名单会自动退回纯只读。
- **后果自负**：对在线控制器写值、改写并下装工程、刷写固件，都可能影响生产运行。
  上现场前先在副本或停机条件下验证，做好备份，确认自己有权限这样做。
- **无担保**：本项目按"现状"提供，不附带任何明示或默示担保，包括对适销性、特定用途
  适用性与不侵权的担保；详见 [LICENSE](LICENSE) 第 15、16 条。

## 4. 权利人异议

如果你认为本仓库的某个文件不当使用了受保护的内容，请在 GitHub 开 issue 或直接联系
仓库所有者 [@xwsjjctz](https://github.com/xwsjjctz)。我们会逐条核对：确属复制或不当使用
的，立即删除或改写。**提异议时请不要附上受保护的原件**（源码、手册全文、安装包、固件），
给文件名加一句说明即可。

## 5. English summary

SnetEditor aims to provide an independent implementation for interoperability with UWin.
The project follows clean-room contribution rules. Available evidence does not establish
source separation for every module. See [implementation evidence](docs/implementation-evidence.md)
for the scope and open questions. The default protocol implementation uses Rust. An optional
adapter and some engineering features can use separately supplied local components or resources.
These are not distributed here. Tests include synthetic inputs and selected
derived statistics or digests. Field captures, reference tables and experiment logs stay local.
Product names identify the interoperable system. This project is not affiliated with or
endorsed by its vendor. The project is licensed under `AGPL-3.0-only` without warranty.
Only use write features on equipment and files you are authorized to modify.
