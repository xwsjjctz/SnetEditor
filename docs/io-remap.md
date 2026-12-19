# I/O 重映射的离线预览与核对

`snet project remap` 处理点的第一个 AV 寄存器链接。默认仅预览，不连接控制器。
选择输入前先确认硬件站目录、现有通道、信号类型和允许的目标范围。原始图纸、端子表、映射表和报告留在本机。

## 两个合成点互换通道

假设实验工程 `CS01` 的 `Data01` 中，模件 0 的通道 0、1 分别绑定 `TAG_A`、`TAG_B`。
表中 `module` 和 `channel` 填**目标**，`expected_register` 填**原链接**。
两个点须在同一批次内交换，单独移动其中一个会遇到已占用的目标。

将以下内容保存为 UTF-8 的 `mapping.csv`。

```csv
tag,station,module,channel,expected_register
TAG_A,1,0,1,S01M00T00.AV
TAG_B,1,0,0,S01M00T01.AV
```

也可以将相同的两条映射写为 `mapping.json`。

```json
[
  {"tag":"TAG_A","station":1,"module":0,"channel":1,"expected_register":"S01M00T00.AV"},
  {"tag":"TAG_B","station":1,"module":0,"channel":0,"expected_register":"S01M00T01.AV"}
]
```

| 字段 | 核对要点 |
|---|---|
| `tag` | 对照点表原名，不能重复，不能通过相似名称猜测 |
| `station` | 使用 DataNN 中的十进制编号。Data01 填 1。同一站在 `trace --station` 中填 0。不要使用 CS 名字后缀 |
| `module`、`channel` | 从 0 开始。同一批次的目标组合不能重复 |
| `expected_register` | 可选。与当前寄存器不符时，停止并重新核对基线 |
| `module_channels` | 可选的模件通道总数，1 至 32。同一模件须一致。仅在硬件资料确认容量后填写，不能用它创建新模件 |

## 先核对预览

```powershell
snet project remap CS01 --data-directory Data01 --mapping mapping.csv --output json
```

在上述前提下，`changed_points` 应为 2，`output` 应为 null。逐行核对 `changes` 的
`before`、`after` 和 `changed`。`written_files` 在预览时列出计划涉及的文件，不表示已落盘。
出现未知模件、表达式链接、目标占用或校验不符时，先查明原因。

## 授权后的副本验收

只在明确要求修改并已备份时，才在预览命令末尾追加 `--to CS02`。
目标必须是源工程外的新目录。停止编辑源工程，核对受影响的设备链接库和相应 `*_c.db` 的 CRC32。
检查未涉及的记录及文件是否保留。按[离线副本验收清单](offline-save-validation.md)核对。
失败时保留原工程与备份，放弃异常副本。

无现场工程时，可运行[自包含测试](../crates/snet-protocol/tests/project_mapping.rs)复核交换和拒绝路径。

```powershell
cargo test --locked -p snet-protocol --test project_mapping
```

测试不能证明实际接线、物理信号类型或目标设备的兼容性。
