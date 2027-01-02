import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { disable, enable, isEnabled } from "@tauri-apps/plugin-autostart";
import { applyTheme } from "./theme";
import {
  defaultSettings,
  idlePlayback,
  type ActivityEntry,
  type AppSettings,
  type CastDevice,
  type DiscoveryStatus,
  type LocalPlayback,
  type Page,
  type PlaybackMetrics,
  type PlaybackStatus,
  type ThemePreference,
} from "./types";

const emptyDiscovery: DiscoveryStatus = {
  running: false,
  error: null,
  serviceType: "_googlecast._tcp.local.",
};

export default function App() {
  const [page, setPage] = useState<Page>("speakers");
  const [settings, setSettings] = useState<AppSettings>(defaultSettings);
  const [settingsReady, setSettingsReady] = useState(false);
  const [persistSettings, setPersistSettings] = useState(true);
  const [devices, setDevices] = useState<CastDevice[]>([]);
  const [discovery, setDiscovery] = useState<DiscoveryStatus>(emptyDiscovery);
  const [refreshing, setRefreshing] = useState(false);
  const [playback, setPlayback] = useState<PlaybackStatus>(idlePlayback);
  const [metrics, setMetrics] = useState<PlaybackMetrics | null>(null);
  const [volume, setVolume] = useState(80);
  const [activity, setActivity] = useState<ActivityEntry[]>([]);
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [toast, setToast] = useState<string | null>(null);
  const [pin, setPin] = useState("");
  const [version, setVersion] = useState("0.2.0");

  const defaultDeviceId = useRef(settings.defaultDeviceId);
  defaultDeviceId.current = settings.defaultDeviceId;
  const skipNextSave = useRef(true);
  const toastTimer = useRef<number | null>(null);

  const showToast = useCallback((message: string) => {
    setToast(message);
    if (toastTimer.current) window.clearTimeout(toastTimer.current);
    toastTimer.current = window.setTimeout(() => setToast(null), 2400);
  }, []);

  const updateSettings = useCallback((patch: Partial<AppSettings>) => {
    setPersistSettings(true);
    skipNextSave.current = false;
    setSettings((current) => ({ ...current, ...patch }));
  }, []);

  useEffect(() => {
    let cancelled = false;
    async function load() {
      if (!isTauri()) {
        if (!cancelled) setSettingsReady(true);
        return;
      }
      try {
        const [saved, ver, vol, logEntries] = await Promise.all([
          invoke<AppSettings>("get_settings"),
          invoke<string>("get_app_version").catch(() => "0.2.0"),
          invoke<number>("get_playback_volume").catch(() => 80),
          invoke<ActivityEntry[]>("get_activity_log").catch(() => []),
        ]);
        const autostart = await isEnabled().catch(() => saved.startWithWindows);
        if (cancelled) return;
        const next = { ...defaultSettings, ...saved, startWithWindows: autostart };
        skipNextSave.current = true;
        setSettings(next);
        setVersion(ver);
        setVolume(Math.round(vol));
        setActivity(logEntries);
        applyTheme(next.theme);
      } catch (error) {
        console.error(error);
        if (!cancelled) {
          setPersistSettings(false);
          showToast("Could not load settings; using defaults.");
        }
      } finally {
        if (!cancelled) setSettingsReady(true);
      }
    }
    void load();
    return () => {
      cancelled = true;
    };
  }, [showToast]);

  useEffect(() => {
    if (!settingsReady) return;
    applyTheme(settings.theme);
    if (!isTauri() || !persistSettings || skipNextSave.current) {
      skipNextSave.current = false;
      return;
    }
    void invoke("save_settings", { settings }).catch((error) => {
      console.error(error);
      showToast("Could not save settings.");
    });
  }, [settings, settingsReady, persistSettings, showToast]);

  useEffect(() => {
    if (!isTauri()) return;
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = () => {
      if (settings.theme === "system") applyTheme("system");
    };
    media.addEventListener("change", onChange);
    return () => media.removeEventListener("change", onChange);
  }, [settings.theme]);

  const refreshDevices = useCallback(async (probe = false) => {
    if (!isTauri()) {
      setDiscovery({
        ...emptyDiscovery,
        error: "Speaker discovery runs in the NestCast desktop window.",
      });
      return;
    }
    setRefreshing(true);
    try {
      const status = probe
        ? await invoke<DiscoveryStatus>("refresh_discovery")
        : await invoke<DiscoveryStatus>("discovery_status");
      const found = await invoke<CastDevice[]>("list_cast_devices");
      setDevices(found);
      setDiscovery(status);
    } catch (error) {
      setDiscovery({
        running: false,
        error: error instanceof Error ? error.message : String(error),
        serviceType: emptyDiscovery.serviceType,
      });
    } finally {
      setRefreshing(false);
    }
  }, []);

  const startPlayback = useCallback(
    async (deviceId?: string | null) => {
      if (!isTauri()) {
        showToast("Playback runs in the NestCast desktop window.");
        return;
      }
      const target = deviceId ?? defaultDeviceId.current;
      if (!target) {
        showToast("Choose a device first.");
        return;
      }
      try {
        setMetrics(null);
        setPlayback(await invoke<PlaybackStatus>("start_playback", { deviceId: target }));
      } catch (error) {
        showToast(error instanceof Error ? error.message : String(error));
      }
    },
    [showToast],
  );

  const stopPlayback = useCallback(async () => {
    if (!isTauri()) return;
    try {
      setPlayback(await invoke<PlaybackStatus>("stop_playback"));
      setMetrics(null);
    } catch (error) {
      showToast(error instanceof Error ? error.message : String(error));
    }
  }, [showToast]);

  useEffect(() => {
    let unlistenDevices: (() => void) | undefined;
    let unlistenTray: (() => void) | undefined;
    let unlistenStatus: (() => void) | undefined;
    let unlistenPlayback: (() => void) | undefined;
    let unlistenMetrics: (() => void) | undefined;
    let unlistenActivity: (() => void) | undefined;
    let timer = 0;

    void (async () => {
      if (!isTauri()) {
        await refreshDevices();
        return;
      }
      unlistenDevices = await listen<CastDevice[]>("cast-devices", (event) => {
        setDevices(event.payload);
        setDiscovery((current) => ({ ...current, running: true, error: null }));
      });
      unlistenStatus = await listen<DiscoveryStatus>("discovery-status", (event) =>
        setDiscovery(event.payload),
      );
      unlistenPlayback = await listen<PlaybackStatus>("playback-status", (event) => {
        setPlayback(event.payload);
        if (event.payload.state !== "streaming") setMetrics(null);
        if (!event.payload.needsPin) setPin("");
      });
      unlistenMetrics = await listen<PlaybackMetrics>("playback-metrics", (event) => {
        setMetrics(event.payload);
      });
      unlistenActivity = await listen<ActivityEntry>("activity-event", (event) => {
        setActivity((current) => [...current.slice(-99), event.payload]);
      });
      unlistenTray = await listen<string>("tray-action", (event) => {
        if (event.payload === "start") {
          setPage("speakers");
          void startPlayback(defaultDeviceId.current);
        }
        if (event.payload === "stop") {
          void stopPlayback();
        }
      });
      try {
        setPlayback(await invoke<PlaybackStatus>("playback_status"));
      } catch (error) {
        console.error(error);
      }
      await refreshDevices(true);
      timer = window.setInterval(() => {
        if (!document.hidden) void refreshDevices(false);
      }, 4000);
    })();

    return () => {
      unlistenDevices?.();
      unlistenTray?.();
      unlistenStatus?.();
      unlistenPlayback?.();
      unlistenMetrics?.();
      unlistenActivity?.();
      window.clearInterval(timer);
    };
  }, [refreshDevices, startPlayback, stopPlayback]);

  // Escape cancels PIN overlay
  useEffect(() => {
    if (!playback.needsPin) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") void stopPlayback();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [playback.needsPin, stopPlayback]);

  async function setStartWithWindows(enabled: boolean) {
    updateSettings({ startWithWindows: enabled });
    if (!isTauri()) return;
    try {
      if (enabled) await enable();
      else await disable();
    } catch (error) {
      updateSettings({ startWithWindows: !enabled });
      showToast(error instanceof Error ? error.message : "Could not change startup.");
    }
  }

  async function submitPin() {
    if (!isTauri()) return;
    try {
      await invoke("submit_airplay_pin", { pin });
      setPin("");
    } catch (error) {
      showToast(error instanceof Error ? error.message : String(error));
    }
  }

  async function handleVolumeChange(next: number) {
    setVolume(next);
    if (!isTauri()) return;
    try {
      await invoke<number>("set_playback_volume", { volume: next });
    } catch (error) {
      console.error(error);
    }
  }

  async function openLogsDir() {
    if (!isTauri()) return;
    try {
      await invoke<string>("open_logs_dir");
    } catch (error) {
      showToast(error instanceof Error ? error.message : String(error));
    }
  }

  async function clearActivity() {
    setActivity([]);
    if (!isTauri()) return;
    await invoke("clear_activity_log").catch(() => {});
  }

  async function forgetPairing(deviceId: string, name: string) {
    if (!isTauri()) return;
    try {
      await invoke("forget_pairing", { deviceId });
      showToast(`Forgot saved pairing for ${name}.`);
    } catch (error) {
      showToast(error instanceof Error ? error.message : String(error));
    }
  }

  async function copyDiagnostics() {
    const lines = [
      `NestCast v${version}`,
      `State: ${playback.state}${playback.error ? ` — ${playback.error}` : ""}`,
      playback.detail ? `Detail: ${playback.detail}` : null,
      metrics
        ? `Metrics: elapsed=${metrics.elapsedSec}s rtt=${metrics.rttMs ?? "?"}ms retx=${metrics.retransmits} underruns=${metrics.underruns} quality=${metrics.quality}`
        : null,
      "",
      "Recent activity:",
      ...activity.slice(-15).map((e) => `${shortTime(e.timestamp)} [${e.level}] ${e.message}${e.detail ? ` (${e.detail})` : ""}`),
    ].filter((line): line is string => line !== null);
    try {
      await navigator.clipboard.writeText(lines.join("\n"));
      showToast("Diagnostics copied.");
    } catch {
      showToast("Could not access clipboard.");
    }
  }

  const onlineCount = devices.filter((d) => d.online).length;
  const busy = playback.state === "pairing" || playback.state === "streaming";
  const activeDevice = useMemo(
    () => devices.find((d) => d.id === playback.deviceId) ?? null,
    [devices, playback.deviceId],
  );
  const pinTargetName = activeDevice?.name ?? "the device";

  return (
    <div className="app">
      <aside className="rail">
        <button type="button" className="brand" onClick={() => setPage("speakers")}>
          <span className="mark" aria-hidden="true">
            <NestCastLogo />
          </span>
          <span className="brand-copy">
            <strong>NestCast</strong>
            <span>Local wireless audio</span>
          </span>
        </button>

        <nav className="nav" aria-label="Primary">
          <button
            type="button"
            className={page === "speakers" ? "nav-btn is-active" : "nav-btn"}
            aria-current={page === "speakers" ? "page" : undefined}
            onClick={() => setPage("speakers")}
          >
            <DevicesIcon />
            <span>Devices</span>
          </button>
          <button
            type="button"
            className={page === "settings" ? "nav-btn is-active" : "nav-btn"}
            aria-current={page === "settings" ? "page" : undefined}
            onClick={() => setPage("settings")}
          >
            <SlidersIcon />
            <span>Settings</span>
          </button>
        </nav>

        <div className="rail-foot">
          <span className="rail-online">
            <span className={onlineCount > 0 ? "live-dot is-on" : "live-dot"} />
            <span>{onlineCount ? `${onlineCount} online` : "No devices"}</span>
          </span>
          <span className="rail-ver">v{version}</span>
        </div>
      </aside>

      <div className="shell">
        <main className="main">
          {page === "speakers" ? (
            <DevicesView
              devices={devices}
              discovery={discovery}
              refreshing={refreshing}
              defaultDeviceId={settings.defaultDeviceId}
              localPlayback={settings.localPlayback}
              playback={playback}
              metrics={metrics}
              volume={volume}
              onVolume={(v) => void handleVolumeChange(v)}
              onRefresh={() => void refreshDevices(true)}
              onPlay={(id) => void startPlayback(id)}
              onStop={() => void stopPlayback()}
              onCopyDetails={() => void copyDiagnostics()}
              onLocalPlayback={(localPlayback) => updateSettings({ localPlayback })}
              onSelectDefault={(id) => {
                updateSettings({ defaultDeviceId: id });
                const chosen = devices.find((d) => d.id === id);
                if (chosen) showToast(`Default set to ${chosen.name}`);
              }}
            />
          ) : (
            <SettingsView
              settings={settings}
              devices={devices}
              version={version}
              onTheme={(theme) => updateSettings({ theme })}
              onMinimized={(startMinimized) => updateSettings({ startMinimized })}
              onStartup={(enabled) => void setStartWithWindows(enabled)}
              onDefaultDevice={(defaultDeviceId) => updateSettings({ defaultDeviceId })}
              onLocalPlayback={(localPlayback) => updateSettings({ localPlayback })}
              onForgetPairing={(id, name) => void forgetPairing(id, name)}
              onOpenLogs={() => void openLogsDir()}
              onCopyDiagnostics={() => void copyDiagnostics()}
            />
          )}
        </main>

        {page === "settings" && busy && (
          <div className="mini-bar" role="status">
            <span className={playback.state === "streaming" ? "status-dot is-live" : "status-dot is-pairing"} />
            <div className="mini-bar-copy">
              <strong>
                {playback.state === "streaming"
                  ? `${activeDevice?.role === "display" ? "Mirroring to" : "Streaming to"} ${activeDevice?.name ?? "device"}`
                  : `Connecting to ${activeDevice?.name ?? "device"}…`}
              </strong>
              <span>
                {metrics ? formatElapsed(metrics.elapsedSec) : "Establishing session"}
                {metrics?.rttMs != null ? ` · ${metrics.rttMs} ms` : ""}
              </span>
            </div>
            {playback.state === "streaming" && metrics?.supportsVolume && (
              <div className="volume-group">
                <VolumeIcon />
                <input
                  type="range"
                  min={0}
                  max={100}
                  value={volume}
                  aria-label="AirPlay volume"
                  onChange={(e) => void handleVolumeChange(Number(e.target.value))}
                />
                <span className="volume-val">{volume}%</span>
              </div>
            )}
            <button type="button" className="ghost is-sm is-danger" onClick={() => void stopPlayback()}>
              Stop
            </button>
          </div>
        )}

        <ActivityDrawer
          open={drawerOpen}
          entries={activity}
          onToggle={() => setDrawerOpen((v) => !v)}
          onClear={() => void clearActivity()}
          onOpenLogs={() => void openLogsDir()}
        />
      </div>

      {toast && (
        <div className="toast" role="status" aria-live="polite">
          {toast}
        </div>
      )}

      {playback.needsPin && (
        <div
          className="pin-overlay"
          role="dialog"
          aria-modal="true"
          aria-labelledby="pin-title"
          onClick={(e) => {
            if (e.target === e.currentTarget) void stopPlayback();
          }}
        >
          <form
            className="pin-card"
            onSubmit={(event) => {
              event.preventDefault();
              void submitPin();
            }}
          >
            <p className="eyebrow">AirPlay pairing</p>
            <h2 id="pin-title">Enter the PIN on {pinTargetName}</h2>
            <p className="sub">The PIN is used once and is never saved or logged.</p>
            <input
              value={pin}
              onChange={(event) => setPin(event.target.value.replace(/\D/g, "").slice(0, 8))}
              inputMode="numeric"
              autoFocus
              aria-label="AirPlay PIN"
            />
            <div className="pin-actions">
              <button type="button" className="ghost" onClick={() => void stopPlayback()}>
                Cancel
              </button>
              <button type="submit" className="chip-btn" disabled={pin.length < 4}>
                Pair
              </button>
            </div>
          </form>
        </div>
      )}
    </div>
  );
}

function DevicesView({
  devices,
  discovery,
  refreshing,
  defaultDeviceId,
  localPlayback,
  playback,
  metrics,
  volume,
  onVolume,
  onRefresh,
  onSelectDefault,
  onPlay,
  onStop,
  onCopyDetails,
  onLocalPlayback,
}: {
  devices: CastDevice[];
  discovery: DiscoveryStatus;
  refreshing: boolean;
  defaultDeviceId: string | null;
  localPlayback: LocalPlayback;
  playback: PlaybackStatus;
  metrics: PlaybackMetrics | null;
  volume: number;
  onVolume: (value: number) => void;
  onRefresh: () => void;
  onSelectDefault: (id: string) => void;
  onPlay: (id: string) => void;
  onStop: () => void;
  onCopyDetails: () => void;
  onLocalPlayback: (value: LocalPlayback) => void;
}) {
  const saved = devices.find((d) => matchesSavedDevice(d.id, defaultDeviceId)) ?? null;
  const busy = playback.state === "pairing" || playback.state === "streaming";
  const featured = busy
    ? devices.find((d) => d.id === playback.deviceId) ?? null
    : saved ??
      devices.find((d) => d.online && d.protocol === "airplay") ??
      devices.find((d) => d.online) ??
      null;

  const onlineCount = devices.filter((d) => d.online).length;
  const readyDevices = devices.filter((d) => d.online && d.protocol === "airplay");
  const castDevices = devices.filter((d) => d.online && d.protocol !== "airplay");
  const offlineDevices = devices.filter((d) => !d.online);

  const audioTarget = featured ? featured.role !== "display" : false;
  const canPlay = Boolean(featured?.online && featured.protocol === "airplay" && !busy);
  const showFooter = Boolean(featured?.online && featured.protocol === "airplay");
  const showVolume = playback.state === "streaming" && Boolean(metrics?.supportsVolume);
  const showErrorStrip = playback.state === "error" && Boolean(playback.error);

  return (
    <section className="page">
      <header className="page-head">
        <div>
          <p className="eyebrow">Local network</p>
          <h1>Devices</h1>
          <p className="sub">
            {discovery.error
              ? discovery.error
              : discovery.running
                ? `${onlineCount} online · AirPlay ready${castDevices.length ? ` · ${castDevices.length} Cast detected` : ""}`
                : "Starting local discovery…"}
          </p>
        </div>
        <button
          type="button"
          className={refreshing ? "ghost is-spin" : "ghost"}
          onClick={onRefresh}
          disabled={refreshing}
        >
          <RefreshIcon />
          Refresh
        </button>
      </header>

      <div className="hero">
        <div className="hero-main">
          <div className={playback.state === "streaming" ? "hero-art is-streaming" : "hero-art"}>
            <DeviceSilhouette device={featured} />
          </div>

          <div className="hero-copy">
            <p className="eyebrow">
              {!busy && saved && !saved.online
                ? "Saved device offline"
                : featured
                  ? `${featured.kind}`
                  : busy
                    ? "In use"
                    : "Searching"}
            </p>
            <div className="hero-title-row">
              <h2>{featured ? featured.name : busy ? "Active device" : "No device selected"}</h2>
              {playback.state === "streaming" && metrics && (
                <span className={`q-badge is-${metrics.quality}`}>
                  {qualityLabel(metrics.quality)}
                  {metrics.rttMs != null ? ` · ${metrics.rttMs} ms` : ""}
                </span>
              )}
            </div>
            <p className="hero-meta">
              {featured
                ? `${protocolLabel(featured.protocol)} · ${featured.model ?? featured.kind} · ${featured.ip || "address pending"}`
                : "Keep speakers and TVs on the same Wi-Fi network as this PC."}
            </p>
            <div className="hero-status" aria-live="polite">
              <span
                className={
                  "status-pill" +
                  (playback.state === "streaming"
                    ? " is-live"
                    : playback.state === "pairing"
                      ? " is-pairing"
                      : playback.state === "error"
                        ? " is-error"
                        : "")
                }
              >
                <span
                  className={
                    "status-dot" +
                    (playback.state === "streaming"
                      ? " is-live"
                      : playback.state === "pairing"
                        ? " is-pairing"
                        : playback.state === "error"
                          ? " is-error"
                          : "")
                  }
                />
                {playbackStatusText(playback, featured)}
              </span>
              {playback.state === "streaming" && metrics && (
                <>
                  <span className="elapsed">{formatElapsed(metrics.elapsedSec)}</span>
                  <AudioMeters level={metrics.audioLevel} />
                </>
              )}
            </div>
          </div>

          <div className="transport-wrap">
            <button
              type="button"
              className={
                playback.state === "streaming"
                  ? "transport is-stop"
                  : playback.state === "pairing"
                    ? "transport is-pairing"
                    : canPlay
                      ? "transport is-ready"
                      : "transport"
              }
              disabled={!busy && !canPlay}
              aria-label={
                playback.state === "streaming"
                  ? "Stop streaming"
                  : playback.state === "pairing"
                    ? "Cancel pairing"
                    : canPlay
                      ? audioTarget
                        ? "Start audio playback"
                        : "Start screen mirroring"
                      : "Playback unavailable"
              }
              onClick={() => {
                if (busy) onStop();
                else if (featured && canPlay) onPlay(featured.id);
              }}
            >
              {busy ? <StopIcon /> : audioTarget || !featured ? <PlayIcon /> : <MirrorIcon />}
            </button>
            <span>
              {playback.state === "streaming"
                ? "Stop"
                : playback.state === "pairing"
                  ? "Cancel"
                  : canPlay
                    ? audioTarget
                      ? "Play"
                      : "Mirror"
                    : "Unavailable"}
            </span>
          </div>
        </div>

        {showErrorStrip && (
          <div className="hero-error" role="alert">
            <div className="hero-error-top">
              <span className="hero-error-msg">
                <AlertIcon />
                {playback.error}
              </span>
              <div className="hero-error-actions">
                <button type="button" className="ghost is-sm" onClick={onCopyDetails}>
                  Copy details
                </button>
                {featured?.online && featured.protocol === "airplay" && (
                  <button type="button" className="ghost is-sm" onClick={() => onPlay(featured.id)}>
                    Retry
                  </button>
                )}
              </div>
            </div>
            {playback.detail && playback.detail !== playback.error && (
              <details className="hero-error-detail">
                <summary>Technical details</summary>
                <code>{playback.detail}</code>
              </details>
            )}
          </div>
        )}

        {showFooter && (
          <div className="hero-foot">
            <div className="routing-group">
              <span className="routing-label">Hear audio on</span>
              <LocalPlaybackPicker value={localPlayback} onChange={onLocalPlayback} />
            </div>
            {showVolume && (
              <div className="volume-group">
                <VolumeIcon />
                <input
                  type="range"
                  min={0}
                  max={100}
                  value={volume}
                  aria-label="Speaker volume"
                  onChange={(e) => onVolume(Number(e.target.value))}
                />
                <span className="volume-val">{volume}%</span>
              </div>
            )}
          </div>
        )}
      </div>

      {devices.length === 0 ? (
        <div className="empty">
          <SpeakerGlyph />
          <h2>Waiting for devices on your network</h2>
          <p className={discovery.error ? "error-text" : undefined}>
            {discovery.error ??
              "Keep this PC, your speakers, and TVs on the same Wi-Fi network. NestCast scans automatically with mDNS."}
          </p>
        </div>
      ) : (
        <>
          {readyDevices.length > 0 && (
            <>
              <div className="section-head">
                <span>
                  Ready to play <b>{readyDevices.length}</b>
                </span>
                <span>AirPlay</span>
              </div>
              <div className="device-grid">
                {readyDevices.map((device) => (
                  <DeviceCard
                    key={device.id}
                    device={device}
                    isDefault={matchesSavedDevice(device.id, defaultDeviceId)}
                    isActive={busy && playback.deviceId === device.id}
                    activeState={
                      (playback.state === "pairing" || playback.state === "streaming") &&
                      playback.deviceId === device.id
                        ? playback.state
                        : null
                    }
                    onSelect={() => onSelectDefault(device.id)}
                    onQuickPlay={!busy ? () => onPlay(device.id) : undefined}
                  />
                ))}
              </div>
            </>
          )}

          {castDevices.length > 0 && (
            <>
              <div className="section-head">
                <span>
                  Detected · Cast coming soon <b>{castDevices.length}</b>
                </span>
                <span>Google Cast</span>
              </div>
              <div className="device-grid">
                {castDevices.map((device) => (
                  <DeviceCard
                    key={device.id}
                    device={device}
                    isDefault={matchesSavedDevice(device.id, defaultDeviceId)}
                    isActive={false}
                    activeState={null}
                    onSelect={() => onSelectDefault(device.id)}
                  />
                ))}
              </div>
            </>
          )}

          {offlineDevices.length > 0 && (
            <>
              <div className="section-head">
                <span>
                  Offline <b>{offlineDevices.length}</b>
                </span>
              </div>
              <div className="device-grid">
                {offlineDevices.map((device) => (
                  <DeviceCard
                    key={device.id}
                    device={device}
                    isDefault={matchesSavedDevice(device.id, defaultDeviceId)}
                    isActive={false}
                    activeState={null}
                    onSelect={() => {}}
                  />
                ))}
              </div>
            </>
          )}
        </>
      )}
    </section>
  );
}

function DeviceCard({
  device,
  isDefault,
  isActive,
  activeState,
  onSelect,
  onQuickPlay,
}: {
  device: CastDevice;
  isDefault: boolean;
  isActive: boolean;
  activeState: "pairing" | "streaming" | null;
  onSelect: () => void;
  onQuickPlay?: () => void;
}) {
  const display = device.role === "display";
  return (
    <div
      className={
        "device-card" +
        (isDefault ? " is-selected" : "") +
        (isActive ? " is-active" : "") +
        (device.online ? "" : " is-offline")
      }
    >
      <button
        type="button"
        className="device-select"
        disabled={!device.online}
        onClick={onSelect}
        title={device.online ? `Select ${device.name} as default` : `${device.name} is offline`}
      >
        <span className="device-icon">{display ? <TvGlyph /> : <SpeakerGlyph />}</span>
        <span className="device-info">
          <span className="device-name-row">
            <strong>{device.name}</strong>
          </span>
          <span className="device-sub">
            {device.kind} · {device.online ? device.ip || "address pending" : formatLastSeen(device.lastSeenMs)}
          </span>
          <span className="device-pills">
            {activeState === "streaming" && <span className="pill is-ok">Streaming</span>}
            {activeState === "pairing" && <span className="pill is-accent">Connecting</span>}
            {!activeState && (
              <span className={device.online ? "pill is-ok" : "pill is-off"}>
                {device.online ? "Online" : "Offline"}
              </span>
            )}
            <span className="pill">{display ? "Video" : "Audio"}</span>
            {isDefault && <span className="pill is-accent">Default</span>}
          </span>
        </span>
      </button>
      {onQuickPlay ? (
        <button
          type="button"
          className="quick-play"
          aria-label={`${display ? "Mirror to" : "Play on"} ${device.name}`}
          title={display ? "Mirror screen" : "Play audio"}
          onClick={onQuickPlay}
        >
          {display ? <MirrorIcon /> : <PlayIcon />}
        </button>
      ) : (
        <span />
      )}
    </div>
  );
}

function SettingsView({
  settings,
  devices,
  version,
  onTheme,
  onMinimized,
  onStartup,
  onDefaultDevice,
  onLocalPlayback,
  onForgetPairing,
  onOpenLogs,
  onCopyDiagnostics,
}: {
  settings: AppSettings;
  devices: CastDevice[];
  version: string;
  onTheme: (theme: ThemePreference) => void;
  onMinimized: (enabled: boolean) => void;
  onStartup: (enabled: boolean) => void;
  onDefaultDevice: (id: string | null) => void;
  onLocalPlayback: (value: LocalPlayback) => void;
  onForgetPairing: (id: string, name: string) => void;
  onOpenLogs: () => void;
  onCopyDiagnostics: () => void;
}) {
  const matchedDefault = devices.find((d) => matchesSavedDevice(d.id, settings.defaultDeviceId));
  const knownDefault = Boolean(settings.defaultDeviceId && matchedDefault);

  return (
    <section className="page">
      <header className="page-head">
        <div>
          <p className="eyebrow">Preferences</p>
          <h1>Settings</h1>
          <p className="sub">Appearance, startup, audio routing, and diagnostics.</p>
        </div>
      </header>

      <div className="settings-group">
        <p className="settings-group-title">Appearance & startup</p>
        <div className="settings-card">
          <div className="setting-row">
            <div className="setting-copy">
              <strong>Theme</strong>
              <span>Match Windows, or lock light or dark.</span>
            </div>
            <ThemePicker value={settings.theme} onChange={onTheme} />
          </div>
          <div className="setting-row">
            <div className="setting-copy">
              <strong>Start with Windows</strong>
              <span>Launch NestCast automatically when you sign in.</span>
            </div>
            <Switch checked={settings.startWithWindows} label="Start with Windows" onChange={onStartup} />
          </div>
          <div className="setting-row">
            <div className="setting-copy">
              <strong>Start in the tray</strong>
              <span>Closing the window keeps NestCast running. Quit from the tray menu.</span>
            </div>
            <Switch
              checked={settings.startMinimized}
              label="Start minimized to the tray"
              onChange={onMinimized}
            />
          </div>
        </div>
      </div>

      <div className="settings-group">
        <p className="settings-group-title">Playback</p>
        <div className="settings-card">
          <div className="setting-row is-stacked">
            <div className="setting-copy">
              <strong>Local playback</strong>
              <span>Choose whether this PC stays audible while streaming.</span>
            </div>
            <div className="radio-stack" role="radiogroup" aria-label="Local playback">
              <button
                type="button"
                role="radio"
                aria-checked={settings.localPlayback === "both"}
                className={settings.localPlayback === "both" ? "radio-card is-active" : "radio-card"}
                onClick={() => onLocalPlayback("both")}
              >
                <div>
                  <strong>This PC and speaker</strong>
                  <span>Keep hearing system audio on this computer while streaming.</span>
                </div>
                <span className="radio-dot" aria-hidden="true" />
              </button>
              <button
                type="button"
                role="radio"
                aria-checked={settings.localPlayback === "speaker"}
                className={settings.localPlayback === "speaker" ? "radio-card is-active" : "radio-card"}
                onClick={() => onLocalPlayback("speaker")}
              >
                <div>
                  <strong>Speaker only</strong>
                  <span>Mutes this PC once streaming starts and restores it on stop.</span>
                </div>
                <span className="radio-dot" aria-hidden="true" />
              </button>
            </div>
          </div>

          <div className="setting-row">
            <div className="setting-copy">
              <strong>Audio format</strong>
              <span>AirPlay 2 realtime stream from Windows output mix.</span>
            </div>
            <span className="readonly-badge">Lossless ALAC · 44.1 kHz</span>
          </div>

          <div className="setting-row">
            <div className="setting-copy">
              <strong>Default device</strong>
              <span>Selected automatically when NestCast opens.</span>
            </div>
            <div className="setting-actions">
              <select
                value={matchedDefault?.id ?? settings.defaultDeviceId ?? ""}
                onChange={(event) => onDefaultDevice(event.target.value || null)}
              >
                <option value="">None selected</option>
                {settings.defaultDeviceId && !knownDefault && (
                  <option value={settings.defaultDeviceId}>Saved device</option>
                )}
                {devices.map((device) => (
                  <option
                    key={device.id}
                    value={device.id}
                    disabled={!device.online && !matchesSavedDevice(device.id, settings.defaultDeviceId)}
                  >
                    {device.name} · {device.kind}
                    {device.online ? "" : " (offline)"}
                  </option>
                ))}
              </select>
              {matchedDefault?.protocol === "airplay" && (
                <button
                  type="button"
                  className="ghost is-sm"
                  onClick={() => onForgetPairing(matchedDefault.id, matchedDefault.name)}
                >
                  Forget pairing
                </button>
              )}
            </div>
          </div>
        </div>
      </div>

      <div className="settings-group">
        <p className="settings-group-title">Diagnostics & about</p>
        <div className="settings-card">
          <div className="setting-row">
            <div className="setting-copy">
              <strong>NestCast v{version}</strong>
              <span>Logs and pairing records stay locally on this computer.</span>
            </div>
            <div className="setting-actions">
              <button type="button" className="ghost is-sm" onClick={onCopyDiagnostics}>
                Copy diagnostics
              </button>
              <button type="button" className="ghost is-sm" onClick={onOpenLogs}>
                Open logs folder
              </button>
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}

function ActivityDrawer({
  open,
  entries,
  onToggle,
  onClear,
  onOpenLogs,
}: {
  open: boolean;
  entries: ActivityEntry[];
  onToggle: () => void;
  onClear: () => void;
  onOpenLogs: () => void;
}) {
  return (
    <div className="drawer">
      <button type="button" className="drawer-toggle" onClick={onToggle} aria-expanded={open}>
        <span className="drawer-left">
          <span>Activity log</span>
          <span className="drawer-count">{entries.length}</span>
        </span>
        <span>{open ? "Hide" : "Show"}</span>
      </button>
      {open && (
        <div className="drawer-body">
          <div className="drawer-actions">
            <button type="button" className="ghost is-sm" onClick={onOpenLogs}>
              Open log file
            </button>
            <button type="button" className="ghost is-sm" onClick={onClear} disabled={entries.length === 0}>
              Clear
            </button>
          </div>
          {entries.length === 0 ? (
            <p className="activity-empty">No session events yet.</p>
          ) : (
            <div className="activity-list">
              {[...entries].reverse().map((entry) => (
                <div
                  key={entry.id}
                  className={entry.level === "error" ? "activity-row is-error" : "activity-row"}
                >
                  <span className="activity-time">{shortTime(entry.timestamp)}</span>
                  <span className="activity-msg">
                    {entry.message}
                    {entry.detail && <code className="activity-detail">{entry.detail}</code>}
                  </span>
                </div>
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  );
}

function AudioMeters({ level }: { level: number }) {
  const clamped = Math.max(0.05, Math.min(1, level * 2.2));
  const weights = [0.55, 0.9, 0.72, 1.0, 0.65];
  return (
    <span className="meters" aria-hidden="true">
      {weights.map((w, idx) => (
        <span key={idx} style={{ height: `${Math.round(3 + clamped * w * 13)}px` }} />
      ))}
    </span>
  );
}

function DeviceSilhouette({ device }: { device: CastDevice | null }) {
  if (!device || device.role !== "display") {
    // Clean geometric acoustic speaker silhouette (no trademarks)
    return (
      <svg viewBox="0 0 64 64" fill="none" stroke="currentColor" strokeWidth="2.4" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
        <rect x="14" y="14" width="36" height="36" rx="16" />
        <ellipse cx="32" cy="18" rx="12" ry="4" opacity="0.55" />
        <path d="M18 28h28M17 34h30M18 40h28" opacity="0.35" strokeWidth="1.6" />
        <circle cx="32" cy="18" r="2.2" fill="currentColor" stroke="none" opacity="0.7" />
      </svg>
    );
  }
  return (
    <svg viewBox="0 0 64 64" fill="none" stroke="currentColor" strokeWidth="2.4" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <rect x="8" y="14" width="48" height="30" rx="6" />
      <path d="M22 52h20M32 44v8" />
      <path d="M24 34a10 10 0 0 1 16 0" opacity="0.55" />
      <circle cx="32" cy="36" r="2" fill="currentColor" stroke="none" />
    </svg>
  );
}

function Switch({ checked, onChange, label }: { checked: boolean; onChange: (value: boolean) => void; label: string }) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      className={checked ? "switch is-on" : "switch"}
      onClick={() => onChange(!checked)}
    >
      <span />
    </button>
  );
}

function LocalPlaybackPicker({ value, onChange }: { value: LocalPlayback; onChange: (value: LocalPlayback) => void }) {
  return (
    <div className="segmented" role="radiogroup" aria-label="Local playback">
      <button
        type="button"
        role="radio"
        aria-checked={value === "both"}
        className={value === "both" ? "segmented-item is-active" : "segmented-item"}
        onClick={() => onChange("both")}
      >
        This PC and speaker
      </button>
      <button
        type="button"
        role="radio"
        aria-checked={value === "speaker"}
        className={value === "speaker" ? "segmented-item is-active" : "segmented-item"}
        onClick={() => onChange("speaker")}
      >
        Speaker only
      </button>
    </div>
  );
}

function ThemePicker({ value, onChange }: { value: ThemePreference; onChange: (theme: ThemePreference) => void }) {
  return (
    <div className="segmented" role="radiogroup" aria-label="Theme">
      <button
        type="button"
        role="radio"
        aria-checked={value === "light"}
        className={value === "light" ? "segmented-item is-active" : "segmented-item"}
        onClick={() => onChange("light")}
      >
        <SunIcon /> Light
      </button>
      <button
        type="button"
        role="radio"
        aria-checked={value === "dark"}
        className={value === "dark" ? "segmented-item is-active" : "segmented-item"}
        onClick={() => onChange("dark")}
      >
        <MoonIcon /> Dark
      </button>
      <button
        type="button"
        role="radio"
        aria-checked={value === "system"}
        className={value === "system" ? "segmented-item is-active" : "segmented-item"}
        onClick={() => onChange("system")}
      >
        <MonitorIcon /> System
      </button>
    </div>
  );
}

function NestCastLogo() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <path d="M4 12v-1M8 15V9M12 18V6M16 15V9M20 12v-1" />
    </svg>
  );
}
function DevicesIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <rect x="3" y="5" width="14" height="10" rx="2" />
      <path d="M7 19h6M10 15v4" />
      <rect x="15" y="10" width="6" height="9" rx="1.5" fill="var(--rail)" />
    </svg>
  );
}
function SlidersIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <path d="M4 7h16M4 12h16M4 17h16" />
      <circle cx="9" cy="7" r="2" fill="var(--rail)" />
      <circle cx="15" cy="12" r="2" fill="var(--rail)" />
      <circle cx="10" cy="17" r="2" fill="var(--rail)" />
    </svg>
  );
}
function SpeakerGlyph() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <rect x="6" y="3.5" width="12" height="17" rx="3" />
      <circle cx="12" cy="14" r="3" />
      <circle cx="12" cy="7.5" r="1" fill="currentColor" stroke="none" />
    </svg>
  );
}
function TvGlyph() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <rect x="3" y="5" width="18" height="11.5" rx="2" />
      <path d="M8 20h8M12 16.5V20" />
    </svg>
  );
}
function RefreshIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <path d="M20 12a8 8 0 1 1-2.2-5.5" />
      <path d="M20 5v5h-5" />
    </svg>
  );
}
function PlayIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <path d="M8.5 6.8v10.4l8.8-5.2-8.8-5.2z" />
    </svg>
  );
}
function StopIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <rect x="7" y="7" width="10" height="10" rx="2" />
    </svg>
  );
}
function MirrorIcon() {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <rect x="3" y="5" width="18" height="12" rx="2" />
      <path d="M9 19l3-3 3 3" />
    </svg>
  );
}
function VolumeIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <path d="M4 10v4h3.5L12 18V6L7.5 10H4z" />
      <path d="M15.5 9.5a3.5 3.5 0 0 1 0 5" />
    </svg>
  );
}
function AlertIcon() {
  return (
    <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <circle cx="12" cy="12" r="9" />
      <path d="M12 8v4M12 16h.01" />
    </svg>
  );
}
function SunIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <circle cx="12" cy="12" r="4" />
      <path d="M12 3v2M12 19v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M3 12h2M19 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" />
    </svg>
  );
}
function MoonIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <path d="M20 14.5A8 8 0 0 1 9.5 4a7 7 0 1 0 10.5 10.5z" />
    </svg>
  );
}
function MonitorIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <rect x="3" y="4" width="18" height="12" rx="2" />
      <path d="M8 20h8M12 16v4" />
    </svg>
  );
}

function playbackStatusText(playback: PlaybackStatus, featured: CastDevice | null) {
  if (playback.state === "streaming") {
    return featured?.role === "display" ? "Mirroring live" : "Streaming live";
  }
  if (playback.state === "pairing") {
    return playback.needsPin ? "Waiting for PIN" : "Connecting…";
  }
  if (playback.state === "error") {
    return "Disconnected";
  }
  if (!featured) return "Waiting for device";
  if (!featured.online) return "Offline";
  if (featured.protocol !== "airplay") return `${featured.kind} · coming soon`;
  return featured.role === "display" ? "Ready to mirror" : "Ready to play";
}

function qualityLabel(quality: PlaybackMetrics["quality"]) {
  if (quality === "good") return "Good";
  if (quality === "fair") return "Fair";
  return "Unstable";
}

function formatElapsed(seconds: number) {
  const hrs = Math.floor(seconds / 3600);
  const mins = Math.floor((seconds % 3600) / 60);
  const secs = seconds % 60;
  if (hrs > 0) return `${hrs}:${String(mins).padStart(2, "0")}:${String(secs).padStart(2, "0")}`;
  return `${String(mins).padStart(2, "0")}:${String(secs).padStart(2, "0")}`;
}

function shortTime(iso: string) {
  const match = iso.match(/T(\d{2}:\d{2}:\d{2})/);
  return match ? match[1] : iso;
}

function matchesSavedDevice(deviceId: string, savedId: string | null) {
  if (!savedId) return false;
  return deviceId === savedId || deviceId === `cast:${savedId}` || savedId === `cast:${deviceId}`;
}

function protocolLabel(protocol: CastDevice["protocol"]) {
  return protocol === "airplay" ? "AirPlay" : "Cast";
}

function formatLastSeen(timestamp: number) {
  if (!timestamp) return "—";
  const delta = Date.now() - timestamp;
  if (delta < 15_000) return "Just now";
  const minutes = Math.round(delta / 60_000);
  if (minutes < 60) return `${Math.max(minutes, 1)} min ago`;
  const hours = Math.round(minutes / 60);
  if (hours < 48) return `${hours} hr ago`;
  return new Date(timestamp).toLocaleString();
}
