# HANDOFF: HCFlasher — HiChip FOTA 烧录复刻(USB 协议逆向 + 真机调试)

**Chain:** standalone-c4b319bd, seq 1(本会话为链首,无 beads — bd 未安装)
**日期:** 2026-12-01 | **作者:** Claude(会话 handoff)
**状态:** 🟢 里程碑 + 🟡 收尾 — **整链跑通:FINISH = 0,烧写成功(用户确认,v0.2.43)!**;遗留 = 单按 RESET 锁存概率性;保活理论证伪(v0.2.44 回显 0x08、保活正常仍 4.7s 离开);**v0.2.45 = 恢复实证有效的 v0.2.43 watcher 设计(3s 门控 + 梯子跟随 + 回显诊断)**,待真机;提交+TAG 在锁存验证后执行

---

## ★★★ 2026-12-02(第三会话):保活理论证伪 → 回退实证设计 ★★★

### v0.2.44 真机(用户日志 08:45)

锁存 → **回显 0x08(全新 ROM 状态)** → 800ms 保活读全程正常 → 4.7s 后设备离开。**保活理论证伪。** docs/latch-v0.2.16.md 确认:v0.2.16 锁存从未成功(0x5A 假门禁+永久拉黑),无方法可恢复;芯片 ID 健康检查自 v0.2.16 存在;ROM 锁存接受随状态变化(v0.2.16 时代回显 0xA5,近期 0x00/0x08)。

### v0.2.45(工作区未提交)

watcher 恢复 v0.2.43 实证设计:3s 首见门控 + 梯子跟随(逐出清计时)+ +300ms 回显诊断。全部检查绿。

### 概率问题候选解释

锁存接受 = ROM 梯子状态决定(0xB8818A02 lane2:0x00/0x08/0xA5;低半字 0xFFFF/0x1995/0xE66A)。"按多次 RESET 才有效" = 每次按键推进梯子计数(疑似跨复位持久),到位后接受。若仍差:USBPcap 长抓包(单次 RESET 抓 60s+,覆盖全部迭代)定位可锁存区间。

---

---

## ★★★ 2026-12-01(第二会话·第十四轮):链路跑通至 98%,FINISH 时机修正 ★★★

### v0.2.42 真机(用户日志 17:36)

锁存粘滞(梯子跟随)→ 全流程 → **Run Updater success · alive=0xEEEEAAAA**(半序列失配修复生效,updater 首次在真机跑起来)→ Upgrade on-going → **设备端进度 2%→98%(NOR 编程真进度!)** → FINISH = 0xffffffff。

### 根因:FINISH 提前

原版 FUN_0041b5b0:**进度 == 100 才发 FINISH**;我们 >=99 就发 —— 98% 时最后几块 NOR 编程/校验还在进行,提前问"完成了吗"必答 -1。

### v0.2.43 改动(工作区未提交)

FINISH 阈值 99→**100**(逐字对齐原版);防卡死保险:连续 100 轮(≈11s)≥99 仍未到 100 → 强发 FINISH 探测真实状态。版本 0.2.43,全部检查绿。

### 下一轮预期

进度到 100 → FINISH → 0 → "Upgrade success" → 释放 0x00 → 设备重启进新固件。若 FINISH 在 100 仍返回非 0,读结果码对照 HCFOTA_ERR 表(-10..-17)。

---

### 协议失配 bug(v0.2.38 抓包 f45/f46 实证)

读序列 = OUT 命令头 + IN 数据,两半必须同会话。旧实现的自愈重试在 **xfer 原语级**:OUT 发到垂死设备成功(排队)、IN 失败 → 重开新句柄 → 只重试 IN → 新设备收到无对应 OUT 的裸 IN → **永不响应**(f45@16.54、f46@21.09 两个挂死 IN)。且后续轮次的 OUT 应落在新设备上 —— 抓包 dev 54 零 OUT,说明挂死的 IN 还占着管道造成进一步失配。

### v0.2.42 修复(工作区未提交)

DriverTransport 恢复粒度从 **xfer 原语级 → 完整逻辑操作级**:
- read_mem:失败 → 重开 → **整块重做**(OUT 命令头 + IN 数据)
- write_mem:失败 → 重开 → **整块重做**(OUT 命令头 + OUT 数据 + IN 状态)
- exec:单 OUT,同样操作级恢复
- xfer(带恢复的包装)删除;xfer_once 为单次原语;恢复期 RECOVERY_OP_TIMEOUT=2s 缩短垂死设备等待,成功后恢复 30s

### Run Updater success 条件(0x4206f0 闭环)

EXEC 接受 → 槽状态 0x10 → 40×Sleep(250ms) 等热插拔线程重开句柄置 **0x40**(= 目标 USB 重枚举完成)→ **读一次** 0x800001FC == 0xEEEEAAAA → success。四条件缺一不可;10s 无 0x40 直接失败。

### Upgrade on-going 进度

fota.rs 信箱循环本就发 FlashEvent::Progress {percent}(设备端回报 0-100)→ commands.rs 映射为 "进度 {percent}% (设备端回报)" 带 percent → UI 进度条 ✓ 接线完好,alive 通后即显示。**当前看不到它 = alive 从未在真机上出现过(半序列失配 bug 很可能就是直接原因)**。

---

---

## ★★★ 2026-12-01(第二会话·第十二轮):锁存粘滞打通(概率性)+ 0xE66A 线索 ★★★

### v0.2.40 真机(用户日志 17:14-17:15)

1. **锁存粘滞首次在纯 RESET 下打通**:梯子跟随(等待 3s → 锁存 → 逐出 → 新迭代 +3s → 锁定),烧录期回显 0xA5 粘滞 —— 概率性 = 梯子迭代竞速
2. **会话标记读出 0xE66A ≠ 0x1995** → host 整字补写 0x1995(读回 0xFFA51995,高半字 0xFFA5 保留锁存字节,RMW 正确)
3. 全流程跑到 `Run Updater(EXEC)` 后静默(用户日志截止,可能仍在 120s 观察窗)
4. **0xE66A = updater sys_hcprogrammer_check 超时路径写入的失败标记**(寄存器跨复位持久 —— 之前某次 EXEC 的 updater 会话超时残留);我们补写的 0x1995 会被覆盖吗?EXEC 后读它 = v0.2.41 新诊断的直接目标

### v0.2.41 改动(工作区未提交)

fota.rs 观察窗每 15s 输出 `WaitDiag { marker, marker_ok, device_present }`(读 0xB8818A00 低半字);commands.rs 映射:0x1995=Info ✓ / 0xE66A=Warn "会话检查已超时失败" / 其它值=Warn。版本 0.2.41,全部检查绿。

### 判读表(用户跑 v0.2.41 后)

| EXEC 后标记读数 | 含义 | 下一步 |
|---|---|---|
| 0x1995 保持 | updater 会话检查应通过 → 卡在 usb_upgrade_process 的锁存等待或 USB 栈 | 查 0xB8818A02 当前值(0xA5?)与重枚举是否发生 |
| 变回 0xE66A | updater 会话检查再失败(读不到 0x1995/0xA5?) | 说明 updater 视角的寄存器与 host 视角不同 → 缓存/视图问题 |
| 读取失败 | 设备已离开(与 UpdaterWait device=false 互证) | 自主烧写或彻底挂死,等 120s UpdaterNoReturn 后重启核实固件 |

---

---

## ★★★ 2026-12-01(第二会话·第十一轮):v0.2.38 抓包 → 阻塞根因 + 协议文档 ★★★

### v0.2.38 抓包(dev48→dev54)完整解读
- dev 48 锁存(字节与原版一致)→ 1s 后 ROM 重启(垃圾描述符 = 半初始化)→ dev 54 重枚举(+1.36s,梯子第 2 迭代)→ **描述符读取无数据、bulk IN(f45/f46)永无返回 → Windows 不绑驱动 → 扫描失明**
- **dev 54 上零 ep0x02(锁存写从未发出)**:旧传输的自愈循环(10s 预算)占住同 symlink 的 held 槽,扫描被 contains_key 阻塞 15s+
- 21.09s 第 3 迭代再重枚举 → 抓包结束

### v0.2.40 改动(工作区未提交)
1. win_driver.rs 恢复预算 REOPEN_WINDOW 10s→**2.5s**(重枚举实测 1.1s)
2. 捕获去除 300ms 诊断睡眠(锁存后零额外 I/O,瞬时持句);+3s 首见门控与梯子跟随保留
3. **docs/protocol.md:人可读完整协议文档**(架构/16B 命令头/地址空间/锁存与梯子/烧录流程 10 步/信箱协议/FOTA 格式/时序表/已证伪清单/未决项)
4. 版本 0.2.40,全部检查绿

---

### 抓包时间线(用户提供的 hcflasher-v0.2.38.pcapng)

| t(s) | 事件 |
|---|---|
| 14.96 | dev 48 枚举(用户按 RESET) |
| 15.035 | **我们的锁存**(写入+ACK 正常)—— 距枚举仅 78ms |
| 15.335 | +300ms 回显读提交 |
| 16.035 | 回显 0 长完成(失败)+ dev 48 上出现**垃圾描述符**(`9a0f0001...`)= ROM 正在重启、USB 控制器半初始化 |
| 16.40 | **dev 54 重枚举(梯子第 2 迭代)** —— 但描述符读取无数据、bulk IN(f45/f46)提交永无返回 = **半死设备,Windows 无法绑定驱动 → 扫描失明** |
| 21.09 | dev 54 再重枚举(第 3 迭代) |
| 25.53 | 抓包结束 |

### 结论
1. **目标确实回来了(梯子)—— 但第 2 迭代是半死设备**,与 v0.2.29 抓包(全迭代可绑定)不同(BOOT vs 纯 RESET?)
2. **锁存时机为唯一未测变量**:原版 6.92s ✓ 粘滞;我们 0.078s ✗(回显 0x00 + 1s 后重启);7.0s ✗(错过窗口正常上电);梯子迭代内时机无关紧要(v0.2.29:迭代 2 早锁→重启,迭代 3 早锁→粘滞)—— **迭代本身才是关键**
3. f21/f23 与原版帧 23-25 的锁存字节完全一致(再证命令层无差异)

### v0.2.39(工作区未提交)

watcher 增加 `first_seen`/`LATCH_DELAY=3s`:**首见后 3s 才开句柄锁存**(0.1s-7.3s 间唯一未测时段);设备等待期间自重枚举 → 逐出+清计时 → 新迭代各自 +3s 重试,直到粘滞;通知窗口代码已移除(新模型下即时锁存有害);版本 0.2.39,全部检查绿。

---

---

## ★★★ 2026-12-01(第二会话·第九轮):4 组子代理系统穷举(用户授权) ★★★

### 组1 寄存器穷举(定案)
- 0xB8818A00 全镜像零引用(所有编码)—— host 从不写 0x1995,**定案**
- 0xB8818A02 共 4 引用:枚举器写 0xA5/读回(0x5A 检查)、FSM 到达写 0xA5(只写不读)、**信箱循环结束写 0x00(成败都写,只要句柄在)**
- **看门狗配置(vtable+0x54)在真实流程中**:升级成功 → 写 0x00 释放 → (0x335c 门控)SendMessage+Sleep(1000) → **vtable+0x54 按族码写 0xB88185xx**(family==3:0x1ACCE551 解锁序列)→ 关句柄 —— **成功后行为,与锁存无关,排除**
- vtable 26 槽全语义建图(+0x0c DDR test/族码、+0x18 DDR test2、+0x2c dump/program 泵 0x1003-0x1017、+0x38-0x44 OTP 0x1018/0x1019)
- record+0x74=族码(1/2/3,由芯片 ID 决定;==1 选 hc15xx updater)

### 组2 升级线程对照(差异表)
| # | 原版 | 我们 |
|---|---|---|
| 1 | 芯片 ID 读在 DDR init **之后**(且有一次 ffffffff 探测读) | 在 DDR init 之前 |
| 2 | chunk 应答 **cmd 1→2**(state 保持 2) | cmd 回显 1 |
| 3 | **0x1000 从不是 host 命令**(数据信箱 chunk 类型) | header-only 发 START —— 需删 |
| 4 | PROGRESS 每 4 轮(~452ms) | 每轮 |
| 5 | **信箱结束写 0x00 @0xB8818A02 成败都写** | 仅成功 |
| 6 | EXEC 后 40×250ms 等热插拔重枚举标志(0x40),alive **只读一次** | 持续轮询(机制异目标同) |
| 7 | 成功后 OTP 认证 + 看门狗复位写(均门控) | 无(功能对齐阶段做) |
- boot 参数 5 写顺序/值、CRC 算法、DDR 脚本解释器全部命令、chunk CRC 链、alive 魔数 **全部一致**;0xAAAA5555 = 构造时写死(0x4156be)

### 组3+4 时序对齐(定案)
- 锁存→DDR init 11.9s = **Sleep(AutoStartDelay)**(该会话 ~12s,默认 1s)—— **纯配置延时,锁存后闲置 12s 依然粘滞 → "时间窗"类假设全部否定**
- t=0→6.92s = 用户启动应用的时机(非代码延时);打开→锁存 2ms;**锁存回显 2ms 内 = 0xA5 立即粘滞**
- EXEC→alive 1.285s = 重枚举 1.096s(dev8→dev12)+ 250ms 轮询对齐
- FOTA 下载 933KB/s = USB 带宽上限(与我们一致,速度案终结)
- 全部显式延时清单:Sleep(12000/3000 AutoStart)、Sleep(250)×≤41(run_updater)、Sleep(100)(信箱循环)、Sleep(5)/(10)(应答轮询)、Sleep(1000)(成功可选)
- **FSM 移除处理:status==0x10 → 静默转 0x20(保留记录不打日志);0x10 = run_updater EXEC 前设置的"设备即将离开"预期态 —— 记录生命周期明确预期"设备掉出 USB 再回来,回来不重锁存"**
- 枚举器 0x5A 握手语义 = "锁存跨设备重启持久 → 同一设备回来"
- 原版 FSM 锁存 = **只写不读回**(FSM 到达分支);枚举器 = 写+读回
- WM_DEVICECHANGE 注册:GUID_NULL(全接口)+ FSM 内过滤 0xA5DCBF10;250ms SetTimer 纯 UI

### 未决(需 USBPcap)
同样的 0xA5 写:原版 2ms 内回显 0xA5 立即粘滞;我们回显 0x00 且 109ms 设备离开。命令/序列/时序全排除后,**唯一变量 = 目标 ROM 收到命令时的内部状态**。v0.2.29 抓包显示无锁存迭代会自重枚举(梯子),我们锁存后 13.5s 无重枚举 —— 需抓我们流程的 B 段(锁存触发重启后总线上到底发生什么)+ 原版全新会话 A 段对照。

### v0.2.38(工作区未提交)
watcher 锁存改为 **只写不立即读**(FSM 精确复刻),+300ms 延迟单次回显诊断;其余不变(每 tick 逐出、观察窗、UpdaterNoReturn)。全部检查绿。

---

### 分析路径(全部可复现)

1. 真主程序定位:HCProgrammer.exe(11.9MB 启动器,.text 仅 14KB)→ 资源树里 MZ@0xa24678、machine=0x14c、**sha 30fd5786 = 与上一会话 Ghidra 检查点一致** → 提取为 `state/extracted/rc146-mfc.exe` → REA 秒开(检查点命中)
2. **vtable 完整落定**(0x42ec64):+0x00 枚举器(0x41fbf0)、+0x04 FSM(0x420860)、+0x08 DDR 脚本(0x41a200)、+0x1c download_updater(0x41b2a0)、+0x20 download_fota(0x41b560)、+0x24 run_updater(0x4206f0)、+0x28 信箱等待(0x41b5b0)、**+0x30 读(0x420e00)、+0x34 写(0x420f80)**、+0x64 EXEC(0x421150)
3. **会话建立(FUN_0041fbf0 末尾)与我们的实现逐语句一致**:CreateFile → 写 0xA5 @0xB8818A02(+0x34)→ 读回(+0x30)→ 回显 0x5A 分支(复制 WinUSB 字段)else "Connected, assign new ID"
4. **写方法(FUN_00420f80)逐字节等价**:WRITE cmd + data + 4B 状态读,0x400 分片,重叠 I/O(原版 INFINITE 等待 vs 我们 30s 有界)
5. **host 从不写 0xB8818A00**(二进制内 0xB8818A00 立即数零命中;0xB8818A02 仅 4 处且都在 .rsrc 驱动资源里)—— **0x1995 由 ROM 自写;"先写标记"假设被否定,v0.2.37 已回退纯锁存**(fota.rs 的整字标记写保留:仅让 BOOT 模式设备状态对齐原版终态,updater 的 sys_hcprogrammer_check 需要)
6. **FSM(0x420860)= WM_DEVICECHANGE 处理器**(param 0x8000=DBT_DEVICEARRIVAL、0x8004=DBT_DEVICEREMOVECOMPLETE)—— 事件驱动、到达即锁存;移除处理置记录 0x20,重连**不重复锁存**
7. FUN_0041ce80:0xB88185xx 看门狗配置(0xB8818500←0xFFFFFFF0、0504←2、0508←0xC100、0xB881851C←0x1ACCE551 解锁)—— **无调用者**(可能死代码/sfburn 相关);FUN_0041ce60(连接线程)= Sleep(AutoStartDelay) → FUN_00418970(trigger);CHCProgrammerDlg 构造器:TransUSB@dlg+0x58c、boot_opts 0xAAAA5555@dlg+0x698、TransUART 0xA5A55A5A

### 结论与未决

- **命令层、序列层、协议层全部排除差异** —— 原版与我们唯一可观测区别 = WM_DEVICECHANGE 事件驱动(到达即刻锁存)vs 我们 100ms 轮询
- **决定性未观测事实:锁存触发的目标重启后,USB 总线上到底发生什么**(是否重枚举/什么身份/多久)—— 静态分析无法回答(ROM 在目标端)
- v0.2.36 稳定期策略真机否定:不锁存 → 设备 ~6s 后正常上电(退出烧录窗口)

### v0.2.37(工作区未提交)

watcher 回退为与原版逐字节一致的纯锁存(写 0xA5 → 读回诊断);保留每 tick 在线检查逐出、观察窗烧写流、UpdaterNoReturn 不可重试;版本 0.2.37;全部检查绿。

### 下一步(需用户提供)

**USBPcap 两段**(最决定性):
A. 原版全新会话:USBPcap 开 → 开原版 → 按 RESET → 等 30s → 停止 —— 看原版锁存时序/回显/设备是否重枚举(×3 循环的线上真相)
B. 我们 v0.2.37:同流程 —— 看锁存触发的重启后目标是否重枚举/什么身份
两段对比 = 纯 RESET 锁存问题的最终裁决。

---

## ★★★ 2026-12-01(第二会话·第八轮):原版二进制深挖(用户指示"逆向原版结合分析") ★★★

(本节内容已并入第九轮 4 组穷举报告 —— 第八轮的单独分析路径记录见 git 历史;关键结论:真主程序提取法、vtable 全图、会话建立逐语句等价、host 零写 0xB8818A00。)

---

## ★★★ 2026-12-01(第二会话·第七轮):首迭代锁存会打死目标 → 梯子稳定期策略(后被 v0.2.36 真机否定) ★★★

### v0.2.35 真机(用户日志 14:04,纯 RESET 两次)

锁存(回显 0x00)→ **114ms 后设备消失** → 逐出正常(100ms 在线检查 ✓)→ **13.5s 内目标永不回归**(直到下一次 RESET)。两次按 RESET 同样结果 = 确定性。

### 机制修正(合并 v0.2.29 抓包与原版抓包)

- 原版抓包:**t=6.9s 自重枚举之前没有任何 bulk 命令** —— 原版从不锁存首迭代
- v0.2.29 抓包:dev13(迭代 1?)锁存 → 无回显应答(立即重启)→ 1.3s 后 dev20 → 锁存回显 a5 生效 → 烧写全程
- v0.2.35:首迭代锁存 → 目标离开 USB 永不回归(非梯子推进,是打死)
- **结论:0xA5 锁存的语义 = "推进/进入下一阶段",对未走完梯子的目标会把它带离 USB;只有梯子终态(不再自重枚举的迭代)接受锁存且粘滞**。INF 仅覆盖 1CBE:0005(6871:1700 无驱动,注意排查重枚举身份时别漏)

### v0.2.36 修复(工作区未提交)

1. `commands.rs` watcher:**稳定期策略** —— 新 symlink 记录 first_seen,等 **SETTLE_DELAY=7s**(> 观测到的最大梯子超时 6.9s)且仍连续在位才开句柄+锁存;期间自重枚举 → 逐出/清计时 → 重新等待。日志:"发现厂商设备,等待烧录梯子稳定(~7s)后再锁存"
2. 锁存成功后清理 settling 去重键;BOOT+RESET 模式兼容(设备一直在线,7s 后锁存,行为不变)
3. 版本 0.2.36;全部检查通过

### v0.2.36 测试指引(纯 RESET)

按 RESET → 日志"发现厂商设备,等待烧录梯子稳定" → ~6-7s 后(若目标自重枚举,会看到逐出+重计时)→ "0xA5 锁存(回显 0xA5)· 会话已锁定" → 设备稳定保持 → 点烧写走整流程。若 7s 后锁存仍回显 0x00 或设备消失,请抓 USBPcap(回答:重启后目标以什么身份重枚举/是否真的没有重枚举)。

---

## ★★★ 2026-12-01(第二会话·第六轮):纯 RESET 锁存失效 = 烧录梯子跟进退化 ★★★

### 机制(原版 pcap 帧 1-45 时间戳 + v0.2.29 抓包 dev17→dev13→dev20 铁证)

1. 纯 RESET 后目标 ROM 在**烧录梯子**上循环:每次迭代等 ~5.8s,超时即重枚举进下一迭代;**前几次迭代的 0xA5 锁存不生效(回显 0x00),后面的迭代才生效(0xA5)**
2. 原版抓包:t=0 枚举 #1 → **t=6.9s 目标自行重枚举(枚举 #2)** → t=6.923s 原版立刻锁存 → **回显 a5 生效** → t=18.8s DDR init(间隙=用户点击)
3. 我们的 v0.2.29 抓包:dev17→dev13→dev20 三次重枚举 = 同一梯子,dev20(第 3 迭代)锁存回显 a5 生效 —— **v0.2.29 的 watcher 能跟上梯子**
4. 退化原因(v0.2.31+):重枚举后 symlink 不变,死句柄滞留 held 表挡住重捕获(`held.contains_key → skip`),健康检查 2s 间隔追不上 5.8s 梯子窗口
5. 原版锁存前无 vendor 控制传输(只有标准枚举)—— 无隐藏握手

### v0.2.35 修复(工作区未提交)

1. `commands.rs` watcher:**每 tick(100ms)纯在线状态检查**,held 中 symlink 从枚举消失 → 立即逐出 → 同轮重捕获重锁存 → 跟上梯子直到回显 0xA5
2. 锁存日志区分:回显 0xA5 = "会话已锁定";0x00 = "本迭代未生效,等待目标重枚举后自动重锁存"
3. 版本 0.2.35;全部检查通过

### v0.2.35 测试指引(纯 RESET,无需 BOOT 键、无需原版)

按 RESET → 日志应出现 1-3 轮"锁存(回显 0x00)…逐出(梯子迭代)…重锁存(回显 0xA5)· 会话已锁定" → 设备稳定保持 → 直接点烧写 → 预期走通整流程(EXEC 后自主烧写观察窗 → UpdaterNoReturn 提示 → 重启目标核实固件)。

---

## ★★★ 2026-12-01(第二会话·第五轮):用户关键实验 + updater 启动链完整解码 ★★★

### 用户实验(决定性)

1. **原版先开 → 按 RESET → 原版显示已连接(会话建立)→ 再用 v0.2.33 烧录 → 成功**(固件确实更新),但 Run Updater 之后依旧无日志 —— **updater 自主烧写不依赖 host,USB 也不回归;成功与否取决于目标的 ROM 会话状态**
2. v0.2.33 无原版触摸 → 固件未更新(v0.2.32 无补写时反而更新了)
3. v0.2.32 的静默卡死其实是 updater 在自主烧写 NOR

### 机制全图(ELF 解码闭合)

- `sys_hcprogrammer_check`(0x8000dbf4)被 **software_init_hook(0x8000cda0,main 之前!)** 调用:读半字 0xB8818A00,==0x1995 → 芯片 ID 检查 → `usb_upgrade_process`(0x8000db20)等待字节 0xB8818A02==0xA5(超时上限 ≈ 固件头 +4 词,近乎无限;超时则写 0xE66A + GPIO 复位脉冲);≠0x1995 → 秒退(init 继续,main 照跑)
- **GPIO 组字节通道独立**:+0 半字(0x1995)与 +2 字节(0xA5 锁存)互不影响 —— 但 **ROM 监视器对短写可能按整字实现** → v0.2.33 的 2 字节补写把 0xA5 清掉 → updater 卡死在锁存等待(main 永不执行)→ 无烧写 ✓
- 调用链补充:sys_hcprogrammer_check 还被 vPortTickInterruptHandler(每 tick)与 module_init2 调用;usb_exchange_backend 任务(ConnectType==0xAAAA5555 才创建)= BUSB_Init×2 + ISR + 永久 sleep(重枚举来源);app_main 任务无条件创建
- **updater 自主烧写 = full-FOTA-DDR 模式完全不需要 host**(原版的信箱协议只是进度观察)
- **待解**:为什么我们环境里 updater 的 USB 永不回归(原版 0.3s)—— 即使烧写成功也不回归;原版会话状态(ROM 内部)与我们 BOOT 模式的差异尚未完全枚举

### v0.2.34 修复(工作区未提交)

1. `fota.rs` 会话标记改**整字读改写**(保留 +2/+3 字节),写后读回验证,事件带 final_word(应形如 0x??A51995)
2. **EXEC 后观察窗**(updater_return_timeout,默认 120s):目标在位 → 原 alive 节奏;离线 → 周期日志"updater 自主烧写 NOR 中(请勿断电)"(15s 间隔);窗末未回归 → **UpdaterNoReturn(不可重试)**,错误信息明示"请重启目标核实固件版本"
3. 重试安全:UpdaterNoReturn 不匹配 commands.rs 的 Transport 重试条件 → EXEC 后不再重跑全流程(避免第二次 EXEC 打断 NOR 写入)
4. 版本 0.2.34;37+1 单测 + clippy + 双 windows-gnu check 全绿

### v0.2.34 测试指引

纯 BOOT+RESET(无原版触摸)直接烧 → 预期:会话标记行(整字补写,读回应为 0x??A51995)→ … → Run Updater → 目标离线 → 每 15s"自主烧写中"日志 → 120s 后报 UpdaterNoReturn → **等 1-2 分钟再断电重启目标,核实固件已更新**。若期间目标回到 USB 会话(设备列表出现),会自动恢复 alive/信箱流程。
**原版触摸法依旧可用**(ROM 已写 0x1995 时我们跳过补写)。

---

## ★★★ 2026-12-01(第二会话·第四轮):v0.2.32 静默卡死 → 找到 updater 的会话门槛 0x1995 ★★★

### v0.2.32 真机结果(用户日志 10:24)

烧写全流程成功到 `Run Updater(EXEC)`(10:24:09.086),然后**长时间静默无任何日志** —— 传输层恢复循环内部空转(设备在位但不应答时,每次 xfer 吃满 30s op_timeout)。无 watcher 重捕获、无错误、无重试日志。

### 根因(ELF 精确解码,fun @0x8000dbf4 `sys_hcprogrammer_check`)

updater 启动后(任务 upg_rpc_backend)**第一道门槛**:读半字 `0xB8818A00`,必须 == **0x1995**(HCProgrammer 会话标记):
- != 0x1995 → **直接 return,不进入升级会话,不服务任何协议** —— EXEC 后设备重枚举成功(usb_exchange_backend 的 BUSB_Init 独立运行)但协议层永远不上线 → host 所有读挂起 → v0.2.32 的静默卡死
- == 0x1995 → 继续调 `usb_upgrade_process`(0x8000db20):轮询字节 `0xB8818A02 == 0xA5`(锁存,我们的已满足且跨 EXEC 持久),看到则 return 0 → 会话继续(alive/信箱);超时则写 0xE66A + GPIO 复位脉冲
- GPIO 组**字节通道独立**:+0 半字(0x1995)与 +2 字节(0xA5)不冲突
- 0x1995 由**ROM 监视器**在建立烧录会话时写入(原版 ×3 锁存重枚举循环建立的会话);**BOOT+RESET 强制进入的 USB 模式 ROM 不写它** —— 原版靠设备状态,我们必须 host 补写
- 次要门槛:芯片 ID 寄存器(0xB8844002/4、0xB8850002/4)为 0 时跳过锁存等待直接继续(不阻塞)
- boot 参数 opts(0x800001f8)== 0xAAAA5555 才创建 usb_exchange_backend 任务(我们正确);0xA5A55A5A=串口、其它值=无后端

### v0.2.33 修复内容(工作区未提交)

1. `protocol.rs`:新增 `REG_SESSION_MAGIC = 0xB881_8A00`、`SESSION_MAGIC_PROGRAMMER = 0x1995`(含机制文档)。
2. `fota.rs`:锁存之后、EXEC 之前,**先读 0xB8818A00 半字,≠0x1995 则补写**(ROM 已写则不动);新事件 `SessionMagic { previous, written }`。
3. `commands.rs`:SessionMagic 事件日志(补写时 Warn 级,已存在时 Info)。
4. `win_driver.rs`:恢复循环内单次操作超时 30s→2s(设备在位但不应答时不再分钟级静默);成功后恢复 30s。
5. 版本 0.2.33;37+1 单测 + clippy + core/app 双 windows-gnu check 全绿。

### v0.2.33 真机预期

日志顺序:锁存(回显 0xA5)→ **会话标记行(BOOT 模式应显示"原值 ≠ 0x1995 → host 补写")** → DDR init → … → Run Updater → ~1s 恢复(重枚举)→ **Run Updater success** → Upgrade on-going → FINISH → 设备重启进新固件。
若 Run Updater 仍失败:抓 USBPcap 看 EXEC 后重枚举是否发生、新设备是否应答读命令;并用 Dump 读 0xB8818A00 核实标记值。

---

---

## ★★★ 2026-12-01(第二会话·第三轮):EXEC 修复真机确认生效,v0.2.32 修复恢复链路 ★★★

### 真机裁决(v0.2.31,用户日志 10:05)

1. **EXEC 修复生效 ✓✓**:BOOT+RESET 强制烧录模式下点击烧写,`Run Updater(EXEC)` 后 **18ms 句柄失效(0x80070006)= 目标接受 EXEC 并复位 USB 重枚举** —— 与原版 dev8→dev12 行为完全一致。根因 1(exec 布局)正式闭环。
2. **失败在恢复链路**:重枚举 ~1s,但 (a) 传输层的单次 reopen 恰好在设备对象 dying 中重开旧句柄 → 重试立刻再失败 → 错误逸出;(b) commands.rs 重试轮在 0.5s 时打开设备(重枚举未完成)→ 打开失败直接放弃。**v0.2.32 修复**:传输层恢复改为 10s 预算循环(尝试→重扫重开→再尝试);flash 重试轮打开设备改为轮询等待回归(最多 10s)。
3. **★ 锁存回显的状态差异(新知识)**:reset-only 进入的 USB 模式,0xA5 写**不生效**(回显 0x00,目标 5.8s 后离开烧录模式);BOOT+RESET 强制模式回显 **0xA5**(寄存器真实存储)。**原版 pcap 帧 32 的回显也是 `a5`** —— 原版会话同样处于粘滞状态。reset-only 不保持的问题 = 目标 ROM 状态差异(用户已有 BOOT+RESET 硬件绕法),深挖需逆向目标 ROM。
4. **原版状态机确认无周期保活**(FUN_00420860 纯事件驱动:新记录写一次 0xA5,无周期 I/O)→ watcher 健康检查改为纯在线状态检查(不再对设备做任何读),句柄老化由传输层自愈兜底。
5. **进程间 VID/PID 确认一致**:原版 dev 8 = OURS dev 20 = VID_1CBE&PID_0005(枚举描述符证实)。
6. **流程纪律新增**:`cargo check -p hcflasher --target x86_64-pc-windows-gnu` 对 app crate **可用且必要**(tauri 支持 windows-gnu;本轮一跑就抓到 &str/String 类型错)—— 以后与 core 检查一起跑。

### v0.2.32 改动(工作区未提交)

1. `win_driver.rs`:`reopen_after_reenum` → `reopen_once`(单轮扫描+重开)+ `xfer` 10s 预算循环(跨过 dying 设备的假成功与 ~1s 重枚举窗口)。
2. `commands.rs`:watcher 健康检查 = 枚举在线状态(无设备 I/O);flash 重试轮打开设备轮询等待回归(10s)。
3. 版本 0.2.32;37+1 单测 + clippy + core/app 双 windows-gnu check 全绿。

### v0.2.32 真机预期

BOOT+RESET 模式 → 烧写 → EXEC 后 **~1s 恢复(日志:Run Updater 停顿后 success)** → Upgrade on-going → FINISH → 设备重启进新固件。若信箱阶段失败,抓 USBPcap 对比 dev 12 上的信箱命令序列(原版:PROGRESS 0x1001 轮询 + FINISH 0x1002,无 START/无 chunk)。

---

---

## ★★★ 2026-12-01(第二会话)重大更新:根因已找到并修复,v0.2.31 待真机验证 ★★★

**先读这一节 —— 上一会话的"头号嫌疑"(尾部写入)已被本会话证伪,勿再实现。**

### 被证伪的理论(全部有 pcap/文件字节级证据)

1. **"EXEC 前缺失尾部写入(FF+partinfo)"** — 证伪:USBPcap 帧 94547 与 HCFOTA.bin @0xECCC00 **逐字节相同**;帧 94553 的 476B partinfo == 文件尾部 476B(@0xECD000 起,含 `ddrinfo/updater/boot/eromfs/user_data/firmware/persistentmem/partinfo` 名字表)。**原版 Download FOTA = 100% 原样透传整个文件,零变换**。我们的 bulk 写(0x400 分片)同样覆盖文件尾部(v0.2.29 抓包同地址同长度)。handoff 早前"原版额外写入"结论源于只看了数据帧前 16 字节的 FF 预览。
2. **"写速 5 倍差异"** — 证伪:tshark 时间戳统计,双方 bulk 段 15.95s vs 16.16s,间隙分布(mean 0.18ms / med 0.05ms / p90 0.83ms)逐位相同。日志口径差异(原版把信箱等待算进 21s)。
3. **"DDR init 脚本不一致"** — 证伪:两条抓包的 DDR init 段(~75 笔寄存器写,含 0xB883E0xx/0xB88010xx/0xB88018xx PHY 序列)地址与顺序完全一致,e010 轮询收敛值相同。
4. **"EXEC 后 CPU 需要更多数据"** — boot 参数顺序/值、updater 大小(0x805A8)、FOTA 全部一致。

### 真正的根因(两层)

**根因 1(致命):win_driver.rs 的 `DriverTransport::exec()` 一直用错误布局** `{EXEC, 0, entry}`(entry 在 +8/len 槽),而 f8966e2"修复"只改了 transport.rs(libusb 路径,Linux 单测覆盖)。**Windows 真机走 DriverTransport → 每一轮 v0.2.16-v0.2.30 的 EXEC 字节都是错的 → 目标读到入口 0,直接忽略,不跳转、不重枚举**。与全部真机观察(无重枚举、读一直成功、代码区完好、BSS=d472、alive=0)吻合。cfg(windows) 盲区又一次咬人。

**根因 2(协议理解缺失):EXEC 成功后目标会复位自身 USB 并重新枚举**(原版抓包铁证:dev 8 覆盖帧 1..94560(EXEC@94557),**dev 12 从帧 94561 出现并承载之后全部流量** —— 94561-94568 是 ep0 枚举帧,94569 即在新设备上读到 alive=0xEEEEAAAA)。原版状态机 0x10(句柄失效)→0x20(等待)→0x40(重开)就是等这个。旧实现拿旧句柄轮询 alive,即使跳转成功也读不到。

### v0.2.31 修复内容(工作区未提交)

1. `transport.rs`:新增共享 `exec_frame(entry)`(入口在 +4,含与原版帧 94557 的逐字节单测),两条传输路径统一调用,杜绝再犯。
2. `win_driver.rs`:exec 改用 exec_frame;**新增 `reopen_after_reenum()`**(xfer 失败 → setupdi 重扫 → 10s 窗口/100ms 间隔 → 换新句柄 → 重试一次;优先原 symlink,兼容换 VID/PID 重枚举;不重写 0xA5,对齐原版状态机);struct 增加 symlink 字段;open_handle 抽出(带 Drop 的类型不能部分移动字段)。
3. `fota.rs`:full 模式不再发 MAILBOX_CMD_START(0x1000)—— 原版整包直写会话全程只发 PROGRESS(0x1001)/FINISH(0x1002),无 START;仅 header-only 模式保留。
4. `firmware.rs`:**修 `offset_in_payload` 换算 bug**(漏加 0x440 = 64B header+1024B 条目表)—— `embedded_updater`/`partinfo_names` 此前读到 ddrinfo 内容区(v0.2.28-29 "内嵌镜像头 80 03 02 92" 的真正来源)。新增 `PAYLOAD_BASE=0x440` 常量。文档依据 docs/HC_FOTA_FORMAT_HANDOFF.md(厂商 SDK 权威格式,本会话收到)。
5. 测试 37+1 全绿(新固件容器测试补了 partinfo 名字内容与 +0x440 断言);clippy、windows-gnu check 通过(xfer 的 `Option<&mut [u8]>` 非 Copy 需 as_deref_mut 重借,又一个只有 windows-gnu 能抓的问题)。

### 真机预期(v0.2.31)

EXEC 后日志应出现 **~1s 的读取暂停(重枚举窗口)** → Run Updater success → Upgrade on-going(信箱流式)→ FINISH → 重启进新固件。USBPcap 佐证:EXEC 帧后设备地址应变化(旧设备消失、新设备出现)。

### 若 v0.2.31 仍失败

1. 先抓 USBPcap:确认 EXEC 帧字节 = `c1c09319 001000a0 00000000 00000000`(排除 exe≠source 第四次复发);
2. 若字节对但仍无重枚举 → 逆向 dongle ROM 对 EXEC 的前置条件(0xB8818A02 回显值?会话状态机?);可逆向 HiChip16xxUSB.sys 与 updater ELF 的 USB 栈初始化;
3. 开发者工具路径:rea 容器(HCProgrammer.exe 检查点秒开),关键函数 FUN_004206f0(Run Updater)/FUN_00420860(状态机)。

---

---

## Goal

复刻 HiChip 官方烧录工具 HCProgrammer.exe 的完整 USB 烧录功能,做成 UI 更优雅的独立程序(HCFlasher)。**用户明确要求:只实现 USB 模式(VID_6871/PID_1700 或 VID_1CBE/PID_0005),不实现串口烧录**。MVP 范围 = 烧写主流程(选固件 → 捕获设备 → DDR init → updater → FOTA 下载 → 执行 → 校验)。

**最终目标(用户原话):** "我让你逆向他的目的是让你复刻一个一样功能,但UI更优雅的可执行程序"。后续可能与 port-pilot(/home/daylong/WorkSpace/port-pilot,同栈 Tauri2+React19)合并。

---

## Where We Are

### 项目结构(全部已验证可构建)

```
/home/daylong/WorkSpace/hcflasher/          ← 复刻品仓库(git main 分支)
├── crates/hcflasher-core/                  ← 协议核心 crate(无 UI 依赖)
│   ├── src/crc32.rs                        zlib 兼容 CRC-32(33 单测全绿)
│   ├── src/protocol.rs                     地址表/信箱结构/USB 命令魔数
│   ├── src/chip.rs                         芯片 ID 分类(0x1512→HC15xx 等)
│   ├── src/firmware.rs                     固件镜像:CRC 修复+ddrinfo 定位+分区表+HeaderInfo
│   ├── src/ddr.rs                          ddrinfo 寄存器脚本解释器(12 种操作码)
│   ├── src/transport.rs                    Transport trait + USB bulk + MockTransport
│   ├── src/win_driver.rs                   ★ Windows KMDF 驱动传输(SetupDi+CreateFile+Overlapped)
│   ├── src/updater.rs                      内置 updater(include_bytes! 两块镜像)
│   └── src/fota.rs                         单设备烧写状态机(核心流程)
├── app/                                    Tauri 2 + React 19(深色 UI,v0.2.x 重设计)
│   ├── src-tauri/src/commands.rs           IPC:list_devices/flash_device/snapshot_ddr/run_diag
│   └── src/App.tsx                         UI(版本徽章/固件卡/设备卡/日志面板)
├── docs/session-protocol.md                USB 协议完整文档(19 步时间线+寄存器手册)
├── docs/session-protocol-v2.md             子代理更新版
├── docs/parser-trace.md                    解析器 FUN_004016d0 追踪(子代理产出)
├── docs/usb-pcap2.rows, usb-pcap2-failed.rows   USBPcap 提取的命令流(95096/94866 行)
└── hcflasher-dist/hcflasher-v0.2.30.exe    最新构建(17:40,含全部修复)
```

```
/home/daylong/WorkSpace/HCProgrammer/      ← 用户提供的原版资料(真机素材)
├── for-debug/                             原版完整工作目录
│   ├── HCFOTA.bin                         测试固件 v2.0.2 treadmill-v2(15,520,220 B)
│   ├── HCFOTA.bin.7dc01                   副本(同大小)
│   ├── HCFOTA_treadmill-v2_v2.0.2.bin     同上(副本)
│   ├── hc16xx_jtag_updater.out            设备端 updater 未 strip MIPS ELF(全符号!)
│   ├── hcprogrammer.log                   原版成功日志(2026-11-30 13:17 全流程 ✓)
│   ├── HCProgrammer.exe                   原版程序
│   └── sfburn.ini                         厂商 JTAG 工具配置(AutoRun 含 0xB8818504 写入)
├── dumps/                                 ★ DDR 快照(原版成功烧录后的真实 DDR 内容)
│   ├── dump-boot.bin                      0xa0000000 起 1KB(boot 参数+信箱区)
│   ├── dump-updater.bin                   0xa0001000 起 512KB(updater 镜像)
│   └── dump-fota-part00..NN.bin           FOTA 0xa0400000 起 15,520,220 B(60×262144B)
├── usb-pcap2.pcapng                       ★ 原版成功烧录 USB 抓包(22MB,95096 帧)
├── usb-pcap2-failed.pcapng                ★ 我们失败烧录抓包(94866 帧)
└── HCProgram_PC_USB_Driver/HiChip16xxUSB.{sys,inf}  驱动本体
```

**工具链容器(全环境已烧入镜像):**
- `/home/daylong/docker/rea/` — REA+Ghidra 逆向容器(rea-mcp.sh 已注册 MCP,rea CLI 可用)
- `/home/daylong/docker/tauri-build/` — Rust 1.97 + Node 24 + webkit2gtk + mingw + clang/LLD + **cargo-xwin**(Windows 交叉编译)+ tshark;入口 `./tb`(-p 项目目录);Windows SDK 缓存持久化
- 构建命令:`cd ~/WorkSpace/hcflasher && ./build-win.sh` → `hcflasher-dist/hcflasher-v0.2.30.exe`(10MB,~40s 增量)

### 版本与提交状态

- 最新提交:`489b348 feat(fota): use the builtin updater, confirmed by DDR snapshot`
- **工作区有大量未提交改动**(v0.2.25-30 全部:0xA5/0x5A 握手、死后探针、看门狗开关、skip_fota 开关、updater_source 配置、DDR 快照、UI v0.2 重设计、版本徽章、FOTA 尾部写入未实现)
- 最新 exe:`hcflasher-dist/hcflasher-v0.2.30.exe`(含全部修复,**未提交,等用户验证**)
- tauri.conf.json / Cargo.toml 版本 = 0.2.30

---

## What We Tried(完整时间线 + 每轮结论)

### 阶段 1:静态逆向(全部门完成,证据充分)

| # | 发现 | 证据来源 | 状态 |
|---|---|---|---|
| 1 | HCProgrammer.exe = 204 函数启动器;真主程序 = .rsrc 资源 146(1.3MB MFC,1533 函数) | REA 资源分析 | ✓ |
| 2 | USB 命令集:读 `{0x1992B0B1,addr,len,0}`→IN len 字节;写 `{0x1991A0A1,addr,len,0}`+OUT 数据(≤0x400)→IN 4B 状态;执行 `{0x1993C0C1,0,entry,0}` | FUN_00420e00/00420f80/00421150 | ✓ |
| 3 | 读块 ≤0x200、写块 ≤0x400 | FUN_00420e00/FUN_00420f80 | ✓ |
| 4 | 0xA5→0xB8818A02 锁存(会话建立);0x00=释放;读回值仅诊断(非 0x5A 也继续) | FUN_00420860 L198-199 + FUN_0041fbf0 0x4204C1 else 分支 | ✓ |
| 5 | boot 参数:1ec=magic 0xABCD1234、1f0=固件大小、1f4=dst(整包 0xa0400000)、1f8=opts 0xAAAA5555、1fc=0 | FUN_0041b2a0 | ✓ |
| 6 | ddrinfo 脚本解释器:魔数 **0xCC10ADDE**(曾误读为 0xCC10B0DE)、终止 0xADDECC10、12 种操作码 | FUN_0041a200 | ✓ |
| 7 | hcfota_header(DWARF 权威,64B packed):+0 crc、+5 compress_type、+6 ignore_version_check、+7 ignore_version_update、+8 version、+12 uncompressed_length、+16 board[16]、+32 payload_size | hc16xx ELF DWARF | ✓ |
| 8 | version 显示口径:(v>>16&ff).(v>>8&ff).(v&ff) → v1.0.0(与原版日志一致) | 原版日志对照 | ✓ |
| 9 | **CRC 口径**:host 与设备都先清零 word0 再算(修正前我们的实现必挂设备校验) | hcfota_check 反编译 + 原版日志对照 | ✓ |
| 10 | **+12 uncompressed_length 原始文件里 = size-0x40,已正确**(v0.2.21 的"修正"是无操作,曾误读为整文件大小) | 真实文件数值验证 | ✓ |
| 11 | **原版下载的是内置 hc16xx updater**(DDR 快照:dump-updater 与 builtin blob 0 差异);固件内嵌分区(80 03 02 92 开头)不是裸镜像 | DDR 快照逐字节对比 | ✓ |
| 12 | **原版 FOTA 下载 = 原始文件原样透传**(快照前 10.8MB 逐字节一致;尾部 4.6MB 差异 = updater 运行时内存,非下载差异) | DDR 快照对比 | ✓ |
| 13 | 设备端 ELF(hc16xx_jtag_updater.out)全符号:main 第一句写 alive 0xEEEEAAAA→0x800001fc;hcfota_request_read 信箱结构 d2h_read_fota_arg_t 与 host 逐字节一致 | Ghidra headless 反编译(elf-main.c/elf-decomp.c) | ✓ |
| 14 | 0xB8818504=0(sfburn.ini AutoRun)疑似看门狗禁用 —— v0.2.26 已加实验开关(watchdog_disable),**未测** | sfburn.ini | ⏳ |

### 阶段 2:真机调试循环(v0.2.16 → v0.2.30,每轮一个修复)

| 轮 | 版本 | 修复内容 | 真机结果 |
|---|---|---|---|
| 1 | v0.2.16 | EXEC 布局"修复"(f8966e2)—— **提交静默失败,修复未真正进入构建!** | alive 超时 |
| 2 | v0.2.18 | watcher 互斥(active 集)+ 死句柄健康检查 + 流程重试 3 次 + share mode 3 + 100ms 轮询 | alive 超时(EXEC 仍是坏的) |
| 3 | v0.2.20-22 | 内嵌 updater 切换(错误方向)、uncompressed_length"修正"(无操作)、探针字段序修正 | alive 超时 |
| 4 | v0.2.23 | DDR 快照功能(子代理) | 快照成功产出 ✓ |
| 5 | v0.2.24 | 快照分析结论:内置 updater + 原样 FOTA | alive 超时(**EXEC 修复仍未进构建**) |
| 6 | v0.2.25-26 | skip_fota_download + watchdog_disable 实验开关(**未生效:sidecar JSON 解析当时未完成**) | alive 超时 |
| 7 | v0.2.27 | Run Updater 等日志行补齐(与原版日志逐行对应) | 日志确认 EXEC 已发出、10s 沉默、fail |
| 8 | v0.2.28 | 死后探针(代码区/BSS/alive) | 代码区=内嵌镜像头(80 03 02 92)、BSS=旧代码残留、alive=0 |
| 9 | v0.2.29 | 内置 updater(实际仍是内嵌——编辑丢失) | 同上 |
| 10 | v0.2.30 | **强制内置 updater**(当前代码已确认)+ 全部修复 | **待测试(最新 exe 17:40)** |

### 关键的真机观察(跨版本一致)

1. **0xA5 锁存生效后,设备不再消失** —— "仅复位保持待烧录"已复刻 ✓(v0.2.29 测试:捕获后设备持续在位)
2. EXEC 后 10 秒内 **读操作全部成功、无重枚举** —— ROM bootloader 仍在服务 USB,CPU 没有跳转
3. 死后探针(v0.2.28,内嵌镜像):代码区=内嵌头、BSS=旧代码残留;v0.2.30(内置):代码区=内置头 ✓、BSS=`d472`重复模式(DDR 未写入特征)、alive=0
4. 写速:我们 4.1MB/s vs 原版 780KB/s(5 倍)—— 未解释;若写入被 dongle 层吸收(未真正到达目标 DDR),EXEC 面对的就是空 DDR —— 采样校验无法排除此可能(读也走同一通道)
5. 原版 EXEC 后 2 秒即 alive(原版日志:Run Updater → 2s → success)

---

## Evidence & Data(关键数值与结构)

### USB 命令流实测(USBPcap,原版成功会话)

```
帧94551 OUT 16B: a1a09119 00d02ca1 dc010000 00000000   ← WRITE {0xA12CD000, 0x1DC}
帧94553 OUT 476B: 74 65 72 00 ... 62 6f 6f 74 00 ... 65 72 6f 6d 66 73 ...  ← partinfo 块
帧94556 IN  4B : 4c 79 09 7f                                          ← 写状态
帧94557 OUT 16B: c1c09319 001000a0 00000000 00000000   ← EXEC {magic, 0xa0001000, 0, 0}
```

**原版 EXEC 前的尾部写入序列(我们从未复刻 —— 当前头号嫌疑)**:
```
0xa12cc000..0xa12cd000  FF × 4KB(4 笔 1KB 写)       ← FOTA 相对 0xECC000-0xECD000
0xa12cd000..0xa12cd1dc  partinfo 块 476B              ← FOTA 相对 0xECD000-0xECD1DC
```
- partinfo 地址 = dst + fw_size - 0x1DC;FF 填充 = partinfo 前 4KB
- partinfo 内容 = 分区名列表(16B 步长):…ter(疑似 updater 尾)、boot、eromfs、user_data、firmware、persistentmem、partinfo…(已提取至 /tmp/partinfo-block.bin,476B)
- 推断:解析器重建缓冲区时在尾部放置分区元数据,updater 启动时读取 —— 缺失则 RTOS 初始化失败 → main(写 alive 处)永不执行

### DDR 快照结论表(原版成功烧录后 vs 原始文件)

| 区域 | 原版 DDR | 原始文件 | 结论 |
|---|---|---|---|
| boot 参数(1ec-1fc) | 0xabcd1234/0xa0400000/0xaaaa5555/0 | 与我们写入一致 | ✓ 无差异 |
| updater(0x805a8 @ 0xa0001000) | **builtin blob 逐字节 0 差异** | 内嵌分区[1]不同(80 03 02 92 开头) | 原版用内置 |
| FOTA 前 10.8MB | 与原始文件一致 | — | ✓ 无变换 |
| FOTA 尾 0xa68000-0xecd1dc | 大量差异(updater 运行时数据:日志格式串 "EXT PW: Initialize backend"、d472 模式) | — | updater 运行后改写,非下载差异 |
| 0xa12cc000-0xa12cd1dc | FF 4KB + partinfo 476B(抓包证实为 EXEC 前写入) | 原始文件此处为分区[6]尾+分区[7] | ★ 原版额外写入,我们缺失 |

### 原版成功日志(2026-11-30 13:17,for-debug/hcprogrammer.log)

```
[1130-13:17:15][ID=0] Create upgrade thread
HCFOTA CRC Updated: old(0x78386100)->new(0x2ce1939a)    ← ★ 证明原版缓冲区被变换(CRC 变了)
[1130-13:17:15][ID=0] DDR init / DDR init success
[1130-13:17:15][ID=0] Download Updater / success
[1130-13:17:15][ID=0] Download FOTA / success(21 秒,780KB/s)
[1130-13:17:15][ID=0] Run Updater
[1130-13:17:16][ID=0] Run Updater success(2 秒内 alive)
[1130-13:17:16][ID=0] Upgrade on-going
[1130-13:17:16][ID=0] Upgrade success(信箱流式 8 秒)
```

**CRC 变化的含义**:原版缓冲区 ≠ 原始文件(变换后 CRC 重算)。注意:变换集中在尾部(快照对比前 10.8MB 一致),但 CRC 覆盖全缓冲 → 尾部 FF+partinfo 写入即足以改变 CRC ✓ 自洽。

### 我们的 USBPcap 对比结论(v0.2.29 会话)

```
我们 EXEC: c1c09319 00000000 001000a0 00000000   ← 入口在 +8(len 槽)!
原版 EXEC: c1c09319 001000a0 00000000 00000000   ← 入口在 +4(addr 槽)✓
```

**当时 f8966e2"修复"提交的编辑静默失败**(diff 无 exec 行改动),v0.2.16-29 所有 exe 带错误布局。当前工作区已真正修复(transport.rs L467 `header(CMD_EXEC_MAGIC, entry, 0)` 已确认落盘 + 单测 493 行断言)。**v0.2.30 是第一个带真正 EXEC 修复的 exe** —— 但 v0.2.30 测试(v0.2.30 版死后探针)显示:代码区=内置头 ✓、BSS=d472、alive=0 → **EXEC 布局修复后 CPU 仍不启动** → 还有缺失步骤(尾部写入序列,见下)。

### 死后探针(v0.2.30 内置镜像版)读数

```
代码区(0xa0001000+64B): 00000000 00000124 00002224 00004324  ← 内置 blob 头 ✓ 写入成功
BSS 区(0xa00815a8+64B): d472d472 d472d472 d472d472 d472d472  ← 重复模式 = DDR 未写入特征
alive(0xa00001fc): 0x00000000                                    ← CPU 未执行
```

注意:0x72d4/0xd472 模式 = DDR 未写入区域的内存控制器特征(原版 dump-boot 的 +0x40-0x5c 也有同样模式 —— 那里是 ddrinfo 脚本未覆盖的 DDR 区域)。

### 用户偏好(必须遵守)

1. **提交纪律**:只有用户真机验证通过并明确告知后才 `git commit`+push;未通过继续修改不提交;同类修补用 `git commit --amend`(仅未推送的)
2. **版本可见**:UI 顶栏徽章 + exe 文件名带版本号(每轮测试版本号递增以区分)
3. **构建环境容器化**:所有工具链走 docker(rea / tauri-build),宿主机不装;tshark 用户已升级到 4.6.9(宿主机可用)
4. **中文交流**;日志/UI 深色主题;错误信息要能定位(用户多次要求"日志信息要能判断原因")
5. **python 批量替换后必须 grep 验证落盘**(多次静默失败教训);cfg(windows) 代码在 Linux 检查不到,必须 windows-gnu 交叉检查

---

## Key Decisions(已定,勿反复)

| 决策 | 理由 |
|---|---|
| 只做 USB 模式,不做串口 | 用户明确要求 |
| MVP = 烧写主流程,Dump/Erase/DDR Test 后续 | 用户选定 |
| Tauri 2 + React 19(与 port-pilot 同栈) | 便于后续合并 |
| updater 用内置镜像(builtin) | DDR 快照证实原版下载的就是它(0 差异) |
| FOTA 原样透传(不做变换) | 快照证实前 10.8MB 一致;尾部差异=updater 运行时 |
| Windows 传输走 KMDF 驱动路径(ReadFile/WriteFile) | libusb 无法 claim 厂商 KMDF 驱动绑定的设备(NOT_SUPPORTED);SetupDi 枚举 GUID_DEVINTERFACE_USB_DEVICE + CreateFile |
| FOTA 尾部 FF+partinfo 写入 | ★ 本轮新发现(见 Where We're Going) |

---

## What We Tried(失败/弯路,避免重蹈)

1. **libusb 直接访问** → NOT_SUPPORTED(设备绑定厂商 KMDF 驱动)→ 改 SetupDi+CreateFile ✓
2. **注册表 DeviceClasses 扫描** → 命中 0(厂商驱动不注册接口)→ 改 SetupDi ✓
3. **内嵌 updater 优先** → 快照证实原版用内置 → 已回退
4. **uncompressed_length "修正"** → 原始文件该字段已正确(size-0x40),无操作
5. **0x5A 读回门禁** → 原版 else 分支证明非门禁(仅 WinUSB 字段复制标记)→ 已降级为诊断日志
6. **EXEC 布局"修复"(f8966e2)** → 编辑静默失败,从未进入构建 → USBPcap 抓包后才抓到 → v0.2.30 真正修复
7. **串口烧录** → 用户明确不需要
8. **永久拉黑失败 symlink** → 0xA5 处理需 1 秒,拉黑导致错过重枚举 → 改为持续重试 ✓
9. **tshark 装在临时容器** → 不保留 → **宿主机已有 tshark 4.6.9,直接用**
10. **docker 内验证 tshark** → 无必要,宿主机即可

---

## Open Questions(未解之谜,按优先级)

1. **★ EXEC 后 CPU 不启动的最终根因** — 头号嫌疑 = 缺失尾部写入序列(FF+partinfo)。若实现后仍失败:
   - dongle 固件(KMDF 驱动 HiChip16xxUSB.sys 或芯片 ROM)对 EXEC 的内部处理 —— 需逆向驱动 .sys(在 HCProgram_PC_USB_Driver/)或 USBPcap 深挖
   - 目标 cache 一致性(dongle 物理直写 vs CPU kseg0 缓存 —— 但原版同样路径可用,应非根因)
   - 写速 5 倍差异是否意味着我们的写入未真正到达目标(采样校验与写入同通道,无法自证)
2. **写速 5 倍差异**(我们 4.1MB/s vs 原版 780KB/s)— 若原版每块有额外开销(信箱轮询?),则我们更快是正常的;USBPcap 可对比
3. **原版的 'Z' 检查**:读回 0x5A 时复制 WinUSB 字段 —— 我们恒为 0xA5(驱动模式),与原版一致 ✓(已排除)
4. **原版会话建立的完整细节**:FUN_00420860 还有 0x10→0x20 转换、FUN_0041ce60 连接线程未完整逆向(当前已能工作,非阻塞)

---

## Where We're Going(下一步行动,按序)

### 立即(当前工作区未提交的改动,验证后提交)

工作区包含(v0.2.25-30 累计):0xA5/0x5A 握手、死后探针、看门狗/skip_fota 开关、updater_source 配置、DDR 快照、UI v0.2 重设计、版本徽章、FOTA 尾部写入(**未实现,见下**)。**先实现尾部写入再一起测**。

### ★ 下一个具体修复(头号任务):复刻 EXEC 前的尾部写入序列

在 `fota.rs` 的 EXEC 之前(boot 参数探针之后)加入:

```rust
// 原版 EXEC 前的尾部写入(USBPcap 帧 94527-94553):
// FF 填充 4KB @ dst+fw_size-0x11DC .. dst+fw_size-0x1DC
// partinfo 476B @ dst+fw_size-0x1DC .. dst+fw_size-0x1DC+0x1DC
let tail_ff_start = fw_size - 0x11DC;
let tail_partinfo = fw_size - 0x1DC;
for i in 0..4 {
    transport.write_mem(DDR_FOTA_FULL + tail_ff_start + i*0x400, &[0xFF; 0x400])?;
}
// partinfo 476B:从 /tmp/partinfo-block.bin 提取的捕获块(内容为分区名表:
// "…ter\0 boot\0 eromfs\0 user_data\0 firmware\0 persistentmem\0 partinfo\0…")
// 注意:首 12B = "…ter\0"("updater"名尾)——完整块结构需从解析器 FUN_00402560 逆向确认
transport.write_mem(DDR_FOTA_FULL + tail_partinfo, &PARTINFO_BLOCK)?;
```

- partinfo 块字节已提取:`/tmp/partinfo-block.bin`(476B,容器外路径 `/tmp/` 重启丢失 —— **需从 USBPcap 重新提取**:`grep '00d02ca1' docs/usb-pcap2.rows` 定位写命令,数据帧 94553)
- FF 起点 = dst + fw_size - 0x11DC;partinfo = dst + fw_size - 0x1DC(均随 fw_size 浮动)
- 这段在原版属于 Download FOTA 的收尾(FUN_0041b560 或升级线程),USBPcap 时序:FF 块 → partinfo → EXEC
- 若担心硬编码:partinfo 名单(boot/eromfs/user_data/firmware/persistentmem)来自原版 GUI 的 Select 项,可从解析器分区名表构建 —— 先硬编码验证,通过后再泛化

### 然后

1. 重测:boot+reset → 捕获 → 烧写 → 预期 EXEC 后 2s alive → 信箱流式 → FINISH → 设备重启进新固件
2. 若通过:按纪律提交(用户确认),进入功能对齐阶段(Part List UI、Dump/Erase/DDR Test)
3. 若 EXEC 仍无效(尾部写入后):逆向 dongle 固件对 EXEC 的处理 —— USBPcap 抓包已有,可对比 EXEC 传输细节(分包、时序);或逆向 HiChip16xxUSB.sys(driver 本体在 for-debug 上级目录 HCProgram_PC_USB_Driver/)
4. 写速 5 倍差异:USBPcap 对比可解释

### 后续功能对齐(原版清单)

Part List UI(boot/individual/eromfs/user_data/firmware/persistentmem 选择)、Dump(NOR/NAND/SDMMC/eFuse/OTP)、Erase entire、DDR Test 1-4、寄存器读写、Part Edit、SHA256 在线认证、Auto Start/Reset、内嵌 updater 分区格式解包(80 03 02 92 开头的包装格式)

---

## Open Questions

1. partinfo 块首 12B "…ter\0" 的完整结构(需 FUN_00402560 注册逻辑逆向 —— 或直接重放捕获块)
2. FF 填充的起点/终点是否随固件变化(当前推导:fw_size-0x11DC 起 4KB + partinfo 至 fw_size)
3. 原版 'Z'(0x5A)读回:何种条件下读回 0x5A(原版可能从未在驱动模式读到过 —— 两套 VID 分支各有一份握手代码)
4. EXEC 后目标是否重枚举 USB(原版状态机 0x20→0x40 暗示会;我们 EXEC 后 10s 无重枚举迹象)

---

## 代码标识符速查(新会话直接 grep)

```
fota.rs: flash_fota / FlashOptions{boot_opts,external_ddr_script,skip_reset_gpio,alive_timeout,
         latch_timeout,session_already_latched,skip_fota_download,watchdog_disable,
         updater_source,reply_timeout} / FlashEvent{...SessionLatchEcho,WatchdogDisabled,
         BootParamsProbe,PostMortem,DownloadFotaDone,RunUpdater,RunUpdaterOk,RunUpdaterFail,
         UpgradeOngoing,FotaWriteProgress,CrcFixed,SessionLatched...}
transport.rs: Transport trait(: Send) / UsbTransport / MockTransport / header() /
         exec()=header(CMD_EXEC_MAGIC, entry, 0)★已修正 / DriverTransport(win_driver.rs)
win_driver.rs: setupdi_scan() / scan_registry() / DriverTransport::open(symlink) /
         xfer(write,read,kind) OVERLAPPED 30s / diag_lines() / GUID_DEVINTERFACE_USB_DEVICE
commands.rs: spawn_watcher(100ms,两段式捕获+warned 去重) / flash_device / snapshot_ddr /
         run_diag / JobRegistry{handles,held,active} / sidecar JSON 解析(<fw>.hcflasher.json)
protocol.rs: REG_CHIP_ID=0xB8800000 / REG_GPIO_RESET=0xB8818A02 / DDR_UPDATER_ADDR=0xA0001000 /
         DDR_FOTA_FULL=0xA0400000 / DDR_BOOT_MAGIC=0xA00001EC / MAILBOX_ALIVE_ADDR=0x800001FC /
         MAILBOX_ALIVE_MAGIC=0xEEEEAAAA / DDRINFO_MAGIC=0xCC10ADDE / USB_IDS=[(0x6871,0x1700),(0x1CBE,0x0005)]
```

## 环境与命令速查

```bash
cd ~/WorkSpace/hcflasher && ./build-win.sh        # 出 Windows exe → hcflasher-dist/
~/docker/tauri-build/tb -p ~/WorkSpace/hcflasher cargo test --workspace    # 36+1 单测
~/docker/tauri-build/tb -p ~/WorkSpace/hcflasher cargo clippy --workspace --all-targets -- -D warnings
~/docker/tauri-build/tb -p ~/WorkSpace/hcflasher cargo check -p hcflasher-core --target x86_64-pc-windows-gnu  # Windows 目标检查
tshark -r ~/WorkSpace/HCProgrammer/usb-pcap2.pcapng -T fields -e frame.number -e usb.device_address -e usb.endpoint_address -e usb.capdata   # 宿主机 tshark 4.6.9
git -C ~/WorkSpace/hcflasher ...                   # git 仓库(main,origin=github daylong-com/hcflasher)
```

**cfg(windows) 盲区警告**:spawn_watcher/latch 代码在 Linux 构建不编译,Linux 全绿≠Windows 能编译 —— 每次改动必须跑 windows-gnu 交叉 check + 提交前人工复查 cfg 块(教训:tauri::Manager 导入、HashSet contains(&&)、map_err 三次漏网)。

---

## Session History(关键转折)

1. 用户目标:复刻 HCProgrammer,只要 USB,不做串口 → 选 MVP 范围
2. REA 容器搭建 → 静态逆向(启动器→资源 146→USB 协议)
3. Tauri 项目 + Rust 移植 → 33 单测 → v0.2.x 真机循环
4. v0.2.16-29:六轮真机修复(EXEC 布局[静默失败]、锁存、互斥、死后探针、快照、USBPcap)
5. 用户提供 for-debug 文件夹 → DDR 快照 + USBPcap 双抓包 → 尾部写入序列发现
6. **当前断点:EXEC 前尾部写入(FF+partinfo)未实现,疑似 updater 不启动的根因**

---

*Handoff end. 下一步 = 实现 fota.rs 尾部写入(FF 4KB + partinfo 476B)→ build-win.sh → 用户真机验证 → 通过后提交 v0.2.31。*

---

## Since Last Handoff(链首,无前序 — 本节记录本会话完整历程)

### 会话分段时间线

**Chunk 1(early):环境搭建 + 静态逆向**

- REA 容器:`/home/daylong/docker/rea/`(Dockerfile:Ghidra 12.2 + JDK25 + node;rea-mcp.sh 注册 MCP)。rea CLI:`/home/daylong/docker/rea/rea`
- 用户补充关键资料:`HCProgrammer/for-debug/`(原版工作目录:hcprogrammer.log、hc16xx_jtag_updater.out 全符号 MIPS ELF、HCFOTA.bin×3、HiChip16xxUSB.sys 驱动本体、sfburn.ini)
- 静态逆向路径:HCProgrammer.exe(启动器)→ .rsrc 资源 146 = rc146.exe(真主程序)→ 资源 137=驱动 .cat、138=HiChip16xxUSB.inf、139=x64 原生 PE(驱动 .sys?)、143/144=x64/x86 CoInstaller DLL
- INF 关键:VID_1CBE&PID_0005、KMDF 内核驱动 HiChip16xxUSB.sys(非 WinUSB!)、无自定义设备接口注册(DeviceClasses 命中 0 的原因)
- Tauri 项目创建:workspace = hcflasher-core + app/src-tauri;36 单测起步

**Chunk 2(mid):真机循环 + 架构修正**

- v0.2.13:0xA5 锁存实现(子代理发现 FUN_00420860 L198-199)
- v0.2.16:EXEC 布局"修复"(f8966e2)— **编辑静默失败,从未进入构建**(USBPcap 对比才暴露)
- v0.2.18:watcher 互斥(active 集)、死句柄逐出、流程重试 3 次、share mode 3、100ms 轮询
- v0.2.20:错误切换内嵌 updater
- v0.2.22:探针字段序修正(dst/size 曾互换标错)
- v0.2.24:DDR 快照功能(子代理)+ builtin 回退
- v0.2.25-26:skip_fota_download/watchdog_disable 开关(sidecar JSON)
- v0.2.27:Run Updater 等日志行补齐
- v0.2.28:死后探针(代码区/BSS/alive)
- v0.2.29:单次锁存修正(双重锁存是未测偏离)
- v0.2.30:builtin 强制(死后探针证实 v0.2.28-29 仍下载内嵌镜像)

**Chunk 3(late):快照分析 + USBPcap 裁决**

- dump-boot.bin 解析:boot 参数与我们的写入一致 ✓;0x00-0x64 有 0x5555/0xaaaa 模式;0x40-0x5c 有 0x72d4 模式(DDR 未写入特征)
- dump-updater 与 builtin blob **0 差异**(原版下载的就是内置)
- dump-FOTA 前 10.8MB 与原始文件一致;尾部 4.6MB 差异 = updater 运行时内存(格式串 "EXT PW: Initialize backend '%s'" 等)
- USBPcap 逐命令对比(见 Evidence 表):**EXEC 入口字段错位是根因**(我们 +8,原版 +4)
- f8966e2"修复"提交静默失败 —— git show 确认 diff 无 exec 行改动
- 尾部写入序列发现:FF 4KB @ 0xa12cc000 + partinfo 476B @ 0xa12cd000(分区名列表)

### 用户反馈全记录(时间序)

1. "rea 还没有完成,目的是逆向 HCProgrammer.exe,接着做" — 会话起点
2. "我给你一个提交时的建议…git commit --amend" — 同类修补合并
3. "在你刚才执行的时候我将 tshark 更新到了最新版本" — 宿主机有 tshark 4.6.9
4. "tshark 在宿主机上也存在,没有必要一直在容器中验证" — 直接用宿主机工具
5. "我给你一个提交时的建议,若你本次提交的内容的功能或目的和上次提交差不多你应该使用 git commit --amend" — 重申
6. "HCProgrammer/for-debug 是原版的完整文件夹,HCProgrammer/dumps 分片内容" — 快照已产出
7. "我查看了原版的日志,他会出现 Run Updater / Run Updater success 这种日志,现在我们的日志中无法体现 Updater 是否已经执行" — 补日志行
8. "还是不正常,请你重新从头逆向查看丢失了哪些细节,或者你存在什么疑问均需要你提出来" — 穷举要求
9. "打断你一下,读取的是通过 HCProgrammer/for-debug 下载的程序,程序文件是 HCProgrammer/for-debug/HCFOTA.bin" — 快照对应文件澄清
10. "在你刚才执行的时候我将 tshark 更新到了最新版本"(第二次)
11. "为什么你提交了" — 违反提交纪律的质问(EXEC 布局修复在 v0.2.29 构建中仍缺失)
12. "现在 exe 文件完全不能看出版本,你应该在 UI 和文件名称上提示其版本" + "你应该在下次验证通过(由我告诉你)时进行提交,若没有通过应该继续修改而不提交" — 版本显示 + 提交纪律明确化
13. "HCProgrammer/usb-pcap2.pcapng 原版,usb-pcap2-failed.pcapng 这是我们实现的版本" — 双抓包提供
14. "现在手动复位后没有显示[watcher 捕获]这段日志了" — 永久拉黑 bug
15. "现在点击复位后,日志是这样的…发现厂商驱动设备,0xA5 锁存 ✓(回显 0x00),句柄已持有…[1.5s 后]持有句柄已失效: 设备没有连接" — 锁存生效但窗口过期(当时无轮询)
16. "现在还是不能正常烧录…请你使用子 agent 检查是否存在遗漏的步骤,可以完整检查每一个寄存器和每一个命令的作用,输出一个文档" — 穷举文档需求
17. "我给你补充了一些文件 HCProgrammer 包含他的驱动和附属配置文件和烧录文件" — for-debug 素材
18. "实际的烧录文件一般是这个 HCFOTA.bin" — 测试文件澄清
19. "updater 是什么 他在下载流程中起到了什么作用?" — 架构问题(已答:两级引导)
20. "拍子代理做变换规则的完整逆向" — 变换分析委托(结论:host 操作已穷尽)
21. "我看见原版的 HCProgrammer.exe 还会读取 sfburn.ini 配置,我们是否也应该读取烧录文件旁的配置" — 已验证:原版不读 sfburn.ini(无 GetPrivateProfile 导入);已实现我们自己的 sidecar JSON
22. "你没有 Run Updater 的步骤" — 日志可见性(本轮修复)
23. "现在 exe 文件完全不能看出版本…UI 较为丑陋,窗口大小也不合理…先通过 html 出一个效果图" — UI 重设计(已实施)
24. "是否将这个编译环境通过 docker 容器实现" + "这个 docker 名称是否合适" — 容器化 + 命名(已实施 tauri-build)
25. "HCProgrammer/for-debug/hcprogrammer.log"(原版成功日志,含 Run Updater success)— 对照基准

### 原版 hcprogrammer.log 三次运行对照

**运行 1(2026-11-27 11:19, treadmill-v3 v1.0.0):**
```
11:19:52 Change connection mode to USB
11:19:52 [ID=0] HiChip16xxUSB Connected, assign new ID=0
11:19:52 Firmware Info: Version v1.0.0 / Product treadmill-v3 / Version Check Disabled / Sysdata Update Disabled
11:19:52 Select boot/individual/eromfs/user_data/firmware/persistentmem(分区选择)
11:19:52 Auto open firmware from E:\hichip\image-group\for-debug\HCFOTA.bin success
11:19:52 AutoStartDelay 1 seconds
11:19:54-56 [ID=0] Disconnected/Connected ×3(重枚举循环!)
11:19:56 Trigger start → No more device for upgrade!(时序未赶上)
11:19:56 [ID=0] Connected
11:20:22 Trigger start → Create upgrade thread → DDR init success → Download Updater success
       → Download FOTA(21 秒)success → Run Updater success(2 秒)→ Upgrade on-going(8 秒)
       → Upgrade success · stats: fail 0, success 1, total 1
```

**运行 2(2026-11-30 13:17, 同固件):** 全流程成功(同上结构,Run Updater 1 秒,Upgrade on-going 8 秒)

**运行 3(2026-11-30 17:30, 用户最新):**
```
17:30:49 Auto open firmware …HCFOTA.bin success + Firmware Info(v1.0.0 treadmill-v3)
17:31:02 [ID=0] Connected, assign new ID=0
17:31:04-05 Disconnected/Connected ×2(重枚举循环,同运行 1)
17:31:05 Trigger start → upgrade thread → DDR init → Download Updater success
       → Download FOTA(21 秒)→ Run Updater success(2 秒)→ Upgrade on-going(8 秒)→ Upgrade success
```

**对照要点**:原版每次 Trigger start 前都有 Connected/Disconnected 循环(锁存生效的重枚举);我们 v0.2.30 的行为(捕获后设备持续在位)已与原版一致;Download FOTA 21 秒(原版)vs 3.5 秒(我们)—— 写速差异未解但非阻塞。

### 关键函数地址速查(rc146.exe,Ghidra 检查点可秒开)

```
FUN_00417600  升级线程编排(DDR init→updater→FOTA→EXEC→alive→信箱)
FUN_0041a200  DDR init 脚本解释器(vtable+0x08)
FUN_0041b2a0  Download Updater(vtable+0x1c):芯片 ID+boot 参数+updater 写入
FUN_0041b560  Download FOTA 整包直写(vtable+0x20)
FUN_004206f0  Run Updater 类 C(vtable+0x24):0x10→EXEC→等 0x40→读 alive
FUN_0041b5b0  信箱流式等待(vtable+0x28):0x1000/0x1001/0x1002 + 0x80000100 块服务
FUN_00420860  周期状态机(0xA5 锁存 L198-199;0x10→0x20→0x40 链;Connected/Disconnected)
FUN_0041fbf0  类 C 构造(SetupDi 枚举+CreateFile+0xA5/0x5A 握手 0x4204C1/0x4204F6)
FUN_00421150  EXEC 命令发送(vtable+0x64):{0x1993C0C1, entry, ?, ?}
FUN_004016d0  固件文件解析器(30KB 反编译,非容器路径未完全读懂)
FUN_00402560  分区注册(name+buffer)
FUN_00418970  Trigger start 按钮处理(固件 CRC 校验+重载提示)
0x4038b0      类 C +0x58/+0x5c(空函数,已排除)
```

### ddrinfo 脚本操作码全表(FUN_0041a200)

```
0xCC10ADDE   头(4 word:魔数+3×0)
0x00000001   Nop
0x00000008   Write8(addr, val)
0x00000016   Write16(addr, val16)
0x00000032   Write32(addr, val) — addr==0xB8801000 时得 DDR 容量 (0x10<<(val&7))<<0x14
0x00000132   WriteMasked(addr, val, mask): (read & ~mask)|(val & mask)
0x00000232   WritePoll(addr, val): 写后轮询至读回相等
0x00320000   ReadDiscard(addr)
0x01320000   PollBitsSet(addr, want, mask): 轮询至 (read & mask)==want
0x02320000   PollBitsClear(addr, want, mask)
0x00000432   AddShifted(addr, val, shift): read += val<<shift
0x00000332   SubShifted(addr, val, shift)
0xAABBCCDD   Skip
0xADDECC10   End(成功)
地址映射:addr 高 16 位 <4 → bank[addr>>16] | (addr&0xFFFF),bank=[0xB8800000,0xB8801000,0xB883E000,0xB8801800]
```

真实固件 ddrinfo @ 0xd04(文件偏移),约 30 条,首条 cmd=0xDF0ADBA(落入 default=Skip)。

### 原版 boot 参数区完整 dump 值(dump-boot.bin,成功烧录后)

```
+0x0000: 0x55550000  +0x0008: 0x00005555  +0x000c: 0x55555555  +0x0010: 0x55550000
+0x0018: 0x00005555  +0x001c: 0x55555555  +0x0020: 0xaaaa0000  +0x0028: 0x0000aaaa
+0x002c: 0xaaaaaaaa  +0x0030: 0xaaaa0000  +0x0038: 0x0000aaaa  +0x003c: 0xaaaaaaaa
+0x0040-0x005c: 0x72d472d4 / 0x72d462dc / 0x72d47ad4 / 0x72f472d4 / 0x72d572d4 / 0x72d472c4 / 0x76d57254(DDR 特征模式)
+0x01ec: 0xabcd1234  +0x01f0: 0x00ecd1dc  +0x01f4: 0xa0400000  +0x01f8: 0xaaaa5555  +0x01fc: 0x00000000
```
0x00-0x64 的 0x5555/0xaaaa 模式与 0x72d4 模式:ROM/DDR 特征,非 host 写入(我们未写,原版 dump 有 —— 原版会话的产物)。我们探针只核对 1ec-1fc ✓ 已一致。

### USBPcap 提取数据格式

```
docs/usb-pcap2.rows, usb-pcap2-failed.rows
每行: frame.number \t usb.device_address \t usb.endpoint_address \t usb.capdata(hex)
过滤: device==8(原版)/device==20(我们);endpoint 0x02=OUT、0x81=IN
去重: OUT 数据帧后跟 0 长完成帧;IN 提交(0 长)后跟数据帧
原版 EXEC: 帧 94557,capdata=c1c09319001000a00000000000000000
我们 EXEC: 帧 94687,capdata=c1c0931900000000001000a000000000(入口在 +8,旧布局)
原版 partinfo 写: 帧 94551 WRITE {0xA12CD000, 0x1DC} + 帧 94553 476B 数据
原版 FF 填充: 帧 94527-94550,4×1KB FF @ 0xa12cc000/c400/c800/cc00
tshark 字段陷阱: usb.direction 在 3.6.2 不存在;usb.capdata 仅数据帧有值
```

### USBPcap 安装与使用(如需再抓)

1. Windows 装 [USBPcap](https://github.com/desowin/usbpcap/releases)(安装器枚举 USB 控制器)→ 重启
2. Wireshark 选 USBPcap 接口捕获 → 跑原版完整烧录 → 停止存 .pcapng
3. 宿主机 tshark 4.6.9 提取:`tshark -r f.pcapng -T fields -e frame.number -e usb.device_address -e usb.endpoint_address -e usb.capdata > f.rows`
4. 注意:`usb.direction` 字段在 3.6.2 不存在(会导致整表提取失败);过滤 device_address 后按 capdata 重建

### 测试固件文件清单(用户多次更换 — 每轮测试前必须确认用哪个)

| 文件 | 大小 | CRC(修复后) | 版本/产品 | 测试轮次 |
|---|---|---|---|---|
| HCFOTA.bin(for-debug) | 15,520,220 (0xECD1DC) | 0x78386100 | v1.0.0 treadmill-v3 | v0.2.24+ 最近几轮 |
| 未知文件 | 15,223,747 (0xE84BC3) | 0x1EC14595 | v1.0.0 treadmill-v3 | v0.2.20-22 轮 |
| 未知文件 | 14,374,434 (0xDB4522) | 0x722ACBE8 | — | v0.2.13 轮 |
| HCFOTA.bin(旧) | 15,222,647 (0xE84777) | 0x76A16001 | v1.0.0 | 未测 |
| HCFOTA_treadmill-v2_v2.0.2.bin | 15,520,220 | 0x78386100 | v2.0.2 treadmill-v2 | 同 for-debug/HCFOTA.bin |

**注意**:最近几轮测试(v0.2.24-30)用的都是 for-debug/HCFOTA.bin(15,520,220)—— 与原版成功日志的文件一致(Q1 已闭合)。原版成功日志的 CRC 行 "old(0x78386100)->new(0x2ce1939a)" 中的 old = 原始文件 CRC ✓ 一致。

### 工具链容器详情(tauri-build)

```
Dockerfile 亮点:
- ubuntu:24.04 + webkit2gtk-4.1 + mingw-w64 + clang/llvm/lld + nsis + tshark(3.6.2,可升级)
- Rust 1.97.0(USTC 镜像)+ targets: windows-gnu(交叉检查)、windows-msvc(cargo-xwin)
- cargo install cargo-xwin --locked
- Node 24.11.1(npmmirror)
- XWIN_CACHE_DIR=/usr/local/xwin-cache(Windows SDK 缓存持久化)
compose 卷:cargo-registry/cargo-git/xwin-cache/npm-cache 全持久化
入口 tb:-p 项目目录;宿主机 tshark 4.6.9 直接可用(不需容器)
```

### build-win.sh(当前内容)

```bash
TB=/home/daylong/docker/tauri-build/tb
$TB -p "$(pwd)/app" npm run build
$TB -p "$(pwd)" cargo xwin build --release --target x86_64-pc-windows-msvc -p hcflasher --features custom-protocol
VER=$(python3 -c "import json;print(json.load(open('app/src-tauri/tauri.conf.json'))['version'])")
cp target/x86_64-pc-windows-msvc/release/hcflasher.exe "hcflasher-dist/hcflasher-v${VER}.exe"
```

### 单测清单(36+1,全绿)

```
crc32: 3(标准校验值/链式/空输入)
chip: 3(已知家族/掩码不相交/未知)
protocol: 3(control/data 往返/短缓冲)
transport: 5(header 三魔数/mock 往返/mock 字节/mock 失败注入/dongle 身份匹配)
firmware: 5(CRC/container/ddrinfo/头过小/分区表+内嵌 updater/无 type3)
ddr: 8(全操作码解码/bank/写入+容量/掩码/写轮询/位轮询/缺终止/无头)
fota: 10(快乐路径/设备错误码/alive 超时/未知芯片/缺 ddrinfo/进度上限等)
+1 集成
```

### 尚未实现(原版功能对齐清单)

Part List UI(5 分区选择)、Dump(NOR/NAND/SDMMC/eFuse/OTP 全套)、Erase entire、DDR Test 1-4、寄存器读写窗口、Part Edit、SHA256 在线认证(hc_auth_online_config.hcac)、Auto Start/Reset、内嵌 updater 分区格式解包(80 03 02 92 开头)、USBPcap 自动对比工具

---

## Where We're Going(重复强调 — 唯一关键行动)

**v0.2.31 = 实现 EXEC 前的尾部写入序列**:

1. `fota.rs` EXEC 之前(boot 探针后):
   - FF 填充:`write_mem(dst + fw_size - 0x11DC, &[0xFF; 0x1000])`×4(即 0xa12cc000 等效位置)
   - partinfo:`write_mem(dst + fw_size - 0x1DC, PARTINFO_476B)`(块内容从 USBPcap 提取,见 /tmp/partinfo-block.bin 提取脚本;或按解析器分区名表构建)
2. `./build-win.sh` → `hcflasher-v0.2.31.exe` → 用户真机验证
3. 预期:EXEC 后 2 秒 alive(对齐原版)→ 信箱流式 → FINISH → 重启进新固件
4. 通过 → 提交(用户确认)+ 提取的 partinfo 结构逆向文档化
5. 不通 → USBPcap 对比 EXEC 传输细节(分包/时序/dongle 内部)


---

## Version History(完整版本与修复对照)

| 版本 | 修复/功能 | 结果 |
|---|---|---|
| v0.2.0 | UI v0.2 重设计(效果图→实施) | 真机:识别 ✓ EXEC 无效 |
| v0.2.1 | (跳过) | — |
| v0.2.2 | CRC 口径修正(清零 word0) | 设备校验通过 |
| v0.2.3 | 诊断按钮 + watcher 纯注册表扫描 | 诊断输出 |
| v0.2.4 | 双 VID + libusb vendored + 内嵌切换 | 仍失败(EXEC 旧布局) |
| v0.2.5 | watcher 互斥 + 健康检查 + 流程重试 + share3 + 100ms | 设备保持 ✓ |
| v0.2.6 | Windows-only 借用修复 | — |
| v0.2.7 | skip_fota/watchdog 开关(sidecar 未完成) | — |
| v0.2.8 | 死后探针 + SetupDi 重构 + Overlapped | 死后探针可用 |
| v0.2.9 | builtin 强制(编辑丢失未生效) | 仍内嵌 |
| v0.2.13 | 0xA5 锁存(flash + watcher) | 设备保持 ✓ |
| v0.2.14 | 单次锁存(修正双重写) | 仍 EXEC 无效 |
| v0.2.15 | 死后探针增强 | 定位用 |
| **v0.2.16** | **EXEC 布局修复(提交静默失败——未真正修)** | 仍失败 |
| v0.2.18 | watcher 两段式捕获 | 捕获 ✓ |
| v0.2.20 | 内嵌 updater 切换 | 仍失败 |
| v0.2.21 | uncompressed_length"修正"(无操作) | — |
| v0.2.22 | 探针字段序修正 | 探针 ✓ |
| v0.2.23 | DDR 快照功能(子代理) | 快照产出 ✓ |
| v0.2.24 | builtin 回退 + 快照入库 | 仍 EXEC 无效(旧布局仍在!) |
| v0.2.25 | skip_fota 开关(真正实现)+ sidecar JSON | — |
| v0.2.26 | watchdog_disable 开关 | — |
| v0.2.27 | Run Updater 日志行 | 可见性 ✓ |
| v0.2.28 | 死后探针增强(代码区/BSS/alive) | 定位关键 |
| v0.2.29 | 单次锁存强化 | 仍失败 |
| **v0.2.30** | **EXEC 布局真正修复(入口 +4)+ 版本徽章** | **待测试 ← 当前** |

**关键教训**:f8966e2 提交的 python 编辑静默失败(sed 匹配不上),commit 信息与 diff 不符 —— 之后 14 个版本都带错误 EXEC 布局。USBPcap 双抓包对比才暴露。

## 原版 vs 我们日志逐行对照(日志格式对齐表)

| 原版日志行 | 我们对应日志 | 状态 |
|---|---|---|
| Change connection mode to USB | (隐式,watcher 自动) | ✓ |
| [ID=0] HiChip16xxUSB Connected, assign new ID=0 | 发现厂商驱动设备,0xA5 锁存 ✓ | ✓ |
| Firmware Info: / Version / Product / Version Check / Sysdata Update | Firmware Info 块(载入时 5 行) | ✓ |
| [ID=0] Disconnected/Connected 循环 | 持有句柄已失效,逐出 + 重新捕获 | ✓ |
| Trigger start | 用户点击"开始烧写" | ✓ |
| [ID=0] Create upgrade thread | (隐式,可补) | — |
| [ID=0] DDR init / DDR init success | DDR init 完成 · 设备 DDR=… | ✓ |
| [ID=0] Download Updater / success | 写 updater(N 字节)→ 0xA0001000 | ✓ |
| [ID=0] Download FOTA / success | Download FOTA success + 整包直写进度 | ✓ |
| [ID=0] Run Updater / success | Run Updater(EXEC…)→ Run Updater success | ✓(本轮补) |
| [ID=0] Upgrade on-going | Upgrade on-going(信箱流式开始) | ✓(本轮补) |
| [ID=0] Upgrade success | FINISH=0 · 写复位 GPIO · 烧写成功 ✓ | ✓ |
| HCFOTA CRC Updated: old→new | 固件 CRC 修复: old→new | ✓ |
| Upgrade stats: fail 0, success 1, total 1 | (未实现,可补) | — |

## 原版会话建立的隐藏细节(FUN_00420860 完整解读)

原版周期状态机(定时器驱动)对每个 USB 设备的处理:

1. SetupDi 枚举 GUID_DEVINTERFACE_USB_DEVICE → 匹配 VID/PID(6871:1700 和 1CBE:0005)
2. CreateFile(0xC0000000, share3, 0x40000080)
3. 新记录 → 写 0xA5 → 0xB8818A02 → 记录 "Connected, assign new ID"
4. 已有记录(0x20 态)重现 → 重开句柄 → 状态 0x40(不重写 0xA5)
5. 句柄错误 → 状态 0x10 → 记录 "Disconnected" → 0x20(等待重开)
6. Run Updater 等 0x40 = 等"EXEC 后重枚举、重开句柄"完成
7. AfxBeginThread(FUN_0041ce60) — 连接线程(未完整逆向,非阻塞)

**原版日志的 Connected/Disconnected ×3 循环** = EXEC 前目标 USB 短暂掉线重连(bootloader 窗口行为),原版状态机自动跟上。我们 v0.2.29 的"捕获→逐出→重捕获"行为与此一致 ✓。

## partinfo 块结构分析(476B @ 0xa12cd000,USBPcap 帧 94553)

```
+0x00: "ter\0" + 9×0                    ← 疑似 "updater" 名的尾部(块起点可能落在名字中间)
+0x0c: "boot\0" + 11×0
+0x1c: "eromfs\0" + 10×0
+0x2c: "user_data\0" + 6×0
+0x3c: "firmware\0" + 7×0
+0x4c: "persistentmem\0" + 3×0
+0x5c: "partinfo\0" + …(到 0x1dc)
名字 12B/16B 步长(NUL 终止),与原版 GUI 分区名(boot/eromfs/user_data/firmware/persistentmem)对应
块首 "ter" = "updater" 名的尾部(写入起点落在名内)——即原版 partinfo 区域从更早处开始,
FF 填充只是清除,partinfo 写入起点 0xa12cd000 恰好落在第一个名字中间
```

**实现策略**:v0.2.31 直接重放捕获的 476B 块(treadmill-v3/v2 平台通用);泛化时从解析器分区名表构建。

## 完整的 EXEC 前尾部写入序列(USBPcap 原版,供实现对照)

```
WRITE {0xA12CAC00, 0x400} + 1KB 实数据(718f04fb f0c5e09c…)
WRITE {0xA12CB000, 0x400} + 1KB 实数据(6c2d7632 00000000 02000200 00000000 0b000000 80005000…)
WRITE {0xA12CB400, 0x400} + 1KB FF
WRITE {0xA12CB800, 0x400} + 1KB FF
WRITE {0xA12CBC00, 0x400} + 1KB FF
WRITE {0xA12CC000, 0x400} + 1KB FF
WRITE {0xA12CC400, 0x400} + 1KB FF
WRITE {0xA12CC800, 0x400} + 1KB FF
WRITE {0xA12CCC00, 0x400} + 1KB FF
WRITE {0xA12CD000, 0x1DC} + 476B partinfo
EXEC  {0x1993C0C1, 0, 0xA0001000, 0}
```

**注意**:这些尾部写入的地址(0xa12ca000-0xa12cd1dc)= FOTA 尾部 = 原始文件的分区[5]尾+分区[6]+分区[7]。原版在写入这些 FF/partinfo 时**覆盖了原始文件的尾部内容** —— 即原版重建的缓冲区尾部就是 FF+partinfo(替换原始文件的分区[6]尾+分区[7])。

**我们的实现**:目前 write_mem 只写到 fw_size(=文件大小)为止(含原始尾部)。需要**追加**:FF 填充 + partinfo 块。注意写入终点 = dst + fw_size(0xa12cd1dc),partinfo 块 476B 恰好落在最后。

## USBPcap 双会话统计

| 指标 | 原版(成功) | 我们(失败) |
|---|---|---|
| 总帧数 | 95,096 | 94,866 |
| 设备地址 | 8 | 20(重枚举后) |
| WRITE 操作 | 15,749 | 15,749 ✓ |
| READ 操作 | 10 | 73(含 alive 轮询 40 次) |
| EXEC | 1 ✓ | **0 ✗(写入被吸收/未上 USB?)** |
| 写速 | 780KB/s(21s/15MB) | 4.1MB/s(3.5s/14.4MB) |
| 尾部 FF+partinfo | ✓ 有 | ✗ 无 |

**EXEC 在我们抓包中存在**(grep c1c09319 命中 1)但字节为旧布局({magic, 0, 0xa0001000, 0})—— v0.2.29 exe 的 bug。v0.2.30 已修(源码确认 + 单测)。**注意**:v0.2.29 的抓包 EXEC 无效的原因 = 布局错;v0.2.30 的抓包 EXEC 布局已对但仍无效 = 后续待解(尾部写入)。

## 完整的 EXEC 前缺失操作清单(按 USBPcap 时序)

1. FF 填充:0xa12cc000-0xa12cd000(4KB,4 笔 1KB 写)— 我们未写
2. partinfo 块:0xa12cd000(476B,分区名表)— 我们未写
3. 之前的实数据写入(0xa12cac00/0xa12cb000 的 718f04fb…/6c2d7632…)= 原始文件尾部内容 ✓ 我们 write_mem 已覆盖(FOTA 直写包含文件尾)

**结论**:缺 1+2。实现后 EXEC 前的 DDR 状态与原版一致。

## 环境备注(补充)

- **tshark**:宿主机 /usr/bin/tshark 4.6.9(用户升级);容器内 3.6.2(apt)—— 用宿主机
- **Windows exe 测试流程**:hcflasher-dist/hcflasher-vN.exe → 拷到 Windows → 双击(WebView2 需 Win10/11)
- **USBPcap**:Windows 装 USBPcap → Wireshark 抓包 → .pcapng → 宿主机 tshark 解析
- **GitHub**:github.com/daylong-com/hcflasher(main + v0.2.x tags);Actions release workflow(.github/workflows/release.yml)可出 NSIS 安装器
- **Windows 交叉检查**:`tb -p … cargo check -p hcflasher-core --target x86_64-pc-windows-gnu`(app crate 的 cfg(windows) 代码 Linux 看不到,须人工复查——三次踩坑)
- **原有资料**:HCProgrammer/ 根目录还有 HCFOTA.bin(15,222,647)、HCFOTA.bin.f58cc、HCFOTA_treadmill-v2_v2.0.2.bin(15,520,220 = 当前测试文件)、HCProgram_PC_USB_Driver/(sys+inf+cat)
- **原版成功日志的固件**:treadmill-v3 v1.0.0(注意与 treadmill-v2 v2.0.2 不同 —— 但两者原版都能烧,updater 通用)

## 失败假设的完整清单(已排除,勿重查)

1. libusb 直接访问 KMDF 驱动设备 → NOT_SUPPORTED(已证)
2. 注册表扫描(厂商驱动无接口)→ 命中 0(已证,改 SetupDi)
3. 内嵌 updater = 裸镜像 → 死后探针证伪(头部 80 03 02 92 ≠ _start)
4. uncompressed_length 错误 → 原始文件已正确(size-0x40)
5. 'Z' 门禁 → 原版 else 分支证明非门禁
6. EXEC 布局(+4)→ 已修并经 USBPcap 验证字节正确……但 v0.2.29 抓包显示仍旧布局 = 修复未进构建(已解决,v0.2.30)
7. 双重 0xA5 锁存 → 已修(单次)
8. 看门狗 → 未测(watchdog_disable 开关已备)
9. 写速 5 倍 → 未解(可能正常)
10. FF 填充 + partinfo 尾部写入缺失 → **当前头号嫌疑,待实现**
