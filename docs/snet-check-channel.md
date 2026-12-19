# `snet check-channel` 通道、点和量程核对

这条命令只读。将同一时间窗口的通道采样、工程链接和点值放在一起检查。
它不能直接验证画面绑定、物理接线或设备动作。

## 用已有抓包核对

以下为合成参数。将 `sample.snetcap` 和 `CS01` 换成本机获准查看、相互匹配的抓包与工程。
先查模件，再看单个通道。最后一条演示在没有工程时显式指定点索引、量程和作用方向。

```powershell
snet check-channel --from-capture sample.snetcap --project CS01 --all --module 0
snet check-channel --from-capture sample.snetcap --project CS01 --module 0 --channel 1
snet check-channel --from-capture sample.snetcap --module 0 --channel 1 --point 7 --range-low 0 --range-high 100 --invert --output json
```

| 选项 | 说明 |
|---|---|
| `--module` / `--channel` | 报文里的 `module_index` 和通道号 |
| `--point` | 期望链接到该通道的点的 `packed_index`；不给则只核对通道本身 |
| `--range-low` / `--range-high` | 量程，默认 0 / 100 |
| `--invert` | 反作用点：20 mA 对应量程下限（给了 `--project` 时自动判断）|
| `--project` | 工程根目录：从 `dev_v1.db` 自动读量程与作用方向；不给 `--point` 时还会按模件/通道反查出链接的点 |
| `--interface-address` | 本机在 SNet 网段的地址（实时模式必需）|
| `--duration-seconds` | 实时接收时长，默认 8 秒 |
| `--from-capture` | 改为分析已有 `.snetcap` |
| `--capture` | 顺便把本次抓包存档 |
| `--tolerance-percent` | 一致性容差（占量程百分比），默认 0.5 |
| `--all` | 有工程时按已链接的点扫描，无工程时按抓包中出现的通道扫描。可用 `--module` 限定范围 |
| `--output json` | 输出结构化结果，分享前去除业务标识与读数 |

实时接收前先按[接收诊断](snet-doctor.md)核对本机网卡和端口占用。
原始抓包与导出的现场报告只留在获准的本机目录。

## 量程与作用方向

对于采用 4–20 mA 线性转换的通道，令 `r = (电流 - 4) / 16`。正作用时用
`下限 + r × (上限 - 下限)`，反作用时用 `上限 - r × (上限 - 下限)`。
例如合成输入 8 mA、量程 0–100，正作用预期为 25，反作用预期为 75。
12 mA 正好在中点，无法单凭这一个读数区分方向。

工程中的 `dev_v1.db` 转换块包含上限、下限、斜率和偏置。
检查输出标注的量程来源。点的 `packed_index` 应从点表或已验证的关联取得，
不能套用固定的每模件通道数推算。

| 类型 | 如何核对 |
|---|---|
| 采用线性转换的 AI、AO | 按量程和作用方向比较 |
| 直通的 AI、以温度为单位的 RTD | 比较同单位读数，不套用电流公式 |
| DI、DO | 数字量不做模拟量偏差判定 |

## 怎样解释结果

- **一致**表示本次偏差在容差内。量程跨度 100、容差 0.5% 时，允许偏差为 0.5。不同通道恰好同值也可能得到同样结论。
- **不一致**时先核对站、点索引和通道，再检查量程、作用方向、单位和采样时差。不要为得到一致结果而反转方向。
- **通道异常**时保留诊断状态，先确认采样有效性。
- **缺点值或通道数据**时检查抓包时间范围、来源及解析支持情况。仅凭缺帧不能判定设备离线。参见[只读接收兼容性检查](receive-compatibility.md)。

## 通道一致，画面仍有差异

可以在离线工程里沿同一位号核对。以下假设合成位号为 `TAG_A`，站目录为 `Data01`。

```powershell
snet project hardware CS01 --channels --output json
snet trace CS01 --station 0 --tag TAG_A --output json
snet apu xref CS01 TAG_A --output json
snet pic project CS01 --output json
snet pic find CS01 --station 0 --tag TAG_A --output json
```

1. 在硬件清单中核对站、模件、通道、信号类型及链接。只看通道号可能匹配到另一站。
2. 区分原位号和带后缀的辅助点，再用算法交叉引用检查读取和赋值位置。存在引用不能证明对应程序当前正在执行。
3. 在画面工程中确认目标画面，再核对对象绑定、显示属性与事件目标。显示和操作可以指向不同的点。未命中时先查解析警告和外部资源是否完整。
4. 若还需比较历史、事件和通道快照，先核对各自的采集时间、时区和时钟来源。上电计时不能直接作为日历时间比较。

这些命令只核对所给工程。工程副本与实际运行版本是否一致，需另行确认。
