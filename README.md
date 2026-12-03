# HCFlasher

HiChip HC15xx/HC16xx FOTA 烧录工具 —— HCProgrammer.exe 的复刻(仅 USB 模式),
协议层与 UI 完全分离。v0.3.0 = 全流程真机验证(锁存 100% / 烧写成功 / 看门狗
复位重启)+ 双尺寸 UI(默认紧凑 / 最大化固件地图)。

## 功能(v0.3.0)

- **FOTA 烧写**:厂商驱动直连 → 0xA5 会话锁存 → 芯片识别 → DDR init →
  updater 下载/EXEC → 信箱流式烧写 → FINISH 校验,七阶段状态机全程可视
- **会话统计**:成功/失败/总数/成功率,数字可点击修正、可重置
- **自动开始烧录**:设备就绪后按延迟自动触发;烧写完成后 15s 冷却防重复烧
- **完成后自动复位**:FINISH=0 → 释放会话 → 看门狗重配(逐字对照原版
  `FUN_0041ce80`)→ SoC 复位重启进新固件;成功后本会话停止捕获/锁存
  (对齐原版 `state+0x3360` 门),设备正常引导
- **禁止设备连接**:手动全局门,开启即逐出已持有设备并停止捕获
- **分区控制**:固件分区按容量成比例的 NOR 内存图,勾选直接发生在图上;
  跳过分区 = FOTA 条目表零化补丁 + payload_header CRC 重算(默认关)
- **日志体系**:全量落盘 `hcflasher.log`(16MB 轮转)+ 级别过滤抽屉 +
  独立日志窗口

## 结构

```
crates/hcflasher-core   协议核心(无 UI 依赖,可独立测试)
  src/protocol.rs         地址表 / 信箱结构 / USB 命令魔数 / 看门狗寄存器
  src/chip.rs             芯片 ID → HC15xx/HC16xx/HC17xx 分类
  src/firmware.rs         固件镜像:CRC 修复(word 0)、分区表、容器判据
  src/ddr.rs              ddrinfo 寄存器脚本解释器(DDR 初始化)
  src/transport.rs        Transport trait + mock(实机走厂商驱动,见下)
  src/win_driver.rs       厂商 KMDF 驱动传输(Windows only,断线自愈)
  src/fota.rs             单设备烧写全流程状态机(含看门狗重配/成功收尾)
  src/updater.rs          内置 updater 固件块(从原程序提取)
app/                    Tauri 2 + React 19 桌面应用
  src-tauri/              IPC 命令(watcher / 烧写 / 事件 / 配置)
  src/                    UI:默认 1120×570 紧凑布局;宽 ≥1520 切固件地图
```

## 构建(容器化,宿主机零依赖)

```bash
~/docker/tauri-build/tb cargo test --workspace       # 协议单测(mock 设备)
./build-win.sh                                       # 交叉编译 Windows exe
# 产物:hcflasher-dist/hcflasher-v<版本>.exe
```

## 硬件前提

- 烧录器 USB 设备:`VID 0x6871 / PID 0x1700` 或 `VID 0x1CBE / PID 0x0005`,
  需安装 HiChip16xxUSB 厂商 KMDF 驱动(与原版一致;libusb/WinUSB 直连路径
  已在 v0.3.0 移除)
- 芯片通过 dongle 直连,上电/RESET 即进入可锁存的 ROM 烧录模式

## 逆向得到的协议速查(证据与完整版见 docs/)

### USB 线协议(bulk,16 字节小端命令头)

| 操作 | 命令头 | 数据 |
|---|---|---|
| 读 | `{0x1992B0B1, addr, len, 0}` | IN len 字节(≤0x200/事务,无状态读) |
| 写 | `{0x1991A0A1, addr, len, 0}` | OUT 数据(≤0x400/事务)→ IN 4B 状态(值不校验) |
| 执行 | `{0x1993C0C1, entry, 0, 0}` | 入口在 +4(不是 +8);无状态读 |

### 设备内存图(常用)

| 地址 | 用途 |
|---|---|
| `0xb8800000` | 芯片 ID(`0x1512xxxx`→HC15xx;`0x1600xxxx`/`0x1700xxxx`(0xffffc000)→HC16xx;`0x1700Axxx`→HC17xx) |
| `0xb8818a00` | 烧录会话标记(半字 `0x1995`;0xE66A = updater 会话检查失败) |
| `0xb8818a02` | 锁存字节:`0xA5` 锁存 / `0x00` 释放(读回 0x5A = 枚举器丢弃判据) |
| `0xb8818500/04/08/1c` | 看门狗:成功收尾重配(HC15xx/16xx 两写直配;HC17xx-A 解锁五写) |
| `0xa00001ec` | 整包模式 magic `0xABCD1234` |
| `0xa00001f0` | 固件大小 |
| `0xa00001f4` | FOTA 目的地(`0xa0000f00` 小 DDR / `0xa0400000` 大 DDR) |
| `0xa00001f8` | 启动配置字(USB 模式 `0xAAAA5555`) |
| `0xa00001fc` | 先写 0;updater 起来后读 `0xEEEEAAAA` = 存活 |
| `0xa0001000` | updater 载入地址 = 执行入口 |
| `0x80000000` | 控制信箱;cmd:`0x1001` 查进度 / `0x1002` FINISH(整包直写模式**无** START) |
| `0x80000100` | 数据信箱 28 字节记录(header-only 模式 chunk 通道) |
| `0x800001fc` | updater 存活魔数 `0xEEEEAAAA` |

### ddrinfo 脚本

`[0xCC10ADDE,0,0,0]` 头 + 16 字节条目 `{cmd,addr,v0,v1}` + `[0xADDECC10]` 结尾;
地址高 16 位 <4 时映射到 4 个寄存器基址。写 `0xb8801000` 时得出 DDR 容量。

### 固件文件

0x40 字节头;word0 = 整个文件的 CRC32(下载前由 host 重算);分区容器判据 =
`≥0x440 字节且 entry_number ∈ 1..=31`(旧口径 word4==0x5A5AA5A5 对真实固件
恒 false —— word4 是机型名)。

## 详细文档

- `docs/protocol.md` — 人可读完整协议(含与原版的已知差异表 §11)
- `docs/latch-mechanism-original.md` — 锁存机制闭环(100% 锁存依据)
- `docs/HC_FOTA_FORMAT_HANDOFF.md` — HCFOTA 容器权威格式
- `design-demos/v6-interactive.html` — UI 视觉基准(双尺寸)
