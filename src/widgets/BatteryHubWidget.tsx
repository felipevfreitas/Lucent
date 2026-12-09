// « BatteryHub »: the battery of wireless mice, headsets, keyboards and controllers, read live from
// BatteryHub (github.com/ferloom/Wireless-Device-Battery-Monitor) when it runs. One segment per
// connected device (icon + level). A click opens a card like BatteryHub's own: level, time left,
// connection, and a chart of the last 12 hours with a 12-hour forecast; its button opens
// BatteryHub's full dashboard of the device.

import { BatteryMedium, Gamepad2, Headphones, Keyboard, Mic, Mouse, Smartphone, Speaker, Zap, type LucideIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Popover, ProgressBar } from "../components/ui";
import { useI18n, type Translate } from "../i18n";
import { errorMessage, ipc } from "../lib/ipc";
import { usePolled } from "../lib/hooks";
import type { HubDevice, HubHistory, HubPoint, HubState, WidgetProps } from "../types/lucent";

const ICONS: Record<string, LucideIcon> = {
  mouse: Mouse,
  headset: Headphones,
  earbuds: Headphones,
  keyboard: Keyboard,
  gamepad: Gamepad2,
  phone: Smartphone,
  microphone: Mic,
  speaker: Speaker,
};

const HOUR = 3600;
const SAMPLE: HubState = {
  installed: true,
  running: true,
  devices: [
    { key: "sample-mouse", name: "Wireless mouse", kind: "mouse", percent: 72, via: "2.4 GHz receiver", detail: "", charging: false, full: false, asleep: false, connected: true, measuredAt: null },
    { key: "sample-headset", name: "Headset", kind: "headset", percent: 18, via: "Bluetooth", detail: "", charging: false, full: false, asleep: false, connected: true, measuredAt: null },
  ],
};

/** "45 min", "3 h 20 min", "14 h", "2 d 4 h". */
function fmtHours(h: number): string {
  const mins = Math.round(h * 60);
  if (mins < 1) return "< 1 min";
  if (mins < 60) return `${mins} min`;
  if (mins < 48 * 60) {
    const hh = Math.floor(mins / 60);
    const mm = mins % 60;
    return hh >= 10 || mm === 0 ? `${Math.round(mins / 60)} h` : `${hh} h ${mm} min`;
  }
  const hh = Math.round(mins / 60);
  return hh % 24 === 0 ? `${hh / 24} d` : `${Math.floor(hh / 24)} d ${hh % 24} h`;
}

function age(t: Translate, measuredAt: number | null, now: number): string {
  if (!measuredAt) return "";
  const secs = Math.max(0, now - measuredAt);
  return secs < 90 ? t("batteryhub.justNow") : t("batteryhub.ago", { time: fmtHours(secs / HOUR) });
}

// ---------------------------------------------------------------- chart

const W = 300;
const H = 70;

function HubChart({ device, history, now }: { device: HubDevice; history: HubHistory | null; now: number }) {
  const { t } = useI18n();
  const [hoverT, setHoverT] = useState<number | null>(null);
  const from = now - 12 * HOUR;
  const x = (t: number) => ((t - from) / (24 * HOUR)) * W;
  const y = (level: number) => 4 + (1 - level / 100) * (H - 8);
  const pts: HubPoint[] = (history?.points ?? []).filter((p) => p.t <= now);
  const lines: Array<{ d: string; charging: boolean }> = [];
  for (let i = 0; i + 1 < pts.length; i++) {
    const a = pts[i];
    const b = pts[i + 1];
    if (b.start) continue;
    const ax = Math.max(0, x(a.t));
    lines.push({ d: `M${ax.toFixed(1)},${y(a.level).toFixed(1)} L${x(b.t).toFixed(1)},${y(b.level).toFixed(1)}`, charging: a.charging });
  }
  // The open stretch reaches now with the live level.
  const last = pts[pts.length - 1];
  const live = device.percent >= 0;
  if (last && live && now - last.t < 40 * 60) {
    lines.push({ d: `M${Math.max(0, x(last.t)).toFixed(1)},${y(last.level).toFixed(1)} L${x(now).toFixed(1)},${y(device.percent).toFixed(1)}`, charging: last.charging });
  }
  // Forecast: down on battery, up while charging, at the measured rate.
  let forecast: string | null = null;
  const rate = device.charging ? history?.chargeRate : history?.dischargeRate;
  if (live && rate && !device.full) {
    const target = device.charging ? 100 : 0;
    const hoursToTarget = Math.abs(target - device.percent) / rate;
    const end = now + Math.min(12 * HOUR, hoursToTarget * HOUR);
    const endLevel = device.charging ? Math.min(100, device.percent + (rate * (end - now)) / HOUR) : Math.max(0, device.percent - (rate * (end - now)) / HOUR);
    forecast = `M${x(now).toFixed(1)},${y(device.percent).toFixed(1)} L${x(end).toFixed(1)},${y(endLevel).toFixed(1)}`;
    if (end < now + 12 * HOUR) forecast += ` L${W},${y(endLevel).toFixed(1)}`;
  }
  // Hover: a line at the pointer, with the time and the level there (a dot on the line when a reading covers it).
  const hover = hoverT === null ? null : levelAt(hoverT);
  let caption = t("batteryhub.chart");
  if (hoverT !== null) {
    const clock = new Date(hoverT * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    const value = hover ? `${Math.round(hover.level)}%${hover.forecast ? `   (${t("batteryhub.forecast")})` : ""}` : t("batteryhub.noReading");
    caption = `${clock}   ${value}`;
  }

  function levelAt(t: number): { level: number; charging: boolean; forecast: boolean } | null {
    if (t > now) {
      if (!live || device.full) return t - now < 60 ? { level: device.percent, charging: device.charging, forecast: false } : null;
      if (!rate) return null;
      const d = (rate * (t - now)) / HOUR;
      return { level: device.charging ? Math.min(100, device.percent + d) : Math.max(0, device.percent - d), charging: device.charging, forecast: true };
    }
    // Inside a joined pair of readings: on the drawn line between them.
    for (let i = pts.length - 1; i >= 0; i--) {
      const a = pts[i];
      if (a.t > t) continue;
      const b = pts[i + 1];
      if (b && !b.start) {
        const k = b.t > a.t ? (t - a.t) / (b.t - a.t) : 0;
        return { level: a.level + (b.level - a.level) * k, charging: a.charging, forecast: false };
      }
      // The last reading: its stretch is still open up to now while the device is read.
      if (!b && live && now - a.t < 40 * 60) {
        const k = now > a.t ? (t - a.t) / (now - a.t) : 0;
        return { level: a.level + (device.percent - a.level) * k, charging: a.charging, forecast: false };
      }
      return t === a.t ? { level: a.level, charging: a.charging, forecast: false } : null;
    }
    return null;
  }

  const onMove = (e: React.PointerEvent<HTMLDivElement>) => {
    const r = e.currentTarget.getBoundingClientRect();
    const k = Math.min(1, Math.max(0, (e.clientX - r.left) / r.width));
    setHoverT(from + k * 24 * HOUR);
  };

  return (
    <>
      <div className="mt-2.5 whitespace-pre text-[11.5px] lb-muted tabular-nums">{caption}</div>
      <div className="relative mt-1" onPointerMove={onMove} onPointerLeave={() => setHoverT(null)}>
        <svg viewBox={`0 0 ${W} ${H}`} width="100%" height={H} preserveAspectRatio="none" aria-hidden>
          {[25, 50, 75, 100].map((l) => (
            <line key={l} x1={0} x2={W} y1={y(l)} y2={y(l)} stroke="var(--lb-track)" strokeWidth={1} strokeDasharray="2 4" vectorEffect="non-scaling-stroke" />
          ))}
          <line x1={x(now)} x2={x(now)} y1={0} y2={H} stroke="var(--lb-track)" strokeWidth={1} vectorEffect="non-scaling-stroke" />
          {lines.map((l, i) => (
            <path key={i} d={l.d} fill="none" stroke={l.charging ? "var(--lb-green)" : "var(--lb-accent)"} strokeWidth={2.2} strokeLinecap="round" vectorEffect="non-scaling-stroke" />
          ))}
          {forecast && <path d={forecast} fill="none" stroke="var(--lb-accent)" strokeOpacity={0.55} strokeWidth={1.8} strokeDasharray="4 4" vectorEffect="non-scaling-stroke" />}
          {hoverT !== null && <line x1={x(hoverT)} x2={x(hoverT)} y1={0} y2={H} stroke="currentColor" strokeOpacity={0.75} strokeWidth={1} vectorEffect="non-scaling-stroke" />}
        </svg>
        {live && <Dot x={x(now)} y={y(device.percent)} charging={device.charging} />}
        {hover && hoverT !== null && <Dot x={x(hoverT)} y={y(hover.level)} charging={hover.charging} faded={hover.forecast} />}
      </div>
    </>
  );
}

/** A round marker over the stretched chart: x in chart units (0..W), y in pixels. */
function Dot({ x, y, charging, faded }: { x: number; y: number; charging: boolean; faded?: boolean }) {
  return (
    <span
      className="pointer-events-none absolute h-[8px] w-[8px] rounded-full"
      style={{ left: `calc(${(x / W) * 100}% - 4px)`, top: y - 4, background: charging ? "var(--lb-green)" : "var(--lb-accent)", opacity: faded ? 0.6 : 1 }}
    />
  );
}

// ---------------------------------------------------------------- card

function HubCard({ device, onDashboard }: { device: HubDevice; onDashboard: () => void }) {
  const { t } = useI18n();
  const [history, setHistory] = useState<HubHistory | null>(null);
  const [now, setNow] = useState(() => Date.now() / 1000);
  useEffect(() => {
    let alive = true;
    const load = () => {
      setNow(Date.now() / 1000);
      void ipc
        .batteryhubHistory(device.key)
        .then((h) => alive && setHistory(h))
        .catch(() => undefined);
    };
    load();
    const timer = window.setInterval(load, 60_000);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, [device.key, device.percent, device.charging]);

  const Icon = ICONS[device.kind] ?? BatteryMedium;
  const live = device.percent >= 0;
  const rate = device.charging ? history?.chargeRate : history?.dischargeRate;
  let left: string;
  if (device.full || (device.charging && device.percent >= 100)) left = t("batteryhub.fully");
  else if (!live || !rate) left = t("batteryhub.noEstimate");
  else if (device.charging) left = t("batteryhub.fullIn", { time: fmtHours((100 - device.percent) / rate) });
  else left = t("batteryhub.left", { time: fmtHours(device.percent / rate) });

  return (
    <div className="flex flex-col">
      <div className="flex items-center gap-2">
        <Icon size={17} strokeWidth={2.2} className="shrink-0" />
        <div className="truncate text-[14px] font-semibold" title={device.name}>
          {device.name}
        </div>
      </div>
      <div className="mt-1.5 flex items-baseline gap-3">
        <span className="text-[30px] font-semibold leading-none tabular-nums">
          {live ? `${device.percent}%` : "?"}
        </span>
        {device.charging && <Zap size={15} strokeWidth={2.6} style={{ color: "var(--lb-green)" }} />}
        <span className="text-[11.5px] lb-muted">{age(t, device.measuredAt, now)}</span>
      </div>
      <div className={`mt-2 text-[12px] ${rate ? "" : "lb-muted"}`}>{left}</div>
      <ProgressBar value={live ? device.percent : 0} color={device.charging ? "var(--lb-green)" : "var(--lb-accent)"} height={6} className="mt-1.5" />
      {device.via && <div className="mt-2 text-[12px] lb-muted">{device.via}</div>}
      <HubChart device={device} history={history} now={now} />
      <div className="mt-1 flex justify-between text-[11px] lb-faint">
        <span>{t("batteryhub.ago", { time: "12 h" })}</span>
        <span>{t("batteryhub.now")}</span>
        <span>{t("batteryhub.inTime", { time: "12 h" })}</span>
      </div>
      <button className="lb-icon-btn lb-focus mt-3 h-7 self-start px-2.5 text-[12px] font-semibold" style={{ background: "var(--lb-track)" }} onClick={onDashboard}>
        {t("batteryhub.open")}
      </button>
    </div>
  );
}

// ---------------------------------------------------------------- widget

export function BatteryHubWidget({ preview }: WidgetProps) {
  const { t } = useI18n();
  const ref = useRef<HTMLDivElement | null>(null);
  const anchor = useRef<HTMLElement | null>(null);
  const [open, setOpen] = useState(false);
  const [cardKey, setCardKey] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [polled, setPolled] = usePolled(ipc.batteryhubState, 15_000, !preview);
  const state = preview ? SAMPLE : polled;
  const devices = (state?.devices ?? []).filter((d) => d.connected);
  const cardDevice = devices.find((d) => d.key === cardKey) ?? null;
  // The card keeps its content while it animates out.
  const lastCard = useRef<HubDevice | null>(null);
  if (cardDevice) lastCard.current = cardDevice;
  const shown = cardDevice ?? lastCard.current;

  const openDashboard = (d: HubDevice) => {
    setError(null);
    setCardKey(null);
    void ipc.batteryhubOpen(d.key).catch((e) => setError(errorMessage(e)));
  };
  const start = () => {
    setError(null);
    void ipc
      .batteryhubLaunch()
      .then(() => window.setTimeout(() => void ipc.batteryhubState().then(setPolled).catch(() => undefined), 2500))
      .catch((e) => setError(errorMessage(e)));
    setOpen(false);
  };

  const height = "calc(var(--lb-height) - 2 * var(--lb-padding))";

  if (devices.length === 0) {
    const message = !state ? t("common.loading") : !state.installed ? t("batteryhub.notInstalled") : !state.running ? t("batteryhub.notRunning") : t("batteryhub.noDevices");
    return (
      <>
        <div
          ref={ref}
          role="button"
          tabIndex={0}
          aria-label={t("widget.batteryhub.name")}
          title={message}
          className="lb-card lb-focus relative flex shrink-0 cursor-pointer items-center justify-center"
          data-fit="icon"
          style={{ height }}
          onClick={() => !preview && setOpen((o) => !o)}
          onKeyDown={(e) => (e.key === "Enter" || e.key === " ") && !preview && setOpen((o) => !o)}
        >
          <BatteryMedium size={17} strokeWidth={2.2} className="lb-muted" />
        </div>
        <Popover anchor={ref} open={open} onClose={() => setOpen(false)} width={260} testId="batteryhub-flyout">
          <div className="mb-1.5 font-semibold">{t("widget.batteryhub.name")}</div>
          <div className="text-[12px] lb-muted">{message}</div>
          {error && <div className="mt-2 text-[11.5px]" style={{ color: "var(--lb-red)" }}>{error}</div>}
          {state?.installed && !state.running && (
            <button className="lb-icon-btn lb-focus mt-2.5 h-7 px-2.5 text-[12px] font-semibold" style={{ background: "var(--lb-track)" }} onClick={start}>
              {t("batteryhub.start")}
            </button>
          )}
        </Popover>
      </>
    );
  }

  return (
    <>
      <div ref={ref} className="lb-card relative flex shrink-0 items-center gap-0.5 px-1" style={{ height }} title={error ?? undefined}>
        {devices.map((d) => {
          const Icon = ICONS[d.kind] ?? BatteryMedium;
          const level = d.percent >= 0 ? `${d.percent}%` : "?";
          return (
            <button
              key={d.key}
              className="lb-icon-btn lb-focus flex h-[calc(100%-6px)] items-center gap-1 px-1.5 text-[12.5px] font-semibold tabular-nums"
              title={d.name}
              aria-label={`${d.name} ${level}`}
              onClick={(e) => {
                if (preview) return;
                anchor.current = e.currentTarget;
                setCardKey((k) => (k === d.key ? null : d.key));
              }}
            >
              <Icon size={16} strokeWidth={2.2} className={d.asleep ? "lb-muted" : ""} />
              {d.charging && <Zap size={11} strokeWidth={2.6} style={{ color: "var(--lb-green)" }} />}
              <span>{level}</span>
            </button>
          );
        })}
      </div>
      <Popover anchor={anchor} open={cardDevice !== null} onClose={() => setCardKey(null)} width={340} testId="batteryhub-card">
        {shown && <HubCard device={shown} onDashboard={() => openDashboard(shown)} />}
      </Popover>
    </>
  );
}
