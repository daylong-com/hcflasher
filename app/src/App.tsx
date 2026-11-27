import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";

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

/** One line of the flashing log. */
export interface LogLine {
  time: string;
  device: string;
  kind: string;
  message: string;
}

const EVENT_NAME = "flash://event";

/** Payload shape of the backend `flash://event` window event. */
interface FlashEventPayload {
  device: string;
  kind: string;
  message: string;
  percent: number | null;
}

const deviceKey = (d: DeviceRow): string => d.id;

const kindClass = (kind: string): string => {
  switch (kind) {
    case "failed":
      return "err";
    case "finished":
      return "ok";
    case "chip":
    case "ddr":
    case "updater":
    case "alive":
      return "info";
    default:
      return "dim";
  }
};

const now = (): string => {
  const d = new Date();
  const p = (n: number, w = 2): string => String(n).padStart(w, "0");
  return `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
};

export function App() {
  const [devices, setDevices] = useState<DeviceRow[]>([]);
  const [firmwarePath, setFirmwarePath] = useState<string | null>(null);
  const [firmwareName, setFirmwareName] = useState<string>("");
  const [firmwareSize, setFirmwareSize] = useState<number | null>(null);
  const [busy, setBusy] = useState<Set<string>>(new Set());
  const [progress, setProgress] = useState<Map<string, number>>(new Map());
  const [logs, setLogs] = useState<LogLine[]>([]);
  const logRef = useRef<HTMLDivElement>(null);

  const appendLog = useCallback((line: LogLine) => {
    setLogs((prev) => [...prev.slice(-500), line]);
  }, []);

  const refresh = useCallback(async () => {
    try {
      const rows = await invoke<DeviceRow[]>("list_devices");
      setDevices(rows);
    } catch (e) {
      appendLog({
        time: now(),
        device: "-",
        kind: "failed",
        message: `枚举设备失败: ${String(e)}`,
      });
    }
  }, [appendLog]);

  useEffect(() => {
    void refresh();
    let unlisten: UnlistenFn | null = null;
    let unlistenHeld: UnlistenFn | null = null;
    let stop = false;
    // 后台抢占到设备 → 立即刷新设备列表(不等 1s 轮询)
    void listen<FlashEventPayload>("device://held", (e) => {
      appendLog({
        time: now(),
        device: e.payload.device,
        kind: "held",
        message: e.payload.message,
      });
      void refresh();
    }).then((fn) => {
      if (stop) {
        fn();
      } else {
        unlistenHeld = fn;
      }
    });
    void listen<FlashEventPayload>(EVENT_NAME, (e) => {
      const p = e.payload;
      appendLog({
        time: now(),
        device: p.device,
        kind: p.kind,
        message: p.message,
      });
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
        if (p.kind === "finished") {
          setProgress((prev) => new Map(prev).set(p.device, 100));
        }
      }
    }).then((fn) => {
      if (stop) {
        fn();
      } else {
        unlisten = fn;
      }
    });
    const reap = setInterval(() => {
      void invoke("reap_jobs").catch(() => undefined);
    }, 2000);
    // 自动扫描:每秒枚举一次,抓住 dongle 上电/复位时的短暂枚举窗口
    // (复刻原版"点复位即识别"的体验),保持设备列表常新。
    const scan = setInterval(() => {
      void refresh();
    }, 1000);
    return () => {
      stop = true;
      unlisten?.();
      unlistenHeld?.();
      clearInterval(reap);
      clearInterval(scan);
    };
  }, [appendLog, refresh]);

  useEffect(() => {
    logRef.current?.scrollTo({ top: logRef.current.scrollHeight });
  }, [logs]);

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
      setFirmwarePath(picked);
      setFirmwareName(picked.split(/[\\/]/).pop() ?? picked);
      try {
        const size = await invoke<number>("firmware_size", { path: picked });
        setFirmwareSize(size);
      } catch {
        setFirmwareSize(null);
      }
    }
  }, []);

  const startFlash = useCallback(
    (d: DeviceRow) => {
      if (!firmwarePath) {
        appendLog({
          time: now(),
          device: d.id,
          kind: "failed",
          message: "请先选择固件文件",
        });
        return;
      }
      const key = d.id;
      setBusy((prev) => new Set(prev).add(key));
      setProgress((prev) => new Map(prev).set(key, 0));
      void invoke<string>("flash_device", {
        kind: d.kind,
        id: d.id,
        firmwarePath,
      }).catch((e) => {
        appendLog({
          time: now(),
          device: key,
          kind: "failed",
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

  return (
    <div className="shell">
      <header className="topbar">
        <div className="brand">
          <span className="logo">HC</span>
          <div>
            <h1>HCFlasher</h1>
            <p>HiChip HC15xx/HC16xx · FOTA 烧录</p>
          </div>
        </div>
        <div className="topbar-actions">
          <span className="conn-hint">{devices.length} 台设备</span>
          <button className="btn ghost" onClick={() => void refresh()}>
            刷新设备
          </button>
        </div>
      </header>

      <main className="content">
        <section className="panel firmware">
          <h2>固件</h2>
          <button className="btn primary" onClick={() => void pickFirmware()}>
            选择固件文件
          </button>
          <div className="fw-meta">
            {firmwarePath ? (
              <>
                <div className="fw-name">{firmwareName}</div>
                <div className="fw-sub">
                  {firmwareSize !== null
                    ? `${(firmwareSize / 1024).toFixed(1)} KiB · CRC 由核心自动校验修复`
                    : "已选择"}
                </div>
              </>
            ) : (
              <div className="fw-sub">尚未选择固件</div>
            )}
          </div>
        </section>

        <section className="panel devices">
          <h2>设备</h2>
          {devices.length === 0 ? (
            <div className="empty">
              未发现 HCProgrammer USB 烧录器。
              <br />
              支持的设备身份:VID_6871&amp;PID_1700 或 VID_1CBE&amp;PID_0005
              (需已装 HiChip16xxUSB 驱动)。
              <br />
              请连接烧录器后点击"刷新设备"。
            </div>
          ) : (
            <div className="device-grid">
              {devices.map((d) => {
                const key = deviceKey(d);
                const isBusy = busy.has(key);
                const pct = progress.get(key) ?? 0;
                return (
                  <div className="device-card" key={key}>
                    <div className="device-head">
                      <span className="device-id">#{key}</span>
                      <span className="device-serial">{d.label}</span>
                      <span className={`device-state ${isBusy ? "busy" : "idle"}`}>
                        {isBusy ? "烧写中" : "就绪"}
                      </span>
                    </div>
                    <div className="progress-track">
                      <div className="progress-fill" style={{ width: `${pct}%` }} />
                    </div>
                    <div className="device-foot">
                      <span className="pct">{pct}%</span>
                      <button
                        className="btn small"
                        disabled={isBusy || !firmwarePath}
                        onClick={() => startFlash(d)}
                      >
                        开始烧写
                      </button>
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </section>
      </main>

      <section className="logpanel">
        <div className="log-head">
          <h2>日志</h2>
          <button className="btn ghost small" onClick={() => setLogs([])}>
            清空
          </button>
        </div>
        <div className="log-scroll" ref={logRef}>
          {logs.length === 0 ? (
            <div className="log-empty">等待事件…</div>
          ) : (
            logs.map((l, i) => (
              <div className="log-line" key={i}>
                <span className="log-time">{l.time}</span>
                <span className="log-dev">{l.device}</span>
                <span className={`log-msg ${kindClass(l.kind)}`}>{l.message}</span>
              </div>
            ))
          )}
        </div>
      </section>
    </div>
  );
}
