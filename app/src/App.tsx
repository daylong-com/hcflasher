import { Fragment, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { emit, listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getVersion } from "@tauri-apps/api/app";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import {
  WebviewWindow,
  getAllWebviewWindows,
  getCurrentWebviewWindow,
} from "@tauri-apps/api/webviewWindow";
import { ask, open } from "@tauri-apps/plugin-dialog";

/** A dongle row as returned by the `list_devices` command. */
export interface DeviceRow {
  /** Reopen identity (symlink). Also the event `device` field / progress key. */
  id: string;
  /** Human-readable label, e.g. `HC16xx 烧录器 #1`. */
  label: string;
  serial: string | null;
}

/** One log line. */
export interface LogLine {
  /** Timestamp HH:MM:SS.mmm (client-side, at append time). */
  time: string;
  /** Origin of the line: `app` / `watcher` / `设置` / `firmware` / `diag` / a device id. */
  source: string;
  /** Severity tag. */
  level: "ok" | "info" | "warn" | "dbg" | "err";
  message: string;
}

/** Snapshot entry shared with the popout log window via `window.__LOG_SNAPSHOT`. */
interface LogSnapshot {
  t: string;
  lv: LogLine["level"];
  src: string;
  msg: string;
}

/** Partition entry from `firmware_info` (type=normal entries only). */
interface Partition {
  name: string;
  size: number;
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
  partitions: Partition[];
}

/** Watcher settings persisted in the backend (`get_watcher_cfg` / `set_watcher_cfg`). */
interface WatcherCfg {
  autoStart: boolean;
  delaySecs: number;
  forbidConnect: boolean;
  /** 烧写成功提示音(默认开)。 */
  soundOn: boolean;
}

/** hcfota_header 的 version word → vMAJ.MIN.REV(与设备端 printf 口径一致)。 */
const fmtVersion = (v: number): string =>
  `v${(v >> 16) & 0xff}.${(v >> 8) & 0xff}.${v & 0xff}`;

/** 未在设备列表中的 id(如日志里的历史 symlink)按驱动 symlink 规则提取短名。 */
const shortDeviceName = (id: string, names: Map<string, string>): string => {
  const hit = names.get(id);
  if (hit) return hit;
  const m = id.match(/#([^#]+)#/i);
  if (m) return `烧录器 #${m[1].split("&").pop() ?? m[1]}`;
  return id;
};

/** Payload shape of the backend `flash://event` / `device://held` events. */
interface FlashEventPayload {
  device: string;
  kind: string;
  message: string;
  /** 当前阶段百分比(FotaWriteProgress→写入固件% / Progress→烧写闪存% / Finished 成功→100 / 其余 null)。 */
  percent: number | null;
  /** 烧录管线阶段 0-6;null = 与阶段无关的事件。 */
  phase: number | null;
  level: "Ok" | "Info" | "Warn" | "Debug" | "Err";
}

const EVENT_NAME = "flash://event";
const HELD_EVENT_NAME = "device://held";

/** 主窗口 → 独立日志窗口的整量快照事件。 */
const LOG_SNAPSHOT_EVENT = "log://snapshot";
/** 主窗口 → 独立日志窗口的单行追加事件。 */
const LOG_PUSH_EVENT = "log://push";
/** 独立日志窗口 → 主窗口:监听就绪,请求回放快照(防竞态双保险)。 */
const LOG_SYNC_EVENT = "log://snapshot-request";
/** 独立日志窗口的 Tauri label。 */
const LOG_WIN_LABEL = "hcflasher-log";

const LEVEL_TAG: Record<LogLine["level"], string> = {
  ok: "成功",
  info: "信息",
  warn: "警告",
  dbg: "调试",
  err: "失败",
};

/** Levels shown for each filter choice; dbg is hidden unless "调试(全部)". */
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

const clampDelay = (n: number): number => Math.min(60, Math.max(1, Math.round(Number(n) || 3)));

/** 独立日志窗口读取的全局快照(主窗口每次 appendLog 更新)。 */
const snapWin = window as unknown as { __LOG_SNAPSHOT?: LogSnapshot[] };
if (!snapWin.__LOG_SNAPSHOT) snapWin.__LOG_SNAPSHOT = [];

const fallbackCopy = (text: string, done: () => void): void => {
  const ta = document.createElement("textarea");
  ta.value = text;
  document.body.appendChild(ta);
  ta.select();
  try {
    document.execCommand("copy");
    done();
  } catch {
    /* ignore */
  }
  ta.remove();
};

/** 底部管线七阶段(由后端事件的 phase 字段直接驱动,不再按 NOR 进度猜)。 */
const PHASE_NAMES = [
  "建立会话",
  "初始化内存",
  "写入烧录程序",
  "写入固件",
  "启动烧录程序",
  "烧写闪存",
  "完成",
] as const;
const phaseName = (ph: number): string =>
  PHASE_NAMES[Math.min(PHASE_NAMES.length - 1, Math.max(0, Math.round(ph)))];

/** 每设备烧录阶段状态(per jobKey):phase 为管线阶段序号,pct 为该阶段内百分比。 */
interface JobPhase {
  phase: number;
  pct: number | null;
}

/** 芯片插画(viewBox 裁到内容框,默认窗口 ~325 宽,流式缩放)。 */
const CHIP_SVG = (
  <svg width="350" height="259" viewBox="50 16 370 274">
    <path
      d="M64 34 C 150 20, 240 30, 268 92"
      fill="none"
      stroke="var(--orange)"
      strokeWidth="1.6"
      strokeDasharray="5 6"
      opacity=".85"
    />
    <rect x="58" y="28" width="12" height="12" rx="2" fill="var(--orange)" />
    <polygon points="92,168 252,248 252,282 92,202" fill="#1B1E23" />
    <polygon points="252,248 412,168 412,202 252,282" fill="#14161A" />
    <polygon points="252,88 412,168 252,248 92,168" fill="#23262C" />
    <polygon points="252,88 412,168 252,248 92,168" fill="none" stroke="#33373E" strokeWidth="1.2" />
    <g fill="#0F1114">
      <polygon points="112,180 121,184.5 121,200 112,195.5" />
      <polygon points="140,196 149,200.5 149,216 140,211.5" />
      <polygon points="168,212 177,216.5 177,232 168,227.5" />
      <polygon points="196,228 205,232.5 205,248 196,243.5" />
      <polygon points="224,244 233,248.5 233,264 224,259.5" />
      <polygon points="284,244 275,239.5 275,225 284,229.5" />
      <polygon points="312,228 303,223.5 303,209 312,213.5" />
      <polygon points="340,212 331,207.5 331,193 340,197.5" />
      <polygon points="368,196 359,191.5 359,177 368,181.5" />
      <polygon points="396,180 387,175.5 387,161 396,165.5" />
    </g>
    <g transform="translate(252,172) rotate(26.565) skewX(-26.565)">
      <text
        x="0"
        y="0"
        textAnchor="middle"
        fontFamily="Consolas,monospace"
        fontSize="21"
        fontWeight="700"
        fill="#C9CDD3"
        letterSpacing="2"
      >
        HC16xx
      </text>
    </g>
    <circle cx="118" cy="166" r="4" fill="none" stroke="#C9CDD3" strokeWidth="1.3" />
    <polygon points="252,88 412,168 252,248 92,168" fill="rgba(255,107,53,.06)" />
  </svg>
);

type DevStatus = "busy" | "ready" | "done" | "fail" | "blocked";

const STATUS_META: Record<DevStatus, { cls: string; text: string }> = {
  busy: { cls: "busy", text: "烧写中" },
  ready: { cls: "ready", text: "已就绪" },
  done: { cls: "done", text: "烧写成功" },
  fail: { cls: "fail", text: "失败" },
  blocked: { cls: "blocked", text: "连接已禁止" },
};

/** NOR 内存图配色(按分区序号循环分配)。 */
// 紫 #8A6CF0 对深色标签文字对比度 4.25:1 略低于 AA,移到末位(≥7 分区才用到)
const PART_PALETTE = ["#FF6B35", "#58C08A", "#E8A33D", "#5FA8D3", "#C9A0DC", "#7FC97F", "#8A6CF0"];

function pruneMap<T>(m: Map<string, T>, ids: Set<string>): Map<string, T> {
  let changed = false;
  const next = new Map<string, T>();
  m.forEach((v, k) => {
    if (ids.has(k)) next.set(k, v);
    else changed = true;
  });
  return changed ? next : m;
}

function pruneSet(s: Set<string>, ids: Set<string>): Set<string> {
  let changed = false;
  const next = new Set<string>();
  s.forEach((v) => {
    if (ids.has(v)) next.add(v);
    else changed = true;
  });
  return changed ? next : s;
}

export function App() {
  const [devices, setDevices] = useState<DeviceRow[]>([]);
  const [firmwarePath, setFirmwarePath] = useState<string | null>(null);
  const [firmwareName, setFirmwareName] = useState<string>("");
  const [fwInfo, setFwInfo] = useState<FirmwareInfo | null>(null);
  const [busy, setBusy] = useState<Set<string>>(new Set());
  const [phaseState, setPhaseState] = useState<Map<string, JobPhase>>(new Map());
  const [released, setReleased] = useState<Set<string>>(new Set());
  const [finState, setFinState] = useState<Map<string, "done" | "fail">>(new Map());
  const [finMsg, setFinMsg] = useState<Map<string, string>>(new Map());
  const [selected, setSelected] = useState<string | null>(null);
  const [stats, setStats] = useState<{ ok: number; fail: number }>({ ok: 0, fail: 0 });
  const [editStat, setEditStat] = useState<"ok" | "fail" | "total" | null>(null);
  const [editVal, setEditVal] = useState<string>("");
  const [tab, setTab] = useState<null | "behavior" | "part">(null);
  const [logOpen, setLogOpen] = useState<boolean>(false);
  const [watcherCfg, setWatcherCfg] = useState<WatcherCfg>({
    autoStart: false,
    delaySecs: 3,
    forbidConnect: false,
    soundOn: true,
  });
  const [delayEdit, setDelayEdit] = useState<string | null>(null);
  const [autoReset, setAutoReset] = useState<boolean>(true);
  const [partCtrl, setPartCtrl] = useState<boolean>(false);
  const [partChecked, setPartChecked] = useState<Record<string, boolean>>({});
  const [logs, setLogs] = useState<LogLine[]>([]);
  const [deviceFilter, setDeviceFilter] = useState<string>("all");
  // 级别梯子:调试(全部)/信息+/成功/警告+/失败,默认"信息+"(调试默认不可见)
  const [levelFilter, setLevelFilter] = useState<"all" | "info" | "ok" | "warn" | "err">("info");
  const [autoScroll, setAutoScroll] = useState<boolean>(true);
  const [copied, setCopied] = useState<boolean>(false);
  const [dragOver, setDragOver] = useState<boolean>(false);
  const [appVersion, setAppVersion] = useState<string>("");
  // 最大化布局(固件地图):宽 ≥1520;日志常驻底栏:高 ≥720 —— 两条件独立生效
  const [maxi, setMaxi] = useState<boolean>(false);
  const [logRes, setLogRes] = useState<boolean>(false);
  const [, setResizeTick] = useState<number>(0);
  // 空工位占位数(渲染后按 ws-row 实测高度回填,卡片高度由 CSS 锁死 72px)
  const [phCount, setPhCount] = useState<number>(2);
  const wsRowRef = useRef<HTMLDivElement>(null);
  const logRef = useRef<HTMLDivElement>(null);
  const namesRef = useRef<Map<string, string>>(new Map());
  const cfgRef = useRef<WatcherCfg>({ autoStart: false, delaySecs: 3, forbidConnect: false, soundOn: true });
  // 独立日志窗口创建中标志(防双击重复创建同 label 窗口)
  const logWinOpeningRef = useRef<boolean>(false);
  // 最近一次"解析成功"的固件选择(firmware_info 失败时回退用)
  const fwPathRef = useRef<string | null>(null);
  const fwNameRef = useRef<string>("");
  const fwVerRef = useRef<string>("");
  // 烧写起始时间(per 设备,CSV 耗时列);device://held 与终态时清除
  const startTimesRef = useRef<Map<string, number>>(new Map());
  // 启动恢复流程:持久化的跳过分区列表(firmware_info 到位后合并进 partChecked)
  const restoredSkipsRef = useRef<Set<string>>(new Set());
  const [configRestored, setConfigRestored] = useState<boolean>(false);
  // busy 的实时镜像(关窗保护 onCloseRequested 闭包用)
  const busyRef = useRef<Set<string>>(busy);
  busyRef.current = busy;

  // 双尺寸切换:matchMedia 驱动 .bench.maxi / .bench.log-res 类 + JSX 结构分支
  useEffect(() => {
    const wq = window.matchMedia("(min-width: 1520px)");
    const hq = window.matchMedia("(min-height: 720px)");
    const upd = (): void => {
      setMaxi(wq.matches);
      setLogRes(hq.matches);
    };
    const onResize = (): void => {
      upd();
      setResizeTick((t) => t + 1);
    };
    upd();
    wq.addEventListener("change", upd);
    hq.addEventListener("change", upd);
    window.addEventListener("resize", onResize);
    return () => {
      wq.removeEventListener("change", upd);
      hq.removeEventListener("change", upd);
      window.removeEventListener("resize", onResize);
    };
  }, []);

  const devNames = useMemo(() => {
    const m = new Map<string, string>();
    devices.forEach((d) => m.set(d.id, d.label));
    return m;
  }, [devices]);
  namesRef.current = devNames;
  // 事件监听器闭包里判断"设备是否已有终态"用的最新 finState
  const finStateRef = useRef<Map<string, "done" | "fail">>(new Map());
  finStateRef.current = finState;

  // 烧写成功提示音(Web Audio 双短音,无资源文件依赖)
  const playDoneSound = useCallback(() => {
    try {
      const Ctx =
        window.AudioContext ??
        (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
      if (!Ctx) return;
      const ctx = new Ctx();
      void ctx.resume().catch(() => undefined);
      const t0 = ctx.currentTime;
      [0, 0.18].forEach((dt) => {
        const osc = ctx.createOscillator();
        const gain = ctx.createGain();
        osc.frequency.value = 880;
        gain.gain.value = 0.12;
        osc.connect(gain);
        gain.connect(ctx.destination);
        osc.start(t0 + dt);
        osc.stop(t0 + dt + 0.12);
      });
      window.setTimeout(() => void ctx.close().catch(() => undefined), 700);
    } catch {
      /* 音频不可用时静默 */
    }
  }, []);

  // 烧写记录:一行 = 时间/设备/固件/结果/耗时/备注(exe 旁 CSV 追加)
  const recordRow = useCallback(
    (device: string, result: string, note: string) => {
      const start = startTimesRef.current.get(device);
      const duration = start ? ((Date.now() - start) / 1000).toFixed(1) : "";
      startTimesRef.current.delete(device);
      const firmware = `${fwNameRef.current}${fwVerRef.current ? ` ${fwVerRef.current}` : ""}`;
      void invoke("append_record_csv", {
        time: now(),
        device: shortDeviceName(device, namesRef.current),
        firmware,
        result,
        duration,
        note,
      }).catch(() => undefined);
    },
    [],
  );

  const appendLog = useCallback((line: LogLine) => {
    const snap = snapWin.__LOG_SNAPSHOT;
    if (snap) {
      snap.push({
        t: line.time,
        lv: line.level,
        src: shortDeviceName(line.source, namesRef.current),
        msg: line.message,
      });
      if (snap.length > 500) snap.splice(0, snap.length - 500);
    }
    setLogs((prev) => [...prev.slice(-2000), line]);
    // 全量落盘:文件记录全部级别,不受 UI 过滤影响(非关键路径,失败静默)
    void invoke("append_log_file", {
      text: `[${line.time}] [${line.source}] [${LEVEL_TAG[line.level]}] ${line.message}`,
    }).catch(() => undefined);
    // 同步到独立日志窗口(emit 到所有窗口;仅日志功能开启即快照非空时)
    if (snap && snap.length > 0) {
      void emit(LOG_PUSH_EVENT, {
        entry: { t: line.time, lv: line.level, msg: line.message },
      }).catch(() => undefined);
    }
  }, []);

  /** 向独立日志窗口整量回放快照(窗口创建后 / 子窗口请求同步时调用)。 */
  const emitLogSnapshot = useCallback(() => {
    void emit(LOG_SNAPSHOT_EVENT, { lines: [...(snapWin.__LOG_SNAPSHOT ?? [])] }).catch(
      () => undefined,
    );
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

  // 挂载时读取后端持久化的烧录行为配置
  useEffect(() => {
    invoke<WatcherCfg>("get_watcher_cfg")
      .then((c) => {
        const cfg: WatcherCfg = {
          autoStart: !!c.autoStart,
          delaySecs: clampDelay(c.delaySecs),
          forbidConnect: !!c.forbidConnect,
          soundOn: c.soundOn !== false,
        };
        cfgRef.current = cfg;
        setWatcherCfg(cfg);
      })
      .catch((e) =>
        appendLog({
          time: now(),
          source: "设置",
          level: "warn",
          message: `读取烧录行为配置失败: ${String(e)}`,
        }),
      );
  }, [appendLog]);

  const refresh = useCallback(async () => {
    try {
      const rows = await invoke<DeviceRow[]>("list_devices");
      setDevices(rows);
      const ids = new Set(rows.map((r) => r.id));
      setPhaseState((prev) => pruneMap(prev, ids));
      setReleased((prev) => pruneSet(prev, ids));
      setFinState((prev) => pruneMap(prev, ids));
      setFinMsg((prev) => pruneMap(prev, ids));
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
      const prevPath = fwPathRef.current;
      const prevName = fwNameRef.current;
      setFirmwarePath(path);
      setFirmwareName(path.split(/[\\/]/).pop() ?? path);
      void invoke<FirmwareInfo>("firmware_info", { path })
        .then((info) => {
          fwPathRef.current = path;
          fwNameRef.current = path.split(/[\\/]/).pop() ?? path;
          fwVerRef.current = fmtVersion(info.version_raw);
          setFwInfo(info);
          // 最近固件路径持久化(重启自动载入)
          void invoke("save_app_config", { patch: { firmwarePath: path } }).catch(() => undefined);
          appendLog({ time: now(), source: "firmware", level: "info", message: "Firmware Info:" });
          appendLog({ time: now(), source: "firmware", level: "info", message: `Version          : ${fmtVersion(info.version_raw)}` });
          appendLog({ time: now(), source: "firmware", level: "info", message: `Product          : ${info.product || "—"}` });
          appendLog({ time: now(), source: "firmware", level: "info", message: `Version Check    : ${info.ignore_version_check !== 0 ? "Disabled" : "Enabled"}` });
          appendLog({ time: now(), source: "firmware", level: "info", message: `Sysdata Update   : ${info.ignore_version_update !== 0 ? "Disabled" : "Enabled"}` });
          appendLog({
            time: now(),
            source: "firmware",
            level: "dbg",
            message: `Size ${info.size} B · CRC 0x${info.crc.toString(16).toUpperCase().padStart(8, "0")} · payload ${info.payload_size} B · compress ${info.compress_type}`,
          });
          const parts = info.partitions ?? [];
          if (parts.length) {
            appendLog({
              time: now(),
              source: "firmware",
              level: "dbg",
              message: `烧写分区: ${parts.map((p) => `${p.name}(${fmtSize(p.size)})`).join(" · ")}`,
            });
          }
        })
        .catch(() => {
          setFwInfo(null);
          // 回退到上一个有效选择:后端 selected_firmware 只在解析成功时
          // 更新 —— 不回退会让 UI 显示新文件而 autostart 烧旧固件(审查发现 M8)
          setFirmwarePath(prevPath);
          setFirmwareName(prevName);
          appendLog({
            time: now(),
            source: "firmware",
            level: "err",
            message: `固件信息读取失败: ${path}${prevPath ? "(保持上一有效选择)" : "(已清除选择)"}`,
          });
        });
    },
    [appendLog],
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
        // 设备被重新捕获:清除上一次烧写的全部残留状态,回到"已就绪"
        const dev = e.payload.device;
        if (dev) {
          setFinState((prev) => {
            const n = new Map(prev);
            n.delete(dev);
            return n;
          });
          setFinMsg((prev) => {
            const n = new Map(prev);
            n.delete(dev);
            return n;
          });
          setPhaseState((prev) => {
            const n = new Map(prev);
            n.delete(dev);
            return n;
          });
          setReleased((prev) => {
            const n = new Set(prev);
            n.delete(dev);
            return n;
          });
          startTimesRef.current.delete(dev);
        }
        void refresh();
      }),
      // 独立日志窗口就绪后主动请求快照回放(防竞态:创建后的定时快照可能早于子窗口监听注册)
      listen(LOG_SYNC_EVENT, () => {
        emitLogSnapshot();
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
        // 阶段状态机:带 phase 的事件直接驱动该设备(per jobKey)的管线状态
        if (p.phase != null) {
          const phase = Math.max(0, Math.min(PHASE_NAMES.length - 1, Math.round(p.phase)));
          setPhaseState((prev) =>
            new Map(prev).set(p.device, { phase, pct: p.percent }),
          );
          if (!startTimesRef.current.has(p.device)) {
            startTimesRef.current.set(p.device, Date.now());
          }
          // 自动烧录等后端自行发起的任务:首次收到阶段事件即视为"烧写中",
          // 让管线/进度条对自动触发的烧录同样可见
          setBusy((prev) => {
            if (prev.has(p.device) || finStateRef.current.has(p.device)) return prev;
            const next = new Set(prev);
            next.add(p.device);
            return next;
          });
        }
        if (p.kind === "gate") {
          // 原版 Enable Connection 语义:成功路径自动开启「禁止设备连接」
          // (仅内存,8 秒后后端定时器自动恢复),取消勾选该开关可立即恢复。
          // 后端已置位,这里只同步本地开关显示。
          setWatcherCfg((c) => (c.forbidConnect ? c : { ...c, forbidConnect: true }));
          cfgRef.current = { ...cfgRef.current, forbidConnect: true };
        }
        if (p.kind === "auto-resume") {
          // 8 秒自动恢复:开关回关,watcher 恢复捕获(设备应已引导新固件)
          setWatcherCfg((c) => (!c.forbidConnect ? c : { ...c, forbidConnect: false }));
          cfgRef.current = { ...cfgRef.current, forbidConnect: false };
        }
        if (p.kind === "post-finish") {
          // 烧写本体已成功,复位收尾失败:计入记录(成功·收尾失败),不计失败
          recordRow(p.device, "成功(收尾失败)", p.message);
        }
        if (p.kind === "released") {
          // 会话已释放:设备进入"复位中"窗口期,等 device://held 后回到就绪
          setReleased((prev) => new Set(prev).add(p.device));
          setFinState((prev) =>
            prev.get(p.device) ? prev : new Map(prev).set(p.device, "done"),
          );
          setBusy((prev) => {
            const next = new Set(prev);
            next.delete(p.device);
            return next;
          });
        }
        if (p.kind === "finished" || p.kind === "failed") {
          // 统计为前端内存态。finished 有两种:code==0(Ok)= 成功;
          // code!=0(Err,设备端报错)= 失败 —— 后端对设备报错不再重复发
          // "failed",这里按 level 分流,同一次失败恰好计一次(审查发现 H2)
          if (p.kind === "finished" && p.level === "Ok") {
            setStats((s) => ({ ...s, ok: s.ok + 1 }));
            setFinState((prev) => new Map(prev).set(p.device, "done"));
            if (cfgRef.current.soundOn) playDoneSound();
            recordRow(p.device, "成功", p.message);
          } else if (p.kind === "finished") {
            setStats((s) => ({ ...s, fail: s.fail + 1 }));
            setFinState((prev) => new Map(prev).set(p.device, "fail"));
            recordRow(p.device, "失败", p.message);
          } else {
            setStats((s) => ({ ...s, fail: s.fail + 1 }));
            setFinState((prev) => new Map(prev).set(p.device, "fail"));
            recordRow(p.device, "失败", p.message);
          }
          setFinMsg((prev) => new Map(prev).set(p.device, p.message));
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
  }, [appendLog, emitLogSnapshot, refresh, recordRow, playDoneSound]);

  // 选中设备跟随列表:当前选中不在列表时回落到第一台
  useEffect(() => {
    setSelected((cur) => (cur && devices.some((d) => d.id === cur) ? cur : devices[0]?.id ?? null));
  }, [devices]);

  // 换固件后分区勾选复位为全选;启动恢复流程则合并持久化的跳过列表
  useEffect(() => {
    if (fwInfo?.partitions?.length) {
      const all: Record<string, boolean> = {};
      fwInfo.partitions.forEach((p) => {
        all[p.name] = true;
      });
      restoredSkipsRef.current.forEach((n) => {
        if (n in all) all[n] = false;
      });
      restoredSkipsRef.current.clear();
      setPartChecked(all);
    }
  }, [fwInfo]);

  // 启动配置恢复:自动复位/分区控制/跳过列表/最近固件(set_flash_prefs
  // 的推送在本恢复完成前不落盘,防止挂载初值覆盖配置文件 —— 恢复后门才开)
  useEffect(() => {
    invoke<{
      prefs?: { skipParts?: string[]; autoReset?: boolean; partCtrl?: boolean };
      firmwarePath?: string;
    }>("get_app_config")
      .then((cfg) => {
        if (cfg.prefs?.autoReset !== undefined) setAutoReset(!!cfg.prefs.autoReset);
        if (cfg.prefs?.partCtrl !== undefined) setPartCtrl(!!cfg.prefs.partCtrl);
        const skips = cfg.prefs?.skipParts ?? [];
        restoredSkipsRef.current = new Set(skips);
        setPartChecked(Object.fromEntries(skips.map((n) => [n, false])));
        if (cfg.firmwarePath) {
          loadFirmware(cfg.firmwarePath);
        }
        setConfigRestored(true);
      })
      .catch(() => setConfigRestored(true));
  }, [loadFirmware]);

  // 烧写中关窗保护:preventDefault + 确认对话框;确认走 destroy(绕过本钩子)
  useEffect(() => {
    const un = getCurrentWebviewWindow().onCloseRequested(async (e) => {
      if (busyRef.current.size === 0) return;
      e.preventDefault();
      try {
        const ok = await ask(
          "有烧写任务进行中,退出会中断 USB 会话。确定要退出吗?",
          { title: "HCFlasher", kind: "warning" },
        );
        if (ok) await getCurrentWebviewWindow().destroy();
      } catch {
        /* 对话框不可用时保持阻止(窗口关不掉好于烧写被静默杀掉) */
      }
    });
    return () => {
      void un.then((fn) => fn());
    };
  }, []);

  // 空工位占位数:渲染后按 ws-row 实测高度回填(卡片高度 CSS 锁死 72px,
  // 行距 86 确定无字体漂移;refresh 1s 轮询触发重渲,自动收敛)
  useEffect(() => {
    if (!maxi) return;
    const el = wsRowRef.current;
    if (!el) return;
    const rows = Math.max(1, Math.floor((el.clientHeight + 14) / 86));
    const want = Math.max(2, rows * 2) - devices.length;
    setPhCount((prev) => (prev === want ? prev : want));
  });

  // 自动滚动(日志抽屉打开时)
  useEffect(() => {
    if (autoScroll) {
      logRef.current?.scrollTo({ top: logRef.current.scrollHeight });
    }
  }, [logs, autoScroll, logOpen]);

  // 滚动感知:用户手动上滚 = 关闭自动滚动;滚回底部(24px 容差)= 重新开启。
  // 程序滚动(自动滚动开启时的 scrollTo)总是落在底部,与本判定自洽 ——
  // 无需区分事件来源;「自动滚动」按钮仍是手动总开关,两者共享同一状态。
  const onLogScroll = useCallback(() => {
    const el = logRef.current;
    if (!el) return;
    const nearBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
    setAutoScroll((prev) => (prev === nearBottom ? prev : nearBottom));
  }, []);

  // 烧录行为开关:乐观更新,失败回退 + 日志
  const applyCfg = useCallback(
    (patch: Partial<WatcherCfg>, label: string) => {
      const prev = cfgRef.current;
      const next: WatcherCfg = {
        autoStart: patch.autoStart ?? prev.autoStart,
        delaySecs: patch.delaySecs !== undefined ? clampDelay(patch.delaySecs) : prev.delaySecs,
        forbidConnect: patch.forbidConnect ?? prev.forbidConnect,
        soundOn: patch.soundOn ?? prev.soundOn,
      };
      cfgRef.current = next;
      setWatcherCfg(next);
      void invoke("set_watcher_cfg", {
        autoStart: next.autoStart,
        delaySecs: next.delaySecs,
        forbidConnect: next.forbidConnect,
        soundOn: next.soundOn,
      })
        .then(() => {
          appendLog({
            time: now(),
            source: "设置",
            level: "info",
            message: `烧录行为 · ${label}(自动烧录${next.autoStart ? "开" : "关"} · 延迟 ${next.delaySecs}s · 禁止设备连接${next.forbidConnect ? "开" : "关"})`,
          });
        })
        .catch((e) => {
          cfgRef.current = prev;
          setWatcherCfg(prev);
          appendLog({
            time: now(),
            source: "设置",
            level: "err",
            message: `保存设置失败(${label}): ${String(e)}`,
          });
        });
    },
    [appendLog],
  );

  const commitDelay = () => {
    if (delayEdit === null) return;
    const v = clampDelay(parseInt(delayEdit, 10) || watcherCfg.delaySecs);
    setDelayEdit(null);
    if (v !== watcherCfg.delaySecs) {
      applyCfg({ delaySecs: v }, `自动烧录延迟 → ${v}s`);
    }
  };

  // 全局门:禁止设备连接开启时,就绪设备显示为"连接已禁止"(busy/done/fail 等已有状态不覆盖);
  // 会话捕获门(captureGated)优先级在其上:自动复位烧写成功后,未处于终态的设备一律"已停止捕获"
  const devStatus = (id: string): DevStatus => {
    if (busy.has(id)) return "busy";
    const fin = finState.get(id);
    if (fin) return fin;
    if (watcherCfg.forbidConnect) return "blocked";
    return "ready";
  };

  // 每设备展示状态(默认设备行与最大化工位卡共用,保证两处一致)
  const devView = (d: DeviceRow) => {
    const status = devStatus(d.id);
    const ps = phaseState.get(d.id) ?? null;
    const showBar = status === "busy" || status === "done";
    // 管线整体进度 = (已完成阶段 + 当前阶段内百分比) / 7
    const overall = ps
      ? ((Math.min(PHASE_NAMES.length - 1, Math.max(0, Math.round(ps.phase))) +
          (ps.pct ?? 0) / 100) /
          PHASE_NAMES.length) *
        100
      : 0;
    // done 态钳 100%:Finished(0) 后进度条必须停在满格(绿色),
    // 不能回 0 也不能冻结在阶段 5 的加权值(v0.3.0 真机问题 1)
    const barPct = status === "done" ? 100 : Math.min(100, overall);
    const meta = STATUS_META[status];
    let sub: string;
    if (status === "busy") {
      sub = `当前阶段:${ps ? phaseName(ps.phase) : "…"}${ps?.pct != null ? ` ${Math.floor(ps.pct)}%` : ""}`;
    } else if (status === "done") {
      sub = released.has(d.id)
        ? "已复位重启进新固件(禁止设备连接已自动开启)"
        : finMsg.get(d.id) || "烧写成功";
    } else if (status === "fail") {
      sub = finMsg.get(d.id) || "失败 · 可重试";
    } else if (status === "blocked") {
      sub = "捕获已暂停 · 关闭「禁止设备连接」开关后即可重新烧写";
    } else if (watcherCfg.autoStart) {
      sub = `自动烧写已启用(延迟 ${watcherCfg.delaySecs}s)`;
    } else {
      sub = d.serial ? `SN ${d.serial}` : "等待烧写指令";
    }
    const pctText =
      status === "done" ? "✓" : status === "fail" ? "✗" : status === "busy" ? `${Math.floor(overall)}%` : "—";
    return { status, overall, barPct, showBar, meta, sub, pctText };
  };

  // skipParts:分区控制开启时,未勾选的分区跳过;关闭 = 按固件定义全部烧录。
  // 未知分区名(partChecked 无记录)默认烧写 === false 判定,消除换固件后
  // 一帧内内存图全斜纹的瞬态(审查发现 L3)
  const skipParts = useMemo(() => {
    if (!partCtrl || !fwInfo?.partitions) return [] as string[];
    return fwInfo.partitions.filter((p) => partChecked[p.name] === false).map((p) => p.name);
  }, [partCtrl, partChecked, fwInfo]);

  // UI 烧写偏好推送(恢复完成后才生效):skipParts/autoReset/partCtrl
  // (放在 skipParts 声明之后 —— 之前放在启动恢复块里会 TS2448 前向引用)
  useEffect(() => {
    if (!configRestored) return;
    void invoke("set_flash_prefs", { skipParts, autoReset, partCtrl }).catch(() => undefined);
  }, [configRestored, skipParts, autoReset, partCtrl]);

  // UI 烧写偏好推送:自动烧录的选项以 UI 实时状态为准(审查发现 M7 ——
  // 旧实现沿用上次手动烧录快照,内存图显示与实际行为相反)
  useEffect(() => {
    void invoke("set_flash_prefs", { skipParts, autoReset }).catch(() => undefined);
  }, [skipParts, autoReset]);

  // NOR 内存图:段宽 ∝ 分区容量(真实字节数),颜色按序分配;跳过段由 skipParts/partChecked 决定
  const mapSegs = useMemo(() => {
    const parts = fwInfo?.partitions ?? [];
    const total = parts.reduce((a, p) => a + p.size, 0);
    return parts.map((p, i) => ({
      name: p.name,
      size: p.size,
      color: PART_PALETTE[i % PART_PALETTE.length],
      w: total > 0 ? (p.size * 100) / total : 100 / Math.max(1, parts.length),
    }));
  }, [fwInfo]);

  const startAll = () => {
    if (!firmwarePath) {
      appendLog({ time: now(), source: "app", level: "warn", message: "请先选择固件文件" });
      return;
    }
    devices
      .filter((d) => devStatus(d.id) === "ready")
      .forEach((d) => {
        const key = d.id;
        startTimesRef.current.set(key, Date.now());
        setBusy((prev) => new Set(prev).add(key));
        setPhaseState((prev) => new Map(prev).set(key, { phase: 0, pct: null }));
        appendLog({
          time: now(),
          source: key,
          level: "info",
          message: "用户点击\"开始烧写\" · 打开设备并启动 FOTA 流程",
        });
        void invoke<string>("flash_device", {
          id: d.id,
          firmwarePath,
          skipParts,
          autoReset,
        })
          .then((jobKey) => {
            if (jobKey && jobKey !== key) {
              setBusy((prev) => {
                const n = new Set(prev);
                n.delete(key);
                n.add(jobKey);
                return n;
              });
            }
          })
          .catch((e) => {
            appendLog({
              time: now(),
              source: key,
              level: "err",
              message: `启动烧写失败: ${String(e)}`,
            });
            setBusy((prev) => {
              const n = new Set(prev);
              n.delete(key);
              return n;
            });
          });
      });
  };

  // ── 统计条(前端内存态,数字可点击修正) ──
  const total = stats.ok + stats.fail;
  const rate = total > 0 ? `${((stats.ok * 100) / total).toFixed(1)}%` : "—";
  const beginStatEdit = (key: "ok" | "fail" | "total", val: string | number) => {
    setEditStat(key);
    setEditVal(String(val));
  };
  const commitStatEdit = () => {
    if (editStat === null) return;
    const v = Math.max(0, parseInt(editVal, 10) || 0);
    const which = editStat;
    setStats((s) =>
      which === "total"
        ? { ...s, ok: Math.max(0, v - s.fail) }
        : which === "ok"
          ? { ...s, ok: v }
          : { ...s, fail: v },
    );
    setEditStat(null);
  };
  const statCell = (key: "ok" | "fail" | "total", val: string | number, cls: string, label: string) =>
    editStat === key ? (
      <span className={`it ${cls}`}>
        <input
          className="edit-input"
          value={editVal}
          autoFocus
          onFocus={(e) => e.currentTarget.select()}
          onChange={(e) => setEditVal(e.target.value)}
          onBlur={commitStatEdit}
          onKeyDown={(e) => {
            if (e.key === "Enter") commitStatEdit();
          }}
        />
        {label}
      </span>
    ) : (
      <span className={`it ${cls}`}>
        <b onClick={() => beginStatEdit(key, val)} title="点击修正">
          {val}
        </b>
        {label}
      </span>
    );

  // ── 设备行 ──
  const readyN = devices.filter((d) => devStatus(d.id) === "ready").length;

  // ── 固件栏(右列 / 居中两用) ──
  const fwBlock = (center: boolean) => (
    <div
      className="fw-col"
      style={center ? { width: "100%", maxWidth: 470, alignSelf: "center" } : undefined}
    >
      <div className="sec-t">
        固件 <span className="hint">烧写前请先选择</span>
      </div>
      <button
        className={`fw-btn${dragOver ? " over" : ""}`}
        onClick={() => void pickFirmware()}
        title={firmwarePath ?? "支持拖入固件文件"}
      >
        <span className="fw-icon">▦</span>
        <span className="fw-info">
          <b>{firmwarePath ? firmwareName : "未选择固件"}</b>
          <span>{firmwarePath ? "点击更换固件文件…" : "点击选择固件文件…(支持拖入)"}</span>
        </span>
      </button>
      {fwInfo ? (
        <>
          <div className="kv">
            <span>固件版本</span>
            <b>{fmtVersion(fwInfo.version_raw)}</b>
          </div>
          <div className="kv">
            <span>适用机型</span>
            <b>{fwInfo.product || "—"}</b>
          </div>
          <div className="kv">
            <span>大小</span>
            <b>{fmtSize(fwInfo.size)}</b>
          </div>
          <div className="kv nob">
            <span>完整性</span>
            <b className="g">校验通过 ✓</b>
          </div>
        </>
      ) : (
        <div className="kv-empty">
          {firmwarePath ? "固件信息读取失败" : "选择 .bin / .hcfota 固件后显示版本、机型与分区"}
        </div>
      )}
    </div>
  );

  // ── 中央舞台(收起 = 插画 + 大读数;展开 = 固件居中) ──
  const sel = devices.find((d) => d.id === selected) ?? null;
  const selStatus: DevStatus | null = selected ? devStatus(selected) : null;
  const selPhase = selected ? phaseState.get(selected) ?? null : null;
  const pctHtml =
    selStatus === "busy" ? (
      <>
        <b>{Math.floor(selPhase?.pct ?? 0)}%</b>
        <span>
          {sel?.label} · {selPhase ? phaseName(selPhase.phase) : PHASE_NAMES[0]}
        </span>
      </>
    ) : selStatus === "done" ? (
      <>
        <b className="idle">✓</b>
        <span>
          {sel?.label} ·{" "}
          {selected && released.has(selected) ? "会话已释放 · 目标复位中" : "烧写成功"}
        </span>
      </>
    ) : selStatus === "fail" ? (
      <>
        <b className="idle">✗</b>
        <span>{sel?.label} · 烧写失败</span>
      </>
    ) : selStatus === "blocked" ? (
      <>
        <b className="idle">✕</b>
        <span>{sel?.label} · 连接已禁止</span>
      </>
    ) : (
      <>
        <b className="idle">—</b>
        <span>{sel ? `${sel.label} · ` : ""}等待烧写</span>
      </>
    );

  // ── 底部管线(由选中设备的 phase 直接驱动) ──
  const pipeCur = sel && selStatus === "busy" && selPhase ? selPhase.phase : -1;
  const pipePct = selPhase?.pct ?? null;
  const pipeAllDone = selStatus === "done";

  // ── 右列面板 ──
  // 烧录行为三开关(默认 TAB 面板与最大化右下角共用,保证两处一致)
  const behaviorCtl = (
    <>
      <div className="ctl">
        <div className="t">
          <b>自动开始烧录</b>
          <small>
            设备就绪后自动触发 · 延迟{" "}
            <input
              className="num"
              inputMode="numeric"
              value={delayEdit ?? String(watcherCfg.delaySecs)}
              onChange={(e) => setDelayEdit(e.target.value.replace(/[^\d]/g, ""))}
              onBlur={commitDelay}
              onKeyDown={(e) => {
                if (e.key === "Enter") e.currentTarget.blur();
              }}
            />{" "}
            秒
          </small>
        </div>
        <button
          className={`sw${watcherCfg.autoStart ? " on" : ""}`}
          aria-pressed={watcherCfg.autoStart}
          onClick={() =>
            applyCfg(
              { autoStart: !watcherCfg.autoStart },
              `自动开始烧录 → ${!watcherCfg.autoStart ? "开" : "关"}`,
            )
          }
        />
      </div>
      <div className="ctl">
        <div className="t">
          <b>完成后自动复位</b>
          <small>烧写成功后让设备立即重启运行</small>
        </div>
        <button
          className={`sw${autoReset ? " on" : ""}`}
          aria-pressed={autoReset}
          onClick={() => {
            const next = !autoReset;
            setAutoReset(next);
            appendLog({
              time: now(),
              source: "设置",
              level: "info",
              message: `完成后自动复位 → ${next ? "开" : "关"}`,
            });
          }}
        />
      </div>
      <div className="ctl">
        <div className="t">
          <b>禁止设备连接</b>
          <small>开启后不再捕获/连接任何设备</small>
        </div>
        <button
          className={`sw${watcherCfg.forbidConnect ? " on" : ""}`}
          aria-pressed={watcherCfg.forbidConnect}
          onClick={() =>
            applyCfg(
              { forbidConnect: !watcherCfg.forbidConnect },
              `禁止设备连接 → ${!watcherCfg.forbidConnect ? "开" : "关"}`,
            )
          }
        />
      </div>
      <div className="ctl">
        <div className="t">
          <b>完成提示音</b>
          <small>烧写成功时播放提示音(默认开)</small>
        </div>
        <button
          className={`sw${watcherCfg.soundOn ? " on" : ""}`}
          aria-pressed={watcherCfg.soundOn}
          onClick={() =>
            applyCfg(
              { soundOn: !watcherCfg.soundOn },
              `完成提示音 → ${!watcherCfg.soundOn ? "开" : "关"}`,
            )
          }
        />
      </div>
    </>
  );

  const behaviorPanel = (
    <div className="panel">
      <div className="ctl cap">
        <div className="t">烧录行为</div>
      </div>
      {behaviorCtl}
      <div className="foot-hint">设置即时生效 · 再点当前 TAB 收起,恢复芯片视图</div>
    </div>
  );

  const partPanel = (
    <div className="panel">
      <div className="ctl cap">
        <div className="t">分区控制</div>
      </div>
      <div className="ctl">
        <div className="t">
          <b>启用分区控制</b>
          <small>关闭 = 按固件定义烧录全部分区</small>
        </div>
        <button
          className={`sw${partCtrl ? " on" : ""}`}
          aria-pressed={partCtrl}
          onClick={() => {
            const next = !partCtrl;
            setPartCtrl(next);
            appendLog({
              time: now(),
              source: "设置",
              level: "info",
              message: `启用分区控制 → ${next ? "开" : "关"}${next ? "" : "(烧录全部分区)"}`,
            });
          }}
        />
      </div>
      <div className={`pz${partCtrl ? "" : " off"}`}>
        {fwInfo?.partitions?.length ? (
          fwInfo.partitions.map((p) => (
            <div
              className="prow"
              key={p.name}
              onClick={() => {
                if (!partCtrl) return;
                setPartChecked((prev) => ({ ...prev, [p.name]: !prev[p.name] }));
              }}
            >
              <span className={`cb${partChecked[p.name] !== false ? " on" : ""}`} />
              <span className="nm">{p.name}</span>
              <span className="sz">{fmtSize(p.size)}</span>
            </div>
          ))
        ) : (
          <div className="prow muted">载入固件后显示分区列表</div>
        )}
      </div>
      <div className="foot-hint">未勾选的分区本次烧写将跳过 · 数据来自当前固件</div>
    </div>
  );

  // ── 日志 ──
  const latest = logs.length ? logs[logs.length - 1] : null;
  const logSources = useMemo(() => {
    const s = new Set<string>(devices.map((d) => d.id));
    logs.forEach((l) => s.add(l.source));
    return [...s];
  }, [devices, logs]);
  const devName = (id: string): string => shortDeviceName(id, devNames);

  const visibleLogs = useMemo(() => {
    return logs.filter((l) => {
      if (deviceFilter !== "all" && l.source !== deviceFilter) {
        return false;
      }
      switch (levelFilter) {
        case "all":
          return true;
        case "ok":
          return l.level === "ok";
        case "err":
          return l.level === "err";
        case "warn":
          return LEVEL_ORDER[l.level] >= LEVEL_ORDER.warn;
        default:
          return LEVEL_ORDER[l.level] >= LEVEL_ORDER.info;
      }
    });
  }, [logs, deviceFilter, levelFilter]);

  const logText = useMemo(
    () =>
      visibleLogs
        .map((l) => `[${l.time}] [${devName(l.source)}] [${LEVEL_TAG[l.level]}] ${l.message}`)
        .join("\n"),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [visibleLogs, devNames],
  );

  const copyLogs = () => {
    const done = () => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
      appendLog({ time: now(), source: "app", level: "ok", message: "已复制日志到剪贴板" });
    };
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(logText).then(done, () => fallbackCopy(logText, done));
    } else {
      fallbackCopy(logText, done);
    }
  };

  const exportLogs = () => {
    const blob = new Blob([logText], { type: "text/plain;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `hcflasher-${new Date().toISOString().slice(0, 19).replace(/[T:]/g, "-")}.log`;
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 5000);
    appendLog({ time: now(), source: "app", level: "ok", message: "日志已导出为 .log 文件" });
  };

  const clearLogs = () => {
    const snap = snapWin.__LOG_SNAPSHOT;
    if (snap) snap.length = 0;
    emitLogSnapshot();
    setLogs([]);
    appendLog({ time: now(), source: "app", level: "warn", message: "日志已清空" });
  };

  const runDiag = () => {
    void invoke("run_diag").catch(() => undefined);
    appendLog({ time: now(), source: "diag", level: "info", message: "开始注册表诊断…" });
  };

  const popoutLog = () => {
    if (logWinOpeningRef.current) return;
    logWinOpeningRef.current = true;
    const doneOpening = () => {
      logWinOpeningRef.current = false;
    };
    void getAllWebviewWindows()
      .then((wins) => {
        const exist = wins.find((w) => w.label === LOG_WIN_LABEL);
        if (exist) {
          doneOpening();
          void exist.setFocus().catch(() => undefined);
          appendLog({
            time: now(),
            source: "app",
            level: "info",
            message: "独立日志窗口已存在 · 已将其聚焦",
          });
          return;
        }
        const win = new WebviewWindow(LOG_WIN_LABEL, {
          url: "logwindow.html",
          title: "HCFlasher 运行日志",
          width: 780,
          height: 560,
        });
        win.once("tauri://created", () => {
          doneOpening();
          appendLog({
            time: now(),
            source: "app",
            level: "ok",
            message: "独立日志窗口已打开(实时同步)",
          });
          // 稍候子窗口完成监听注册后整量回放;子窗口就绪也会主动请求,双保险
          window.setTimeout(emitLogSnapshot, 350);
        });
        win.once("tauri://error", (e) => {
          doneOpening();
          const detail =
            typeof e.payload === "string" ? e.payload : JSON.stringify(e.payload ?? e);
          appendLog({
            time: now(),
            source: "app",
            level: "err",
            message: `独立日志窗口创建失败: ${detail}`,
          });
        });
      })
      .catch((e) => {
        doneOpening();
        appendLog({
          time: now(),
          source: "app",
          level: "err",
          message: `无法打开独立日志窗口: ${String(e)}`,
        });
      });
  };

  // 最大化 = 固件地图布局,TAB 语义消失(面板不展开)
  const panelOpen = tab !== null && !maxi;

  return (
    <div className={`bench${maxi ? " maxi" : ""}${logRes ? " log-res" : ""}`}>
      {/* ── 顶栏 ── */}
      <header className="top">
        <div className="name">
          HCFlasher <small>v{appVersion || "…"}</small>
        </div>
        <div className="statsbar">
          {statCell("ok", stats.ok, "g", "成功")}
          {statCell("fail", stats.fail, "r", "失败")}
          {statCell("total", total, "", "总数")}
          <span className="it o">
            <b>{rate}</b>成功率
          </span>
          <span
            className="reset"
            onClick={() => {
              setStats({ ok: 0, fail: 0 });
              appendLog({ time: now(), source: "app", level: "warn", message: "统计已重置" });
            }}
          >
            重置
          </span>
        </div>
        <span className="vsep" />
        <button className="go-top" title="作用于全部已就绪设备" disabled={readyN === 0} onClick={startAll}>
          开始烧写
          <small>{readyN ? `${readyN} 台就绪` : "无就绪设备"}</small>
        </button>
      </header>

      {/* ── 主列区 ── */}
      <div className={`cols ${!maxi && panelOpen ? "g-open" : "g-close"}`}>
        {maxi ? (
          <>
            {/* 最大化 = 固件地图:左固件巨卡(内存图+机架)/ 右执行竖栏 */}
            <div className="devcol">
              <div className="fwmap-card">
                <div className="fwmap-hd">
                  <span className="fw-icon">▦</span>
                  <b
                    className="fw-name"
                    onClick={() => void pickFirmware()}
                    title={firmwarePath ?? "点击选择固件(支持拖入)"}
                  >
                    {firmwarePath ? firmwareName : "未选择固件 · 点击选择"}
                  </b>
                  <span className="fmeta">
                    {fwInfo ? (
                      <>
                        <span>
                          版本 <b>{fmtVersion(fwInfo.version_raw)}</b>
                        </span>
                        <span>
                          机型 <b>{fwInfo.product || "—"}</b>
                        </span>
                        <span>
                          大小 <b>{fmtSize(fwInfo.size)}</b>
                        </span>
                        <span>
                          CRC <b>0x{fwInfo.crc.toString(16).toUpperCase().padStart(8, "0")}</b>
                        </span>
                      </>
                    ) : (
                      <span>载入固件后显示版本 / 机型 / 分区内存图</span>
                    )}
                  </span>
                </div>
                {mapSegs.length ? (
                  <>
                    <div className="normap">
                      {mapSegs.map((p) => {
                        const skip = partCtrl && !partChecked[p.name];
                        return (
                          <div
                            key={p.name}
                            className={`nseg${skip ? " skip" : ""}`}
                            title={`${p.name} · ${fmtSize(p.size)}`}
                            style={{
                              width: `${p.w}%`,
                              ...(skip ? {} : { background: p.color }),
                            }}
                            onClick={() => {
                              if (!partCtrl) return;
                              setPartChecked((prev) => ({ ...prev, [p.name]: !prev[p.name] }));
                            }}
                          >
                            <span className="nsn">{p.name}</span>
                            <span className="nss">{fmtSize(p.size)}</span>
                          </div>
                        );
                      })}
                    </div>
                    <div className="map-legend">
                      <span style={{ display: "flex", alignItems: "center", gap: 6 }}>
                        <span className="sw2" style={{ background: "#FF6B35CC" }} />
                        将烧写的分区
                      </span>
                      <span style={{ display: "flex", alignItems: "center", gap: 6 }}>
                        <span className="sw2 skip" />
                        跳过(斜纹)
                      </span>
                      <span>段宽 ∝ 分区容量 · 点击分区段勾选/取消</span>
                      <button
                        className={`sw${partCtrl ? " on" : ""}`}
                        aria-pressed={partCtrl}
                        onClick={() => {
                          const next = !partCtrl;
                          setPartCtrl(next);
                          appendLog({
                            time: now(),
                            source: "设置",
                            level: "info",
                            message: `启用分区控制 → ${next ? "开" : "关"}${next ? "" : "(烧录全部分区)"}`,
                          });
                        }}
                      />
                      <span>分区控制 {partCtrl ? "开" : "关(全部烧录)"}</span>
                    </div>
                  </>
                ) : (
                  <div className="map-empty">
                    {firmwarePath
                      ? "该固件未解析到分区表 · 将按固件定义全部烧录"
                      : "载入固件后显示分区内存图"}
                  </div>
                )}
                <div className="ws-row" ref={wsRowRef}>
                  {devices.map((d) => {
                    const { status, overall, barPct, showBar, meta, sub } = devView(d);
                    const pct2 =
                      status === "busy"
                        ? `${Math.floor(overall)}%`
                        : status === "done"
                          ? "✓"
                          : status === "fail"
                            ? "✗"
                            : "—";
                    return (
                      <div
                        className={`wscard${d.id === selected ? " sel" : ""}`}
                        key={d.id}
                        title={d.id}
                        onClick={() => setSelected(d.id)}
                      >
                        <div className="ws-h">
                          <span className="nm">{d.label}</span>
                          <span className={`st ${meta.cls}`}>
                            <i />
                            {meta.text}
                          </span>
                          <span className="ws-sn">SN {d.serial ?? "—"}</span>
                        </div>
                        <div className="ws-f">
                          <div className="bar">
                            <i
                              className={status === "done" ? "full" : ""}
                              style={{ width: `${showBar ? barPct : 0}%` }}
                            />
                          </div>
                          <span
                            className="pct2"
                            style={
                              status === "done"
                                ? { color: "var(--green)" }
                                : status === "fail"
                                  ? { color: "var(--red)" }
                                  : undefined
                            }
                          >
                            {pct2}
                          </span>
                          <span className="ws-ph">{sub}</span>
                        </div>
                      </div>
                    );
                  })}
                  {Array.from({ length: Math.max(0, phCount) }, (_, i) => (
                    <div className="wscard empty" key={`ph-${i}`}>
                      <div className="ws-h">
                        <span className="nm">空工位 {devices.length + i + 1}</span>
                      </div>
                      <div className="ws-empty">
                        {watcherCfg.forbidConnect
                          ? "自动捕获已暂停(禁止设备连接开启 · 取消勾选恢复)"
                          : "等待设备接入 · 自动捕获已启用"}
                      </div>
                    </div>
                  ))}
                </div>
              </div>
            </div>
            <div className="stage excol">
              <div className="ex-hd">执行 · {sel ? sel.label : "未选中设备"}</div>
              <div className="pct">{pctHtml}</div>
              <div className="steps">
                {PHASE_NAMES.map((label, i) => {
                  const cls =
                    selStatus === "done" ? "done" : i < pipeCur ? "done" : i === pipeCur ? "now" : "";
                  const sp =
                    i < pipeCur
                      ? "✓"
                      : i === pipeCur && selStatus === "busy" && selPhase?.pct != null
                        ? `${Math.floor(selPhase.pct)}%`
                        : "";
                  return (
                    <div className={`step ${cls}`} key={label}>
                      <span className="si">{i + 1}</span>
                      <span className="sn">{label}</span>
                      <span className="sp">{sp}</span>
                    </div>
                  );
                })}
              </div>
              <div className="exctl">
                <div className="ex-hd">烧录行为 · 设置即时生效</div>
                {behaviorCtl}
              </div>
            </div>
          </>
        ) : (
          <>
        {/* 设备列 */}
        <div className="devcol">
          <div className="sec-t">
            设备 <span className="hint">自动捕获新接入设备</span>
          </div>
          <div className="devcard">
            {devices.length === 0 ? (
              <div className="dev-none">
                未发现烧录器 · 接入后自动出现在此处
                <br />
                (需已装 HiChip16xxUSB 驱动)
              </div>
            ) : (
              devices.map((d) => {
                const { status, barPct, showBar, meta, pctText, sub } = devView(d);
                const pctStyle =
                  status === "done"
                    ? { color: "var(--green)" }
                    : status === "fail"
                      ? { color: "var(--red)" }
                      : showBar
                        ? undefined
                        : { color: "var(--ink-3)" };
                return (
                  <div
                    className={`dev${d.id === selected ? " sel" : ""}`}
                    key={d.id}
                    title={d.id}
                    onClick={() => setSelected(d.id)}
                  >
                    <div className="row1">
                      <span className="nm">{d.label}</span>
                      <span className={`st ${meta.cls}`}>
                        <i />
                        {meta.text}
                      </span>
                    </div>
                    <div className="row2">
                      <div className="bar">
                        <i
                          className={status === "done" ? "full" : ""}
                          style={{ width: `${showBar ? barPct : 0}%` }}
                        />
                      </div>
                      <span className="pct" style={pctStyle}>
                        {pctText}
                      </span>
                    </div>
                    <div className="sub">{sub}</div>
                  </div>
                );
              })
            )}
          </div>
          <div className="auto-hint">
            自动烧录 <b>{watcherCfg.autoStart ? `开(${watcherCfg.delaySecs}s)` : "关"}</b> · 自动复位{" "}
            <b>{autoReset ? "开" : "关"}</b> · 禁止设备连接{" "}
            <b>{watcherCfg.forbidConnect ? "开" : "关"}</b> · 分区控制 <b>{partCtrl ? "开" : "关"}</b>
          </div>
        </div>

        {/* 中央舞台 */}
        <div className={`stage${panelOpen ? " fw-mode" : ""}`}>
          {panelOpen ? (
            fwBlock(true)
          ) : (
            <>
              {CHIP_SVG}
              <div className="pct">{pctHtml}</div>
            </>
          )}
        </div>

        {/* 右列 */}
        {panelOpen ? (tab === "behavior" ? behaviorPanel : partPanel) : fwBlock(false)}

        {/* 右缘垂直 TAB */}
        <div className="tabstrip">
          <button
            className={`vtab${tab === "behavior" ? " on" : ""}`}
            onClick={() => setTab(tab === "behavior" ? null : "behavior")}
          >
            烧录行为
          </button>
          <button
            className={`vtab${tab === "part" ? " on" : ""}`}
            onClick={() => setTab(tab === "part" ? null : "part")}
          >
            分区控制
          </button>
        </div>
          </>
        )}
      </div>

      {/* ── 底部管线 ── */}
      <div className="pipe">
        {PHASE_NAMES.map((label, i) => (
          <Fragment key={label}>
            {i > 0 && <div className={`seg${pipeAllDone || i - 1 < pipeCur ? " done" : ""}`} />}
            <div
              className={`node${
                pipeAllDone ? " done" : i < pipeCur ? " done" : i === pipeCur ? " now" : ""
              }`}
            >
              <i className="bx" />
              <span>
                {label}
                {i === pipeCur && pipePct !== null ? ` ${Math.floor(pipePct)}%` : ""}
              </span>
            </div>
          </Fragment>
        ))}
      </div>

      {/* ── 日志抽屉(默认 = 绝对定位叠加;log-res = 常驻底栏,不可折叠) ── */}
      {(logOpen || logRes) && (
        <div className="logdrawer">
          <div className="hd">
            <span className="tt">运行日志</span>
            <select value={deviceFilter} onChange={(e) => setDeviceFilter(e.target.value)}>
              <option value="all">全部设备</option>
              {logSources.map((s) => (
                <option key={s} value={s}>
                  {devName(s)}
                </option>
              ))}
            </select>
            <select
              value={levelFilter}
              onChange={(e) => setLevelFilter(e.target.value as typeof levelFilter)}
            >
              <option value="all">调试(全部)</option>
              <option value="info">信息+</option>
              <option value="ok">成功</option>
              <option value="warn">警告+</option>
              <option value="err">失败</option>
            </select>
            <button
              className={`chip-t${autoScroll ? " on" : ""}`}
              onClick={() => setAutoScroll((v) => !v)}
            >
              自动滚动
            </button>
            <span className="sp" />
            <button className="bt" onClick={copyLogs}>
              {copied ? "已复制 ✓" : "复制全部"}
            </button>
            <button className="bt" onClick={exportLogs}>
              导出 log
            </button>
            <button className="bt" onClick={clearLogs}>
              清空
            </button>
            <button className="bt" onClick={popoutLog}>
              独立窗口
            </button>
            <button className="bt" onClick={runDiag} title="注册表 / 驱动诊断">
              诊断
            </button>
            {!logRes && (
              <button className="bt" onClick={() => setLogOpen(false)}>
                收起 ▴
              </button>
            )}
          </div>
          <div className="lg-scroll" ref={logRef} onScroll={onLogScroll}>
            {visibleLogs.length === 0 ? (
              <div className="ln">
                <span className="t">—</span> 无匹配日志
              </div>
            ) : (
              visibleLogs.map((l, i) => (
                <div
                  className={`ln ${
                    l.level === "ok" ? "ok" : l.level === "err" ? "err" : l.level === "warn" ? "warn" : ""
                  }`}
                  key={`${l.time}-${i}`}
                >
                  <span className="lt">[{LEVEL_TAG[l.level]}]</span>{" "}
                  <span className="t">{l.time}</span> · <span className="m">{l.message}</span>
                </div>
              ))
            )}
          </div>
        </div>
      )}

      {/* ── 日志细条 ── */}
      <footer className="foot" onClick={() => setLogOpen((v) => !v)}>
        {latest ? (
          <>
            <span className={`lv ${latest.level === "err" ? "bad" : "ok"}`}>
              {latest.level === "err" ? "✕" : "✓"}
            </span>
            <span className="tx">
              {latest.time} · {latest.message}
            </span>
          </>
        ) : (
          <span className="tx">等待事件…</span>
        )}
        <span className="more">{logOpen ? "收起日志 ▴" : "展开日志 ▾"}</span>
      </footer>
    </div>
  );
}
