import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getVersion } from "@tauri-apps/api/app";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open, save } from "@tauri-apps/plugin-dialog";

/** A dongle row as returned by the `list_devices` command. */
export interface DeviceRow {
  /** Transport to use for reopening: `driver` or `libusb`. */
  kind: "driver" | "libusb";
  /** Reopen identity (symlink for driver devices, `bus:addr` otherwise). */
  id: string;
  /** Human-readable transport label. */
  label: string;
  serial: string | null;
}

/** One log line. */
export interface LogLine {
  /** Timestamp HH:MM:SS.mmm (client-side, at append time). */
  time: string;
  /** Origin of the line: `watcher` or a device id. */
  source: string;
  /** Severity tag. */
  level: "ok" | "info" | "warn" | "dbg" | "err";
  message: string;
}

/** Firmware facts from the `firmware_info` command. */
interface FirmwareInfo {
  size: number;
  crc: number;
  container: boolean;
  ddrinfo: number | null;
  mtime_unix: number | null;
  version_raw: number;
  product: string;
  compress_type: number;
  ignore_version_check: number;
  ignore_version_update: number;
  payload_size: number;
}

/** hcfota_header 的 version word → vMAJ.MIN.REV(与设备端 printf 口径一致)。 */
const fmtVersion = (v: number): string =>
  `v${(v >> 16) & 0xff}.${(v >> 8) & 0xff}.${v & 0xff}`;

/** 从厂商驱动 symlink 提取简短设备名(烧录器 #实例尾号)。 */
const shortDeviceName = (id: string, kind: string): string => {
  if (kind !== "driver") {
    return id;
  }
  const m = id.match(/#([\w&]+)#/i);
  const inst = m ? m[1] : "";
  const tail = inst.split("&").pop() ?? "?";
  return `烧录器 #${tail}`;
};

/** Payload shape of the backend `flash://event` / `device://held` events. */
interface FlashEventPayload {
  device: string;
  kind: string;
  message: string;
  percent: number | null;
  level: "Ok" | "Info" | "Warn" | "Debug" | "Err";
}

const EVENT_NAME = "flash://event";
const HELD_EVENT_NAME = "device://held";

const LEVEL_TAG: Record<LogLine["level"], string> = {
  ok: "成功",
  info: "信息",
  warn: "警告",
  dbg: "调试",
  err: "失败",
};

/** Levels shown for each filter choice; dbg is hidden unless "全部". */
const LEVEL_ORDER: Record<LogLine["level"], number> = { dbg: 0, info: 1, warn: 2, err: 3, ok: 1 };

const now = (): string => {
  const d = new Date();
  const p = (n: number, w = 2): string => String(n).padStart(w, "0");
  return `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}.${p(d.getMilliseconds(), 3)}`;
};

const fmtSize = (n: number): string =>
  n >= 1024 * 1024 ? `${(n / 1024 / 1024).toFixed(1)} MiB` : `${(n / 1024).toFixed(1)} KiB`;

const fmtTime = (unix: number | null): string => {
  if (unix === null) return "—";
  const d = new Date(unix * 1000);
  const p = (n: number): string => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
};

export function App() {
  const [devices, setDevices] = useState<DeviceRow[]>([]);
  const [firmwarePath, setFirmwarePath] = useState<string | null>(null);
  const [firmwareName, setFirmwareName] = useState<string>("");
  const [fwInfo, setFwInfo] = useState<FirmwareInfo | null>(null);
  const [busy, setBusy] = useState<Set<string>>(new Set());
  const [progress, setProgress] = useState<Map<string, number>>(new Map());
  const [logs, setLogs] = useState<LogLine[]>([]);
  const [deviceFilter, setDeviceFilter] = useState<string>("all");
  // 默认"信息"级:调试级(diag/probe/verify 等)默认隐藏,选"调试(全部)"可见
  const [levelFilter, setLevelFilter] = useState<"all" | "info" | "warn">("info");
  const [autoScroll, setAutoScroll] = useState<boolean>(true);
  const [copied, setCopied] = useState<boolean>(false);
  const [dragOver, setDragOver] = useState<boolean>(false);
  const [appVersion, setAppVersion] = useState<string>("");
  const logRef = useRef<HTMLDivElement>(null);

  const appendLog = useCallback((line: LogLine) => {
    setLogs((prev) => [...prev.slice(-2000), line]);
    // 全量落盘:文件记录全部级别,不受 UI 过滤影响(非关键路径,失败静默)
    void invoke("append_log_file", {
      text: `[${line.time}] [${line.source}] [${LEVEL_TAG[line.level]}] ${line.message}`,
    }).catch(() => undefined);
  }, []);

  // 启动日志:程序版本 + 日志文件位置(排在日志最前)
  useEffect(() => {
    getVersion()
      .then((v) => {
        setAppVersion(v);
        appendLog({
          time: now(),
          source: "app",
          level: "info",
          message: `HCFlasher v${v} 启动(${fmtTime(Date.now() / 1000)})`,
        });
        invoke<string>("log_file_path")
          .then((p) =>
            appendLog({
              time: now(),
              source: "app",
              level: "dbg",
              message: `日志文件: ${p}(全部级别落盘,16MB 轮转)`,
            }),
          )
          .catch(() => undefined);
      })
      .catch(() => setAppVersion("dev"));
  }, [appendLog]);

  const refresh = useCallback(async () => {
    try {
      const rows = await invoke<DeviceRow[]>("list_devices");
      setDevices(rows);
    } catch (e) {
      appendLog({
        time: now(),
        source: "watcher",
        level: "err",
        message: `枚举设备失败: ${String(e)}`,
      });
    }
  }, [appendLog]);

  const loadFirmware = useCallback(
    (path: string) => {
      setFirmwarePath(path);
      setFirmwareName(path.split(/[\\/]/).pop() ?? path);
      void invoke<FirmwareInfo>("firmware_info", { path })
        .then((info) => {
          setFwInfo(info);
          appendLog({ time: now(), source: "firmware", level: "info", message: "Firmware Info:" });
          appendLog({ time: now(), source: "firmware", level: "info", message: `Version          : ${fmtVersion(info.version_raw)}` });
          appendLog({ time: now(), source: "firmware", level: "info", message: `Product          : ${info.product || "—"}` });
          appendLog({ time: now(), source: "firmware", level: "info", message: `Version Check    : ${info.ignore_version_check !== 0 ? "Disabled" : "Enabled"}` });
          appendLog({ time: now(), source: "firmware", level: "info", message: `Sysdata Update   : ${info.ignore_version_update !== 0 ? "Disabled" : "Enabled"}` });
          appendLog({ time: now(), source: "firmware", level: "dbg", message: `Size ${info.size} B · CRC 0x${info.crc.toString(16).toUpperCase().padStart(8, "0")} · payload ${info.payload_size} B · compress ${info.compress_type}` });
        })
        .catch(() => setFwInfo(null));
    },
    [],
  );

  const pickFirmware = useCallback(async () => {
    const picked = await open({
      title: "选择固件 (HCFOTA)",
      filters: [
        { name: "固件", extensions: ["bin", "ota", "fota", "hcfota"] },
        { name: "所有文件", extensions: ["*"] },
      ],
      multiple: false,
    });
    if (typeof picked === "string") {
      loadFirmware(picked);
    }
  }, [loadFirmware]);

  // 拖入固件文件(Tauri 原生拖放事件)
  useEffect(() => {
    const promise = getCurrentWebview().onDragDropEvent((event) => {
      if (event.payload.type === "over") {
        setDragOver(true);
      } else if (event.payload.type === "leave") {
        setDragOver(false);
      } else if (event.payload.type === "drop") {
        setDragOver(false);
        const first = event.payload.paths[0];
        if (first) {
          loadFirmware(first);
          appendLog({
            time: now(),
            source: "firmware",
            level: "info",
            message: `固件已载入: ${first}`,
          });
        }
      }
    });
    return () => {
      void promise.then((fn) => fn());
    };
  }, [appendLog, loadFirmware]);

  useEffect(() => {
    void refresh();
    const unlisteners: Promise<UnlistenFn>[] = [
      listen<FlashEventPayload>(HELD_EVENT_NAME, (e) => {
        appendLog({
          time: now(),
          source: "watcher",
          level: "ok",
          message: e.payload.message,
        });
        void refresh();
      }),
      listen<FlashEventPayload>(EVENT_NAME, (e) => {
        const p = e.payload;
        const level: LogLine["level"] =
          p.level === "Ok" ? "ok"
          : p.level === "Warn" ? "warn"
          : p.level === "Debug" ? "dbg"
          : p.level === "Err" ? "err"
          : "info";
        appendLog({ time: now(), source: p.device, level, message: p.message });
        const pct = p.percent;
        if (pct !== null) {
          setProgress((prev) => new Map(prev).set(p.device, pct));
        }
        if (p.kind === "finished" || p.kind === "failed") {
          setBusy((prev) => {
            const next = new Set(prev);
            next.delete(p.device);
            return next;
          });
        }
      }),
    ];
    const reap = setInterval(() => {
      void invoke("reap_jobs").catch(() => undefined);
    }, 2000);
    // 自动扫描:抓住 dongle 上电/复位后的短暂枚举窗口
    const scan = setInterval(() => {
      void refresh();
    }, 1000);
    return () => {
      void Promise.all(unlisteners.map((p) => p.then((fn) => fn())));
      clearInterval(reap);
      clearInterval(scan);
    };
  }, [appendLog, refresh]);

  // 自动滚动
  useEffect(() => {
    if (autoScroll) {
      logRef.current?.scrollTo({ top: logRef.current.scrollHeight });
    }
  }, [logs, autoScroll]);

  const visibleLogs = useMemo(() => {
    return logs.filter((l) => {
      if (deviceFilter !== "all" && l.source !== deviceFilter) {
        return false;
      }
      if (levelFilter === "warn") {
        return LEVEL_ORDER[l.level] >= LEVEL_ORDER.warn;
      }
      if (levelFilter === "info") {
        return LEVEL_ORDER[l.level] >= LEVEL_ORDER.info;
      }
      return true;
    });
  }, [logs, deviceFilter, levelFilter]);

  const logText = useMemo(
    () =>
      visibleLogs
        .map((l) => `[${l.time}] [${l.source}] [${LEVEL_TAG[l.level]}] ${l.message}`)
        .join("\n"),
    [visibleLogs],
  );

  const copyLogs = useCallback(() => {
    void navigator.clipboard
      .writeText(logText)
      .then(() => {
        setCopied(true);
        setTimeout(() => setCopied(false), 1500);
      })
      .catch(() => undefined);
  }, [logText]);

  const exportLogs = useCallback(async () => {
    const path = await save({
      title: "导出日志",
      defaultPath: `hcflasher-${new Date().toISOString().slice(0, 19).replace(/[T:]/g, "-")}.log`,
      filters: [{ name: "日志", extensions: ["log", "txt"] }],
    });
    if (path) {
      await invoke("export_log", { path, content: logText });
      appendLog({
        time: now(),
        source: "log",
        level: "info",
        message: `日志已导出到 ${path}`,
      });
    }
  }, [appendLog, logText]);

  const startFlash = useCallback(
    (d: DeviceRow) => {
      if (!firmwarePath) {
        appendLog({
          time: now(),
          source: d.id,
          level: "warn",
          message: "请先选择固件文件",
        });
        return;
      }
      const key = d.id;
      setBusy((prev) => new Set(prev).add(key));
      setProgress((prev) => new Map(prev).set(key, 0));
      appendLog({
        time: now(),
        source: key,
        level: "info",
        message: "用户点击\"开始烧写\" · 打开设备并启动 FOTA 流程",
      });
      void invoke<string>("flash_device", {
        kind: d.kind,
        id: d.id,
        firmwarePath,
      }).catch((e) => {
        appendLog({
          time: now(),
          source: key,
          level: "err",
          message: `启动烧写失败: ${String(e)}`,
        });
        setBusy((prev) => {
          const next = new Set(prev);
          next.delete(key);
          return next;
        });
      });
    },
    [appendLog, firmwarePath],
  );

  const startAll = useCallback(() => {
    devices.filter((d) => !busy.has(d.id)).forEach(startFlash);
  }, [busy, devices, startFlash]);

  const anyIdleDevice = devices.some((d) => !busy.has(d.id));

  return (
    <div className="shell">
      <header className="topbar">
        <div className="brand">
          <div className="logo">HC</div>
          <div>
            <h1>
              HCFlasher
              <span className="ver">v{appVersion || "…"}</span>
            </h1>
            <p>HiChip HC15xx / HC16xx · FOTA 烧录 · USB</p>
          </div>
        </div>
        <div className="top-right">
          <div className="stat-pill">
            <span className={`dot ${devices.length === 0 ? "off" : ""}`} />
            {devices.length === 0
              ? "未发现设备"
              : `${devices.length} 台设备 · ${devices.length - busy.size} 台空闲`}
          </div>
          <button className="btn small" onClick={() => void refresh()}>
            刷新设备
          </button>
          <button
            className="btn small"
            onClick={() => {
              void invoke("run_diag").catch(() => undefined);
              appendLog({
                time: now(),
                source: "diag",
                level: "info",
                message: "开始注册表诊断…",
              });
            }}
          >
            诊断
          </button>
        </div>
      </header>

      <div className="main">
        <div className="col">
          {/* 固件 */}
          <section className="card">
            <div className="card-title">
              固件 <span className="hint">支持拖入文件</span>
            </div>
            <div
              className={`fw-drop ${dragOver ? "over" : ""}`}
              onClick={() => void pickFirmware()}
            >
              {firmwarePath ? (
                <>
                  <div className="big">{firmwareName}</div>
                  已加载 · 点击更换
                </>
              ) : (
                <>
                  <div className="big">点击选择固件文件</div>
                  或把 .bin 直接拖到这里
                </>
              )}
            </div>
            {fwInfo && (
              <div className="fw-info">
                <div className="row">
                  <span className="k">大小</span>
                  <span className="v mono">
                    {fwInfo.size.toLocaleString()} B ({fmtSize(fwInfo.size)})
                  </span>
                </div>
                <div className="row">
                  <span className="k">CRC32 (自动修复)</span>
                  <span className="v mono">0x{fwInfo.crc.toString(16).toUpperCase().padStart(8, "0")}</span>
                </div>
                <div className="row">
                  <span className="k">容器格式</span>
                  <span className="v mono">{fwInfo.container ? "0x5A5AA5A5 分区容器" : "raw 镜像"}</span>
                </div>
                <div className="row">
                  <span className="k">ddrinfo 脚本</span>
                  <span className="v mono">
                    {fwInfo.ddrinfo !== null ? `@ 0x${fwInfo.ddrinfo.toString(16).padStart(8, "0")} ✓` : "未找到"}
                  </span>
                </div>
                <div className="row">
                  <span className="k">Version</span>
                  <span className="v mono">{fmtVersion(fwInfo.version_raw)}</span>
                </div>
                <div className="row">
                  <span className="k">Product</span>
                  <span className="v">{fwInfo.product || "—"}</span>
                </div>
                <div className="row">
                  <span className="k">Version Check</span>
                  <span className="v">{fwInfo.ignore_version_check !== 0 ? "Disabled" : "Enabled"}</span>
                </div>
                <div className="row">
                  <span className="k">Sysdata Update</span>
                  <span className="v">{fwInfo.ignore_version_update !== 0 ? "Disabled" : "Enabled"}</span>
                </div>
                <div className="row">
                  <span className="k">修改时间</span>
                  <span className="v">{fmtTime(fwInfo.mtime_unix)}</span>
                </div>
              </div>
            )}
            <button
              className="btn primary"
              disabled={!firmwarePath || !anyIdleDevice}
              onClick={startAll}
            >
              ▶ 全部开始
            </button>
          </section>

          {/* 设备 */}
          <section className="card devcard">
            <div className="card-title">
              设备 <span className="hint">点击选中</span>
            </div>
            {devices.length === 0 ? (
              <div className="empty">
                未发现 HCProgrammer USB 烧录器。
                <br />
                支持:VID_6871&amp;PID_1700 或 VID_1CBE&amp;PID_0005
                <br />
                (需已装 HiChip16xxUSB 驱动)。连接后按复位,
                <br />
                程序会在枚举窗口内自动抢占并持有设备。
              </div>
            ) : (
              <div className="dev-list">
                {devices
                  .filter((d) => d.kind === "driver" || !devices.some((x) => x.kind === "driver"))
                  .map((d) => {
                  const key = d.id;
                  const isBusy = busy.has(key);
                  const pct = progress.get(key) ?? 0;
                  const badgeCls = isBusy ? "busy" : d.kind === "driver" ? "held" : "idle";
                  const badgeText = isBusy ? "烧写中" : d.kind === "driver" ? "已抢占" : "就绪";
                  return (
                    <div className="dev" key={key}>
                      <div className="head">
                        <span className="name" title={key}>
                          {shortDeviceName(key, d.kind)}
                        </span>
                        <span className={`badge ${badgeCls}`}>{badgeText}</span>
                      </div>
                      <div className="sub">
                        {d.label}
                        {d.serial ? ` · SN ${d.serial}` : ""}
                      </div>
                      <div className="track">
                        <div className="fill" style={{ width: `${pct}%` }} />
                      </div>
                      <div className="foot">
                        <span className="pct">{pct}%</span>
                        <div className="dev-btns">
                          <button
                            className="btn small"
                            disabled={isBusy || !firmwarePath}
                            onClick={() => startFlash(d)}
                          >
                            开始烧写
                          </button>
                          <button
                            className="btn small"
                            disabled={isBusy}
                            onClick={() => {
                              setBusy((prev) => new Set(prev).add(key));
                              void invoke("snapshot_ddr", { kind: d.kind, id: d.id })
                                .catch((e) => {
                                  appendLog({
                                    time: now(),
                                    source: key,
                                    level: "err",
                                    message: `快照失败: ${String(e)}`,
                                  });
                                })
                                .finally(() => {
                                  setBusy((prev) => {
                                    const next = new Set(prev);
                                    next.delete(key);
                                    return next;
                                  });
                                });
                            }}
                          >
                            DDR 快照
                          </button>
                        </div>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </section>
        </div>

        {/* 日志 */}
        <section className="card logcard">
          <div className="card-title">
            日志
            <div className="log-tools">
              <select
                value={deviceFilter}
                onChange={(e) => setDeviceFilter(e.target.value)}
              >
                <option value="all">全部设备</option>
                {devices.map((d) => (
                  <option key={d.id} value={d.id}>
                    {shortDeviceName(d.id, d.kind)}
                  </option>
                ))}
              </select>
              <select
                value={levelFilter}
                onChange={(e) => setLevelFilter(e.target.value as "all" | "info" | "warn")}
              >
                <option value="all">级别: 调试(全部)</option>
                <option value="info">级别: 信息+</option>
                <option value="warn">级别: 警告+</option>
              </select>
              <button
                className="btn small"
                onClick={() => setAutoScroll((v) => !v)}
                title="自动滚动到底部"
              >
                自动滚动 {autoScroll ? "✓" : "✗"}
              </button>
              <button className="btn small" onClick={copyLogs}>
                {copied ? "已复制 ✓" : "复制全部"}
              </button>
              <button className="btn small" onClick={() => void exportLogs()}>
                导出 .log
              </button>
              <button className="btn small" onClick={() => setLogs([])}>
                清空
              </button>
            </div>
          </div>
          <div className="logwrap" ref={logRef}>
            {visibleLogs.length === 0 ? (
              <div className="log-empty">等待事件… 日志支持选中复制,可用"复制全部/导出"存档</div>
            ) : (
              visibleLogs.map((l, i) => (
                <div className={`ln ${l.level === "err" ? "err-line" : ""}`} key={i}>
                  <span className="t">{l.time}</span>
                  <span className="d" title={l.source}>
                    {shortDeviceName(l.source, l.source.startsWith("\\\\?\\") ? "driver" : l.source)}
                  </span>
                  <span className={`lv ${l.level}`}>{LEVEL_TAG[l.level]}</span>
                  <span className="m">{l.message}</span>
                </div>
              ))
            )}
          </div>
        </section>
      </div>
    </div>
  );
}
