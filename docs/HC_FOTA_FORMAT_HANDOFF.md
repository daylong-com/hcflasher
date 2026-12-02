# HCFOTA.bin 固件包格式与 partinfo 块 — 逆向 HCProgrammer 交接档案

> **阅读对象**:逆向分析 HCProgrammer 工具的 agent。**本文档完全自包含**,不依赖任何仓库/文件访问——所有结构体定义、源码摘录、十六进制锚点、验证数据均已内嵌。
> **事实来源**:HCRTOS 厂商 SDK 生成器源码 + 真实固件包二进制验证(来源路径仅作溯源,见文末 §13,无需读取)。
> **验证样本**:`HCFOTA.bin`(for-debug 包,工程 systech_treadmill_android,hc16xx 板级,机型 `treadmill-v3`,版本 v1.0.0,总长 15224441 字节)
> **日期**:2026-12-01

---

## 0. 结论速览

1. HCFOTA.bin 三段式布局:**文件头(64B) + 条目表(1024B) + payload(各条目内容顺序拼接)**。
2. **partinfo 块不是独立输入文件**,而是打包器边打包边累积的"条目名字典":每插入一个条目就把名字记进 `char names[31][16]` 数组,最后以 `entry_type=4` 的特殊条目追加到 payload 末尾。
3. partinfo 条目特征:`upgrade_enable=0`、`dev_type=6(NONE)`、`offset_in_dev=0xFFFFFFFF`、`erase_length=0`、`length=496(0x1F0)`——**不参与任何烧写,仅供 HCProgrammer 的分区列表 UI 显示**。打包器源码注释原文:*"process the partinfo, only for HCProgrammer to display the part names"*。
4. 条目数上限 31(`payload_header.entry[31]` 与 `names[31][16]` 同源)。
5. 本树压缩类型恒为 none(0),`payload_size == uncompressed_length`。

---

## 1. 权威结构体定义(逐字摘自厂商 `components/hcfota/source/hcfota.h`)

全小端(little-endian),GCC 位域 LSB-first 打包。以下为完整定义:

```c
struct hcfota_header {                  /* 64 字节 */
    uint32_t crc;                       /* 0x00 整包 CRC(crc 字段本身按 0 参与计算,见 §6) */
    uint8_t  reserved1;                 /* 0x04 */
    uint8_t  compress_type;             /* 0x05 0=none 1=gzip 2=lzma */
    uint8_t  ignore_version_check;      /* 0x06 1=接收方跳过版本/机型比对 */
    uint8_t  ignore_version_update;     /* 0x07 persistentmem 增量更新标志 */
    uint32_t version;                   /* 0x08 固件版本(编码见 §7.2) */
    uint32_t uncompressed_length;       /* 0x0C = sizeof(payload_header) + payload 长度 */
    uint8_t  board[16];                 /* 0x10 机型名,NUL 结尾字符串 */
    uint32_t payload_size;              /* 0x20 本树与 uncompressed_length 恒相等 */
    uint8_t  spinor_en_cs0;             /* 0x24 SPI NOR CS0 使能 */
    uint8_t  spinand_en_cs0;            /* 0x25 SPI NAND CS0 使能 */
    uint8_t  spinand_en_cs1;            /* 0x26 SPI NAND CS1 使能 */
    uint8_t  pnand_en;                  /* 0x27 并行 NAND 使能 */
    uint8_t  emmc_v20_left_en;          /* 0x28 */
    uint8_t  emmc_v20_top_en;           /* 0x29 */
    uint8_t  emmc_v30_en;               /* 0x2A */
    /* 0x2B 四个 2-bit 位域(GCC 小端,LSB 在前):
       bit[1:0]  spinor_cs0_reg
       bit[3:2]  spinor_cs1_reg
       bit[5:4]  spinand_cs0_reg
       bit[7:6]  spinand_cs1_reg   (CS 硬件寄存器选择 0/1) */
    /* 0x2C 位域:bit[0] lowlevelerase_spinand_chip,
       bit[1] lowlevelerase_spinand1_chip,bit[7:2] 保留 */
    uint8_t  reserved3;                 /* 0x2D */
    uint8_t  erase_spinand1_chip;       /* 0x2E 整片擦除标志 */
    uint8_t  erase_pnand_chip;          /* 0x2F 整片擦除标志 */
    uint8_t  erase_nor_chip;            /* 0x30 整片擦除标志 */
    uint8_t  erase_spinand_chip;        /* 0x31 整片擦除标志 */
    uint8_t  spinor_en_cs1;             /* 0x32 SPI NOR CS1 使能 */
    uint8_t  erase_nor1_chip;           /* 0x33 整片擦除标志 */
    uint8_t  spinor_gpio_cs0;           /* 0x34 CS 引脚 pinpad 枚举值(非 GPIO 编号) */
    uint8_t  spinor_gpio_cs1;           /* 0x35 同上 */
    uint8_t  spinand_gpio_cs0;          /* 0x36 同上 */
    uint8_t  spinand_gpio_cs1;          /* 0x37 同上 */
    uint8_t  reserved4[8];              /* 0x38 */
};                                      /* sizeof == 64 */

union hcfota_entry {                    /* 32 字节 */
    struct {                            /* upgrade 变体(打包端全部用这个) */
        uint8_t  index;                 /* 0x00 条目序号 == 在 entry[] 中的下标 */
        uint8_t  dev_index;             /* 0x01 设备序号,单设备恒 0xFF */
        uint8_t  dev_type;              /* 0x02 设备类型,枚举见 §2 */
        uint8_t  upgrade_enable;        /* 0x03 是否参与烧写 */
        uint32_t offset_in_payload;     /* 0x04 内容在 payload 区的偏移 */
        uint32_t length;                /* 0x08 内容字节数 */
        uint32_t erase_length;          /* 0x0C 烧写前需擦除的大小 */
        uint8_t  entry_type;            /* 0x10 条目类型,枚举见 §2 */
        uint8_t  reserved1[3];          /* 0x11 */
        uint32_t offset_in_dev;         /* 0x14 flash 内目标偏移;无设备概念时 0xFFFFFFFF */
        uint32_t offset_in_blkdev;      /* 0x18 块设备偏移(打包恒 0) */
        uint8_t  reserved2[4];          /* 0x1C */
    } upgrade;

    struct {                            /* backup 变体:备份升级用,本树打包端未产生 */
        uint8_t  index;
        uint8_t  old_dev_index;
        uint8_t  old_dev_type;
        uint8_t  upgrade_enable;
        uint32_t old_offset_in_dev;
        uint32_t old_length;
        uint8_t  reserved1[4];
        uint8_t  entry_type;
        uint8_t  new_dev_index;
        uint8_t  new_dev_type;
        uint8_t  reserved2[1];
        uint32_t new_offset_in_dev;
        uint32_t new_length;
        uint8_t  reserved3[4];
    } backup;
};                                      /* sizeof == 32 */

struct hcfota_payload_header {          /* 1024 字节 */
    uint32_t crc;                       /* 0x00 条目表 CRC(算法同 §6) */
    uint32_t entry_number;              /* 0x04 实际条目数(≤31) */
    uint8_t  reserved1[8];              /* 0x08 */
    uint8_t  reserved2[16];             /* 0x10 */
    union hcfota_entry entry[31];       /* 0x20 起,31×32=992B,合计 1024B */
};

struct hcfota_entry_info {              /* ★ partinfo 块本体,496 字节 */
    char names[31][16];                 /* 每条目一个 16B 名字槽位,与 entry[i] 下标一一对应 */
};
```

---

## 2. 枚举表

**entry_type(条目类型)** — 生成器与设备端两处定义一致:

| 值 | 名称 | 语义 |
| --- | --- | --- |
| 0 | `IH_ENTTRY_NORMAL` | 普通分区烧写(写 flash `offset_in_dev`) |
| 1 | `IH_ENTTRY_REMAP` | 重映射条目 |
| 2 | `IH_ENTTRY_DDRINFO` | DDR 初始化参数,不落 flash |
| 3 | `IH_ENTTRY_UPDATER` | JTAG 升级器,不落 flash |
| 4 | `IH_ENTTRY_PARTINFO` | **partinfo 名字表,不落 flash,仅 HCProgrammer 显示用** |

**dev_type(设备类型)**:

| 值 | 名称 | 含义 |
| --- | --- | --- |
| 0 | `IH_DEVT_SPINOR` | SPI NOR |
| 1 | `IH_DEVT_SPINAND` | SPI NAND |
| 2 | `IH_DEVT_PNAND` | 并行 NAND |
| 3 | `IH_DEVT_EMMC` | eMMC/SD |
| 4 | `IH_DEVT_SPINOR1` | 第二片 SPI NOR |
| 5 | `IH_DEVT_SPINAND1` | 第二片 SPI NAND |
| 6 | `IH_DEVT_NONE` | 无设备(ddrinfo/updater/partinfo 条目专用) |

⚠️ 注意:厂商生成器里有一个 `map_device_type[]` 调试打印表漏掉了 PNAND 项,导致其控制台输出错位;但**写入文件的枚举值以上表为准**(样本 partinfo 条目 `dev_type=0x06` 实测验证)。

**compress_type**:0=none,1=gzip,2=lzma。

---

## 3. partinfo 块详解(逆向重点)

### 3.1 语义与填充规则

- `names[i]` 与条目表 `entry[i]` **下标一一对应**;NUL 结尾,未用槽位全 0,单名超 15 字符截断。
- 打包器(`HCFota_Generator.c` 的 `main()`)每插入一个条目就执行:
  `snprintf(entry_info.names[entry_number], 16, "%s", partname);`
  所以 partinfo 内容 = **按插入顺序的条目名快照**。

### 3.2 插入顺序(打包器 main() 固定记账顺序)

| 下标 | 名字 | 来源 |
| --- | --- | --- |
| 0 | `ddrinfo` | CLI 传入的 DDR 初始化文件 |
| 1 | `updater` | CLI 传入的 JTAG 升级器 |
| 2…N | 各分区名 | **遍历设备树分区表**:依次扫 SPI NOR / SPI NOR1 / SPI NAND / SPI NAND1 / 并行 NAND / sdmmc 节点,逐个读 `partN-label` |
| 末位 | `partinfo` | 自指(最后一个有效槽位写死 "partinfo") |

关键规则(生成器源码摘录,SPI NOR 分支,其余介质分支同构):

```c
/* 逐分区读取:part%d-reg / part%d-label / part%d-filename / part%d-upgrade */
for (unsigned i = 1; i <= npart; i++) {
    ...
    if (!part_upgrade)          /* partN-upgrade == 0 → 跳过,不进包也不进 partinfo */
        continue;
    ...
    if (partname == persistentmem 的 mtdname) {
        h.ignore_version_update = 1;
        /* 暂存为 e_persistentmem,挪到所有普通分区之后(见 3.3) */
        continue;
    }
    ...
    snprintf(entry_info.names[entry_number], sizeof(...), "%s", partname);
    ph.entry[entry_number] = e;
    entry_number++;
}
```

### 3.3 persistentmem 挪位规则

遍历时识别(与设备树 `/hcrtos/persistentmem` 节点的 `mtdname` 比对),暂存为专用条目 `e_persistentmem`,**在所有 normal 分区之后、partinfo 之前**才插入。所以 **partinfo 里的名字顺序 ≠ 设备树声明顺序**(样本中 persistentmem 在 DTB 里声明为第 6 分区,却排在条目 7)。

### 3.4 partinfo 条目创建(源码摘录,`HCFota_Generator.c:1577-1594`)

```c
/* process the partinfo, only for HCProgrammer to display the part names */
memset(&e, 0, sizeof(e));
e.upgrade.length        = sizeof(entry_info);   /* 496 */
e.upgrade.index         = entry_number;
e.upgrade.dev_index     = -1;                   /* 0xFF */
e.upgrade.dev_type      = IH_DEVT_NONE;         /* 6 */
e.upgrade.upgrade_enable= 0;
e.upgrade.offset_in_payload = offset_in_payload;
e.upgrade.erase_length  = 0;
e.upgrade.entry_type    = IH_ENTTRY_PARTINFO;   /* 4 */
e.upgrade.offset_in_dev = -1;                   /* 0xFFFFFFFF */
snprintf(entry_info.names[entry_number], 16, "partinfo");
payload = realloc(payload, offset_in_payload + e.upgrade.length);
memcpy(payload + offset_in_payload, &entry_info, sizeof(entry_info));
```

eMMC 路径还有隐藏分区 `HGPT` 条目(名字写死 "HGPT"),本样本为 NOR 无此项。

### 3.5 完整写入顺序小结

`main()` 依序:ddrinfo(若有) → updater(若有) → 各介质分区遍历(persistentmem 暂存) → [eMMC 时 HGPT] → persistentmem → **partinfo** → 收尾(CRC、写文件)。

---

## 4. 文件总体布局

```
偏移 0x000000  hcfota_header          64 字节   文件头
偏移 0x000040  hcfota_payload_header  1024 字节 条目表
偏移 0x000440  payload                可变      各条目内容按 offset_in_payload 顺序拼接
```

- 总文件大小 = `64 + uncompressed_length`。
- `uncompressed_length = 1024 + Σ(各条目 length)`,最后一个条目恰好在文件末尾结束(partinfo 块是 payload 最后一段)。
- compress_type 非 0 时,payload 是压缩流,`uncompressed_length` 为解压后大小。

---

## 5. 实测样本锚点(for-debug/HCFOTA.bin,15224441 字节)

### 5.1 文件头(0x00–0x40)

```
00000000: cd67 b90d 0000 0101 0000 0100 394e e800  .g..........9N..
00000010: 7472 6561 646d 696c 6c2d 7633 0000 0000  treadmill-v3....
00000020: 394e e800 0100 0000 0000 0144 0000 0000  9N.........D....
00000030: 0000 0000 a0a0 a0a0 0000 0000 0000 0000  ................
```

| 偏移 | 字段 | 值 | 解读 |
| --- | --- | --- | --- |
| 0x00 | crc | `0x0DB967CD` | zlib.crc32 复现验证 ✓ |
| 0x05 | compress_type | 0x00 | none |
| 0x06 | ignore_version_check | 0x01 | for-debug 包恒 1 |
| 0x07 | ignore_version_update | 0x01 | persistentmem 增量 |
| 0x08 | version | `0x00010000` | v1.0.0 |
| 0x0C | uncompressed_length | `0x00E84E39` | 15224377 |
| 0x10 | board | `"treadmill-v3"` | |
| 0x20 | payload_size | `0x00E84E39` | 与 uncompressed_length 相等 |
| 0x24–0x2A | 使能字节 | `01 00 00 00 00 00 01` | 仅 spinor CS0 与 eMMC v30 使能 |
| 0x2B | CS reg 位域 | `0x44` | spinor_cs0_reg=0, spinor_cs1_reg=1, spinand_cs0_reg=1, spinand_cs1_reg=1 |
| 0x2C | lowlevelerase | `0x00` | |
| 0x30–0x33 | 整片擦除 | 全 0 | 不整片擦 |
| 0x34–0x37 | gpio cs | `a0 a0 a0 a0` | pinpad 枚举值 160 |

### 5.2 条目表头(0x40–0x60)

```
00000040: 0248 0835 0900 0000 0000 0000 0000 0000  .H.5............
00000050: 0000 0000 0000 0000 0000 0000 0000 0000  ................
```

- 0x44:`entry_number = 9`
- 0x40:payload_header.crc = `0x35084802`(zlib.crc32 复现验证 ✓)

### 5.3 条目表(9 条,0x60–0x180)

```
00000060: 00ff 0600 0000 0000 0030 0000 0000 0000  entry[0] ddrinfo
00000070: 0200 0000 ffff ffff 0000 0000 0000 0000
00000080: 01ff 0600 0030 0000 a805 0800 0000 0000  entry[1] updater
00000090: 0300 0000 ffff ffff 0000 0000 0000 0000
000000a0: 02ff 0001 a835 0800 50c2 0600 0000 0a00  entry[2] boot
000000b0: 0000 0000 0000 0000 0000 0000 0000 0000
000000c0: 03ff 0001 f8f7 0e00 0004 0000 0010 0000  entry[3] individual
000000d0: 0000 0000 0000 0a00 0000 0000 0000 0000
000000e0: 04ff 0001 f8fb 0e00 0034 0200 0000 0a00  entry[4] eromfs
000000f0: 0000 0000 0010 0a00 0000 0000 0000 0000
00000100: 05ff 0001 f82f 1100 00c0 7400 00c0 7400  entry[5] user_data
00000110: 0000 0000 0010 1400 0000 0000 0000 0000
00000120: 06ff 0001 f8ef 8500 5138 6200 0030 7500  entry[6] firmware
00000130: 0000 0000 00d0 8800 0000 0000 0000 0000
00000140: 07ff 0001 4928 e800 0020 0000 0000 0200  entry[7] persistentmem
00000150: 0000 0000 0000 fe00 0000 0000 0000 0000
00000160: 08ff 0600 4948 e800 f001 0000 0000 0000  entry[8] partinfo ★
00000170: 0400 0000 ffff ffff 0000 0000 0000 0000
```

汇总表:

| idx | 名字 | entry_type | dev_type | en | off_payload | length | erase_length | off_dev |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 0 | ddrinfo | 2 | 6 none | 0 | 0x0 | 0x3000 | 0 | 0xFFFFFFFF |
| 1 | updater | 3 | 6 none | 0 | 0x3000 | 0x805A8 | 0 | 0xFFFFFFFF |
| 2 | boot | 0 | 0 spinor | 1 | 0x835A8 | 0x6C250 | 0xA0000 | 0x0 |
| 3 | individual | 0 | 0 spinor | 1 | 0xEF7F8 | 0x400 | 0x1000 | 0xA0000 |
| 4 | eromfs | 0 | 0 spinor | 1 | 0xEFBF8 | 0x23400 | 0xA0000 | 0xA1000 |
| 5 | user_data | 0 | 0 spinor | 1 | 0x112FF8 | 0x74C000 | 0x74C000 | 0x141000 |
| 6 | firmware | 0 | 0 spinor | 1 | 0x85EFF8 | 0x623851 | 0x753000 | 0x88D000 |
| 7 | persistentmem | 0 | 0 spinor | 1 | 0xE82849 | 0x2000 | 0x20000 | 0xFE0000 |
| 8 | partinfo | 4 | 6 none | 0 | 0xE84849 | 0x1F0 | 0 | 0xFFFFFFFF |

自洽校验:最后条目末尾 = 0x440 + 0xE84849 + 0x1F0 = 0xE84E79 = 64 + 0xE84E39 = 文件总长 ✓

### 5.4 partinfo 块完整内容(文件偏移 0x440 + 0xE84849 = 0xE84C89,496 字节)

```
00e84c89: 6464 7269 6e66 6f00 0000 0000 0000 0000  "ddrinfo"
00e84c99: 7570 6461 7465 7200 0000 0000 0000 0000  "updater"
00e84ca9: 626f 6f74 0000 0000 0000 0000 0000 0000  "boot"
00e84cb9: 696e 6469 7669 6475 616c 0000 0000 0000  "individual"
00e84cc9: 6572 6f6d 6673 0000 0000 0000 0000 0000  "eromfs"
00e84cd9: 7573 6572 5f64 6174 6100 0000 0000 0000  "user_data"
00e84ce9: 6669 726d 7761 7265 0000 0000 0000 0000  "firmware"
00e84cf9: 7065 7273 6973 7465 6e74 6d65 6d00 0000  "persistentmem"
00e84d09: 7061 7274 696e 666f 0000 0000 0000 0000  "partinfo"   ← 自指
00e84d19 — 0x00E84E78:全 0(其余 22 个槽位)
```

---

## 6. CRC 校验算法(已用 zlib.crc32 复现验证)

标准 zlib CRC32(反射多项式 0xEDB88320,初值 0xFFFFFFFF,终值异或 0xFFFFFFFF;Python `zlib.crc32`、C `crc32()` 等价)。**链式计算,crc 字段本身按 0 参与**:

1. `payload_header.crc = crc32(0, payload_header[crc字段=0], 1024)` 续 `crc32(payload, payload_len)`
2. `hcfota_header.crc = crc32(0, header[crc字段=0], 64)` 续 `crc32(payload_header, 1024)` 续 `crc32(payload, payload_len)`

设备端验证逻辑(`hcfota.c:510-552`,HCProgrammer 应当镜像):

```c
crc = header->crc;  header->crc = 0;        /* 取出并清零 */
crc2 = crc32(0, header, 64);                /* 从 header 开始 */
/* 分块(0x10000)续接后续 uncompressed_length 字节 */
/* 即覆盖 header + payload_header + payload 全部 */
crc2 == crc ? OK : HCFOTA_ERR_HEADER_CRC;
```

**实测复现**(样本文件,两处 CRC 均精确匹配):

```python
import struct, zlib
f = open('HCFOTA.bin','rb').read()
hdr = bytearray(f[:64]); stored, = struct.unpack_from('<I', hdr, 0)
hdr[0:4] = b'\0\0\0\0'
calc = zlib.crc32(bytes(hdr))
calc = zlib.crc32(f[64:], calc)          # → == stored (0x0DB967CD)
```

---

## 7. 版本/机型检查与错误码

### 7.1 检查行为(设备端 `hcfota.c`,HCProgrammer 应同源)

- **机型**:`ignore_version_check == 0` 时,`memcmp(header->board, sysdata.product_id, 16) != 0` → `HCFOTA_ERR_PRODUCT`。设备端报错字符串 `"product check failed"`。
- **版本**:两侧均为日期型(`version & 0xFF000000` 非零)时直接比较数值;否则按 vM.m.p 语义(新 ≥ 当前)。
- for-debug 包 `ignore_version_check=1`(任意同芯片机器可烧);for-upgrade 包恒 0。

### 7.2 版本编码两种形态

- 语义版本:`major<<16 | patchlevel<<8 | sublevel`(样本 0x00010000 = v1.0.0)
- 日期版本:`YYMMDDHHMM` 十进制(此时 `& 0xFF000000` 必然非零,以此区分两种形态)

### 7.3 错误码(摘自 `hcfota.h:95-103`,HCProgrammer 的报错映射大概率同值)

| 值 | 宏 | 含义 |
| --- | --- | --- |
| -10 | `HCFOTA_ERR_HEADER_CRC` | 整包 CRC 错 |
| -11 | `HCFOTA_ERR_PAYLOAD_CRC` | 条目表 CRC 错 |
| -12 | `HCFOTA_ERR_DOWNLOAD` | 下载失败 |
| -13 | `HCFOTA_ERR_LOADFOTA` | 加载失败 |
| -14 | `HCFOTA_ERR_DECOMPRESSS` | 解压失败(源码拼写就是三个 S) |
| -15 | `HCFOTA_ERR_UPGRADE` | 烧写失败 |
| -16 | `HCFOTA_ERR_VERSION` | 版本不匹配 |
| -17 | `HCFOTA_ERR_PRODUCT` | 机型不匹配 |

---

## 8. 打包器 CLI 参考(逆向 HCProgrammer"生成侧"对照用)

生成器 getopt 定义(`HCFota_Generator.c:313-336`,长/短选项):

| 短 | 长 | 作用 |
| --- | --- | --- |
| `-d` | `--dtb` | **必填**,设备树文件(分区表来源) |
| `-o` | `--output` | 输出路径;同时自动写一份 `<product>_<ver>.bin` 后缀副本 |
| `-u` | `--upgrade` | OTA 模式:`ignore_version_check=0`,扩展名 `.ota.bin` |
| `-r` | `--ram` | DDR 初始化文件 → 条目 ddrinfo(**长选项名与实际用途不符**) |
| `-p` | `--updater` | JTAG 升级器 → 条目 updater |
| `-v` | `--version` | 版本号 |
| `-P` | `--product` | 机型名 → header.board |
| `-e/-E/-a/-A/-b` | `--erasenor/1 --erasespinand/1 --eraseparallelnand` | 各介质整片擦除标志 |
| `-c` | `--versioncheck` | 非 OTA 包是否启用版本检查 |
| `-s` | `--skip` | 跳过的分区名 |
| `-w` | `--wkdir` | 工作目录 |

产物命名规则(自动副本):日期型版本 `HCFOTA_<product>_<ver>.bin`,语义版本 `HCFOTA_<product>_vM.m.p.bin`;OTA 模式加 `.ota.bin`。实际产物例:

```
for-debug/   HCFOTA.bin   HCFOTA.bin.<md5前5位>   HCFOTA_treadmill-v3_v1.0.0.bin
             HCProgrammer.exe   sfburn.ini   hc16xx_jtag_updater.out
for-upgrade/ HCFOTA.ota.bin   HCFOTA_treadmill-v3_v1.0.0.ota.bin
```

for-debug / for-upgrade 内容**完全一致**(同次编译、同一 DTB),仅 `ignore_version_check` 与扩展名不同。

---

## 9. 分区表数据源参考(设备树)

分区名/偏移/大小来自设备树 `/hcrtos/sfspi/spi_nor_flash/partitions` 节点(样本工程的原始声明,文件偏移与 §5.3 的 `off_dev`/`erase_length` 一一对应):

```dts
partitions {
    part-num = <6>;
    /* part0 is for entire norflash by default */
    part1-label = "boot";          part1-reg = <0x0      0xa0000>;  part1-filename = "bootloader.bin";
    part2-label = "individual";    part2-reg = <0xa0000  0x1000>;   part2-filename = "hrxkey.bin";
    part3-label = "eromfs";        part3-reg = <0xa1000  0xa0000>;  part3-filename = "romfs.img";
    part4-label = "user_data";     part4-reg = <0x141000 0x74C000>; part4-filename = "user_data.bin";
    part5-label = "firmware";      part5-reg = <0x88D000 0x753000>; part5-filename = "projector.uImage";
    part6-label = "persistentmem"; part6-reg = <0xfe0000 0x20000>;  part6-filename = "persistentmem.bin";
};
```

- `partN-upgrade = 0` → 该分区不进升级包、不进 partinfo(密钥类分区可借此不随 OTA 分发)。
- persistentmem 特殊挪位见 §3.3。
- partinfo 名字顺序 = 打包插入顺序,非此声明顺序。

---

## 10. 自包含验证脚本(可直接运行)

对任意 HCFOTA.bin 完整解析头/条目表/partinfo 并校验 CRC,与本文档格式定义逐字对应:

```python
#!/usr/bin/env python3
import struct, sys, zlib

f = open(sys.argv[1], 'rb').read()
hdr = bytearray(f[:64])
crc, comp, ivc, ivu = struct.unpack_from('<IBBB', hdr, 0)
ver, uncomp = struct.unpack_from('<II', hdr, 8)
board = hdr[16:32].split(b'\0')[0].decode()
print(f"header: crc={crc:#010x} compress={comp} ignore_vcheck={ivc} ignore_vupdate={ivu} "
      f"ver={ver:#010x} uncomp={uncomp:#x} board={board!r}")

# 整包 CRC:header.crc 清零后从 0 链式累计全文件
h0 = bytearray(hdr); h0[0:4] = b'\0'*4
calc = zlib.crc32(bytes(h0)); calc = zlib.crc32(f[64:], calc)
print(f"  header crc: stored={crc:#010x} calc={calc:#010x} {'OK' if calc==crc else 'FAIL'}")
assert 64 + uncomp == len(f), "file size mismatch"

ph = f[64:1088]
pcrc, n = struct.unpack_from('<II', ph, 0)
print(f"payload_header: crc={pcrc:#010x} entry_number={n}")
TYPES = {0:'normal',1:'remap',2:'ddrinfo',3:'updater',4:'partinfo'}
DEVS  = {0:'spinor',1:'spinand',2:'pnand',3:'emmc/sd',4:'spinor1',5:'spinand1',6:'none'}
entries = []
for i in range(n):
    o = 32 + i*32
    idx, dev_i, dev_t, en, o_pay, ln, erase = struct.unpack_from('<BBBBIII', ph, o)
    et, = struct.unpack_from('<B', ph, o+16)
    o_dev, = struct.unpack_from('<I', ph, o+20)
    entries.append((et, o_pay, ln))
    print(f"  [{idx}] {DEVS[dev_t]:8} {TYPES.get(et,et):8} en={en} "
          f"off_payload={o_pay:#x} len={ln:#x} erase={erase:#x} off_dev={o_dev:#x}")

# 条目表 CRC
p0 = bytearray(ph); p0[0:4] = b'\0'*4
c2 = zlib.crc32(bytes(p0)); c2 = zlib.crc32(f[1088:1088+uncomp-1024], c2)
print(f"  payload crc: stored={pcrc:#010x} calc={c2:#010x} {'OK' if c2==pcrc else 'FAIL'}")

et, o_pay, ln = next(e for e in entries if e[0] == 4)
blob = f[1088+o_pay : 1088+o_pay+ln]
assert ln == 496, "partinfo length != sizeof(entry_info)"
names = [blob[i*16:(i+1)*16].split(b'\0')[0].decode() for i in range(31)]
print(f"partinfo block @file 0x{1088+o_pay:x} (496B):")
print(" ", [x for x in names if x])
print(f"  names[i] 与 entry[i] 一一对应;最后一个有效槽位应自指 'partinfo'")
```

对样本文件运行输出:`header crc OK`、`payload crc OK`、partinfo 名单 `['ddrinfo','updater','boot','individual','eromfs','user_data','firmware','persistentmem','partinfo']`。

---

## 11. RE 定位提示(在 HCProgrammer.exe 中找什么)

1. **结构体尺寸常量**:64(header)、1024/0x400(payload_header)、32(entry)、496/0x1F0(entry_info)、31(entry 上限)、16(name 槽宽)。反编译中按这些立即数锁定栈缓冲/堆分配。
2. **枚举分支**:entry_type 的 switch(0/1/2/3/4)、dev_type 的 switch(0–6);partinfo 分支应表现为"整块拷贝 + 16 字节步长截断字符串 + 填 UI 列表"。
3. **partinfo 过滤特征**:`entry_type==4 && upgrade_enable==0 && offset_in_dev==0xFFFFFFFF` 的组合判断,或等价位测试。
4. **CRC 位置**:zlib crc32 表(反射多项式 0xEDB88320 特征)调用前有"读 4 字节 crc → 写 0 回缓冲"动作(§6 清零校验模式);分块大小设备端为 0x10000。
5. **错误码**:-10~-17(0xFFFFFFF6~0xFFFFFFEF)作为返回值/对话框映射。
6. **机型比对**:16 字节 memcmp + `"product check failed"` 类字符串撞库。
7. **共享定义**:HCProgrammer 与生成器同厂商、几乎肯定共用 `hcfota.h` 结构体;若手头有生成器 `HCFota_Generator.pdb`(随 SDK 分发,见 §13),可先提取符号/类型再映射到 HCProgrammer。
8. **UI 语义**:partinfo 只是显示层名字表,HCProgrammer 的分区列表应直接来自 `names[i]`;烧写动作只依赖 `entry[i]` 的 normal 条目(erase_length、offset_in_dev、payload 区间)。

---

## 12. 设备端消费行为摘要(逆向对照)

设备端库 `hcfota.c` 的处理模式,HCProgrammer 交互行为应与之对齐:

- 解析流程:读 64B header → CRC 校验(§6)→ 读 1024B payload_header → 遍历 `entry_number` 个条目 → `entry_type==NORMAL` 写 flash、`REMAP` 重映射;`DDRINFO`/`UPDATER`/`PARTINFO` 为特殊类型,不参与 flash 写入(PARTINFO 对设备端亦无用途,纯属给 PC 工具的注释)。
- 进度上报:`HCFOTA_REPORT_EVENT_DOWNLOAD_PROGRESS` / `UPGRADE_PROGRESS`。
- persistentmem:`ignore_version_update=1` 表示增量更新数据、不清空。

## 13. 事实来源存档(仅供人工溯源,阅读本文档无需访问)

| 事实 | 来源(厂商 SDK 内路径) |
| --- | --- |
| 全部结构体/枚举定义 | `components/hcfota/source/hcfota.h` |
| 打包逻辑(记账顺序/persistentmem 挪位/partinfo 创建/CRC/命名) | `build/tools/fdt/HCFota_Generator.c`(约 1670 行) |
| 设备端解析与校验 | `components/hcfota/source/hcfota.c` |
| 打包调用与产物布局 | `board/hc16xx/common/post-build.sh`(hc17xx 同构) |
| 分区表数据源 | `board/hc16xx/common/dts/systech-d3000-common.dtsi` |
| 打包器/工具二进制 | `build/tools/HCProgrammer.exe`(11.9MB PE)、`build/tools/HCFota_Generator.exe` + `.pdb` |
| 验证样本 | 某 treadmill 工程编译产物 `images/for-debug/HCFOTA.bin`(15224441 字节) |

本文档所有十六进制值与 CRC 均从真实产物实测,并通过 §10 脚本复现;若读者拿到不同工程的 HCFOTA.bin,格式不变,仅条目数/名字/偏移随该工程分区表变化。
