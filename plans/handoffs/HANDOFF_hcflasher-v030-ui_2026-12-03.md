# HCFlasher v0.3.0 — UI 重写 + 四功能实施完成;真机验证发现两个新问题(进度条不归百、缺看门狗重配不重启)待修

**Date:** 2026-12-03
**Status:** COMPLETED(2026-12-03:看门狗重配/进度归百/抑制冷却/会话捕获门 0x3360/双尺寸 UI 固件地图全部实施,真机复测通过,commit + tag v0.3.0)
**Bead(s):** none
**Epic:** none
**Chain:** `standalone-c4b319bd` seq `3`
**Parent:** `HANDOFF_hcflasher-fota-exec_2026-12-02.md`
**Prior chain:** `HANDOFF_hcflasher-fota-exec_2026-12-01.md` (seq 1) > `HANDOFF_hcflasher-fota-exec_2026-12-02.md` (seq 2) > this

---

## Stale References

父 handoff(seq 2)中以下标识符在 v0.3.0 代码中**已不存在**,遇到时以现状为准,勿按父文档找:

- `UsbTransport` / `open_by_location` / `open_with_filter` / `rusb` 依赖 — v0.3.0 传输层厂商驱动唯一化,全删(transport.rs / 两级 Cargo.toml)
- `DeviceSource` 枚举 / `DeviceId::Usb{bus,address}` — 删除;`DeviceId` 现为 `pub struct { pub symlink: String }`
- `parse_usb_id` / `DeviceRow.kind` — 删除;`DeviceRow = {id,label,serial}`
- `FlashEvent::SessionLatchEcho` — v0.2.46 删除(回显读证伪)
- `blocked` 集 / `forbid_reconnect` 字段 — 本会话轮 2 加入又删除(语义变更:全局门 `forbid_connect`)
- `held: HashMap<String, Box<dyn Transport>>` — 改为 `HashMap<String, HeldEntry{transport, since}>`
- `prepare_for_device()` / `SessionHandshakeFailed` — 父 handoff 已标记 stale,仍未存在
- `usb-pcap2.rows` / `usb-pcap2-failed.rows` / `session-protocol*.md` / `ui-mockup.html` — 文件已清理
- 父 handoff 的"测试固件真值表"**部分过时**:真机二轮日志显示 firmware v2.0.2/treadmill-v2 + CRC 0x78386100 + fw_size=0x00DB4522(14,370,082B)——与父表两行(15,520,220B/0xECD1DC 与 14,370,082B/CRC 0x722ACBE8)都不完全吻合,以真机日志为准,用前先核对用户当前固件文件

---

## Since Last Handoff

父 handoff(seq 2)的走向是"修复锁存概率性 → 提交 v0.2.45 → 协议对齐 → 功能对齐"。实际发生:

- **锁存概率性已彻底解决**(v0.2.46):3 个子 agent 逆向 rc146-mfc.exe 锁存机制 + 用户提供的两份抓包(orig-reset-idle/start.pcapng)证明:原版 = 每次枚举立即写 0xA5、无门控无回显、host 零保活;根因 = 此前 +300ms 回显读落在 ROM 阶段过渡窗口内楔死 IN 通道。v0.2.46 对齐后**真机单按 RESET 锁存 100%**
- **日志体系上线**(v0.2.47):诊断消息降 Debug 级、前端默认"信息+"过滤、全量落盘 hcflasher.log(16MB 轮转)
- 仓库清理(16 旧 exe / 68MB rows / 过时文档)+ 提交 c2ee1ff(v0.2.47)
- **v0.3.0 大版本**:UI 全量重设计(八轮迭代定稿 V6 交互原型)+ 四个原版对齐功能(统计/自动烧录/自动复位/禁止连接)+ 分区控制,由两个并行实施 agent 完成(后端 Rust / 前端 React)
- 真机验证两轮:第一轮 4 个问题(阶段对不上/自动开始不触发/复位不可见/禁止连接语义)→ 第二轮 agent 修复 → 第二轮真机:烧录全链成功、自动烧录正确触发、**但发现 2 个新问题**(进度条不归百、缺看门狗重配设备不重启)——修复方案已定位,**未实施**

## Reference Documents

- `plans/handoffs/HANDOFF_hcflasher-fota-exec_2026-12-02.md` — 父 handoff(seq 2):协议/锁存机制/已证伪清单/watcher 演进/vtable/信箱命令族/DDR 操作码/FOTA header 全表都在里面
- `docs/protocol.md` — 人可读协议(已按 2026-12-02 证据修订,含 §11 与原版差异表)
- `docs/latch-mechanism-original.md` — 原版锁存机制闭环文档(100% 锁存的依据)
- `docs/HC_FOTA_FORMAT_HANDOFF.md` — FOTA 容器权威格式(§6 CRC 链式算法是分区补丁的依据)
- `design-demos/v6-interactive.html` — **UI 定稿交互原型**(布局/样式/交互的唯一视觉基准)
- `design-demos/direction-approved.md` — 八轮设计决策记录(gate 文件)

## The Goal

复刻 HiChip 官方烧录工具 HCProgrammer.exe,做成 UI 更优雅的独立程序 HCFlasher。用户明确:只实现 USB 模式(VID_1CBE&PID_0005 / VID_6871&PID_1700),不实现串口烧录。当前里程碑 = **v0.3.0**:V6 原型 UI 落地 + 四个原版对齐功能(会话统计、自动开始烧录、烧录完成自动复位、禁止设备连接)+ 分区控制(勾选决定哪些分区被烧录)。剩余 = 修复真机二轮发现的 2 个问题,真机复测通过后提交 + tag v0.3.0。

## Where We Are

- 仓库:main 分支,最后提交 c2ee1ff(v0.2.47);**工作树 23 个文件已 git add -A staged 未提交**(v0.3.0 全部改动 + design-demos 定稿产物)
- `hcflasher-dist/hcflasher-v0.3.0.exe`(12-03 08:42 构建)= 当前测试版;旁边保留 v0.2.47.exe(上一发布)
- 测试基线:**cargo test --workspace 41+1 全绿**(原 37+1 + phase 映射表 + 分区补丁 + auto_reset 两态);clippy -D warnings 零警告;windows-gnu 双 check 过
- **后端架构(v0.3.0)**:
  - transport.rs:厂商驱动唯一化——UsbTransport/DeviceSource/DeviceId::Usb/rusb 全删;`DeviceId = pub struct { pub symlink: String }`;`DeviceInfo = {symlink, serial: Option<String>}`;非 Windows list 返回空
  - commands.rs:`DeviceRow{id,label,serial}`,label = "HC16xx 烧录器 #N"(symlink 排序后 1 基);flash_device 去 kind;JobRegistry 增 watcher_cfg/last_flash/selected_firmware/suppress_auto/HeldEntry{transport,since};spawn_flash_job 抽出供手动+自动共用
  - fota.rs:`FlashOptions{skip_parts: Vec<String>, auto_reset: bool=true}`;`patch_skip_partitions()`(条目表@0x60、names 按索引对齐、命中 32B 清零、§6 链式重算 payload_header.crc;**默认关闭,设备端零化条目处理需真机验证**);`FlashEvent::SessionReleased`(auto_reset=false 时不发);`phase_of_event()` 纯函数;FlashEvent 去 Copy 留 Clone(含 String)
  - firmware.rs:`partitions() -> Vec<(String,u32)>`(names↔条目索引配对,仅 entry_type==0);`is_container()` 扩展口径(≥0x440 且 entry_number∈1..=31;旧口径 word4==0x5A5AA5A5 对真实固件恒 false——word4 是机型名)
  - watcher(commands.rs):每次 tick 读 WatcherCfg;**forbid_connect 全局门**(开启=跳过全部捕获锁存+逐出所有 held);自动烧录:selected_firmware(优先)→last_flash 回退→皆无不触发;`suppress_auto` 集合(任务结束 Ok/Err 都插入,eviction 移除)防"成功→复位→3s 又自动烧"死循环;手动 flash_device 不受 suppress 影响
  - tauri.conf.json:0.3.0、窗口 1340×630(min=默认,bench 1280×570 固定布局)、**withGlobalTauri:true**
  - capabilities:default.json(main)+ core:webview:allow-create-webview-window + core:window:allow-set-focus;log-window.json(hcflasher-log)+ core:event:default
- **前端架构(App.tsx + styles.css 全量重写)**:
  - 顶栏:统计条(ok/fail/total 可内联修正,total 按 ok=total−fail 拆分;rate 只读;重置)→ `.vsep` → go-top 开始烧写按钮("N 台就绪"/disabled)
  - 三列(align-items:start):设备列(devcard 圆角卡片 + auto-hint 摘要)| 中央(收起=芯片SVG+58px 大读数;展开=固件居中 max-width 470)| 右列(收起=固件栏;展开=设置面板无边框)| 右缘 vtab(烧录行为/分区控制,点击展开/切换/再点收起,固件移中、插画隐藏)
  - **阶段状态机**:后端 `phase_of_event` 产出 → payload.phase(0..=6)+ payload.percent(阶段百分比)→ 前端 per-jobKey phaseState;管线七节点 `<done ==now(橙+%)> >待`;设备行进度条 = overall = (phase+(pct??0)/100)/7*100;中央大读数 = 阶段百分比
  - 日志抽屉:绝对定位叠加不改窗口;固定头部 = 设备筛选/级别筛选(调试(全部)/信息+/成功/警告+/失败,默认信息+)/自动滚动 chip/复制全部/导出 log/清空/独立窗口/诊断/收起;`.lg-scroll` 时间序自动滚底
  - 独立日志窗口:WebviewWindow(label "hcflasher-log",url "logwindow.html")+ `log://snapshot`/`log://push`/`log://snapshot-request` 事件握手;__LOG_SNAPSHOT 上限 500
  - 保留管线:append_log_file 全量落盘、log_file_path 调试行、flash://event→appendLog+percent+finished/failed→busy 清除、1s 设备轮询、2s reap_jobs
- **真机二轮验证结果**(2026-12-03 08:43-08:45,treadmill-v2 v2.0.2):全链成功——自动烧录正确触发(就绪 3s 后)→ 锁存/标记补写(0xFCA51995)/芯片 ID/CRC/DDR init(0x8000000=128MB)/updater/FOTA 直写 15.6s/校验/探针/EXEC/alive/NOR 0→99%(53 秒)/FINISH=0/会话已释放 ✓;禁止设备连接开→关工作正常
- **两个新问题(本 handoff 核心,修复方案已定位见 Where We're Going)**:
  1. FINISH 后设备行进度条停在 **85%** 不归百(85% = 阶段5/99% 的加权整体值;done 态没有钳到 100%)
  2. **烧录完成后设备没有重启**——原版靠 FINISH 后**看门狗重配**让 SoC 复位;我们只写 0x00 释放,updater 永远活着
- 附带观测:第二次烧录尝试读回会话标记 `0xFF5A1995`(+2 字节 = **0x5A**,非 0xA5)——FINISH+复位后的设备 ROM 状态信号,与枚举器 0x5A 丢弃判据呼应,记入未解之谜

## What We Tried (Chronological)

### UI 设计(八轮,huashu-design skill)
| 轮 | 内容 | 结果 |
|---|---|---|
| 1 | 三方向:Rams 仪器面板/深色 SaaS 工程台/示波器荧光屏 | **全部否决**("都不行");三族记入品味档案 |
| 2 | D 烧录单据/E 聚焦环/F 芯片工位 + 4 修订(可读名/去专业信息/多设备/固件入口) | D+F 风格获认可 |
| v2 | F 构图×D 版式融合;固件↔控制换位;统计右上角可修正重置;固件 D 式表格线 | 采纳 |
| v3 | 开始烧写→中心;控制收进下拉;Enable Part Edit 占位 | 采纳 |
| v4 | 方案A 弹窗双TAB/方案B 双侧展开 | **否决**;用户提出方案 C 思路(右列展开/固件移中/插画隐藏/窗口不变) |
| v5 | 方案1=C修复版/方案2 整页切换/方案3 底部抽屉 | **使用方案 1** + 四点精修 |
| v6 | 三状态静态稿(收起/展开A/展开B) | 用户要求可交互版 |
| 交互版 | 完整模拟(阶段/统计/自动行为)+ 三轮修订(设备卡片/日志工具条/顶栏按钮/面板去框/顶部间隔/滚动条) | **定稿**;窗口高度子 agent 实测 562.6 → bench 570px |

### v0.3.0 实施与真机验证
| 轮 | 内容 | 结果 |
|---|---|---|
| 实施 | 后端+前端两个并行 agent,契约先行 | 40+1 绿/构建零错/1340×630 |
| 真机 1 | HC16D3000V20 固件实测 | 烧录成功但 4 问题:阶段对不上/自动开始不触发(且完成后误触发一次,死循环风险)/复位不可见/禁止连接语义错;独立窗口被拦截(window.open 在 Tauri 不可用);观测 0xFF5A1995 |
| 修复轮 2 | 后端(phase 状态机进 payload/SessionReleased/selected_firmware/suppress_auto/forbid_connect 全局门/WebviewWindow 基础设施)+ 前端(阶段渲染/三态流转/改名/WebviewWindow+logwindow.html) | 41+1 绿/构建零错 |
| 真机 2 | treadmill-v2 v2.0.2 实测 | **全链成功 + 自动烧录正确触发 + 复位流转可见**;2 新问题:进度条 85% 不归百 / 设备不重启(缺看门狗重配) |

## Key Decisions

1. **阶段状态机放后端**:`phase_of_event(&FlashEvent) -> Option<(u8, Option<u8>)>` 纯函数(单一事实源),payload.phase 透传前端只渲染——修复"阶段/进度/日志对不上"的正确位置
2. **自动烧录固件来源 = selected_firmware**(firmware_info 命令时记录),不再依赖 last_flash;**suppress_auto 防死循环**:任务结束(Ok/Err)插入、eviction(设备消失=用户 RESET)移除——"成功→复位重枚举→3s 又自动烧"死循环由此堵死
3. **禁止连接 = 全局门**(用户澄清):forbid_connect 开启时不捕获任何设备+逐出已持有,默认关;原"成功后禁单设备"(blocked 集)按用户澄清删除
4. **分区跳过 = 烧录前补丁容器**:32B 条目清零 + §6 链式重算 payload_header.crc(word0 由既有 fix_crc 覆盖);**默认关闭**——设备端对零化条目的处理未真机验证
5. **is_container() 扩展口径**:word4==0x5A5AA5A5 旧判据对真实固件恒 false(word4=机型名),新增"≥0x440 且 entry_number∈1..=31";副作用 firmware_info.container 对真实固件 false→true
6. **watcher 自动烧录选项来源**:last_flash(上次手动),无则默认(空 skip_parts、true auto_reset)
7. **UI 视觉基准 = design-demos/v6-interactive.html**(交互原型即规格);bench 1280×570 由子 agent 实测四状态需求 562.6px 定稿;窗口 1340×630 min=默认(固定 1280 宽布局,再小只裁切)
8. **huashu-design 三方向门不豁免**:第一轮三方向全部否决后重新生成;用户否决的三族(浅灰仪器面板/深色SaaS卡片/示波器荧光屏)已记入本机品味档案(~/.huashu-design/experience.md)
9. **日志 = 全量落盘 hcflasher.log**(16MB 轮转,exe 旁)+ 前端内存统计(会话级)+ __LOG_SNAPSHOT 上限 500
10. **拒绝的方向(勿重试)**:Rams/SaaS/示波器三种视觉族;window.open 做子窗口(Tauri 拦截);事件驱动即时锁存+回显读(v0.2.46 已证伪);Rams 式 keep-alive(原版零保活)

## Evidence & Data

### 真机二轮时间线(2026-12-03,固件 v2.0.2/treadmill-v2,CRC 0x78386100,fw_size=0x00DB4522=14,370,082B —— 与父 handoff 固件真值表不吻合,以日志为准)
| t | 事件 |
|---|---|
| 08:43:40 | 禁止设备连接 开→关(用户测试全局门,工作正常)|
| 08:43:53 | 选固件(v2.0.2 treadmill-v2;烧写分区: boot 434.1KiB/eromfs 240KiB/user_data 7.3MiB/firmware 5.2MiB/persistentmem 0.2KiB)|
| 08:44:04→05.9 | 捕获→逐出→重捕获(梯子,正常)|
| 08:44:09.058 | **自动开始烧写(就绪 3s 后)**← 自动烧录首次正确触发 |
| 08:44:09-29 | 锁存/标记补写 0xFCA51995/芯片 ID 0x1600af01/DDR init 128MB/updater/FOTA 直写 15.6s |
| 08:44:25 前 | firmware_info 输出烧写分区行:boot 434.1KiB · eromfs 240.0KiB · user_data 7.3MiB · firmware 5.2MiB · persistentmem 0.2KiB —— **partitions API 对真实固件工作正常**(分区控制列表的数据源)|
| 08:44:27 | Run Updater success · alive=0xEEEEAAAA |
| 08:44:27→08:45:20 | NOR 0→99%(53 秒,设备端回报)|
| 08:45:20.943 | **FINISH = 0 · 烧写成功** |
| 08:45:20.945 | 会话已释放(0x00 写入)|
| (之后) | **设备未重启**(无重枚举)← 新问题 2 |

### 真机一轮时间线(2026-12-02 17:47-17:53,HC16D3000V20 v58.45.242)
| t | 事件 |
|---|---|
| 17:47:28 | 手动开始烧写 → 全链成功(FOTA 16s/NOR 53s/FINISH=0)|
| 17:48:38.260 | FINISH 后 18ms 设备重枚举,watcher 重捕获 |
| 17:48:41.281 | **自动烧录误触发**(对刚复位设备;3s 后)→ 17:48:43 DDR init 失败"设备没有连接"(0x8007048F)→ 幸运失败,暴露死循环风险 |
| (观测) | 第二次尝试会话标记读回 **0xFF5A1995**(+2=0x5A)——FINISH+复位后的 ROM 状态,与枚举器 0x5A 丢弃判据呼应 |

### 前后端命令契约(v0.3.0 实测口径)
```ts
list_devices() -> {id, label, serial|null}[]              // id=symlink, label="HC16xx 烧录器 #N"
flash_device({id, firmwarePath, skipParts, autoReset})    // skipParts/autoReset 必传(缺省 Tauri 报参数错)
get_watcher_cfg() -> {autoStart, delaySecs, forbidConnect}
set_watcher_cfg({autoStart, delaySecs, forbidConnect})    // delaySecs 夹 1..=60
firmware_info({path}) -> {...原有字段, partitions:[{name,size}]}
// flash://event payload {device,kind,message,percent,phase:number|null,level}
//   phase 0..=6:0建立会话 1初始化内存 2写入烧录程序 3写入固件 4启动烧录程序 5烧写闪存 6完成;null=无关事件
//   新 kind:"released"(SessionReleased);"autostart"/"autostart-failed"/"skip"
```

### 事件→阶段映射(fota.rs phase_of_event,单一事实源)
| phase | 阶段 | 事件 |
|---|---|---|
| 0 | 建立会话 | SessionLatched/SessionMagic/ChipId/CrcFixed/PartitionSkipped/PartitionPatchDone |
| 1 | 初始化内存 | DdrInit |
| 2 | 写入烧录程序 | UpdaterWritten |
| 3 | 写入固件 | FotaMode/DownloadFotaDone/VerifySlice → None;FotaWriteProgress → percent=written*100/total |
| 4 | 启动烧录程序 | RunUpdater/Ok/Fail/UpdaterAlive/BootParamsProbe/PostMortem |
| 5 | 烧写闪存 | UpgradeOngoing → None;Progress → percent 透传 |
| 6 | 完成 | Finished(code==0→100,失败 None);SessionReleased → (6,None) |
| None | 不推阶段 | WatchdogDisabled/WaitDiag/UpdaterWait/ChunkServed |

### 分区补丁算法(fota.rs patch_skip_partitions,默认关闭)
```
前提:is_container() 新口径;skip_parts 非空
1. payload_header @0x40:entry_number@0x44,条目表 @0x60 起 31×32B
2. names = partinfo_names()(按条目索引对齐)
3. 命中 skip_parts 且 len>0 的条目 → 32B 整体清零 → 发 PartitionSkipped{name}
4. payload_header.crc(@0x40+0,字段自身清 0)= crc32(0, ph[清0],1024) 续 crc32(payload)  ← §6 链式
5. word0 由既有 fix_crc 覆盖(流式 CRC 拼接等价,注释已补)
风险:设备端对零化条目的处理未真机验证
```

### 看门狗重配序列(原版 FINISH 成功路径,vtable+0x54 FUN_0041ce80——**新问题 2 的修复规格,照抄**)
| 族码(芯片 ID 判定) | 序列 |
|---|---|
| ==3(HC17xx,0x1700Axxx,掩码 0xfffff000)| `0xB881851C←0x1ACCE551`(解锁)→ `0xB8818500←0xFFFFFFF0` → `0xB8818504←2` → `0xB8818508←0xC100` → `0xB881851C←0`(重锁)|
| 1/2(HC15xx/HC16xx)| `0xB8818500←0xFFF9900C` → `0xB8818504←0x26` |
| 族码来源 | 芯片 ID 读 0xB8800000:0x1512xxxx→1、0x1600xxxx→2、0x1700xxxx(0xffffc000)→2、0x1700Axxx→3;读失败回退 1 |

原版成功路径完整顺序(信箱循环 0x41b5b0 尾):写 0x00 @0xB8818A02 → SendMessage(0xf1,1,0) → **Sleep(1000)** → 看门狗重配(vtable+0x54)→ vtable+0x60 关句柄。**看门狗踢出 → SoC 复位 → 启动新固件 = "烧录完成后设备重启"的机制**。

### 测试与构建状态
| 项 | 值 |
|---|---|
| cargo test --workspace | 41 passed + 1 doctest(phase 映射表/分区补丁/auto_reset 两态为新增)|
| clippy -D warnings | 零警告 |
| windows-gnu check(core+app)| 过 |
| npm build(tsc+vite)| 零错误,logwindow.html 已入 dist |
| 构建产物 | hcflasher-dist/hcflasher-v0.3.0.exe(12-03 08:42)|

## Code Analysis

- `fota.rs::patch_skip_partitions(&mut FirmwareImage, &FlashOptions)` — 补丁入口;在 chip ID 之后、CRC 修复之前调用;门控 = is_container() 新口径 && !skip_parts.is_empty()
- `fota.rs::phase_of_event(&FlashEvent) -> Option<(u8, Option<u8>)>` — 阶段映射纯函数;FotaWriteProgress 用 u64 中间量防溢出,saturating+clamp 0..=99,total=0→0
- `fota.rs` 成功路径顺序(现状):FINISH 事件 → `write_mem(REG_GPIO_RESET,&[0])`(条件 `auto_reset && !skip_reset_gpio`)→ `SessionReleased` → 返回。**缺:Sleep(1000)+ 看门狗重配**(新问题 2)
- `fota.rs` 芯片 ID/族码:读 0xB8800000 → family 判定已在流程内(updater 选择用),该值在 FINISH 路径可用(作用域确认后复用)
- `commands.rs::spawn_flash_job` — 手动+自动共用;线程结束插入 suppress_auto;成功后原 blocked.insert 已删
- `commands.rs::from_event` — FlashEventPayload.phase 由 phase_of_event 填充;SessionReleased kind="released"
- watcher tick 顺序:读 cfg → forbid_connect 门(逐出+跳过)→ eviction(同步清 suppress_auto)→ 捕获/锁存 → auto_start 检查(suppress 跳过)
- App.tsx:phaseState Map<jobKey,{phase,pct}>;overall=(phase+(pct??0)/100)/7;`device://held` 清 finState/finMsg/phaseState/released;`log://snapshot-request` 回放握手

## done 冻结 bug 精确定位(新问题 1 的修复入口)

- 症状:FINISH=0 到达后,设备行进度条停在 85%(= 阶段5/99% 的加权 overall (5+0.99)/7≈85.5%),没有跳到 100%
- 加权公式本身正确:Finished → phase_of_event 返回 (6, Some(100)) → overall=(6+1)/7=100%
- **嫌疑点(按可能性排序)**:① 事件处理器对 finished 事件先写 finState=done,渲染端 done 分支可能直接渲染 finState 而不再读 phaseState(bar width 计算的分支条件)→ 修法:done 渲染分支强制 width:100%;② 事件处理器内 finState 与 phaseState 的写入顺序/守卫(finStateRef 闭包防陈旧逻辑可能把 finished 事件的 phase 更新拦掉);③ 中央读数 done 分支显示 ✓ 不受影响,仅设备行受影响——对照原型交互版(v6-interactive.html 的 finish(d) 逻辑)可参考正确实现
- 顺带评估:阶段5 长时间停在 99%(设备端 NOR 校验期 ~5 秒)时加权条显示 85% 是否易误读——可选改法:设备行 sub 行显示阶段名+阶段百分比为主,进度条为辅

## 锁存机制速查(v0.2.46 定稿,详见 docs/latch-mechanism-original.md)

- 锁存 = 每次枚举到达**立即**单笔写 0xA5 → 0xB8818A02(wire 见下),写后彻底静默;无门控/无回显/无保活
- RESET 后首次枚举必有 ~1.05s ROM 阶段过渡重启(锁存拦不住,寄存器跨过渡持久);迭代 2 锁住即永久自持
- FSM 语义:空闲重连每次重锁;升级窗口(0x10→0x20→0x40)不重锁;state+0x3360 全局门 = 成功后不再锁(原版)
- 枚举器初扫读回 1B:**==0x5A → 静默丢弃设备**;非 0x5A → 登记。读回观测值 0x00/0x08/0xA5/0x5A(0x5A/0x08 设备侧写入者未解)
- 真机 v0.2.46 单按 RESET 锁存 100%

## USB wire 协议速查(16B 小端包头 + 数据,调试抓包必用)

```
WRITE:{A1 A0 91 19, addr, len, 0} OUT → 数据 OUT(≤0x400/块)→ 4B 状态 IN(值不校验)
READ :{B1 B0 92 19, addr, len, 0} OUT → 数据 IN(≤0x200/块,无状态读!)
EXEC :{C1 C0 93 19, entry, 0, 0} OUT(入口在 +4;无状态读)
锁存写实例:a1a09119 028a81b8 01000000 00000000 + a5 + 00000000(ack)
```

## 信箱命令速查(updater 运行期,0x80000000 控制 / 0x80000100 数据)

- 0x1001 进度查询(word3=0-100)/ 0x1002 FINISH(word3=结果码)/ 0x1000 设备→host chunk 请求(host 从不发)
- 0x1003-0x100d Dump/Program 族 / 0x100e memtester / 0x1018 Flash UID / 0x1019 OTP 认证
- 数据信箱 28B 记录应答:state=2、cmd 1→2、crc32(0,记录) 续 crc32(数据)——**当前复刻 cmd 回显 1 未对齐**(protocol.md §11 差异表)

## 已证伪清单(从父 handoff 继承 + 本会话新增,勿重查)

1. EXEC 前缺失尾部写入 —— 原样透传(文件尾部即 partinfo)
2. 写速 5 倍差异 —— 时间戳逐位相同(933KB/s=带宽上限)
3. DDR init 脚本不一致 —— 逐笔一致
4. uncompressed_length 需修正 —— 原始已正确
5. 0x5A 门禁 —— 原版语义 = 丢弃设备,非门禁
6. EXEC 入口 +8 —— 正确在 +4(v0.2.16-30 失败根因)
7. 双重 0xA5 锁存 —— 每次到达一笔(升级窗口除外)
8. 缺失启动命令 0x1000 —— host 从不发送
9. 先写 0x1995 会话标记 —— host 全镜像零引用(ROM 自写)
10. 保活健康检查延长窗口 —— v0.2.44 证伪
11. settle 稳定期 —— 设备直接上电
12. 事件驱动即时锁存+回显 —— 回显读楔死 ROM IN 通道(v0.2.46 根因)
13. 锁存时机越早越好 —— 立即锁存=原版语义(旧"78ms 被拒"结论已作废重判)
14. 串口烧录 —— 用户明确不需要
15. **(新)window.open 做子窗口 —— Tauri WebView 拦截,必须 WebviewWindow**
16. **(新)事件阈值套设备端 NOR 进度 —— 阶段必须用后端 phase 字段**

## 日志体系速查(v0.2.47)

- 落盘:`append_log_file({text})` 每次 appendLog 同步调用;`hcflasher.log` 在 exe 旁(不可写回退 %APPDATA%\hcflasher);追加模式跨运行累积;16MB 轮转 .old;用户当前日志在 `E:\hichip\image-group\hcflasher.log`
- 级别梯子:调试(全部)/信息+(默认)/警告+;行格式 `[HH:MM:SS.mmm] [source] [级别] 消息`
- 启动行带日期 = 会话分隔;真机日志证据都在 hcflasher.log(两轮真机的完整日志由用户提供,已摘录进本文件)

## 前端实施偏差表(实施 agent 自报,均闭环)

| 偏差 | 理由 |
|---|---|
| 倒计时 sub 行未做(后端 watcher 驱动) | 前端不知 readySince;显示静态"自动烧写已启用(延迟 Ns)" |
| 「诊断」按钮置于收起 ▴ 前 | 折叠动线一致 |
| 级别筛选合并:调试(全部)/信息+/成功/警告+/失败 | 成功/失败精确过滤,其余梯子;默认信息+ |
| go-top 仅触发"已就绪"设备(不重试 fail) | 契约第 9 条字面;原型 fail 重试行为未保留 |
| 抽屉头部小按钮 ~11px | 原型定稿优先于 44px 触达规则 |
| log://push 用结构化 {entry:{t,lv,msg}} | 子窗口需要级别配色;两侧都在前端改动内 |
| 新增 log://snapshot-request | 子窗口就绪后请求回放快照,防竞态 |

## Files Changed(v0.3.0,全部已 staged 未提交)

### Source code
- crates/hcflasher-core/src/transport.rs — 厂商驱动唯一化(删 rusb/UsbTransport/DeviceSource/DeviceId::Usb)
- crates/hcflasher-core/src/win_driver.rs — list_driver_devices 新 DeviceInfo 形状
- crates/hcflasher-core/src/fota.rs — FlashOptions 扩展/分区补丁/SessionReleased/phase_of_event/auto_reset
- crates/hcflasher-core/src/firmware.rs — partitions()/as_bytes_mut()/is_container 扩展
- crates/hcflasher-core/src/lib.rs — 文档更新
- app/src-tauri/src/commands.rs — 命令契约 v0.3.0/watcher 配置与自动烧录/phase 透传/spawn_flash_job
- app/src/App.tsx — **全量重写**(V6 原型落地 + 修复轮 2)
- app/src/styles.css — **全量重写**(原型 CSS)

### Tests
- crates/hcflasher-core/src/fota.rs 测试模块 — phase_of_event_mapping_table/分区补丁/auto_reset 两态(共 3 新增,总 41+1)

### Data & results
- design-demos/v6-interactive.html — UI 定稿交互原型
- design-demos/direction-approved.md — 设计决策 gate 记录
- design-demos/_shots/final-*.png ×5 — 窗口高度验证证据
- app/public/logwindow.html — 独立日志窗口页(WebviewWindow url)

### Config
- app/src-tauri/tauri.conf.json — 0.3.0/1340×630/withGlobalTauri
- app/src-tauri/capabilities/default.json — main + create-webview-window + set-focus
- app/src-tauri/capabilities/log-window.json — 新增(hcflasher-log)
- Cargo.toml / crates/hcflasher-core/Cargo.toml — 0.3.0 / 删 rusb

## User Feedback & Preferences (REQUIRED)

1. 「请你完成剩下内容」→「查看交接文档然后给出余下工作内容」— 会话起点(执行 seq2 交接)
2. 「请你通过子agent逆向分析原版的exe…如何使CPU保持在等待烧录状态的,若需要我抓USB包或提供其他证据,告诉我一声」+ 提供两份抓包 — 授权逆向并供证据
3. 「很好现在能够100%锁存了,现在需要你删除无用文件、过时文件。完成后,修正文档中部分错误的描述。或补充文档缺失的内容」— 清理+文档修订
4. 「提交」(v0.2.46/47 两次)
5. 「现在需要你完善程序的日志信息,调试信息应该显示在调试等级,默认应该显示信息级别」+ 「这种信息也属于调试」(进度行降级)+ 「现在需要你在exe执行处写一个日志文件,默认写入全部日志信息」
6. 「提交时忽略hcflasher/hcflasher-dist」+「提交」
7. 「现在需要你完成原版的成功计数和成功率统计、自动开始烧录、烧录完成自动复位和禁止连接功能 并将版本更新为v0.3.0 UI需要重新设计,先给出html的效果图,日志不占主体.可以使用技能huashu-design来设计」
8. 「我觉得这三个方案都不行,请你重新生成」(第一轮三方向全否)
9. 「我装了火狐浏览器,你可以截图」
10. 「D和F的风格我觉得可以」+ 四点信息修订(设备名不可读/专业信息太多/多设备/固件入口)+ 代码逻辑(仅厂商驱动)
11. V2:「固件和控制的位置应该交换」「会话统计可以仅在右上角展示」「统计数据可以被修正或者重置」
12. V3:「开始烧写按钮可以放置在中心的图标下方」「控制部分应该通过一个下拉框或其他操作之后再在UI上展示」「应该添加原版中的 Enable Part Edit 操作」
13. V4 后:「我已经舍弃AB方案了,请你着心生成新的方案」+ 提出方案 C 思路
14. V5:「使用方案1」+ 四点精修(侧按钮移除入口在右缘/固件栏底部对齐/TAB 即入口右缘/分区控制=控制哪些分区被烧录)
15. V6:「V6的实现存在较多问题,请你实现可交互版本」→ 交互三轮修订(设备卡片圆角/日志工具条+独立窗口/开始烧写顶栏最右+明显间隔/面板去外框)+「所有状态在主窗口的顶部都存在大量间隔…」+「你读取的是展开动画的中间状态,请你使用子agent分析…」
16. 「现在所有元素都具备了,现在需要你通过子agent给出一个合适的窗口大小…主窗口底部存在大量空白」
17. 「开始正式实施」
18. 真机一轮反馈:「现在只是一个空壳,很多功能都没有实现」+ 四问题 + 完整日志
19. 真机二轮反馈(本 handoff 核心):「烧录器 #1在日志上显示已经完成,但设备列表中的进度才到85%」「烧录完成后设备没有重启,请你通过逆向原程序实现」+ 完整日志
20. 「当前对话上下文可能不足了,请你使用handoff产出交接文档,以便我新开会话」

**核心纪律(贯穿)**:真机验证后才 commit;同类修补用 --amend;版本号每轮递增;中文交流;日志可定位原因;cfg(windows) 必须 windows-gnu 检查;批量替换后 grep 验证;**设计决策用 huashu-design 流程(三方向门+gate 文件)**;用户澄清语义时以澄清为准(如禁止连接)。

## Where We're Going(下一会话任务,按序)

1. **修进度条不归百(前端,小)**:Finished(code==0) 到达后设备行/中央读数进度钳 100%——overall 公式本应 (6+1)/7=100%,疑 done 分支冻结了阶段5 时的加权值 85%;同时检查 phaseState 在 finished 事件时是否被正确更新(事件处理器顺序)。顺带考虑:阶段5 长时间 99% 时加权条 85% 是否易误读(可改为阶段5 内显示设备端%为主读数)
2. **实现看门狗重配重启(后端,新问题 2 的修复)**:fota.rs 成功路径在 SessionReleased 之后按原版顺序补:`Sleep(1000)` → 看门狗重配(vtable+0x54 序列,族码分支见上文"看门狗重配序列"表;族码来源=芯片 ID 0xB8800000,HC16xx=0x1600xxxx→family 2)→ 发事件"看门狗已重配,设备即将复位重启"(可新增 FlashEvent::WatchdogRearmed→phase 6)→ 关句柄(job 结束)。注意:需要 transport 仍开着(在 job 线程内、SessionReleased 之后执行);Sleep(1000) 在 job 线程可接受
3. **重新构建 build-win.sh → 真机复测**:烧录成功后设备应数秒内重启进新固件(重枚举,watcher 捕获回"已就绪");进度条 FINISH 时归百
4. **复测通过 → commit + tag v0.3.0**(用户已批准提交机制;提交信息含 V6 UI + 四功能 + 分区控制 + 本轮修复)
5. 后续遗留(非阻塞):分区控制设备端真机验证(默认关);0x5A 后置状态解读;差异表剩余项(chunk cmd 2/PROGRESS 4 圈/0x00 成败都写/OTP)

## Risks & Blockers

- **看门狗重配的副作用**:写 0xB8818504←0x26 后看门狗开始倒计时(~数秒),若 job 线程此时还持有句柄做其它操作,设备复位会断连——顺序必须严格"最后一步";失败路径不踢看门狗
- suppress_auto 与自动烧录的交互:用户改设置(forbid_connect 开→关)后,已 suppress 的设备仍抑制直到设备消失——如需"改设置立即解除"再评估
- 分区控制:设备端对零化条目的接受度未验证(默认关,开启后 FINISH 异常即此因)
- 真机二轮日志止于 08:45:20——设备"没有重启"的判定基于无重枚举记录;修复后应看到 FINISH+数秒 → 重枚举 → 捕获
- gen/schemas/capabilities.json(tauri 生成物)已随 staged 变更,正常

## Open Questions

- FINISH+复位后设备 lane2 读回 0x5A(0xFF5A1995)是什么状态?与枚举器 0x5A 丢弃判据、v0.2.44 时代观测的 0x08 什么关系?(ROM 侧,已有未解之谜清单)
- 原版 Sleep(1000)(0x00 写入与看门狗重配之间)的确切目的?(照抄即可,不必逆向)
- HC17xx-A(family 3)设备的看门狗序列未真机验证(当前只有 HC16xx)

## V6 原型交互行为规格(前端实现的验收基准,design-demos/v6-interactive.html)

| 区块 | 行为 |
|---|---|
| 设备列表 | devcard 圆角卡片;行 = 名称+状态点(烧写中橙色呼吸/已就绪绿/成功/失败)+进度条+sub(当前阶段);点击选中(橙色渐变高亮);消失即逐出 |
| 中央舞台 | 收起 = 等距芯片 SVG + 58px 大读数(阶段百分比/✓/✗/—)+ 阶段名;展开 = 固件栏居中(max-width 470) |
| 右缘 TAB | 垂直无边框文字;激活 = 橙色 + 左 2px 橙条;点未激活 → 展开面板+固件移中+插画隐藏;点激活 → 收起还原 |
| 烧录行为面板 | 三开关 + 延迟输入(1-60 clamp);foot-hint「设置即时生效 · 再点当前 TAB 收起,恢复芯片视图」 |
| 分区控制面板 | 主开关(关=按固件定义全部烧录,列表置灰)+ 勾选行(checkbox 橙色 ✓)+ foot-hint「未勾选的分区本次烧写将跳过」 |
| 管线 | 七节点 done/now/待;now 节点橙框发光 + 百分比;done 全绿 |
| 日志抽屉 | 固定头部工具条 + 时间序滚动区;自动滚动跟随;行 = [级别] 时间 · 消息 |
| 窗口 | bench 1280×570;内容顶对齐(align-items:start);foot 贴底 |

## 窗口高度实测明细(子 agent:DOM 注入 + PNG 像素扫描双路验证)

| 状态 | top | cols 内容需求 | pipe | foot | 需求高度 |
|---|---|---|---|---|---|
| 收起 | 71.0 | **364.7**(devcol 336.7 > stage 332.0 > fw-col 271.8 > tabstrip 206.8)| 71.1 | 53.8 | **562.6** |
| 烧录行为面板 | 71.0 | **364.7**(devcol 336.7 > panel 278.1)| 71.1 | 53.8 | **562.6** |
| 分区控制面板 | 71.0 | **364.7**(devcol 336.7 ≈ panel 336.5)| 71.1 | 53.8 | **562.6** |
| 日志抽屉 | 同收起(抽屉 absolute 不占布局)| — | — | — | **562.6** |

→ bench 高度取 **570px**(562.6+7.4 呼吸);四状态同高是因为 align-items:start 后最高列都是设备列。devcol 高度大头是 auto-hint 虚线框(3 行)——真实实现精简提示行则 stage(332)接管,570 仍有富余。

## 四功能语义规格(v0.3.0 后端实现口径)

| 功能 | 精确语义 | 已知偏差/备注 |
|---|---|---|
| 统计 | 前端内存态;kind "finished" code==0 → ok++、kind "failed" → fail++(每事件计一次) | **已知 quirk**:打开设备失败也发 "failed" → 计入 fail;自动烧录被抑制前的失败尝试也计入 —— 如需区分可按 message 前缀过滤 |
| 自动开始烧录 | watcher tick:cfg.auto_start && selected_firmware/last_flash 有固件 && held 设备 since.elapsed ≥ delay && 不在 suppress_auto && 不在 active → spawn_flash_job | suppress_auto:任务结束(Ok/Err)插入、eviction 移除 |
| 完成后自动复位 | options.auto_reset && !skip_reset_gpio → FINISH=0 后写 0x00 @0xB8818A02 → SessionReleased 事件 | **缺看门狗重配**(新问题 2);auto_reset=false 时会话保持(不发 release) |
| 禁止设备连接 | cfg.forbid_connect(默认 false)开启:跳过全部扫描/捕获/锁存 + 逐出所有 held(去重提示一条);关闭恢复 | 全局门;UI 置灰显示"连接已禁止" |

## 真机一轮 4 问题 → 根因 → 修复 → 状态

| # | 症状 | 根因 | 轮 2 修复 | 真机轮 2 验证 |
|---|---|---|---|---|
| 1 | 阶段/进度/日志对不上 | 前端用设备端 NOR 进度硬套七阶段阈值;FOTA 直写 15s 与 EXEC 阶段不可见 | 后端 phase_of_event → payload.phase;前端 per-jobKey 渲染 | 待复测(本轮重点) |
| 2 | 建立会话后自动开始不进行 | 自动烧录依赖 last_flash(首次为 None) | selected_firmware(firmware_info 时记录) | ✅ 08:44:09 正确触发 |
| 2b | (并发发现)完成后 3s 对刚复位设备又自动烧 | 无抑制 → 死循环风险 | suppress_auto(任务结束插入/eviction 移除) | 待复测 |
| 3 | 自动复位不可见 | 复位发生了但被 2b 的误触发掩盖 | SessionReleased 事件 + 三态流转渲染 | ✅ 日志见 release 行 |
| 4 | 禁止连接语义 | 做成了成功后禁单设备 | forbid_connect 全局门(默认关) | ✅ 开→关工作正常 |
| 5 | (并发发现)独立窗口被拦截 | window.open 在 Tauri 不可用 | WebviewWindow + logwindow.html + capability | 待复测(本轮重点) |

## 关键寄存器速查(调试必用,完整版见父 handoff 与 docs/protocol.md)

| 地址 | 用途 |
|---|---|
| 0xB8818A00 | 会话标记(半字 0x1995 门槛;+2 锁存字节;0xE66A=updater 会话检查超时标记)|
| 0xB8818A02 | 锁存字节(0xA5 锁存 / 0x00 释放;读回 0x5A=枚举器丢弃判据)|
| 0xB8800000 | 芯片 ID(读 4B;0x1600af01=HC16xx;族码判定来源)|
| 0xB8818500/04/08/1C | **看门狗**(新问题 2 的重配目标;序列见上文)|
| 0xA00001EC-FC | boot 参数(magic/dst/opts/flag/fw_size/alive)|
| 0xA0001000 | updater 加载执行地址 |
| 0xA0400000 | FOTA 整包 DDR 下载地址 |
| 0x80000100 / 0x80000000 | 数据/控制信箱 |
| 0x800001FC | alive(0xEEEEAAAA = updater 就绪)|

## App.tsx 结构与状态图(修改前端前先看)

```
App()
├─ 状态:devices[](list_devices 轮询)、selected、busySet(Set<jobKey>)、
│        phaseState Map<jobKey,{phase,pct}>、finState/finMsg Map、released Set、
│        stats{ok,fail}、watcherCfg、fwInfo(含 partitions)、skipParts(前端勾选派生)、
│        tab(null|behavior|part)、logOpen、logFilter{dev,level}、logAuto、LOG_SNAPSHOT(全局 500 上限)
├─ TopBar:name+v | StatsBar(内联修正)+vsep+go-top(=flash 全部就绪设备)
├─ cols(g-close 320 / g-open 368)
│   ├─ devcol:sec-t + devcard(dev 行)+ auto-hint
│   ├─ center:收起=chipSVG+pct / 展开=fw-col 居中
│   ├─ right:收起=fw-col / 展开=panel(behavior:3 开关+delay / part:主开关+勾选)
│   └─ tabstrip:2×vtab
├─ pipe:七节点(phase 驱动)
├─ logdrawer(absolute):hd 工具条 + lg-scroll
└─ foot:最新一条 + 展开 ▾
事件:flash://event → appendLog + phaseState 写入 + percent(阶段百分比)→
      finished/failed → finState + busy 清除;device://held → 清残留回就绪
```

## 后端实施三决策详述(实施 agent 自报,均已落码)

| 决策 | 旧→新 | 理由 |
|---|---|---|
| is_container() 口径扩展 | word4==0x5A5AA5A5 → "≥0x440 且 entry_number∈1..=31"(旧口径保留兼容) | 旧口径对真实 HCFOTA.bin 恒 false(word4 是机型名 "trea…"),分区清单和补丁会全死;副作用:firmware_info.container 对真实固件 false→true |
| 补丁门控 = is_container | 原计划"仅 full 模式" | full/header-only 判定依赖 DDR 容量,在 DDR init(补丁点之后)才可知;条目表两种模式都在镜像内由设备端解析,补丁语义一致 |
| active 集合任务结束即移除 | 原代码泄漏不清 | 否则 forbid_connect=false 时 watcher 永远不会重新捕获,与"重新就绪"规格矛盾;成功且禁止连接时先 blocked 再释放(注:blocked 后被语义变更删除,但 active 修正保留)|

## 两轮真机固件身份对照(父 handoff 真值表已不可靠,以日志为准)

| 轮 | Version/Product | word0 CRC | fw_size | 对照父表 |
|---|---|---|---|---|
| 一轮(12-02)| v58.45.242 / HC16D3000V20 | 0x722ACBE8(修复前后一致)| 0x00DB4522(14,370,082)| 与父表"未知文件"行吻合 |
| 二轮(12-03)| v2.0.2 / treadmill-v2 | 0x78386100(修复前后一致)| 0x00DB4522(14,370,082)| **与父表两行都不吻合**(父表 treadmill 行 = 0xECD1DC/15,520,220B)|

结论:用户更新过 treadmill 固件文件;下会话涉及固件尺寸/CRC 断言时,一律以 firmware_info 实时输出为准,勿引用父表数值。

## 提交计划(复测通过后执行)

```bash
cd ~/WorkSpace/hcflasher
git add -A
git commit -m "feat: v0.3.0 — V6 UI rewrite, session stats, auto flash,
auto reset, connection gate, partition control

- UI rewritten from approved V6 interactive prototype (bench 1280x570,
  window 1340x630): device cards, chip stage, edge tabs, phase pipeline,
  log drawer with filters/copy/export/popout
- transport: vendor-driver only (rusb removed), friendly device names
- backend phase state machine (payload.phase 0..=6) — pipeline matches logs
- stats: session counters editable/resettable
- auto flash on capture (delay, suppress-after-job, cleared on eviction)
- auto reset: FINISH=0 -> release + watchdog rearm (device reboots new fw)
- forbid connect: global gate, default off
- partition control: skip-list patching of FOTA entry table (default off,
  device-side acceptance pending field verification)
- full on-disk log hcflasher.log (all levels)

Co-Authored-By: Claude Code <noreply@anthropic.com>"
git tag -a v0.3.0 -m "v0.3.0: V6 UI + stats/auto-flash/auto-reset/connection-gate/partition-control"
git push origin main --follow-tags
```

## Agent 编排经验(本会话实施过程,供后续编排参考)

- **契约先行**:两个并行 agent 的文件面互不相交(backend=crates/**+commands.rs+conf,frontend=App.tsx+styles.css),接口在任务书中定死 → 零契约错位,集成一次通过
- **capability 追加**:前端实施中发现 new WebviewWindow 需要 `core:webview:allow-create-webview-window`(不在默认集)→ 用 SendMessage 向运行中的后端 agent 追加要求,成功闭环
- **卡住诊断**:agent 长时间无落盘 ≠ 死亡——先 stat 输出文件与目标文件 mtime(对照活跃 agent 的写入时间),再 SendMessage 探针;探针不会打断工作
- **重启**:TaskStop + 同任务书重发 + 节奏约束("尽快开始写文件"),第二次顺利完成
- **动画帧陷阱**:headless 截图会抓到 CSS 动画中间帧(slideup opacity .5 → 误判"层叠穿透")——原型加了 `#noanim` 模式(`.noanim *{animation:none}`)专供截图;红色底替换是有效的判定实验

## Session File Inventory

| 文件 | 说明 |
|---|---|
| plans/handoffs/HANDOFF_hcflasher-v030-ui_2026-12-03.md | 本文件(seq 3,自包含)|
| plans/handoffs/HANDOFF_hcflasher-fota-exec_2026-12-02.md | 父 handoff(seq 2,协议/锁存/已证伪/看门狗表)|
| plans/handoffs/HANDOFF_hcflasher-fota-exec_2026-12-01.md | 祖 handoff(seq 1,历史)|
| design-demos/v6-interactive.html | UI 定稿交互原型(**前端实现的视觉与交互规格**)|
| design-demos/direction-approved.md | 八轮设计决策记录 |
| ~/.claude/projects/-home-daylong-WorkSpace/memory/hcflasher-project.md | 记忆文件(本轮已同步)|

## Quick Start for Next Session

```bash
# 恢复上下文
cat plans/handoffs/HANDOFF_hcflasher-v030-ui_2026-12-03.md   # 本文件(修复方案+规格都在里面)
cat plans/handoffs/HANDOFF_hcflasher-fota-exec_2026-12-02.md  # 父 handoff(协议/已证伪/看门狗表/信箱族)

# 关键文件(按任务)
crates/hcflasher-core/src/fota.rs        # 任务2:成功路径补 Sleep(1000)+看门狗重配(搜 SessionReleased)
app/src/App.tsx                          # 任务1:done 态进度条钳 100%(搜 phaseState/overall)
crates/hcflasher-core/src/firmware.rs    # 族码判定参考(partitions/updater 选择)
design-demos/v6-interactive.html         # UI 视觉基准(改 UI 前对照)

# 验证当前状态
cd ~/WorkSpace/hcflasher && git status -s | wc -l   # 23 staged
~/docker/tauri-build/tb -p ~/WorkSpace/hcflasher cargo test --workspace  # 41+1 全绿基线
./build-win.sh                                            # 产出 hcflasher-v0.3.0.exe

# Next action:
# 1) App.tsx:Finished(code==0) → 设备行/读数进度钳 100%(查 done 分支是否冻结 overall)
# 2) fota.rs:成功路径 SessionReleased 后补 Sleep(1000) + 看门狗重配(族码分支,序列见本文件
#    "看门狗重配序列"表)→ 发"看门狗已重配"事件 → job 结束;失败路径不踢
# 3) build-win.sh → 真机复测(FINISH 后设备应数秒内重启重枚举;进度条归百)
# 4) 复测通过 → git commit + tag v0.3.0
```
