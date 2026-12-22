import { useCallback, useEffect, useState } from "react";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { disable, enable, isEnabled } from "@tauri-apps/plugin-autostart";
import { applyTheme } from "./theme";
import {
  defaultSettings,
  type AppSettings,
  type AudioQuality,
  type CastDevice,
  type DiscoveryStatus,
  type Page,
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
  const [notice, setNotice] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);

  const updateSettings = useCallback((patch: Partial<AppSettings>) => {
    setPersistSettings(true);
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
        const saved = await invoke<AppSettings>("get_settings");
        const autostart = await isEnabled().catch(() => saved.startWithWindows);
        if (cancelled) return;
        const next = { ...defaultSettings, ...saved, startWithWindows: autostart };
        setSettings(next);
        applyTheme(next.theme);
      } catch (error) {
        console.error(error);
        if (!cancelled) {
          setPersistSettings(false);
          setNotice("Could not load settings. NestCast is using its defaults and will not overwrite the saved file until you change a setting.");
        }
      } finally {
        if (!cancelled) setSettingsReady(true);
      }
    }

    void load();
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    if (!settingsReady) return;
    applyTheme(settings.theme);
    if (!isTauri() || !persistSettings) return;
    void invoke("save_settings", { settings }).catch((error) => {
      console.error(error);
      setNotice("Could not save settings.");
    });
  }, [settings, settingsReady, persistSettings]);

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

  useEffect(() => {
    let unlistenDevices: (() => void) | undefined;
    let unlistenTray: (() => void) | undefined;
    let unlistenStatus: (() => void) | undefined;
    let timer = 0;

    void (async () => {
      if (!isTauri()) { await refreshDevices(); return; }
      unlistenDevices = await listen<CastDevice[]>("cast-devices", (event) => {
        setDevices(event.payload);
        setDiscovery((current) => ({ ...current, running: true, error: null }));
      });
      unlistenStatus = await listen<DiscoveryStatus>("discovery-status", (event) => setDiscovery(event.payload));
      unlistenTray = await listen<string>("tray-action", (event) => {
        if (event.payload === "start") {
          setPage("speakers");
          setNotice("Streaming is coming soon. Choose a speaker to set your default.");
        }
        if (event.payload === "stop") {
          setNotice("Streaming is already idle.");
        }
      });
      await refreshDevices(true);
      timer = window.setInterval(() => {
        void refreshDevices(false);
      }, 4000);
    })();

    return () => {
      unlistenDevices?.();
      unlistenTray?.();
      unlistenStatus?.();
      window.clearInterval(timer);
    };
  }, [refreshDevices]);

  async function setStartWithWindows(enabled: boolean) {
    updateSettings({ startWithWindows: enabled });
    if (!isTauri()) return;
    try {
      if (enabled) await enable();
      else await disable();
    } catch (error) {
      updateSettings({ startWithWindows: !enabled });
      setNotice(error instanceof Error ? error.message : "Could not change startup.");
    }
  }

  const onlineCount = devices.filter((device) => device.online).length;

  return (
    <div className="app">
      <aside className="rail">
        <button type="button" className="mark" aria-label="NestCast" onClick={() => setPage("speakers")}>
          <CastMark />
        </button>
        <div className="brand-copy"><strong>NestCast</strong><span>Audio, around you</span></div>
        <nav className="nav" aria-label="Primary">
          <button
            type="button"
            className={page === "speakers" ? "nav-btn is-active" : "nav-btn"}
            onClick={() => setPage("speakers")}
          >
            <SpeakerIcon />
          <span>Speakers</span>
          </button>
          <button
            type="button"
            className={page === "settings" ? "nav-btn is-active" : "nav-btn"}
            onClick={() => setPage("settings")}
          >
            <GearIcon />
            <span>Settings</span>
          </button>
        </nav>
        <div className="rail-foot">
          <span className={onlineCount > 0 ? "live-dot is-on" : "live-dot"} />
          <span className="rail-status">{onlineCount ? `${onlineCount} online` : "No speakers"}</span>
        </div>
      </aside>

      <main className="main">
        {notice && (
          <div className="banner" role="status">
            <p>{notice}</p>
            <button type="button" onClick={() => setNotice(null)}>
              Dismiss
            </button>
          </div>
        )}

        {page === "speakers" ? (
          <SpeakersView
            devices={devices}
            discovery={discovery}
            refreshing={refreshing}
            defaultDeviceId={settings.defaultDeviceId}
            onRefresh={() => void refreshDevices(true)}
            onSelectDefault={(id) => {
              updateSettings({ defaultDeviceId: id });
              const chosen = devices.find((device) => device.id === id);
              setNotice(
                chosen
                  ? `${chosen.name} is selected. Playback is not connected yet, so NestCast cannot send audio to it.`
                  : "Speaker selected. Playback is not connected yet.",
              );
            }}
          />
        ) : (
          <SettingsView
            settings={settings}
            devices={devices}
            onTheme={(theme) => updateSettings({ theme })}
            onQuality={(audioQuality) => updateSettings({ audioQuality })}
            onMinimized={(startMinimized) => updateSettings({ startMinimized })}
            onStartup={(enabled) => void setStartWithWindows(enabled)}
            onDefaultDevice={(defaultDeviceId) => updateSettings({ defaultDeviceId })}
          />
        )}
      </main>
    </div>
  );
}

function SpeakersView({
  devices,
  discovery,
  refreshing,
  defaultDeviceId,
  onRefresh,
  onSelectDefault,
}: {
  devices: CastDevice[];
  discovery: DiscoveryStatus;
  refreshing: boolean;
  defaultDeviceId: string | null;
  onRefresh: () => void;
  onSelectDefault: (id: string) => void;
}) {
  const saved = devices.find((device) => matchesSavedDevice(device.id, defaultDeviceId)) ?? null;
  const featured = saved ?? devices.find((device) => device.online) ?? null;
  const online = devices.filter((device) => device.online).length;
  const offline = devices.length - online;

  return (
    <section className="page">
      <header className="page-head">
        <div>
          <p className="eyebrow">Local network</p>
          <h1>Speakers</h1>
          <p className="sub">
            {discovery.error
              ? discovery.error
              : discovery.running
                ? `${online} online${offline ? ` · ${offline} offline` : ""} · scanning for Cast and AirPlay`
                : "Starting discovery"}
          </p>
        </div>
        <div className="head-actions">
          <button
            type="button"
            className={refreshing ? "ghost is-spin" : "ghost"}
            onClick={onRefresh}
            disabled={refreshing}
          >
            <RefreshIcon />
            Refresh
          </button>
        </div>
      </header>

      <div className="stage">
        <div className="stage-copy">
          <p className="eyebrow">{saved && !saved.online ? "Saved speaker offline" : featured ? "Speaker selected" : "Searching"}</p>
          <h2>{featured ? featured.name : "No speaker selected"}</h2>
          <p className="sub">
            {featured
              ? `${protocolLabel(featured.protocol)} · ${featured.model ?? protocolLabel(featured.protocol)} · ${featured.ip || "address pending"}`
              : "Google Cast and AirPlay speakers show up here when they are on the same Wi-Fi."}
          </p>
          <div className="stream-note"><span className="status-dot" /> {featured ? `${featured.name} is selected. Playback is not connected yet.` : "Choose a speaker. Playback is not connected yet."}</div>
        </div>
        <div className="transport-wrap">
          <button type="button" className="transport" disabled aria-label="Streaming coming soon">
            <PlayIcon />
          </button>
          <span>Coming soon</span>
        </div>
      </div>

      <div className="section-label">
          <span>Available speakers <b>{online}</b></span>
          <span>CAST AND AIRPLAY</span>
      </div>

      {devices.length === 0 ? (
        <div className="empty">
          <SpeakerIcon />
          <h2>Waiting for a speaker</h2>
          <p className={discovery.error ? "error" : undefined}>
            {discovery.error ??
              "Keep the computer and the speaker on the same network. NestCast looks for Google Cast and AirPlay devices with mDNS."}
          </p>
        </div>
      ) : (
        <div className="device-list">
            {devices.map((device) => {
            const isDefault = matchesSavedDevice(device.id, defaultDeviceId);
            return (
              <button
                key={device.id}
                type="button"
                className={
                  "device" +
                  (isDefault ? " is-selected" : "") +
                  (device.online ? "" : " is-offline")
                }
                onClick={() => device.online && onSelectDefault(device.id)}
                disabled={!device.online}
              >
                <span className="device-icon" style={{ background: deviceHue(device.name) }}>
                  <SpeakerIcon />
                </span>
                <span>
                  <strong>{device.name}</strong>
                  <em>
                    {protocolLabel(device.protocol)}
                    {" · "}
                    {device.model ?? protocolLabel(device.protocol)}
                    {" · "}
                    {device.ip || "No address"}
                    {device.online ? "" : ` · ${formatLastSeen(device.lastSeenMs)}`}
                  </em>
                </span>
                <span className="device-side">
                  <span className={device.online ? "pill" : "pill is-off"}>
                    {device.online ? "Online" : "Offline"}
                  </span>
                  <span className="pill is-protocol">{protocolLabel(device.protocol)}</span>
                  {isDefault && <span className="pill is-accent">Default</span>}
                </span>
              </button>
            );
          })}
        </div>
      )}
    </section>
  );
}

function SettingsView({
  settings,
  devices,
  onTheme,
  onQuality,
  onMinimized,
  onStartup,
  onDefaultDevice,
}: {
  settings: AppSettings;
  devices: CastDevice[];
  onTheme: (theme: ThemePreference) => void;
  onQuality: (quality: AudioQuality) => void;
  onMinimized: (enabled: boolean) => void;
  onStartup: (enabled: boolean) => void;
  onDefaultDevice: (id: string | null) => void;
}) {
  const matchedDefault = devices.find((device) =>
    matchesSavedDevice(device.id, settings.defaultDeviceId),
  );
  const knownDefault = Boolean(settings.defaultDeviceId && matchedDefault);

  return (
    <section className="page">
      <header className="page-head">
        <div>
          <p className="eyebrow">Preferences</p>
          <h1>Settings</h1>
          <p className="sub">Appearance, startup, and the speaker NestCast prefers.</p>
        </div>
      </header>

      <div className="settings">
        <div className="setting">
          <div>
            <strong>Theme</strong>
            <span>Match the system, or lock light or dark.</span>
          </div>
          <ThemePicker value={settings.theme} onChange={onTheme} />
        </div>

        <div className="setting">
          <div>
            <strong>Start with Windows</strong>
            <span>Open NestCast when you sign in.</span>
          </div>
          <Switch checked={settings.startWithWindows} label="Start with Windows" onChange={onStartup} />
        </div>

        <div className="setting">
          <div>
            <strong>Start in the tray</strong>
            <span>Closing the window keeps NestCast running. Quit from the tray.</span>
          </div>
          <Switch checked={settings.startMinimized} label="Start minimized to the tray" onChange={onMinimized} />
        </div>

        <div className="setting">
          <div>
            <strong>Audio quality</strong>
            <span>Preset for when streaming becomes available.</span>
          </div>
          <div className="choice is-disabled" role="radiogroup" aria-label="Audio quality, coming soon" aria-disabled="true">
            <button
              type="button"
              className={settings.audioQuality === "standard" ? "is-active" : undefined}
              disabled
              onClick={() => onQuality("standard")}
            >
              Standard · 128 kbps
            </button>
            <button
              type="button"
              className={settings.audioQuality === "high" ? "is-active" : undefined}
              disabled
              onClick={() => onQuality("high")}
            >
              High · 256 kbps
            </button>
          </div>
        </div>

        <div className="setting">
          <div>
            <strong>Default speaker</strong>
            <span>Chosen from the speakers NestCast has seen.</span>
          </div>
          <select
            value={matchedDefault?.id ?? settings.defaultDeviceId ?? ""}
            onChange={(event) => onDefaultDevice(event.target.value || null)}
          >
            <option value="">None selected</option>
            {settings.defaultDeviceId && !knownDefault && (
              <option value={settings.defaultDeviceId}>Saved speaker</option>
            )}
            {devices.map((device) => (
              <option
                key={device.id}
                value={device.id}
                disabled={!device.online && !matchesSavedDevice(device.id, settings.defaultDeviceId)}
              >
                {device.name}
                {` · ${protocolLabel(device.protocol)}`}
                {device.online ? "" : " (offline)"}
              </option>
            ))}
          </select>
        </div>
      </div>
    </section>
  );
}

function Switch({
  checked,
  onChange,
  label,
}: {
  checked: boolean;
  onChange: (value: boolean) => void;
  label: string;
}) {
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

function ThemePicker({
  value,
  onChange,
}: {
  value: ThemePreference;
  onChange: (theme: ThemePreference) => void;
}) {
  const options: { id: ThemePreference; label: string }[] = [
    { id: "light", label: "Light" },
    { id: "dark", label: "Dark" },
    { id: "system", label: "System" },
  ];

  return (
    <div className="segmented" role="radiogroup" aria-label="Theme">
      {options.map((option) => (
        <button
          key={option.id}
          type="button"
          role="radio"
          aria-checked={value === option.id}
          className={value === option.id ? "segmented-item is-active" : "segmented-item"}
          onClick={() => onChange(option.id)}
        >
          {option.label}
        </button>
      ))}
    </div>
  );
}

function CastMark() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <path d="M5 9v6h4l5 3V6L9 9H5z" />
      <path d="M16 9.5a3.5 3.5 0 0 1 0 5" />
      <path d="M16 6.5a6.5 6.5 0 0 1 0 11" />
    </svg>
  );
}

function SpeakerIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <path d="M4 10v4h3.2L12 18V6L7.2 10H4z" />
      <path d="M15.2 9.2a3.2 3.2 0 0 1 0 5.6" />
      <path d="M17.4 7a6 6 0 0 1 0 10" />
    </svg>
  );
}

function GearIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <path d="M4 7h16" />
      <path d="M4 12h16" />
      <path d="M4 17h16" />
      <circle cx="8" cy="7" r="2.1" />
      <circle cx="15" cy="12" r="2.1" />
      <circle cx="10" cy="17" r="2.1" />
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
      <path d="M9 7.5v9l8-4.5-8-4.5z" />
    </svg>
  );
}

function matchesSavedDevice(deviceId: string, savedId: string | null) {
  if (!savedId) return false;
  return deviceId === savedId || deviceId === `cast:${savedId}` || savedId === `cast:${deviceId}`;
}

function protocolLabel(protocol: CastDevice["protocol"]) {
  return protocol === "airplay" ? "AirPlay" : "Cast";
}

function deviceHue(name: string) {
  const hues = [214, 168, 28, 262, 338, 198];
  const index = name.split("").reduce((sum, char) => sum + char.charCodeAt(0), 0) % hues.length;
  return `linear-gradient(160deg, hsl(${hues[index]} 78% 58%), hsl(${hues[index]} 70% 42%))`;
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
