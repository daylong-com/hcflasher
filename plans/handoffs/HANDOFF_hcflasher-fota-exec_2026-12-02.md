# HCFlasher — HiChip FOTA USB 烧录复刻:整链跑通(FINISH=0),纯 RESET 锁存概率性待收敛

**Date:** 2026-12-02
**Status:** IN PROGRESS(烧录链路已打通,锁存概率性收敛中)
**Bead(s):** none
**Epic:** none
**Chain:** `standalone-c4b319bd` seq `2`
**Parent:** `HANDOFF_hcflasher-fota-exec_2026-12-01.md`
**Prior chain:** `HANDOFF_hcflasher-fota-exec_2026-12-01.md` (seq 1) > this

---

## Since Last Handoff

Parent(seq 1)计划 = "实现 EXEC 前尾部写入(FF+partinfo)→ 真机 → 提交 v0.2.31"。实际发生:

- **尾部写入理论被字节级证伪**(pcap 帧 94547 == 固件文件字节;partinfo == 文件尾部)—— 原样透传,无缺失
- 真根因找到:**win_driver.rs 的 exec() 入口在 +8**(f8966e2 只修了 libusb 路径),v0.2.16-0.2.30 全部真机 EXEC 无效
- EXEC 修复后(v0.2.31)**真机确认生效**:目标接受 EXEC 并重枚举
- 后续 8 轮迭代(0.2.31→0.2.45):重枚举恢复 → 观察窗 → 会话标记 0x1995/0xE66A → 半序列失配 → FINISH 时机 → **v0.2.43 整链跑通 FINISH=0 烧写成功(用户确认)**
- 剩余:纯 RESET 单键锁存概率性(需梯子迭代或多次按键),v0.2.45 为当前收敛尝试
- 优先级转移:从"跑通"转为"锁存可靠性 + 功能对齐(Dump/Part List/OTP)"

## Reference Documents

- `docs/protocol.md` — **人可读完整协议文档**(本会话产出:命令头/地址空间/锁存梯子/10 步流程/信箱/FOTA 格式/时序表/8 条已证伪清单)
- `docs/HC_FOTA_FORMAT_HANDOFF.md` — 厂商 SDK 权威 FOTA 容器格式(外部提供,自包含)
- `docs/latch-architecture.md` — v0.2.30 锁存基准架构(单按复位锁存的基准描述)
- `docs/latch-v0.2.16.md` — v0.2.16 锁存历史存档(0x5A 假门禁 + 永久拉黑,从未成功)
- `docs/session-protocol-v2.md` — 会话协议早期文档
- plans/handoffs/HANDOFF_hcflasher-fota-exec_2026-12-01.md — 父 handoff(含第一~十五轮 addendum)

## The Goal

复刻 HiChip 官方烧录工具 HCProgrammer.exe 的完整 USB 烧录功能,做成 UI 更优雅的独立程序(HCFlasher)。
**用户明确要求:只实现 USB 模式(VID_1CBE&PID_0005 / VID_6871&PID_1700),不实现串口烧录。**
最终目标(用户原话):"我让你逆向他的目的是让你复刻一个一样功能,但UI更优雅的可执行程序"。
当前里程碑:**v0.2.43 真机整链跑通(FINISH=0 烧写成功)**;剩余 = 纯 RESET 单键锁存概率性收敛 + 功能对齐。

## Where We Are

- `hcflasher-dist/hcflasher-v0.2.45.exe` = 当前构建(工作树 v0.2.45,未提交)
- **v0.2.43 真机整链跑通(用户确认)**:纯 RESET(概率性锁存)→ 梯子跟随 → EXEC → Run Updater success(alive=0xEEEEAAAA)→ Upgrade on-going → 设备端 NOR 编程 2%→99% → FINISH=0 → 烧写成功 ✓
- `crates/hcflasher-core/src/transport.rs` — `exec_frame(entry)` 共享构造器(入口在 +4,与原版帧 94557 逐字节单测);EXEC wire 布局只有这一处定义
- `crates/hcflasher-core/src/win_driver.rs` — **恢复粒度 = 完整逻辑操作**(read_mem/write_mem/exec 失败 → reopen_once → 整块重做;REOPEN_WINDOW=2.5s,RECOVERY_OP_TIMEOUT=2s;重构自 xfer 原语级恢复 —— 半序列失配 bug 修复)
- `crates/hcflasher-core/src/win_driver.rs` — reopen_once():重扫 setupdi(优先原 symlink,兼容换 VID/PID)+ 开新句柄,不重写 0xA5
- `crates/hcflasher-core/src/fota.rs` — 观察窗(120s,EXEC 后):alive 轮询 + 每 15s `WaitDiag`(读 0xB8818A00 低半字)+ UpdaterNoReturn(不可重试);FINISH 阈值 = **进度 ≥100**(防卡死:连续 100 轮 ≥99 强发)
- `crates/hcflasher-core/src/fota.rs` — 会话标记整字 RMW(0xB8818A00,保留 +2 锁存字节),`PAYLOAD_BASE=0x440` 常量
- `crates/hcflasher-core/src/firmware.rs` — embedded_updater/partinfo_names 修复(+0x440 换算)
- `app/src-tauri/src/commands.rs` — watcher(v0.2.45 = v0.2.43 实证设计):3s 首见门控 + 梯子跟随(逐出清计时)+ 捕获(开→写 0xA5→+300ms 回显诊断→持有)+ 每 tick 纯在线逐出;**保活健康检查已移除(v0.2.44 证伪)**
- 测试:37+1 全绿(clippy、windows-gnu core+app 双检查)
- 用户实测(v0.2.43):**FINISH=0 烧写成功**,设备端进度 2%→99%(NOR 真实编程进度)
- 用户实测(v0.2.44):回显 **0x08**(全新 ROM 状态)、保活读正常仍 4.7s 离开 → **保活理论证伪**
- 单按 RESET 锁存概率性:梯子迭代竞速(0xB8818A02 lane2 状态 0x00/0x08/0xA5;低半字 0xFFFF/0x1995/0xE66A)
- git:main 分支,最后提交 489b348(v0.2.30 时代);**工作树含 v0.2.31-0.2.45 全部改动未提交**(部分 staged,含 11 个 dist exe + 4 个 docs)
- REA 会话:rc146-mfc.exe(sha 30fd5786,检查点 a2e3d747 秒开)已打开;提取脚本/解析产物在 ~/docker/rea/state/

## What We Tried (Chronological)

### 本会话(第二会话续,15 个版本)

| 轮 | 版本 | 假设/改动 | 真机结果 |
|---|---|---|---|
| 1 | — | **尾部写入理论证伪**:pcap 帧 94547 == 文件 @0xECCC00 逐字节相同;帧 94553 == 文件尾 476B;原版 = 100% 原样透传 | 无需实现 |
| 2 | — | **写速 5 倍差异证伪**:tshark 时间戳,双方 bulk 段 15.95s vs 16.16s,间隙分布逐位相同(933KB/s = USB 带宽上限)| 纯日志口径假象 |
| 3 | — | **DDR init 不一致证伪**:两条抓包 ~75 笔寄存器写逐笔一致,e010 轮询收敛值相同 | 排除 |
| 4 | — | **win_driver.rs exec() 入口在 +8 = 真根因**(f8966e2 只修了 libusb 路径;Linux 单测盲区)| v0.2.31 |
| 5 | v0.2.31 | exec_frame(entry) 共享构造器 + 3s 门控雏形 + firmware +0x440 修正 + full 模式去 START | **真机:EXEC 后 18ms 句柄失效 = 目标接受 EXEC 并重枚举!** |
| 6 | v0.2.32 | 恢复循环(reopen 预算)+ 重试等待设备回归 | 用户:卡住但**固件实际更新成功**(updater 自主烧写!)|
| 7 | — | firmware.rs 会话标记:半字写 0x1995 | 用户:**无原版触摸时不烧写**(2 字节写被 ROM 整字实现清掉 +2 的 0xA5)|
| 8 | v0.2.33 | + 原版触摸法验证:原版先建立会话 → 0.2.33 烧录成功 | **"原版先建立会话 → 我们必成功"实证** |
| 9 | v0.2.34 | 会话标记改**整字 RMW**(保留锁存字节)+ EXEC 后 120s 观察窗 + UpdaterNoReturn 不可重试 | 观察窗机制保留至今 |
| 10 | v0.2.35 | 移除 3s 门控 + 移除保活健康检查(误判)| 回显 0x00 + 114ms 设备消失 |
| 11 | v0.2.36 | 稳定期策略(7s 不锁存)| 设备正常上电 → 门控思路错误 |
| 12 | — | **4 组子代理穷举**(寄存器/升级线程/时序/建立流程)| vtable 全图、13 项差异表、时序归因(见 Evidence)|
| 13 | v0.2.37/38 | 恢复循环预算 + 会话标记门槛发现(0x1995/0xE66A)| 0x2.38:EXEC 后静默 = 标记诊断缺失 |
| 14 | — | **rc146-mfc.exe 提取**(资源树 MZ@0xa24678,sha=检查点)+ vtable 全图 + 建立序列逐语句等价 + host 零写 0xB8818A00 定案 | 用户:"原版先建立会话 → 0.2.33 成功"机制闭合 |
| 15 | v0.2.39/40 | 3s 首见门控 + 梯子跟随 + 恢复预算 2.5s + FINISH@99 | **锁存粘滞打通(概率性)+ 烧写跑到 98%** |
| 16 | — | **半序列失配 bug 发现**(OUT 发到垂死设备、IN 重试到新设备 = 裸 IN 永不响应,f45/f46 挂死实证)| 协议级修复 |
| 17 | v0.2.42 | 恢复粒度 → 完整逻辑操作(read/write/exec 整块重做)| **Run Updater success!alive=0xEEEEAAAA → 设备端进度 2%→98%** |
| 18 | v0.2.43 | FINISH 阈值 99→**100**(原版逐字对照;99% 提前发必答 -1)+ 连续 100 轮 ≥99 强发保险 | **FINISH = 0 · 烧写成功 ✓(用户确认)** |
| 19 | v0.2.44 | 保活理论(800ms 芯片 ID 读延长窗口)| **证伪**:回显 0x08(新状态)、保活正常仍 4.7s 离开 |
| 20 | v0.2.45 | 回退 v0.2.43 实证设计(3s 门控+梯子跟随+回显诊断)| 待真机 |

### 上一会话(父 handoff)关键背景

- v0.2.30 及之前:EXEC 入口 +8 错位(v0.2.16-0.2.30 全部真机 EXEC 无效;f8966e2 编辑静默失败)
- DDR 快照证实:原版下载内置 updater(0 差异)、FOTA 原样透传
- 4 组子代理穷举:寄存器穷举(0xB8818A00 host 零引用定案)、升级线程 13 项差异表、时序归因(AutoStartDelay=Sleep(配置秒)、FOTA 933KB/s=带宽上限)、建立流程(FSM=WM_DEVICECHANGE 0x8000/0x8004)

## Key Decisions

1. **EXEC 布局只有一处定义**:共享 `exec_frame(entry)`(transport.rs),两条传输路径统一调用 —— 防 exe≠source 复发
2. **恢复粒度 = 完整逻辑操作**(v0.2.42):xfer 原语级重试会造成协议失配(OUT 到垂死设备、IN 到新设备 = 裸 IN 永不响应)
3. **FINISH 阈值 = 进度 100**(原版逐字对照;99% 时最后几块 NOR 编程/校验中,提前必答 -1)
4. **观察窗 + UpdaterNoReturn 不可重试**:EXEC 后重跑全流程会二次 EXEC 打断 NOR 写入
5. **会话标记整字 RMW**:2 字节写可能被 ROM 整字实现清掉 +2 的 0xA5 锁存(0x2.33 教训)
6. **fota.rs 的 0x1995 补写保留**:原版 host 不写(全镜像零引用),但 updater 的 sys_hcprogrammer_check 需要它;BOOT 模式 ROM 不写 → host 补写使状态对齐原版终态
7. **watcher 设计以真机实证为准,不以理论为准**:v0.2.44 保活理论证伪后回退 v0.2.43 实证设计
8. **锁存概率性问题不改烧录流程**:锁存与烧录解耦,概率收敛只动 watcher
9. **提交纪律**:用户验证(FINISH=0)后才提交;当前因锁存概率性延迟提交(用户指示)
10. **拒绝的方向(勿重试)**:改锁存字节/顺序、先写 0x1995、事件驱动即时锁存、保活健康检查、settle 稳定期

## Evidence & Data

### 版本迭代表(本会话,v0.2.31-0.2.45)

| 版本 | 改动 | 真机结果 |
|---|---|---|
| v0.2.31 | exec_frame 统一 + 重枚举恢复 + full 去 START + 0x440 修正 | **EXEC 生效(18ms 句柄失效 = 重枚举)** |
| v0.2.32 | reopen 预算循环 + 重试等待回归 | 卡住但固件自主更新成功 |
| v0.2.33 | 半字标记补写(有缺陷) | 原版触摸 → 成功;无触摸 → 不烧写 |
| v0.2.34 | 整字 RMW + 120s 观察窗 + UpdaterNoReturn | 机制保留 |
| v0.2.35 | 移除门控 + 移除保活健康检查 | 回显 0x00 + 114ms 消失 |
| v0.2.36 | settle 稳定期(7s 不锁存) | 设备正常上电(证伪)|
| v0.2.37 | 纯锁存回退(原版逐字复刻)| 回显 0x00 + 114ms 消失(同 0.2.35)|
| v0.2.38 | +300ms 回显诊断 | EXEC 后静默 → **0xE66A 标记发现** |
| v0.2.39 | 3s 首见门控(梯子跟随)| 等待期间设备上电 |
| v0.2.40 | 恢复预算 2.5s + 捕获瞬时化 | **锁存粘滞打通(概率性)+ 烧写到 EXEC** |
| v0.2.41 | EXEC 后标记诊断(WaitDiag) | 机制保留 |
| v0.2.42 | **恢复粒度 = 完整逻辑操作** | **Run Updater success + 进度 2%→98%** |
| v0.2.43 | FINISH 阈值 100 + 强发保险 | **FINISH=0 烧写成功 ✓(用户确认)** |
| v0.2.44 | 保活健康检查(理论)| 回显 0x08、4.7s 离开(**证伪**)|
| v0.2.45 | 回退 v0.2.43 watcher | 待真机 |

### 0xB8818A00/02 寄存器状态观测表

| 寄存器 | 观测值 | 场景 |
|---|---|---|
| 0xB8818A00 低半字 | 0xFFFF | 纯 RESET 早期(v0.2.38 读)|
| 0xB8818A00 低半字 | 0x1995 | 原版会话/我们补写后(updater 门槛)|
| 0xB8818A00 低半字 | 0xE66A | updater sys_hcprogrammer_check 超时失败标记(跨复位持久)|
| 0xB8818A02 字节 | 0x00 | 纯 RESET 未锁存 |
| 0xB8818A02 字节 | **0x08** | v0.2.44 观测(新状态)|
| 0xB8818A02 字节 | 0xA5 | 锁存粘滞(accepted)|
| 0xB8818A02 字节 | 0x5A | 原版枚举器读回(锁存跨重启持久标志)|

### 原版成功会话时间轴(usb-pcap2.pcapng,44.27s)

| t(s) | 事件 |
|---|---|
| 0 | dev 8 枚举(设备已在总线)|
| 6.92 | 应用打开(WinUsb_Initialize)+ 锁存(**2ms 内回显 0xA5 粘滞**)|
| 6.92→18.84 | Sleep(AutoStartDelay ~12s,纯配置;设备闲置保持)|
| 18.84 | DDR init(~75 笔,15ms)|
| 18.86 | 芯片 ID 读(之前有一次 0xFFFFFFFF 探测读)|
| 18.86-19.42 | boot 参数 5 写 + updater 0.56s(923KB/s)|
| 19.42-35.37 | FOTA 15.5MB(933KB/s = USB 带宽上限)|
| 35.39 | EXEC |
| 36.49 | dev 12 重枚举(+1.1s)|
| 36.68 | alive 读到 0xEEEEAAAA(+1.29s)|
| 36.68-44.25 | 信箱循环(读 0x80000100 Sleep(100);进度每 4 圈 ~452ms)|
| 44.27 | FINISH(结果 0)+ 解锁存 0x00 |

### 升级线程对照差异表(子代理产出,待对齐)

| # | 原版 | 我们 |
|---|---|---|
| 1 | 芯片 ID 读在 DDR init 之后(前有一次 0xFFFFFFFF 探测读) | 在 DDR init 之前 |
| 2 | chunk 应答 **cmd 1→2**(state 保持 2) | cmd 回显 1 |
| 3 | 0x1000 从不是 host 命令(数据信箱 chunk 类型) | header-only 发 START |
| 4 | PROGRESS 每 4 圈(~452ms) | 每圈 |
| 5 | 信箱结束写 0x00 @0xB8818A02 **成败都写**(只要句柄在) | 仅成功 |
| 6 | EXEC 后 40×Sleep(250ms) 等热插拔重枚举标志(0x40),alive **只读一次** | 持续轮询(机制异目标同)|
| 7 | 成功后 OTP 认证(0x3368 门控)+ 看门狗复位写(vtable+0x54,0x335c 门控) | 无(功能对齐阶段)|
| 8 | trigger 前磁盘固件 CRC 校验 + 重载弹窗 | 无(UI 层)|

### TransUSB vtable 全图(0x42ec64,26 槽)

| 槽 | 函数 | 功能 |
|---|---|---|
| +0x00 | 0x41fbf0 | 枚举器(SetupDi→open→锁存→读回 0x5A 检查)|
| +0x04 | 0x420860 | FSM(WM_DEVICECHANGE 0x8000 到达/0x8004 移除)|
| +0x08 | 0x41a200 | DDR init 脚本解释器 |
| +0x1c / +0x20 | 0x41b2a0 / 0x41b560 | Download Updater / Download FOTA |
| +0x24 / +0x28 | 0x4206f0 / 0x41b5b0 | Run Updater / 信箱循环(FINISH+0x00 释放)|
| +0x30 / +0x34 | 0x420e00 / 0x420f80 | **UsbRead / UsbWrite**(≤0x200/0x400 分片)|
| +0x48/+0x4c/+0x50 | 0x41a5c0/0x41a5e0/0x41a620 | WriteReg32/ReadReg32/ReadReg32&mask |
| +0x54 | 0x41ce80 | 看门狗重配(按 record+0x74 族码;成功路径调用)|
| +0x64 | 0x421150 | EXEC 命令包 |

### 关键抓包数据(v0.2.38,用户提供的 hcflasher-v0.2.38.pcapng)

| t(s) | 事件 |
|---|---|
| 14.96 | dev 48 枚举(用户按 RESET)|
| 15.035 | 我们锁存(距枚举 78ms;写+ACK 正常)|
| 15.335 | +300ms 回显读提交 |
| 16.035 | 回显取消(0 长完成)+ dev 48 垃圾描述符(`9a0f0001...`)= ROM 重启半初始化 |
| 16.40 | dev 54 重枚举(梯子第 2 迭代)—— 描述符读失败、bulk IN 无数据 = 半死设备 |
| 21.09 | dev 54 再重枚举(第 3 迭代)|

### 数据文件

- `docs/usb-pcap2.rows` / `usb-pcap2-failed.rows` — 原版/我们抓包提取行(95k+ 行)
- `/home/daylong/WorkSpace/HCProgrammer/hcflasher-v0.2.38.pcapng` — v0.2.38 完整抓包(用户)
- `/home/daylong/docker/rea/state/extracted/rc146-mfc.exe` — 真主程序(sha 30fd5786,检查点秒开)
- `/tmp/fota-parse.py`、`/tmp/hctimeline.py`、`/tmp/mipsdis.py`、`/tmp/devrange.py`、`/tmp/p38d.py` — 本会话分析脚本(临时)

## Code Analysis

- `exec_frame(entry)` — transport.rs,唯一 EXEC 帧构造:`header(CMD_EXEC_MAGIC, entry, 0)`(入口 +4,len 0);单测逐字节对照原版帧 94557
- `DriverTransport` 恢复结构:xfer_once(单原语,OVERLAPPED+有界等待)+ read_mem/write_mem/exec 的操作级恢复循环(失败 → recovery_enter(2s 超时)→ reopen_once → 整块重做;预算 2.5s;成功 → recovery_exit(30s))
- `reopen_once()` — setupdi 重扫(优先原 symlink)+ open_handle 换句柄;不重写 0xA5(对齐原版 0x40 重开语义)
- fota.rs 观察窗:alive 轮询(设备在位 10s alive 超时 → AliveTimeout;离线 → 120s 窗 → UpdaterNoReturn);WaitDiag 每 15s 读标记
- fota.rs 信箱循环:FINISH @ percent≥100(high_rounds≥100 强发);chunk 应答 cmd 回显 1(原版 = 2,待对齐)
- firmware.rs:PAYLOAD_BASE=0x440;embedded_updater/partinfo_names 用它换算
- protocol.rs:REG_SESSION_MAGIC=0xB8818A00、SESSION_MAGIC_PROGRAMMER=0x1995、REG_GPIO_RESET=0xB8818A02
- watcher(commands.rs):100ms 节拍;每 tick 纯在线逐出;捕获 = open → write 0xA5 → +300ms 回显 → hold;`warned` 去重
- updater ELF 关键:sys_hcprogrammer_check@0x8000dbf4(0x1995 门槛,software_init_hook/main 前调用);usb_upgrade_process@0x8000db20(等 0xB8818A02==0xA5);usb_exchange_backend@0x80008900(BUSB_Init×2+永久 sleep);main@0x8000a7d0(opts==0xAAAA5555 才建 USB 后端;app_main 无条件创建)

## Files Changed

### Source code
- `crates/hcflasher-core/src/transport.rs` — exec_frame 共享构造器 + 逐字节单测;USB_READ/WRITE_CHUNK 常量
- `crates/hcflasher-core/src/win_driver.rs` — 操作级恢复重构(symlink 字段/open_handle/reopen_once/恢复循环);exec 用 exec_frame
- `crates/hcflasher-core/src/fota.rs` — 会话标记整字 RMW;观察窗 + UpdaterWait/WaitDiag/UpdaterNoReturn;FINISH@100 + high_rounds 强发;full 模式去 START
- `crates/hcflasher-core/src/firmware.rs` — PAYLOAD_BASE=0x440;embedded_updater/partinfo_names 换算修正
- `crates/hcflasher-core/src/protocol.rs` — REG_SESSION_MAGIC/SESSION_MAGIC_PROGRAMMER 常量与文档
- `app/src-tauri/src/commands.rs` — watcher 多轮重写(当前 = v0.2.43 设计);WaitDiag/UpdaterWait 事件映射;重试轮等待设备回归

### Tests
- `crates/hcflasher-core/src/transport.rs` — exec_frame_matches_original_capture(帧 94557 逐字节)
- `crates/hcflasher-core/src/firmware.rs` — tool_container_entries(+0x440 断言 + partinfo 名字内容)

### Data & results
- `docs/protocol.md` — 人可读完整协议文档(本会话产出)
- `docs/HC_FOTA_FORMAT_HANDOFF.md` — 权威 FOTA 格式(用户提供)
- `docs/latch-architecture.md` / `docs/latch-v0.2.16.md` — 锁存架构基准/历史(用户提供)
- `plans/handoffs/HANDOFF_hcflasher-fota-exec_2026-12-01.md` — 父 handoff + 本会话 15 轮 addendum

### Config
- `Cargo.toml` / `app/src-tauri/tauri.conf.json` — version 0.2.45
- `hcflasher-dist/hcflasher-v0.2.{30..45}.exe` — 各轮构建产物(11 个,已 staged)

## User Feedback & Preferences (REQUIRED)

1. "请你完成剩下内容" — 会话起点(执行父 handoff 计划)
2. "hcflasher/docs/HC_FOTA_FORMAT_HANDOFF.md 你可以先阅读这个文档" — 提供权威格式文档,要求先读
3. "现在单击设备的reset按键不会保持在待烧录状态" — 锁存问题首次报告
4. "我使用boot和reset的方法,强制让设备保持在烧录模式" — BOOT+RESET 绕法
5. "现在长时间卡在这里" — v0.2.32 卡死报告
6. "在0.2.32版本,虽然显示的日志卡住,但是我上电后发现固件被更新了,但0.2.33实际没有更新固件" — 关键观察:updater 自主烧写
7. "你可以逆向原版程序结合分析" — 指示用原版二进制分析
8. "reverse-engineer-anything(官方)…rea-reverse-engineering(我们的)…请你加载相关skill" — 要求加载技能
9. "我再次验证依旧能成功…先打开了原版程序…在原版上能够看见设备已连接…这种方法在0.2.33也能进行烧录,但是在Run Updater之后没有任何日志" — 原版触摸法 + 成功实证
10. "现在通过按reset键还是不能锁存设备" — v0.2.35 报告
11. "这是点击两次复位按键的效果" — v0.2.35 两次日志
12. "现在出现这个之后设备就正常上电了" — v0.2.36 证伪报告
13. "本轮0.2.33修复可能有什么异常…我上电后发现固件被更新了" — v0.2.32 自主烧写确认
14. "我记得之前有能够正常锁存的案例。现在还是不行" — v0.2.44 报告 + 提示有历史成功案例
15. "hcflasher/docs/latch-v0.2.16.md 2.16应该是这个文档" — 提供 v0.2.16 存档
16. "hcflasher/docs/latch-architecture.md 查看v0.2.16实现的方法是否对你有帮助" — 提供基准文档(实为 v0.2.30)
17. "HCProgrammer/hcflasher-v0.2.38.pcapng 这是0.2.38的完整抓包" — 提供决定性抓包
18. "我认为你应该使用相关技能程序分析相关流程,现在可能遗漏了很多信息。可以使用子agent来工作" — 授权 4 组子代理
19. "现在UI的进度是Download FOTA的进度,原版的进度是Run Updater success之后的 Upgrade on-going的进度。请你分析Run Updater success的条件是什么,并补充Upgrade on-going的进度" — 分析 + 进度需求
20. "现在基本成功了,可以提交一个版本并打上TAG" — FINISH=0 确认 + 提交指示(后被打断)
21. "但还有一些问题需要提醒你:单按reset按无法锁存CPU进入等待烧录状态的概率较高,下一个版本解决" + "先不提交,先解决…hcflasher/docs/latch-architecture.md 查看v0.2.16实现的方法是否对你有帮助" — 延迟提交,先修锁存
22. "v0.2.44.exe不能正常锁存" — v0.2.44 证伪
23. "现在需要你输出一个关于这个烧录软件的完整协议文档,人可读" — 协议文档需求(已交付 docs/protocol.md)
24. "/handoff" — 本命令

**核心纪律(贯穿)**:用户验证后才提交;同类修补用 --amend;版本号每轮递增;中文交流;日志要能定位原因;批量替换后 grep 验证;cfg(windows) 必须 windows-gnu 检查。

## Where We're Going

1. **测试 v0.2.45**(当前构建):单按 RESET → 观察锁存概率(3s 门控 + 梯子跟随,即 v0.2.43 实证设计)
2. **若概率仍差**:USBPcap 长抓包(单次 RESET 抓 60s+,覆盖全部梯子迭代 + 最终命运)→ 定位 ROM"可锁存区间"在哪个迭代 → 精确对齐
3. **锁存可靠后**:用户确认 → `git add -A` → 提交(信息含整链跑通 + 15 轮修复史)→ **TAG v0.2.45**(用户此前已明确要求提交+TAG)
4. **对齐子代理差异表**(纯 RESET 打通后):芯片 ID 读移到 DDR init 后、chunk 应答 cmd 1→2、0x1000 移除、信箱结束 0x00 成败都写、PROGRESS 每 4 圈
5. **功能对齐**(原版清单):Part List UI、Dump(NOR/NAND/SDMMC/eFuse/OTP)、Erase、DDR Test、寄存器读写窗口、OTP 认证(0x1018/0x1019)、内嵌 updater 解包

## Risks & Blockers

- **单按 RESET 锁存概率性** = 当前唯一阻塞项;ROM 梯子状态机制未完全逆向(寄存器状态多元:0x00/0x08/0xA5 + 0xFFFF/0x1995/0xE66A)
- 半死迭代(梯子第 2 迭代)上 Windows 驱动绑定不稳定 → 扫描可能失明 1-2 个迭代(v0.2.38 抓包)
- git 工作树部分 staged(v0.2.42 时代 `git add -A` 残留)+ 未 staged(v0.2.45)—— 提交前需统一 add
- 概率性验证需要多次 RESET 循环,用户时间成本高
- EXEC 后 updater 自主烧写期间断电 = NOR 半写状态(下一轮全流程可自愈,但用户需知)

## Open Questions

- ROM 烧录梯子的状态机:锁存接受由什么决定(迭代计数?跨复位持久的标志?0xB8818A02 lane2 的 0x08 状态是什么?)
- 我们环境里 updater 的 USB 为何"有时"回归(v0.2.43 成功时重枚举 + alive 读到)而早期"永不回归" —— 半序列失配修复后重枚举是否稳定发生?
- 0xB8818A00 低半字 0xE66A 的写入者:updater 超时路径已证实;ROM 自身是否也会写(梯子超时)?
- BOOT+RESET 模式下 0x1995 是否会出现(v0.2.33 读到 0xFFFF;若永不出现,BOOT 模式的 updater 会话检查如何通过?)
- ROM 对"未接受锁存"的反应为何不同:v0.2.35 = 114ms 立即离开(疑似引导应用)、v0.2.38 = +1.0s 重启进梯子第 2 迭代、v0.2.44 = 4.7s 后离开(回显 0x08)—— 三种结局对应三种 ROM 状态?

## ROM 会话状态机(sys_hcprogrammer_check 完整解码,ELF 0x8000dbf4)

调用链:`software_init_hook(0x8000cda0,main 之前)` → check(首次);`vPortTickInterruptHandler`/`module_init2` 亦调用;`sys_hcprogrammer_check_timeout(0x8000dd80)` 循环重试直至 `lhu@0xA0000002 < sys_time_from_boot()`。

```
入口:lhu v0, 0xB8818A00(半字)
  ├─ != 0x1995 → 跳 0x8000dd6c,a1=1(延迟槽)→ return 1
  │   (不跑升级流程、不写标记、不复位 —— 静默退出)
  └─ == 0x1995 → printf → 芯片 ID 组装(0xB8844002/4、0xB8850002/4,或 0 → v0=0)
      ├─ v0==0 → a1=0 → 跳 0x8000dcb4(跳过锁存等待,直接返回 0 = 放行)
      └─ v0!=0 → jal usb_upgrade_process(0x8000db20)
            循环:BUSBIrqProcess(服务 USB)→ 读字节 0xB8818A02
            ├─ == 0xA5 → return 1(锁存确认)
            └─ 超时 = word@0xA0000004 + 500(≈0x01010000,近乎无限)→ return 0
          返回后:
          ├─ ret==1(锁存见)→ printf → usleep(1000000) → call 0x8000c770(reset?)→ a1=0
          └─ ret==0(超时)→ a1=1
          0x8000dcb4:jal sys_time_from_boot → lhu 0xA0000002 → sltu
          → 若 a1!=0(超时/非会话路径)→ 0x8000dcd8:
              sh 0xE66A → 0xB8818A00(半字)★失败标记
              + GPIO 脉冲(0xB8800080|=0x1000 / 0xB8800084|=0x2000,各 usleep(0x384) 后清除)
              + 0xB8800064 |= 0x03000000
          → 尾部:return a1(0 = 放行,1 = 中止)
```

**推论链**:0xE66A = "HCProgrammer 会话检查超时"标记(设备侧写入,跨复位持久 —— 寄存器非 DDR);
0x1995 = 会话建立时 ROM 写入的门槛值;两个值都出现在真机日志(v0.2.41 的 WaitDiag 可实时判读)。
usb_upgrade_process 有两个同名符号:0x8000be10(GLOBAL,BUSB_Init×2+装 ISR+永久 sleep —— usb_exchange_backend 任务体,重枚举来源)与 0x8000db20(LOCAL,锁存等待循环 —— sys_hcprogrammer_check 调用)。

## Watcher 架构演进(v0.2.16 → v0.2.45)

| 维度 | v0.2.16 | v0.2.30 | v0.2.35-0.2.38 | v0.2.39-0.2.43 | v0.2.44 | v0.2.45(当前)|
|---|---|---|---|---|---|---|
| 首见锁存 | 即刻(0x5A 门禁)| 即刻 | 即刻 | **+3s 门控** | 即刻 | **+3s 门控** |
| 回显读 | 立即(0x5A 门禁)| 立即(诊断)| 无 | +300ms 诊断 | 无 | +300ms 诊断 |
| 失败处理 | **永久拉黑**(bug)| 逐轮重试 | 逐轮重试 | 逐轮重试+梯子跟随 | — | 逐轮重试+梯子跟随 |
| held 健康检查 | 8 tick 芯片 ID 读 | 8 tick 芯片 ID 读(保活)| **纯在线检查(零 I/O)** | 纯在线 | **8 tick 芯片 ID 读(保活,证伪)** | 纯在线(v0.2.43 设计)|
| 逐出触发 | 健康检查失败 | 健康检查失败 | 每 tick 在线检查 | 每 tick 在线检查 | 每 tick + 保活 | 每 tick 在线检查 |
| 逐出后重捕 | **拉黑挡死** | 重捕 ✓ | 重捕 ✓ | 重捕 ✓(+3s)| 重捕 ✓(保活干扰)| 重捕 ✓(3s)|

**单按复位可靠时期 = v0.2.30(芯片 ID 保活 + 即刻锁存);当前实证 = v0.2.43 设计(3s 门控,概率性);保活已被 v0.2.44 证伪(不延长窗口)。两份历史文档的"单按复位可靠"结论与近期观测的差异仍未完全解释 —— 首选解释 = 梯子计数跨复位持久,历史成功 = 计数恰在可接受区间。**

## 原版主程序分析(rc146-mfc.exe,sha 30fd5786)

**提取方法**:HCProgrammer.exe(11.9MB 启动器,.text 仅 14KB/204 函数)→ .rsrc 资源树向后扫描 MZ → MZ@0xa24678(machine=0x14c,0x136800B,**sha 30fd5786 = 与既有 Ghidra 检查点一致**)→ 存 `~/docker/rea/state/extracted/rc146-mfc.exe` → REA `open_binary /home/rea/extracted/rc146-mfc.exe` 秒开。

**消息映射**(CHCProgrammerDlg,.rdata 0x42d570-0x42d858):WM_DEVICECHANGE(0x219)@0x42d5e8 → 0x417260(5 指令 thunk:`mov ecx,[dlg+0x588]; mov eax,[ecx]; pop ebp; jmp [eax+4]` = 尾跳 FSM);WM_TIMER(0x113)@0x42d5d0 → 0x416fc0(纯 UI,零设备 I/O);无 WM_INITDIALOG 映射(0x415c20 独立实现)。

**OnInitDialog(0x415c20)**:`RegisterDeviceNotificationW(hwnd, DEV_BROADCAST_DEVICEINTERFACE{GUID_NULL}, DEVICE_NOTIFY_WINDOW_HANDLE)`(全接口注册,FSM 内过滤 0xA5DCBF10 + VID/PID)→ **SetTimer(hwnd,1,250ms)** → FUN_00417270(模式切换处理器,初扫 = 枚举器唯一调用点)→ AutoStart 配置(+0x3330=0 关、+0x335c=1、+0x3364=3000ms)。

**事件驱动确认**:设备到达/移除 = WM_DEVICECHANGE 事件(FSM 处理),无设备轮询;250ms 定时器纯 UI。**与我们的 100ms SetupDi 轮询 = 已知唯一未对齐项**(时序归因:原版打开→锁存仅 2ms,我们 ~100ms —— v0.2.43 实测 3s 门控下概率性成功,时序差异未被判为关键)。

**TransUSB 构造**(0x4156be):boot_opts 0xAAAA5555 写死(全镜像唯一出现);对象在 dlg+0x58c;record 数组 0x6798B(FUN_00401220)。

## 已证伪假设完整清单(14 项,勿重查)

1. EXEC 前缺失尾部写入(FF+partinfo)—— 原样透传(帧 94547 逐字节 = 文件)
2. 写速 5 倍差异 —— 时间戳逐位相同(933KB/s = 带宽上限)
3. DDR init 脚本不一致 —— 两条抓包逐笔一致
4. uncompressed_length 需修正 —— 原文件已正确
5. 0x5A 门禁 —— 原版 else 分支照常继续(非门禁)
6. EXEC 入口在 +8 —— 原版在 +4(v0.2.16-0.2.30 失败根因,已修)
7. 双重 0xA5 锁存 —— 单次(每记录一次,重连不重锁)
8. 缺失启动命令 0x1000 —— host 从不发送
9. 先写 0x1995 会话标记 —— host 全镜像零引用(ROM 自写);2 字节写有清锁存风险
10. 保活健康检查延长窗口 —— v0.2.44 证伪(读正常仍离开)
11. settle 稳定期(不锁存等窗口)—— 设备直接上电(v0.2.36)
12. 事件驱动即时锁存 —— 更早反而打死目标(v0.2.35/44 对照)
13. 锁存时机越早越好 —— 78ms 被拒,6.92s 被接受
14. 串口烧录 —— 用户明确不需要

## 关键日志摘录(真机)

**v0.2.43 成功尾部(用户日志 17:42)**:
```
17:42:16.832 进度 99% ×9 轮(~107ms/轮)
17:42:17.791 [成功] FINISH = 0 · 写复位 GPIO · 烧写成功 ✓
```

**v0.2.42 失败点(用户日志 17:36)**:
```
17:36:11.903 [成功] Run Updater success · alive = 0xEEEEAAAA   ← 半序列修复生效
17:36:11.903 [信息] Upgrade on-going(信箱流式传输开始)
17:36:11.910-18.488 进度 2%→98%(设备端回报)
17:36:18.596 [失败] FINISH = 0xffffffff · 设备报错              ← 99% 提前发
```

**v0.2.40 锁存粘滞首现(用户日志 17:14-17:15)**:
```
17:14:32.933 [watcher] 发现厂商驱动设备,0xA5 锁存,句柄已持有
17:14:34.031 [警告] 设备已从枚举中消失,逐出(梯子迭代)
17:14:34.359 发现厂商设备,等待锁存时机(~3s)
17:14:37.373 [watcher] 发现厂商驱动设备,0xA5 锁存,句柄已持有   ← 第 2 迭代锁定
17:15:24.128 [调试] 0xA5 锁存回显 0xA5(0x5A=WinUSB 模式)       ← 烧录期粘滞
17:15:24.129 [警告] 会话标记 0xB8818A00 原值 0xE66A ≠ 0x1995 → host 整字补写,读回 0xFFA51995
```

**v0.2.40 标记 RMW 字节序说明**:0xB8818A00 字 = 低半字(标记)+ 高半字(含 +2 锁存字节);
0xFFA51995 = 标记 0x1995(低)+ 锁存 0xA5(高半字低字节)+ 0xFF(原 +3 字节)—— RMW 正确保留。

## 看门狗配置表(vtable+0x54,FUN_0041ce80,成功路径 0x335c 门控)

调用点:FUN_0041b5b0 FINISH 成功 → SendMessageW(hwnd, 0xf1, 1, 0) + Sleep(1000) → vtable+0x54 → vtable+0x60(关句柄)。按 record+0x74 族码分支:

| 族码 | 序列 |
|---|---|
| == 3(HC17xx,0x1700Axxx)| 0xB881851C ← 0x1ACCE551(解锁)→ 0xB8818500 ← 0xFFFFFFF0 → 0xB8818504 ← 2 → 0xB8818508 ← 0xC100 → 0xB881851C ← 0(重锁)|
| 1/2(HC15xx/HC16xx)| 0xB8818500 ← 0xFFF9900C → 0xB8818504 ← 0x26 |

record+0x74 族码来源:芯片 ID 读(vtable+0x0c/+0x1c 两处):0x1512xxxx→1、0x1600xxxx→2、0x1700xxxx(0xffffc000 掩码)→2、0x1700Axxx(0xfffff000 掩码)→**3**。+0x74 同时决定内置 updater 选择(==1 → hc15xx)。

## 信箱命令族全表(0x80000000 控制 / 0x80000100 数据)

| cmd | 方向 | 含义 | 出处 |
|---|---|---|---|
| 0x1000 | 设备→host(数据信箱)| chunk 请求(state=2,cmd=1,chunk=0x1000,offset,dst,nbytes)| vtable+0x28 |
| 0x1001 | host→设备(控制信箱)| 进度查询({1,0x1001,1,0};回读 state==2,w3=0-100)| 抓包 + 0x41b5b0 |
| 0x1002 | host→设备 | FINISH(回读 w3 = 结果码)| 抓包 |
| 0x1003-0x100d | host→设备 | Dump/Program 命令族(vtable+0x2c 泵,按 table+0x3354 选择器组包)| 0x41ba70 |
| 0x100e | — | memtester | 0x41ba70 |
| 0x1009 / 0x100a / 0x100f | 设备→host | dump 回读 / 完成 / 进度文本(入日志)| 0x41ba70 |
| 0x1018 | — | Flash UID 读(vtable+0x40)| 0x41cf20 |
| 0x1019 | host→设备 | OTP 认证(数据先写 0xA0400000;24B 控制块含 bank_flag/lock;OTP 失败 = 整体失败)| vtable+0x44=0x41d0f0 |

OTP 授权门(vtable+0x3c=0x41d690):3 个槽位(state+0x376c/0x476c/0x576c 使能),类型 1=直接 / 2=SHA256(UID‖CERT)/ 3=在线授权("余额:%u")。vtable+0x38=0x41d250 分发。整体受 *(state+0x3368) 使能。

## DDR init 脚本操作码全表(0x41a200 解释器)

```
头:DE AD 10 CC 00 00 00 00 00 00 00 00(word0=0xCC10ADDE)—— 此前误读 0xCC10B0DE
条目结束:0xADDECC10 → return 0
地址映射:addr 高 16 位 < 4 → base[高16位] | (addr&0xffff)
  base = {0xB8800000, 0xB8801000, 0xB883E000, 0xB8801800}

0x01       Nop/Skip
0x08       Write8(addr, val)
0x16       Write16(addr, val)
0x32       Write32(addr, val) —— addr==0xB8801000 时 DDR 大小 = (0x10<<(val&7))<<20 存 *(0x2c24)
0x132      WriteMasked: (~mask & v) | (data & mask)
0x232      写-读回-不等重试(WritePoll)
0x320000   ReadDiscard(addr)
0x1320000  PollBitsSet:轮询至 (reg & mask) == val
0x2320000  PollBitsClear:轮询至 (reg & mask) != val
0x432      AddShifted:read += (data << shift) → write
0x332      SubShifted:read -= (data << shift) → write
0xAABBCCDD Skip
脚本来源:用户 DDR Setting(state+0x2bd0)优先,否则 FOTA 内嵌(缓冲 + *(0x2c1c) 偏移)
```

## FOTA header 字段全表(hcfota_header,64B,实测 treadmill-v2)

| 偏移 | 字段 | 测试文件值 |
|---|---|---|
| 0x00 | crc(算前清零参与)| 0x78386100 |
| 0x04 | reserved1 | 0 |
| 0x05 | compress_type(0=none/1=gzip/2=lzma)| 0 |
| 0x06 | ignore_version_check | 0 |
| 0x07 | ignore_version_update | 1 |
| 0x08 | version(vM.m.p 或日期型)| 0x00020002 = v2.0.2 |
| 0x0C | uncompressed_length = 文件长 − 0x40 | 0x00ECD19C |
| 0x10 | board[16] NUL 结尾 | "treadmill-v2" |
| 0x20 | payload_size(本树 == uncompressed_length)| 0x00ECD19C |
| 0x24-0x2A | spinor_cs0/spinand_cs0/cs1/pnand/emmc_v20_l/t/emmc_v30 使能 | 01 00 00 00 00 00 01(仅 spinor CS0 + emmc_v30)|
| 0x2B | CS reg 位域(2bit×4)| — |
| 0x2C | lowlevelerase 位域 | 0 |
| 0x2E-0x33 | erase_spinand1/pnand/nor/spinand/nor1 整片擦除标志 | 全 0 |
| 0x34-0x37 | spinor/spinand gpio_cs0/cs1(pinpad 枚举,0xA0 = 不用)| — |

## 原版 hcprogrammer.log 会话结构(三次运行对照)

```
运行 1(11-27 11:19,treadmill-v3 v1.0.0):
  Change connection mode to USB → HiChip16xxUSB Connected, assign new ID=0
  → Firmware Info(v1.0.0)→ Select 分区 → Auto open firmware success
  → AutoStartDelay 1 seconds → Disconnected/Connected ×3(锁存重枚举循环!)
  → Trigger start → No more device!(时序未赶上)→ Connected
  → Trigger start → Create upgrade thread → DDR init success → Download Updater success
  → Download FOTA(21 秒)→ Run Updater success(2s)→ Upgrade on-going(8s)→ Upgrade success
运行 2(11-30 13:17):全流程成功(锁存 1s,Upgrade on-going 8s)
运行 3(11-30 17:30):同运行 2 结构
```

对照要点:原版日志每次 Trigger start 前有 Connected/Disconnected 循环;**Download FOTA 21s(日志口径,含等待)vs 线上 16s(带宽)**;FINISH 前进度循环 ~8s。

## 提交计划(锁存验证通过后执行)

```bash
cd ~/WorkSpace/hcflasher
git add -A                          # 统一 staged/unstaged(含 11 个 dist exe、4 个 docs、handoff)
git commit -m "feat: full USB flash chain working — ladder-following latch,
logical-op-level recovery, session marker RMW, FINISH@100

- exec_frame unified (entry @+4, both transports, byte-exact test)
- recovery granularity = full logical operations (half-sequence desync fix)
- ladder-following latch (3s first-seen gate + per-iteration retry)
- session marker 0x1995 whole-word RMW (payload offset +0x440 fix)
- post-EXEC observation window with marker diagnostics + UpdaterNoReturn
- FINISH at progress==100 (99 was premature, device answers -1)
- docs/protocol.md: full human-readable protocol reference

Co-Authored-By: Claude Code <noreply@anthropic.com>"
git tag -a v0.2.45 -m "v0.2.45: full flash chain verified (FINISH=0)"
git push origin main --follow-tags   # 用户 release workflow 由 tag 触发
```

**提交内容注意**:11 个 dist exe 已在 staged(沿用既有实践);若想瘦身可在 add 前从 index 移除 dist(用户未要求)。

## Environment & Tooling

```bash
# 构建(容器化,宿主机不装工具链)
cd ~/WorkSpace/hcflasher && ./build-win.sh
#   = $TB(app npm run build)+ $TB(cargo xwin build --release --target x86_64-pc-windows-msvc)
#   $TB = /home/daylong/docker/tauri-build/tb(-p 项目目录)
#   产物 → hcflasher-dist/hcflasher-v{version}.exe(版本来自 tauri.conf.json)

# 测试(37+1 全绿为基线)
~/docker/tauri-build/tb -p ~/WorkSpace/hcflasher cargo test --workspace
~/docker/tauri-build/tb -p ~/WorkSpace/hcflasher cargo clippy --workspace --all-targets -- -D warnings
~/docker/tauri-build/tb -p ~/WorkSpace/hcflasher cargo check -p hcflasher-core --target x86_64-pc-windows-gnu   # 必须
~/docker/tauri-build/tb -p ~/WorkSpace/hcflasher cargo check -p hcflasher    --target x86_64-pc-windows-gnu   # 必须(app watcher)

# REA 逆向(docker:~/docker/rea/,README 有全文档)
~/docker/rea/rea analyze <路径> --json        # CLI;或 MCP mcp__rea__*(deferred,ToolSearch 加载)
# 路径约定:/home/daylong/WorkSpace 宿主机=容器;~/docker/rea/state ↔ 容器 /home/rea
# 检查点:同 sha 秒开;MIPS 不被 REA 支持 → Ghidra headless 兜底(~/docker/rea/scripts/DecompByName.java)
# 当前已打开:rc146-mfc.exe(检查点 a2e3d747 秒开)

# 抓包分析(宿主机 tshark 4.6.9;容器内 3.6.2 不用)
tshark -r <pcapng> -Y 'usb.device_address==N' -T fields \
  -e frame.number -e frame.time_relative -e usb.device_address \
  -e usb.endpoint_address -e usb.capdata -e usb.idVendor -e usb.idProduct
# 坑:3.6 无 usb.direction;capdata 仅数据帧有值;OUT 数据帧后跟 0 长完成帧
```

## 测试固件真值(for-debug/HCFOTA.bin,15520220B = 0xECD1DC)

```
header: crc=0x78386100 compress=0 ivc=0 ivu=1 ver=0x00020002 uncomp=0xecd19c board='treadmill-v2'
payload_header: crc=0x00ce383b entry_number=8
  [0] none   ddrinfo  off=0x0        len=0x3000
  [1] none   updater  off=0x3000     len=0x805a8
  [2] spinor normal   off=0x835a8    len=0x6d480   erase=0xa0000  dev=0x0
  [3] spinor normal   off=0xf0a28    len=0x33000   erase=0xa0000  dev=0xa1000
  [4] spinor normal   off=0x123a28   len=0x74c000  erase=0x74c000 dev=0x141000
  [5] spinor normal   off=0x86fa28   len=0x65b184  erase=0x753000 dev=0x88d000
  [6] spinor normal   off=0xecabac   len=0x2000    erase=0x20000  dev=0xfe0000
  [7] none   partinfo off=0xeccbac   len=0x1f0                    (→ 文件 0xeccfec)
partinfo 名字:ddrinfo, updater, boot, eromfs, user_data, firmware, persistentmem, partinfo
```

**用户固件历史**(每轮测试前确认用哪个):
| 文件 | 大小 | CRC | 版本/机型 | 使用轮次 |
|---|---|---|---|---|
| for-debug/HCFOTA.bin | 15,520,220 (0xECD1DC) | 0x78386100 | v2.0.2 treadmill-v2 | v0.2.40-45 |
| 未知文件(HC16D3000V20) | 14,370,082 (0xDB4522) | 0x722ACBE8 | v58.45.242 | v0.2.31-0.2.39 |
| HCFOTA.bin(旧) | 15,222,647 | 0x76A16001 | v1.0.0 | 未测 |

## 设备/USB 拓扑数据(三份抓包)

| 抓包 | 设备序列 | 说明 |
|---|---|---|
| 原版成功(usb-pcap2.pcapng) | dev 8(帧 1..94560)→ dev 12(94561..95096) | EXEC 后重枚举;dev 12 承载 alive/信箱/FINISH |
| 我们失败(v0.2.29) | dev 17(1..48)→ dev 13(49..68)→ dev 20(69..) | 纯梯子三迭代;dev 20 锁存粘滞、烧写全程 |
| 我们 v0.2.38 | dev 48(13..44)→ dev 54(35..52) | 锁存 +1s 重启;第 2 迭代半死;第 3 迭代 21.09 |
| 共同 | VID_1CBE&PID_0005 全程;重枚举无 18B 设备描述符读(Windows 缓存复用)| dev 2/3/17 = 总线其它设备(0x30c9 相机、0x0bda Realtek)|

## updater ELF 关键地址表(hc16xx_jtag_updater.out,全符号 MIPS)

| 地址 | 符号/函数 | 作用 |
|---|---|---|
| 0x8000a7d0 | main | 读 boot 参数(@0x800001ec-f8)→ alive @0x800001fc → FDT 处理 → 建任务(USB 后端仅 ConnectType==0xAAAA5555)| 
| 0x8000dbf4 | sys_hcprogrammer_check | 0x1995 门槛 → 芯片 ID → 锁存等待 → 超时写 0xE66A + GPIO 脉冲 |
| 0x8000dd80 | sys_hcprogrammer_check_timeout | 循环重试 check 至 lhu@0xA0000002 < elapsed |
| 0x8000db20 | usb_upgrade_process(LOCAL) | BUSBIrqProcess 循环 + 等 0xB8818A02==0xA5 |
| 0x8000be10 | usb_upgrade_process(GLOBAL) | BUSB_Init(controller 0/1)+ ISR(0x3d/0x3b)+ sleep 永久 |
| 0x80008900 / 0x800088e0 | usb/uart_exchange_backend | 任务入口(调 GLOBAL usb_upgrade_process)|
| 0x800083d8 | app_main | 无条件创建(FOTA 主流程任务)|
| 0x80009be0 | upg_rpc_backend | RPC 协议后端 |
| 0x800085e8 | hcfota_request_read | 0x80000100 信箱 28B 记录(dir=2,id=0x1000,status,offset,buf,nbytes,crc)|
| 0x8000cda0 | software_init_hook | main 前调用 sys_hcprogrammer_check |
| 0x8000dd6c | check 超时尾路径 | 0xE66A 写入 + GPIO 脉冲复位 |

## "原版先建立会话"工作流(已验证的可靠烧录兜底)

1. Windows 装 USBPcap(可选诊断)
2. 打开原版 HCProgrammer.exe(FSM 运行,事件驱动)
3. 按目标 RESET → 原版立即锁存 → 日志 "Connected, assign new ID" → 设备保持
4. 打开 HCFlasher → watcher 捕获已锁存设备(回显 0xA5)
5. 选固件 → 烧写 → 全流程成功(v0.2.33/0.2.43 两次实证)

**此流程 = 兜底方案**:若 v0.2.45 概率仍差,用户可用此法烧录;同时继续追纯 RESET 单键可靠。

## git 工作树状态明细(提交前必读)

```
staged(此前 git add -A 残留,v0.2.42 时代):
  M  Cargo.lock/Cargo.toml/commands.rs/tauri.conf.json(v0.2.42 版本)
  M  crates/{firmware,fota,protocol,transport,win_driver}.rs
  A  docs/{HC_FOTA_FORMAT_HANDOFF.md,session-protocol-v2.md,usb-pcap2*.rows}
  A  hcflasher-dist/hcflasher-v0.2.{30,31,33,34,35,...}.exe + R 0.2.24→0.2.32
working tree(未 staged,最新):
  commands.rs(v0.2.45 watcher)、Cargo.toml/tauri.conf.json(0.2.45)、
  fota.rs(FINISH@100)、win_driver.rs(操作级恢复)、
  docs/protocol.md(最新)、plans/handoffs/*(handoff)
提交时:git add -A 统一(含最新 handoff);dist exe 是否入库沿既有实践(已 tracked)
```

## Stale References

- `prepare_for_device()` — 父 handoff 提及,当前 fota.rs 已无此函数名(功能 = CRC 修复,已内联至流程 ①)
- `SessionHandshakeFailed` 事件 — v0.2.16 存档提及,当前 FlashEvent 无此变体(0x5A 门禁已移除)
- `hcflasher-v0.2.24.exe → hcflasher-v0.2.32.exe` — git index 有 rename 记录,staged 状态非工作树现状

## Session File Inventory

| 文件 | 说明 |
|---|---|
| plans/handoffs/HANDOFF_hcflasher-fota-exec_2026-12-01.md | 父 handoff,本会话追加 15 轮 addendum(全部保留作历史)|
| plans/handoffs/HANDOFF_hcflasher-fota-exec_2026-12-02.md | 本文件(seq 2,自包含整合版)|
| ~/.claude/projects/-home-daylong-WorkSpace/memory/hcflasher-project.md | 记忆文件已同步至最新(每轮更新)|

## Quick Start for Next Session

```bash
# 恢复上下文
cat plans/handoffs/HANDOFF_hcflasher-fota-exec_2026-12-02.md   # 本文件
cat plans/handoffs/HANDOFF_hcflasher-fota-exec_2026-12-01.md   # 父 handoff(15 轮 addendum)

# 关键文件(按序)
docs/protocol.md                                    # 完整协议(先读)
docs/HC_FOTA_FORMAT_HANDOFF.md                      # 权威 FOTA 格式
docs/latch-architecture.md + docs/latch-v0.2.16.md  # 锁存架构基准 + 历史
crates/hcflasher-core/src/win_driver.rs             # 操作级恢复(重构后)
crates/hcflasher-core/src/fota.rs                   # 烧录流程 + 观察窗
app/src-tauri/src/commands.rs                       # watcher(v0.2.43 设计)

# 验证当前状态
cd ~/WorkSpace/hcflasher && git status -s | head; git diff --stat | tail -3
~/docker/rea/rea doctor --provider ghidra --json 2>/dev/null | head -3
# REA 会话:open_binary /home/rea/extracted/rc146-mfc.exe(检查点 a2e3d747 秒开)

# 构建与测试
./build-win.sh                                       # → hcflasher-dist/hcflasher-v{ver}.exe
~/docker/tauri-build/tb -p ~/WorkSpace/hcflasher cargo test --workspace
~/docker/tauri-build/tb -p ~/WorkSpace/hcflasher cargo check -p hcflasher --target x86_64-pc-windows-gnu

# 抓包分析工具(宿主机)
tshark -r <pcapng> -T fields -e frame.number -e frame.time_relative -e usb.device_address -e usb.endpoint_address -e usb.capdata

# Next action:测试 v0.2.45 单按 RESET 锁存;若概率仍差 → USBPcap 长抓包(60s+)定梯子区间;
# 锁存可靠后 git add -A + commit + TAG v0.2.45(用户已批准)
```
