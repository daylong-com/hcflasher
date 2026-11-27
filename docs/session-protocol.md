# HCProgrammer USB 模式会话协议完整手册

> 证据来源:rc146.exe(主程序)Ghidra 反编译(函数地址均为该二进制的 VA)。
> 所有"写内存/读内存/执行"指经厂商 KMDF 驱动的 16 字节命令协议
> (读 `{0x1992B0B1,addr,len,0}` / 写 `{0x1991A0A1,addr,len,0}+data+4B状态` /
> 执行 `{0x1993C0C1,0,entry,0}`)。
> 本文档覆盖从「USB 会话建立」到「updater 上线(0x800001FC == 0xEEEEAAAA)」的每一个设备操作。

## 一、完整操作时间线

| # | 函数(地址) | 操作 | 地址 | 长度 | 值 | 目的推断 |
|---|---|---|---|---|---|---|
| 1 | FUN_00420860(周期状态机) | CreateFileW | - | - | 0xC0000000, share3, flags 0x40000080 | 打开会话 |
| 2 | FUN_00420860 | **写 1B** | 0xB8818A02 | 1 | **0xA5** | 锁存目标于烧录会话(仅新建记录时;L198-199) |
| 3 | FUN_0041fbf0(构造函数,两处:0x4204C1/0x4204F6) | **写 1B** | 0xB8818A02 | 1 | 0xA5 | 同上(两套 VID 匹配分支各一份) |
| 4 | FUN_0041fbf0 | **读 1B** | 0xB8818A02 | 1 | 必须返回 **0x5A**('Z') | **会话有效性握手!** 写 0xA5 后读回应为 0x5A;不等时记录不置就绪(L: `local_90d = '\0'; read(...); if (local_90d == 'Z') {...}`) |
| 5 | FUN_00417600(升级线程) | 读 4B | 0xB8800000 | 4 | → 芯片 ID | 分类 HC15xx/16xx/17xx(FUN_0041b2a0) |
| 6 | FUN_00417600 | (host 侧) | - | - | word0=0 → crc32(全文件) → 回写 | 固件 CRC 修复(设备端同口径校验) |
| 7 | FUN_0041a200(vtable+0x08) | 读/写若干 | bank 映射寄存器 | 1/2/4B | ddrinfo 脚本 | DDR 初始化;写 0xB8801000 时得 DDR 容量 `(0x10<<(v&7))<<0x14` |
| 8 | FUN_0041b2a0(vtable+0x1c) | 写 4B | 0xA00001F0 | 4 | 固件大小(原始文件字节数) | boot 参数 |
| 9 | FUN_0041b2a0 | 写 4B | 0xA00001F4 | 4 | 0xA0400000(整包)或 0xA0000F00(仅头) | FOTA 目的地 |
| 10 | FUN_0041b2a0 | 写 4B | 0xA00001F8 | 4 | 0xAAAA5555(USB)/0xA5A55A5A(UART) | ConnectType(设备 main 校验此值) |
| 11 | FUN_0041b2a0 | 写 4B | 0xA00001EC | 4 | 0xABCD1234(整包模式) | FotaPayloadMagic(设备 main 读取) |
| 12 | FUN_0041b2a0 | 写 0x40B | 0xA0000F00 | 0x40 | 固件头 0x40 字节 | 仅头模式才写 |
| 13 | FUN_0041b2a0 | 写 4B | 0xA00001FC | 4 | 0 | 清存活标志 |
| 14 | FUN_0041b2a0 | 写 N B | 0xA0001000 | updater 大小 | updater 镜像 | 下载 updater(**默认源 = 固件内嵌 updater,经解析器提取,此路径无日志**;builtin 需 +0x2C18 标志) |
| 15 | FUN_0041b560(vtable+0x20) | 写 ~15MB | 0xA0400000 | 固件大小 | 整包镜像(0x400 分块+状态) | Download FOTA(仅整包模式) |
| 16 | 0x4206F0(vtable+0x24) | 写 16B | - | 16 | {0x1993C0C1, 0, 0xA0001000, 0} | EXEC:目标 CPU 从 updater 入口启动 |
| 17 | 0x4206F0 | 读 4B | 0xA00001FC | 4 | 必须 == 0xEEEEAAAA | updater 上线确认(经重开句柄;updater main 第一句写入) |
| 18 | FUN_0041B5B0(vtable+0x28) | 读/写 | 0x80000000/0x80000100 | - | 信箱协议 | 流式传输 + 进度 + FINISH |
| 19 | FUN_0041B5B0 | 写 1B | 0xB8818A02 | 1 | 0x00 | 释放(成功路径) |
| 20 | FUN_0041CE80(vtable+0x54) | 写 4B | 0xB8818500 / 0xB8818504 | 4+4 | 0xFFF9900C / 0x26(类型 1/2);类型 3 另有 0xB881851C=0x1ACCE551、0xB8818508=0xC100 | **烧写成功后**的模式切换(+0x335C 标志时经 `call [eax+54h]` @ 0x41BA14 调用) |

### 会话状态链(每芯片记录 +0x20)

```
新建记录 → 0(句柄已开+0xA5 已写)
设备消失 → 0x10 → 0x20(等待重开)
设备重现 → 重新 CreateFile → 0x40(就绪;Run Updater 等的就是它)
升级中   → 0x10(EXEC 后)→ 0x40(重枚举后状态机重新打开)
```

## 二、寄存器手册(0xB8818xxx 系统寄存器)

| 寄存器 | 写入场景 | 值 | 语义推断 |
|---|---|---|---|
| 0xB8818A02 | 会话建立(新建记录) | 0xA5(1B) | 锁存烧录会话 / 保持 bootloader |
| 0xB8818A02 | 同上(握手) | 读回应为 0x5A | 锁存确认回显 |
| 0xB8818A02 | 烧写成功后 | 0x00(1B) | 释放目标 |
| 0xB8818A02 | 升级线程结尾(+0x335C 时) | 0x00(1B) | 同上 |
| 0xB8818500 | vtable+0x54(类型 1/2,烧写成功后) | 0xFFF9900C(4B) | strap/pin 复配置 |
| 0xB8818504 | vtable+0x54(类型 1/2) | 0x26(4B) | 同上(sfburn.ini 写 0x0 为厂商工具变体) |
| 0xB881851C | vtable+0x54(类型 3) | 0x1ACCE551(4B) | 写保护解锁魔数("1ACCE551") |
| 0xB8818500/04/08 | vtable+0x54(类型 3) | 0xFFFFFFF0/2/0xC100 | 类型 3 配置序列 |
| 0xB8800000 | 读芯片 ID | - | 芯片身份 |
| 0xB8801000 | DDR init 脚本(cmd 0x32) | DDR 容量 `(0x10<<(v&7))<<0x14` | DDR 控制器 |
| 0xB883E000 / 0xB8801800 | ddrinfo bank 2/3 | - | 其他系统寄存器基址 |

## 三、复刻品(fota.rs)差异清单

复刻品当前序列:`0xA5 锁存 → 读芯片 ID → CRC 修复 → DDR init → boot 参数 → updater → 整包 FOTA → EXEC → alive 轮询 → 信箱流式 → FINISH → 0x00`。

| # | 差异 | 影响 | 修复建议 |
|---|---|---|---|
| 1 | **缺少 'Z' 读回握手**(步骤 4) | 无法区分"锁存成功"与"目标不在 bootloader";不影响后续操作,但缺诊断能力 | fota.rs 锁存后 `read_mem(REG_GPIO_RESET,&mut [1B])`,非 0x5A 时报"目标不在烧录模式"并终止 |
| 2 | **updater 来源**:原版默认用固件内嵌 updater(解析器提取,无日志);复刻品现用内置镜像(HCProgrammer 自带) | 内嵌与固件配套;版本错配可能导致 updater 行为差异 | 两种都已试且均不上线 → 非唯一根因;建议保留可切换,并在'Z' 握手通过后再对比 |
| 3 | **Run Updater 的 0x40 等待**:原版等状态机重开句柄后才读 alive;复刻品用同一句柄直接轮询 | 若 updater 启动会引发 USB 重枚举,原句柄失效,轮询读到的 0x800001FC 是旧值/错误值 | 真机日志显示 EXEC 后 10s 内读全部成功且无重枚举迹象 → 判定 CPU 未启动,此项暂非根因;若后续发现重枚举,需复刻状态机重开逻辑 |
| 4 | **每会话 0xA5 只写一次** | 已对齐(v0.2.14);双重写入是未测偏离 | 无 |

## 四、未解问题与下一步

**EXEC({0x1993C0C1,0,0xA0001000,0})后目标 CPU 不启动**,而 host 侧可穷举的操作已全部复刻(步骤 1-16 逐字节一致,15 有采样校验)。剩余可能性超出 host 静态分析范围:

1. **dongle 固件内部**:EXEC 处理器可能要求目标处于 debug-halt 状态,或执行目标 cache 同步 —— host 侧无痕迹。
2. **目标 cache 一致性**:host 经 dongle 写 DDR 是物理写;目标 CPU(kseg0 缓存)执行时可能命中陈旧缓存行。原版同理,但原版可用 —— 除非 dongle 在 EXEC 内部做了 cache 同步,而触发条件依赖某处我们尚未复刻的状态。
3. **时序**:EXEC 紧跟最后一笔 FOTA 写(1ms 内);原版 Download FOTA 与 Run Updater 之间无间隙,但原版的分块写更慢(19s vs 3.5s),目标可能有未文档化的稳定时间。

**决定性下一步**:在 Windows 上安装 USBPcap,抓取原版 HCProgrammer.exe 一次完整烧录的 USB 字节流,与复刻品逐命令对比 —— 任何遗漏步骤都会直接显形。抓包重点:`0xB8818xxx` 寄存器写入序列与 EXEC 前后的命令间隔。

## 五、证据索引

| 结论 | 函数 | 关键反编译片段 |
|---|---|---|
| 0xA5 锁存(新记录) | FUN_00420860 @ 0x420D02 | `local_15 = 0xa5; (**(code**)(*(int*)this + 0x34))(iVar9,&local_15,0xb8818a02,1);` |
| 'Z' 读回握手 | FUN_0041FBF0 @ 0x4204C1/0x4204F6 | `local_90d = -0x5b; write(...,0xb8818a02,1); local_90d='\0'; read(...,0xb8818a02,1); if (local_90d == 'Z') {...}` |
| 类型分支寄存器配置 | FUN_0041CE80(vtable+0x54) | `write32(0xb881851c,0x1acce551); write32(0xb8818504,2);` / `write32(0xb8818500,0xfff9900c); write32(0xb8818504,0x26);` |
| +0x54 调用时机 | FUN_0041B5B0 @ 0x41BA14 | 成功路径 +0x335C 分支内 `call [eax+54h]` |
| 0x40 转换 | FUN_00420860 @ L177 | `if (+0x20 == 0x20) { +0x30 = handle; +0x20 = 0x40; }` |
| Run Updater | 0x4206F0 | `+0x20 = 0x10; EXEC; wait 0x40; read 0x800001FC == 0xEEEEAAAA` |
| alive 写入时机 | 设备端 ELF main @ 0x8000A7D0 | `ConnectType = _DAT_800001f8; FotaPayloadMagic = _DAT_800001ec; _DAT_800001fc = 0xeeeeaaaa;`(main 第一句) |
| +0x48/+0x4c/+0x50 | 0x41A5C0/0x41A5E0/0x41A620 | write32 / read32 / read32-and-mask 包装器 |
| +0x60 | 0x420810 | WinUsb_Free + CloseHandle(关闭) |
| 0x3c/0x40/0x44 | 0x41D690/0x41CF20/0x41D0F0 | 在线认证/OTP(命令 0x1018/0x1019),默认关闭 |
