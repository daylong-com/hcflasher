# HC16xx USB 烧录协议完整文档

> 本文档描述 HiChip HC15xx/HC16xx/HC17xx 系列 SoC 通过 USB 进行 FOTA 烧录的完整协议,
> 依据:HCProgrammer.exe(官方工具)二进制逆向、原版成功会话 USBPcap 抓包、
> 设备端 updater(未 strip MIPS ELF,全符号)反编译、厂商 SDK 权威格式文档,
> 并经真机逐字节验证。所有偏移、魔数、时序均给出证据来源。

---

## 1. 总体架构

烧录采用**两级引导**:

```
PC(HCProgrammer / HCFlasher)
   │  USB(厂商 KMDF 驱动 HiChip16xxUSB.sys 绑定的设备接口)
   ▼
目标 SoC(USB 烧录模式)
   ├─ 阶段 1:ROM 内置 USB 监视器 —— 服务内存读/写/执行三种命令
   ├─ 阶段 2:JTAG updater(525,736 B,含完整 USB 协议栈 + hcfota 逻辑)
   │           由 host 下载到 DDR 并 EXEC,接管后续全部流程
   └─ 阶段 3:updater 自主把 FOTA 容器烧写进 SPI NOR(整包直写模式下无需 host 参与)
```

**关键事实:整包直写模式下(full-FOTA-in-DDR),updater 收到 EXEC 后完全自主工作,
host 的信箱轮询只是进度观察。**(v0.2.32 真机:EXEC 后 host 无任何动作,固件仍被成功更新。)

### USB 身份

| VID:PID | 阶段 | 驱动 |
|---|---|---|
| `VID_1CBE&PID_0005` | ROM 烧录模式 / updater 运行期(重枚举后同身份) | HiChip16xxUSB.sys(KMDF,INF 仅覆盖此 ID) |
| `VID_6871&PID_1700` | 部分批次 | 同上(INF 未覆盖此 ID 时走 WinUSB 分支) |

bulk 端点:`EP 0x02` OUT(命令+写数据)、`EP 0x81` IN(读数据+写状态)。

---

## 2. USB 命令协议(16 字节包头)

所有命令 = 16 字节小端包头 + 可选数据,全部经 bulk 端点:

```
偏移  长度  字段
0x00  4    magic(命令类型)
0x04  4    addr(目标地址;EXEC 时为入口地址!)
0x08  4    len(数据长度;EXEC 时为 0)
0x0C  4    0(恒零)
```

| 命令 | magic | 包头后 | 设备应答 |
|---|---|---|---|
| **READ** | `0x1992B0B1` | 无 | IN `len` 字节(≤ 0x200/次,超过分片) |
| **WRITE** | `0x1991A0A1` | OUT `len` 字节数据(≤ 0x400/次,超过分片) | IN 4 字节状态(不校验值) |
| **EXEC** | `0x1993C0C1` | 无,**入口地址在 +4(addr 槽),len 槽 = 0** | 无状态读(仅完成帧) |

**EXEC 的入口在 +4** —— 历史教训:入口放 +8(len 槽)时目标读到 0 直接忽略,
v0.2.16~v0.2.30 全部真机失败均由此而来。EXEC 发出后目标复位自身 USB 控制器并重新枚举。

**wire 逐字节示例**(EXEC,原版成功会话帧 94557):

```
c1c09319 001000a0 00000000 00000000   ← EXEC 入口 0xA0001000
```

**wire 逐字节示例**(锁存写,原版与 HCFlasher 抓包逐字节相同):

```
a1a09119 028a81b8 01000000 00000000   ← WRITE 头:addr=0xB8818A02,len=1
a5                                     ← 数据(独立一笔 OUT)
00000000                               ← 4B 状态应答(值不校验,丢弃)
```

**READ 命令没有 4B 状态应答**(只有 头OUT + 数据IN 两笔)。若读路径多发一次
4B 读,IN 端点会积压一条陈旧状态,后续所有 IN 全部错位。

---

## 3. 目标地址空间

| 区间 | 用途 |
|---|---|
| `0xB8800000` | 芯片 ID(读 4B,HC16xx = 0x1600AF01) |
| `0xB8801000` | DDR 控制器(脚本写值 → DDR 大小 = `(0x10 << (val & 7)) << 20`) |
| `0xB8801800` / `0xB883E000` | DDR PHY / PLL(初始化脚本区) |
| `0xB8800220` | DDR 测试使能(`|= 0x1000000`) |
| `0xB8818A00` | **会话标记寄存器(半字)**:ROM 就绪/会话建立后低半字 = `0x1995`;host 从不写 |
| `0xB8818A02` | **会话锁存寄存器(1 字节)**:host 写 `0xA5` = 锁存会话;写 `0x00` = 释放(烧录尾);读回观测值 `0x00`/`0x08`/`0xA5`(0x5A = 原版枚举器的"丢弃设备"判据)。**非 DDR,跨 ROM 重启持久** |
| `0xB8818500` | 看门狗装载寄存器(成功后按族码重配) |
| `0xB8818504` | 看门狗控制(成功路径:family==3 → 2,其余 → 0x26) |
| `0xB8818508` | 看门狗中断清除(family==3 → 0xC100) |
| `0xB881851C` | 看门狗接口解锁(0x1ACCE551)/重锁(0) |
| `0xA0000000..0xA0000FFF` | boot 参数区(见 §5) |
| `0xA0001000` | updater 加载/执行地址(0x805A8 字节) |
| `0xA0000F00` | header-only 模式的 64B FOTA 头存放处 |
| `0xA0400000` | FOTA 容器整包下载地址 |
| `0x80000000` | 控制信箱(16B 命令 / 256B 窗口) |
| `0x80000100` | 数据信箱(28B chunk 记录 / 256B 窗口) |
| `0x800001FC` | alive 标志(updater main 第一句写 `0xEEEEAAAA`) |

---

## 4. 会话建立与烧录梯子(纯 RESET 场景)

### 4.1 锁存寄存器

- host 写 1 字节 `0xA5` → `0xB8818A02`(wire 见 §2 示例;**写后不读回**,
  原版 FSM 路径无读回 —— 机制全解见 docs/latch-mechanism-original.md)。
- 读回语义(仅原版枚举器初扫会读):`==0x5A` → **原版静默丢弃该设备**
  (记录复位、句柄泄漏、零日志);非 0x5A(含 `0xA5`)→ 正常登记
  "Connected, assign new ID"。读回不是门禁。设备侧观测值:
  `0x00`(未锁存)/ `0x08`(中间态,未闭环)/ `0xA5`(粘滞)。
- 会话释放:烧录成功后写 `0x00`。

### 4.2 ROM 阶段过渡与梯子(2026-12-02 双抓包定案)

纯 RESET 后的完整时间线(orig-reset-start.pcapng,95140 帧逐帧核对):

| 阶段 | 行为 | 证据 |
|---|---|---|
| 迭代 1(枚举后 ~21ms)| host 锁存(写 0xA5,4B ack 正常) | 原版/HCFlasher 抓包一致 |
| **+1.03s ROM 阶段过渡** | **设备必然重启 —— 锁存拦不住**(ROM 正常流程) | 两份原版抓包均如此(锁存拦不拦都重启) |
| 迭代 2(重枚举后 ~17ms)| host 再次锁存 → **设备进入等待烧录态,永久自持**(22.4s 实证) | orig-reset-start dev 31 |
| 空闲期 | **零 USB 流量**(5.4s+ 实测;无保活) | 同上 |
| 长时间无锁存 | 引导应用固件(正常上电,烧录设备消失) | v0.2.36 真机 |
| BOOT+RESET 强制模式 | 锁存无条件粘滞,无窗口限制 | v0.2.31+ 真机 |

锁存字节**跨阶段过渡持久**(寄存器非 DDR):迭代 1 写入的 0xA5 迭代 2 仍然
有效;原版 FSM 对每次重枚举都重写一遍(见 4.3)。

**HCFlasher 实践策略(v0.2.46,真机 100% 锁存确认)**:每次枚举立即锁存
(无门控、无回显、写后静默);设备消失即逐出,重枚举即重锁(梯子跟随)。
**已证伪的方向(更新)**:改锁存字节/顺序、先写 0x1995(全镜像零引用)、
**锁存后过渡窗口内(~1.05s)的任何额外 I/O** —— v0.2.38 的 +300ms 回显读
楔死 ROM IN 通道导致迭代 2 半死,是 v0.2.35-0.2.45 锁存概率性的根因
(docs/latch-mechanism-original.md §9)。

### 4.3 原版的事件驱动结构(供对照)

- `RegisterDeviceNotificationW`(GUID_NULL 注册全部接口,FSM 内过滤 `0xA5DCBF10` + VID/PID)
- WM_DEVICECHANGE `0x8000`(到达)→ CreateFileW → 写 0xA5(**只写不读回**);`0x8004`(移除)→ 持互斥体 CloseHandle
- 升级窗口内移除:记录状态 `0x10` → **静默转 0x20**;重连时 0x20 → 0x40 重开句柄**不重复锁存**
- **空闲期重连(非升级窗口):每次到达都重开句柄 + 重写 0xA5**(原版日志
  "Disconnected/Connected ×3" 循环 = 设备自重启 + 原版每次自动补锁)
- 全局门 `state+0x3360`:FINISH 成功后本会话不再锁存任何设备(到达事件静默丢弃)
- 枚举器(仅启动初扫/模式切换):写 0xA5 → 读回 1B;`==0x5A` → 静默丢弃设备;非 0x5A → 登记

---

## 5. 烧录流程(整包直写模式,按原版顺序)

```
[会话锁存](§4)
  │
  ▼
① HCFOTA CRC 修复(host 内存操作)
     word0 ← 0;crc32(0, 整文件);写回 word0
     (设备端校验同口径;原文件已正确时日志 old==new)
  │
  ▼
② DDR init —— 固件内嵌 ddrinfo 脚本解释执行(~75 笔寄存器写,15ms)
     脚本定位:FOTA 容器 ddrinfo 条目(payload 起始,魔数 0xCC10ADDE)
     地址映射:addr 高 16 位 < 4 → base[高16位] | (addr&0xffff),
       base = {0xB8800000, 0xB8801000, 0xB883E000, 0xB8801800}
  │
  ▼
③ 读芯片 ID(0xB8800000,4B)→ 族码(1=HC15xx / 2=HC16xx / 3=HC17xx)
     ★ 原版在 DDR init 之后读(Download Updater 入口 0x41b2a0 第一条 I/O,全程唯一一次)
     ★ 传闻的"0xFFFFFFFF 探测读"不存在 —— 是末笔 DDR init 写
       (0xB88018A8 ← 0xFFFFFFFF)的 4B 状态应答被误读
     ★ 原版读失败静默回退族码 1(HC15xx)→ 选错内置 updater 的陷阱,勿学
  │
  ▼
④ boot 参数(5 笔写,顺序如下)
     0xA00001F0 ← fw_size          (0x00ECD1DC)
     0xA00001F4 ← dst              (0xA0400000;header-only 时 0xA0000F00)
     0xA00001F8 ← opts             (0xAAAA5555 = USB 模式;0xA5A55A5A = UART)
     0xA00001EC ← magic            (0xABCD1234)
     0xA00001FC ← 0                (alive 预清零!)
  │
  ▼
⑤ 写 updater(0xA0001000,525,736 B ≈ 0.56s)
     来源优先级:外部文件 > 内置 bin(按族码选 hc15xx/hc16xx)> FOTA 内嵌条目
  │
  ▼
⑥ 整包 FOTA 直写(0xA0400000,~15.5MB ≈ 16s,933KB/s = USB 带宽上限)
     ★ 原样透传零变换 —— 文件尾部(FF 填充 + 496B partinfo 名字表)就是文件自身内容
  │
  ▼
⑦ EXEC {0x1993C0C1, 0xA0001000, 0, 0}
     目标复位自身 USB → ~1.1s 后以新 USB 实例重枚举(dev8→dev12)
  │
  ▼
⑧ 等待重枚举 + alive
     原版:40 × Sleep(250ms) 等热插拔线程重开句柄(状态 0x40),然后**读一次** 0x800001FC
     == 0xEEEEAAAA → 成功("Run Updater success")
  │
  ▼
⑨ 信箱循环("Upgrade on-going",~7.6s)
     读 0x80000100(256B 窗口,Sleep(100) 节奏)→ 收到 {state=2, cmd=1, chunk=0x1000}
     才服务 chunk(整包直写模式不会发生);每 4 圈发进度查询(见 §6)
  │
  ▼
⑩ FINISH:写 0x80000000 {1, 0x1002, 1, 0} → Sleep(10) 轮询回读 state==2 → 结果码 = word3
     结果 0 = 成功 → 写 0x00 @0xB8818A02(释放)→ (可选)OTP 认证/看门狗重配 → 关句柄
```

---

## 6. 信箱协议(updater 运行期)

### 6.1 数据信箱 `0x80000100`(28 字节记录,host 读 256B 窗口)

```
偏移  字段
0x00  state(设备→host 请求时 = 2)
0x04  chunk_size(0x1000)
0x08  cmd(1 = 请求固件块)
0x0C  offset(固件内偏移)
0x10  dst(写入地址)
0x14  nbytes
0x18  crc32
```

host 应答:同记录写回,`state=2`、**cmd 1→2**、crc = `crc32(0, 28B记录)` 续 `crc32(数据)`。
(整包直写模式设备不会请求 chunk —— 数据已在 DDR。)

### 6.2 控制信箱 `0x80000000`(16 字节)

```
{kind=1, cmd, state=1, 0}
```

| cmd | 含义 | 回读(state==2 后) |
|---|---|---|
| `0x1001` | 进度查询(word3 = 0-100) | 每 4 个空闲循环发一次(实测 ~452ms) |
| `0x1002` | FINISH(烧写结束) | word3 = 结果码(0 = 成功) |
| `0x1000` | (设备→host 的 chunk 请求类型,**host 从不发送**) | — |
| `0x1003`–`0x1017` | Dump/Program/memtester 命令族 | — |
| `0x1018` / `0x1019` | Flash UID 读 / OTP 认证(数据先写 0xA0400000) | — |

---

## 7. FOTA 容器格式(权威定义见 docs/HC_FOTA_FORMAT_HANDOFF.md)

```
0x000000  hcfota_header(64B):+0 crc(算前清零)、+5 compress_type、+0x0C uncompressed_length、
          +0x10 board[16]、+0x24..0x37 SPI/NAND/eMMC 使能与 CS 配置
0x000040  hcfota_payload_header(1024B):+4 entry_number(≤31)、+0x20 起 31×32B 条目
0x000440  payload(条目内容顺序拼接)
```

条目类型:0=normal(烧写)、2=ddrinfo、3=updater、4=partinfo(496B 名字表,仅 UI 显示用)。
**`offset_in_payload` 相对 payload 区:文件偏移 = 0x440 + offset_in_payload**(漏加 0x440 曾导致
内嵌 updater 读到 ddrinfo 内容区)。

---

## 8. 时序参数汇总(实测/反编译)

| 参数 | 值 | 来源 |
|---|---|---|
| 枚举→锁存 | 17~45ms(含 WinUSB 初始化控制传输;open→写仅 ~2ms)| orig-reset-start f29→f37 |
| RESET 后首次枚举 → ROM 阶段过渡重启 | **~1.03s(锁存拦不住,正常流程)** | orig-reset-idle/start 双抓包 |
| 锁存→Start 点击 | 零流量(任意时长,设备自持)| orig-reset-start 空闲 5.4s |
| 锁存→DDR init | 手动点击 Start 后立即;AutoStartDelay(默认 1s,可配)**仅在 AutoStart 模式**(到达事件触发) | FUN_0041ce60 / orig-reset-start 17.07s |
| DDR init | ~75 笔写,15ms | 抓包 |
| updater 下载 | ~0.56s(923KB/s)| 抓包 |
| FOTA 下载 | ~16s(933KB/s = USB 带宽上限)| 抓包 |
| EXEC→重枚举完成 | ~1.1s | 抓包(dev31→dev33)|
| EXEC→alive 可读 | ~1.29s | 抓包 |
| 重枚举等待 | 40 × Sleep(250ms) | 0x4206f0 |
| 信箱循环节奏 | 读 Sleep(100),进度每 4 圈,FINISH 应答 Sleep(10) | 0x41b5b0 |
| 锁存→释放 | 37.34s(整会话)| 抓包 |

---

## 9. 已证伪理论清单(勿重查)

1. "EXEC 前缺失尾部写入" —— 原版 = 100% 原样透传,尾部 FF+partinfo 是文件自身内容
2. "写速 5 倍差异" —— 抓包时间戳逐位相同(933KB/s = 带宽上限)
3. "DDR init 脚本不一致" —— 两条抓包 ~75 笔逐笔一致
4. "uncompressed_length 需修正" —— 原始文件已正确(+0x0C = size−0x40)
5. "先写 0x1995 会话标记" —— 全镜像零引用,0x1995 由 ROM 自写
6. "EXEC 入口在 +8" —— 原版在 +4(v0.2.16-0.2.30 失败根因,已修)
7. ~~"极早期(78ms)锁存不被接受"~~ → **作废重判(2026-12-02)**:早期失败
   真因 = 锁存后过渡窗口内的 +300ms 回显读楔死 ROM IN 通道;立即锁存 =
   原版语义,v0.2.46 真机 100% 锁存
8. "缺失启动命令 0x1000" —— host 从不发送

## 10. 已知未决

- ~~纯 RESET 锁存粘滞的 ROM 内部条件~~ **已解决(2026-12-02)**:v0.2.46
  对齐原版 FSM 语义(每次枚举立即锁存 + 写后静默)后真机 100% 锁存;
  机制全解见 docs/latch-mechanism-original.md
- 原版 EXEC 后依赖 WM_DEVICECHANGE 事件重开句柄;HCFlasher 用传输层自愈 + 观察窗等价实现
- 0xB8818A02 的 `0x08`/`0x5A` 观测态、阶段过渡计时器锚点(枚举 or 锁存写)—— 设备侧未闭环(latch-mechanism-original.md §11)

## 11. HCFlasher 与原版的已知差异(2026-12-02)

| # | 原版 | HCFlasher | 影响 |
|---|---|---|---|
| 1 | 芯片 ID 读在 DDR init 之后(Download Updater 入口) | 在 DDR init 之前(fota.rs 步骤 1) | 时序对齐项 |
| 2 | ~~chunk 应答 cmd 1→2~~ | **已对齐(v0.3.1)**:应答 state=2、cmd=2,CRC 覆盖应答记录(crc 清零)‖ chunk | — |
| 3 | PROGRESS 每 4 圈(~452ms) | 每圈 | 仅 UI 频率 |
| 4 | 信箱结束写 0x00 @0xB8818A02 **成败都写**(句柄在就写) | 仅成功路径写 | 失败后设备残留锁存态(重上电自愈) |
| 5 | ~~成功后看门狗重配(vtable+0x54 族码分支)~~;OTP 认证(0x3368 门控) | **重配已实现(v0.3.0,HC15xx/16xx 两写、HC17xx-A 五写)**;OTP 未实现 | OTP 待功能对齐 |
| 6 | trigger 前磁盘固件 CRC 对账 + 重载弹窗 | 无 | UI 层 |
| 7 | 成功后捕获门 state+0x3360(后续到达全静默) | **已对齐(v0.3.0)**:会话捕获门 capture_gate | 仅应用重启解除 |
| 8 | boot 参数 EC(magic)两种模式都写 | **已对齐(v0.3.1)**:header-only 写 0 | 旧实现不写 → 探针必然失败 |
| 7 | 芯片 ID 读失败静默回退族码 1(陷阱) | 读失败显式报错 | 有意不学 |
