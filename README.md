# HCFlasher

HiChip HC15xx/HC16xx FOTA 烧录工具 —— HCProgrammer.exe 的复刻(仅 USB 模式),
UI 更现代,协议层与 UI 完全分离,便于后续并入 [port-pilot/serialbot](../port-pilot)。

## 结构

```
crates/hcflasher-core   协议核心(无 UI 依赖,可独立测试)
  src/crc32.rs            zlib 兼容 CRC-32(固件与信箱数据块校验)
  src/protocol.rs         地址表 / 信箱结构 / USB 命令魔数
  src/chip.rs             芯片 ID → HC15xx/HC16xx/HC17xx 分类
  src/firmware.rs         固件镜像:CRC 修复(word 0)、ddrinfo 定位
  src/ddr.rs              ddrinfo 寄存器脚本解释器(DDR 初始化)
  src/transport.rs        Transport trait + USB bulk 实现 + mock
  src/updater.rs          内置 updater 固件块(从原程序提取)
  src/fota.rs             单设备烧写全流程状态机
app/                    Tauri 2 + React 19 桌面应用
  src-tauri/              IPC 命令(枚举设备 / 烧写 / 事件)
  src/                    UI(深色主题,设备卡片 + 进度 + 日志)
```

## 构建(容器化,宿主机零依赖)

```bash
~/docker/tauri-build/tb cargo build --workspace      # Rust
cd app && ~/docker/tauri-build/tb npm install        # 前端依赖
cd app && ~/docker/tauri-build/tb npm run tauri dev  # 开发运行(Linux)
~/docker/tauri-build/tb cargo test --workspace       # 协议单测(mock 设备)
```

Windows exe 与 port-pilot 同路数:走 GitHub Actions release 流水线(本仓库未
包含 CI 配置,复用 port-pilot 的 release.yml 骨架即可)。

## 硬件前提

- 烧录器 USB 设备:`VID 0x6871 / PID 0x1700`,需有 bulk IN/OUT 端点
  (HCProgrammer 用 WinUSB 打开;libusb 在 Windows 上经由 WinUSB 后端访问,
  需原程序安装的 HiChip16xxUSB 驱动或 Zadig 绑定 WinUSB)。
- 芯片通过 dongle 直连,上电即处于可被 DDR 初始化的状态。

## 逆向得到的协议速查(证据:HCProgrammer.exe 静态分析)

### USB 线协议(bulk,16 字节小端命令头)

| 操作 | 命令头 | 数据 |
|---|---|---|
| 读 | `{0x1992B0B1, addr, len, 0}` | IN len 字节(≤0x200/事务) |
| 写 | `{0x1991A0A1, addr, len, 0}` | OUT 数据(≤0x400/事务)→ IN 4B 状态 |
| 执行 | `{0x1993C0C1, 0, entry, 0}` | — |

### 设备内存图

| 地址 | 用途 |
|---|---|
| `0xb8800000` | 芯片 ID(`0x1512xxxx`→HC15xx;`0x1600xxxx`/`0x1700_0xxx`→HC16xx;`0x1700Axxx`→HC17xx) |
| `0xa00001ec` | 整包模式 magic `0xABCD1234` |
| `0xa00001f0` | 固件大小 |
| `0xa00001f4` | FOTA 目的地(`0xa0000f00` 小 DDR / `0xa0400000` 大 DDR) |
| `0xa00001f8` | 启动配置字(USB 模式 `0xAAAA5555`) |
| `0xa00001fc` | 先写 0;updater 起来后读 `0xEEEEAAAA` = 存活 |
| `0xa0000f00` | 小 DDR 模式:预写 0x40 字节 FOTA 头 |
| `0xa0001000` | updater 载入地址 = 执行入口 |
| `0x80000000` | 控制信箱 `{kind=1, cmd, state}`;cmd:`0x1000` 启动 / `0x1001` 查进度 / `0x1002` 结束校验;应答 state=2、值在 word3 |
| `0x80000100` | 数据信箱 28 字节 `{state,0x1000,1,offset,dst,nbytes,crc}`;host 补齐数据后回写 `{state=2,…,crc}`,CRC=crc32(28B 记录 ‖ 数据) |
| `0x800001fc` | updater 存活魔数 `0xEEEEAAAA` |
| `0xb8818a02` | 成功后写 1 字节 0(复位/释放) |

### ddrinfo 脚本

`[0xCC10B0DE,0,0,0]` 头 + 16 字节条目 `{cmd,addr,v0,v1}` + `[0xADDECC10]` 结尾;
地址高 16 位 <4 时映射到 4 个寄存器基址。写 `0xb8801000` 时得出 DDR 容量
`(0x10 << (v&7)) << 0x14`。

### 固件文件

0x40 字节头;word0 = 整个文件的 CRC32(下载前由 host 重算);
word4 == `0x5A5AA5A5` 表示分区容器。`ddrinfo` 通过 magic 扫描定位。
