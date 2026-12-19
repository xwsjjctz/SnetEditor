# 工程 ID 扫描与重新签发（`snet project id-scan` / `set-project-id`）

> 目标：离线列出一份 UWin 工程里所有工程 ID 副本，并一次性把**所有已知副本**改成新 ID，
> 同时重算 UWin 的 CRC32 伴随文件。默认只预览；`--to` 才写新副本，源目录永不修改。

## 1. 为什么不能只改 `ProjectCfg.cfg`

`ProjectCfg.cfg` 偏移 `0x14` 是工程 ID 的主字段，但 UWin 会在很多派生文件里复制同一个 64 位 ID：

| 文件 | 偏移 |
|---|---|
| `ProjectCfg.cfg`（加密） | `0x14` |
| `Cfg/Ft.cfg`（加密） | `0x08` |
| `Cfg/InterStnSync.cfg`（加密） | `0x06` |
| `Cfg/PrjStnLinkSfAuth.cfg`（加密） | `0x04` |
| `Cfg/Odb/General.cfg` | `0x00` |
| `Cfg/apu/ArithID.def` | `0x10` |
| `Cfg/apu/eng00001.prj` | `0x04` |
| `Cfg/apu/eng00002.prj` / `.ext` | `0x20` |
| `DataNN/cfg/CfgPos.cfg`（加密） | `0x07` |
| `DataNN/cfg/DesignIO.cfg` | `0x8C`、`0xA0`、`0x160` |
| `DataNN/cfg/StnLinkSf.cfg` | `0x04` |
| `DataNN/rdb/{alarm,base,dev,dev_v1,dgrp,info}.db` | `0x0C` |
| `DataNN/his/hdb.cfg`（加密） | `0x11C` |
| `DataNN/web/WebSvrCfg.dat`（加密） | `0x2C` |
| `Event/CtlSys.st`（加密） | `0x04` |

我只改了 `ProjectCfg.cfg` 时，`CS01` 里仍有 32 个副本保持旧 ID，算法管理器编译
不会自动替你把 `rdb/*.db`、`DesignIO.cfg`、`Data63/*` 等全部同步。

## 2. 先扫描（只读）

```powershell
snet project id-scan C:\DCS\CS01
```

输出每一处 `文件 @偏移: ID [类别] [encrypted] OK/MISMATCH`，末尾给出：

```text
33 occurrences, 0 mismatches, 0 unclassified, 0 unreadable
```

- `unclassified`：在已知字段之外还发现了同一个 ID，说明还有副本没建模；默认拒绝整体改写；
- `MISMATCH`：某处不是当前工程 ID，说明工程已经不一致；
- JSON 输出：`--output json`。

## 3. 重新签发（默认全部副本）

```powershell
# 预览：只打印将改哪些文件，不写盘
snet project set-project-id C:\DCS\CS01 --id 0x1122334455667788

# 写新副本（源目录不变）
snet project set-project-id C:\DCS\CS01 `
  --id 0x1122334455667788 `
  --to C:\DCS\CS01_ID
```

默认会：

1. 改所有识别到的 ID 字段（包括加密容器，按原算法重新封装）；
2. 重算对应的 CRC32 伴随文件：`*.hash`、`rdb/*_c.db`；
3. 拒绝以下情况：
   - 某个已知字段里是第三种 ID；
   - 旧 ID 还出现在未识别的偏移；
   - 伴随 CRC 与当前文件不匹配；
4. 写完后重新解析副本：新 ID、点数不变，并再次 `id-scan` 确认 `mismatches == 0`。

只改 `ProjectCfg.cfg` 的旧行为保留为：

```powershell
snet project set-project-id ... --project-cfg-only --to ...
```

## 4. 边界

- 这是**离线字节级**工具，不运行 UWin、不调用厂商 DLL、不连接控制器；
- 它只保证“工程文件内部所有已知 ID 副本一致”；UWin 是否还有内存缓存/注册表状态，仍需
  关闭 UWin、重新打开副本确认；
- 改 ID 不等于改站地址，也不等于能直接下装。下装前仍要按
  `snet-download-howto.md` 做版本/文件校验；
- 新 ID 一旦下装到控制器，所有仍持有旧 ID 工程的操作站都会无法在线监视，必须一起更新。
