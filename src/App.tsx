import { useCallback, useEffect, useRef, useState } from "react";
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
  type LocalPlayback,
  type Page,
  type PlaybackStatus,
  type ThemePreference,
  idlePlayback,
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
  const [playback, setPlayback] = useState<PlaybackStatus>(idlePlayback);
  const [pin, setPin] = useState("");
  const defaultDeviceId = useRef(settings.defaultDeviceId);
  defaultDeviceId.current = settings.defaultDeviceId;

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
    let unlistenPlayback: (() => void) | undefined;
    let timer = 0;

    void (async () => {
      if (!isTauri()) { await refreshDevices(); return; }
      unlistenDevices = await listen<CastDevice[]>("cast-devices", (event) => {
        setDevices(event.payload);
        setDiscovery((current) => ({ ...current, running: true, error: null }));
      });
      unlistenStatus = await listen<DiscoveryStatus>("discovery-status", (event) => setDiscovery(event.payload));
      unlistenPlayback = await listen<PlaybackStatus>("playback-status", (event) => {
        setPlayback(event.payload);
        if (event.payload.state === "error" && event.payload.error) {
          setNotice(event.payload.error);
        }
        if (!event.payload.needsPin) setPin("");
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
        void refreshDevices(false);
      }, 4000);
    })();

    return () => {
      unlistenDevices?.();
      unlistenTray?.();
      unlistenStatus?.();
      unlistenPlayback?.();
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

  async function startPlayback(deviceId?: string | null) {
    if (!isTauri()) {
      setNotice("Playback runs in the NestCast desktop window.");
      return;
    }
    const target = deviceId ?? settings.defaultDeviceId;
    if (!target) {
      setNotice("Choose a speaker first.");
      return;
    }
    try {
      setPlayback(await invoke<PlaybackStatus>("start_playback", { deviceId: target }));
    } catch (error) {
      setNotice(error instanceof Error ? error.message : String(error));
    }
  }

  async function stopPlayback() {
    if (!isTauri()) return;
    try {
      setPlayback(await invoke<PlaybackStatus>("stop_playback"));
    } catch (error) {
      setNotice(error instanceof Error ? error.message : String(error));
    }
  }

  async function submitPin() {
    if (!isTauri()) return;
    try {
      await invoke("submit_airplay_pin", { pin });
      setPin("");
    } catch (error) {
      setNotice(error instanceof Error ? error.message : String(error));
    }
  }

  const onlineCount = devices.filter((device) => device.online).length;

  return (
    <div className="app">
      <aside className="rail">
        <button type="button" className="mark" aria-label="NestCast" onClick={() => setPage("speakers")}>
          <CastMark />
        </button>
        <div className="brand-copy"><strong>NestCast</strong><span>Play around the house</span></div>
        <nav className="nav" aria-label="Primary">
          <button
            type="button"
            className={page === "speakers" ? "nav-btn is-active" : "nav-btn"}
            aria-label="Devices"
            onClick={() => setPage("speakers")}
          >
            <SpeakerIcon />
          <span>Devices</span>
          </button>
          <button
            type="button"
            className={page === "settings" ? "nav-btn is-active" : "nav-btn"}
            aria-label="Settings"
            onClick={() => setPage("settings")}
          >
            <GearIcon />
            <span>Settings</span>
          </button>
        </nav>
        <div className="rail-foot">
          <span className={onlineCount > 0 ? "live-dot is-on" : "live-dot"} />
          <span className="rail-status">{onlineCount ? `${onlineCount} online` : "No devices"}</span>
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
            localPlayback={settings.localPlayback}
            playback={playback}
            pin={pin}
            onPin={setPin}
            onSubmitPin={() => void submitPin()}
            onPlay={(id) => void startPlayback(id)}
            onStop={() => void stopPlayback()}
            onLocalPlayback={(localPlayback) => updateSettings({ localPlayback })}
            onSelectDefault={(id) => {
              updateSettings({ defaultDeviceId: id });
              const chosen = devices.find((device) => device.id === id);
              setNotice(chosen ? `${chosen.name} is selected.` : "Device selected.");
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
            onLocalPlayback={(localPlayback) => updateSettings({ localPlayback })}
          />
        )}
        {playback.needsPin && (
          <div className="pin-overlay" role="dialog" aria-labelledby="pin-title">
            <form
              className="pin-card"
              onSubmit={(event) => {
                event.preventDefault();
                void submitPin();
              }}
            >
              <p className="eyebrow">AirPlay pairing</p>
              <h2 id="pin-title">Enter the PIN on the TV</h2>
              <p className="sub">The PIN is used once and is not saved.</p>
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
      </main>
    </div>
  );
}

function SpeakersView({
  devices,
  discovery,
  refreshing,
  defaultDeviceId,
  localPlayback,
  playback,
  onRefresh,
  onSelectDefault,
  onPlay,
  onStop,
  onLocalPlayback,
}: {
  devices: CastDevice[];
  discovery: DiscoveryStatus;
  refreshing: boolean;
  defaultDeviceId: string | null;
  localPlayback: LocalPlayback;
  playback: PlaybackStatus;
  pin: string;
  onPin: (value: string) => void;
  onSubmitPin: () => void;
  onRefresh: () => void;
  onSelectDefault: (id: string) => void;
  onPlay: (id: string) => void;
  onStop: () => void;
  onLocalPlayback: (value: LocalPlayback) => void;
}) {
  const saved = devices.find((device) => matchesSavedDevice(device.id, defaultDeviceId)) ?? null;
  const busy = playback.state === "pairing" || playback.state === "streaming";
  // While a session runs, show the device it is using, not the one selected for next time.
  const featured = busy
    ? devices.find((device) => device.id === playback.deviceId) ?? null
    : saved ?? devices.find((device) => device.online) ?? null;
  const online = devices.filter((device) => device.online).length;
  const offline = devices.length - online;
  const audioTarget = featured ? isAudioDevice(featured) : false;
  const canPlay = Boolean(featured?.online && featured.protocol === "airplay" && !busy);
  const showLocalPlayback = Boolean(featured?.online && featured.protocol === "airplay");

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
          <p className="eyebrow">{!busy && saved && !saved.online ? "Saved device offline" : featured ? featured.kind : busy ? "In use" : "Searching"}</p>
          <h2>{featured ? featured.name : busy ? "Unlisted device" : "No device selected"}</h2>
          <p className="sub">
            {featured
              ? `${protocolLabel(featured.protocol)} · ${featured.model ?? featured.kind} · ${featured.ip || "address pending"}`
              : busy
                ? "The device in use is no longer in the list."
                : "Speakers and TVs on the same Wi-Fi show up here."}
          </p>
          {featured && <p className="suggestion">{deviceSuggestion(featured)}</p>}
          <div className="stream-note"><span className={busy ? "status-dot is-live" : "status-dot"} /> {playbackLabel(playback, featured, localPlayback)}</div>
          {showLocalPlayback && (
            <div className="local-playback">
              <span>Hear audio on</span>
              <LocalPlaybackPicker value={localPlayback} onChange={onLocalPlayback} />
            </div>
          )}
        </div>
        <div className="transport-wrap">
          <button
            type="button"
            className={busy ? "transport is-ready is-stop" : canPlay ? "transport is-ready" : "transport"}
            disabled={!busy && !canPlay}
            aria-label={
              busy
                ? "Stop streaming"
                : canPlay
                  ? "Start streaming"
                  : featured && featured.protocol !== "airplay"
                    ? "Cast playback unavailable"
                    : "Playback unavailable"
            }
            onClick={() => {
              if (busy) onStop();
              else if (featured && canPlay) onPlay(featured.id);
            }}
          >
            {busy ? <StopIcon /> : <PlayIcon />}
          </button>
          <span>
            {busy
              ? playback.state === "pairing"
                ? "Pairing"
                : "Stop"
              : canPlay
                ? audioTarget
                  ? "Play"
                  : "Mirror"
                : "Unavailable"}
          </span>
        </div>
      </div>

      <div className="section-label">
          <span>Available devices <b>{online}</b></span>
          <span>CAST AND AIRPLAY</span>
      </div>

      {devices.length === 0 ? (
        <div className="empty">
          <SpeakerIcon />
          <h2>Waiting for a device</h2>
          <p className={discovery.error ? "error" : undefined}>
            {discovery.error ??
              "Keep the computer, speakers, and TVs on the same network. NestCast looks for Google Cast and AirPlay devices with mDNS."}
          </p>
        </div>
      ) : (
        <div className="device-list">
            {devices.map((device) => {
            const isDefault = matchesSavedDevice(device.id, defaultDeviceId);
            const display = device.role === "display";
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
                  {display ? <TvIcon /> : <SpeakerIcon />}
                </span>
                <span>
                  <strong>{device.name}</strong>
                  <em>
                    {device.kind}
                    {" · "}
                    {protocolLabel(device.protocol)}
                    {" · "}
                    {device.ip || "No address"}
                    {device.online ? "" : ` · ${formatLastSeen(device.lastSeenMs)}`}
                  </em>
                  <em className="device-hint">{deviceSuggestion(device)}</em>
                </span>
                <span className="device-side">
                  <span className={device.online ? "pill" : "pill is-off"}>
                    {device.online ? "Online" : "Offline"}
                  </span>
                  <span className={display ? "pill is-display" : "pill is-protocol"}>
                    {display ? "Video" : "Audio"}
                  </span>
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
  onLocalPlayback,
}: {
  settings: AppSettings;
  devices: CastDevice[];
  onTheme: (theme: ThemePreference) => void;
  onQuality: (quality: AudioQuality) => void;
  onMinimized: (enabled: boolean) => void;
  onStartup: (enabled: boolean) => void;
  onDefaultDevice: (id: string | null) => void;
  onLocalPlayback: (value: LocalPlayback) => void;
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
          <p className="sub">Appearance, startup, local playback, and the device NestCast prefers.</p>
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
            <span>AirPlay audio currently uses the system mix at 44.1 kHz.</span>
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
            <strong>Local playback</strong>
            <span>Keep this PC audible, or mute it while audio streams to a speaker.</span>
          </div>
          <LocalPlaybackPicker value={settings.localPlayback} onChange={onLocalPlayback} />
        </div>

        <div className="setting">
          <div>
            <strong>Default device</strong>
            <span>Chosen from the speakers and TVs NestCast has seen.</span>
          </div>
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
                {device.name}
                {` · ${device.kind}`}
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

function LocalPlaybackPicker({
  value,
  onChange,
}: {
  value: LocalPlayback;
  onChange: (value: LocalPlayback) => void;
}) {
  const options: { id: LocalPlayback; label: string }[] = [
    { id: "both", label: "This PC and speaker" },
    { id: "speaker", label: "Speaker only" },
  ];

  return (
    <div className="segmented" role="radiogroup" aria-label="Local playback">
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

function TvIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <rect x="3.5" y="5.5" width="17" height="11" rx="2" />
      <path d="M8 19h8" />
      <path d="M12 16.5V19" />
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

function StopIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <path d="M8 8h8v8H8z" />
    </svg>
  );
}

function playbackLabel(
  playback: PlaybackStatus,
  featured: CastDevice | null,
  localPlayback: LocalPlayback,
) {
  if (playback.state === "streaming") {
    const target = featured ? featured.name : "the speaker";
    const action = featured?.role === "display" ? "Mirroring to" : "Streaming to";
    return localPlayback === "speaker"
      ? `${action} ${target}. This PC is muted.`
      : `${action} ${target}. This PC is still playing.`;
  }
  if (playback.state === "pairing") {
    return playback.needsPin
      ? "Enter the PIN shown on the Apple TV."
      : featured
        ? `Connecting to ${featured.name}.`
        : "Connecting.";
  }
  if (playback.state === "error") {
    return playback.error ?? "Playback stopped.";
  }
  if (!featured) return "Choose a speaker or TV.";
  if (!featured.online) return `${featured.name} is offline.`;
  if (featured.role === "display" && featured.protocol === "airplay") {
    return `${featured.name} is ready. Mirror shows this computer's screen on the TV.`;
  }
  if (featured.role === "display") return `${featured.name} is a ${featured.kind}. Cast video is not available yet.`;
  if (featured.protocol !== "airplay") return `${featured.name} is a ${featured.kind}. Cast audio is not available yet.`;
  return `${featured.name} is ready. Play sends this computer's audio.`;
}

function isAudioDevice(device: CastDevice) {
  return device.role !== "display";
}

function deviceSuggestion(device: CastDevice) {
  if (!device.online) return "This device is offline.";
  if (device.role === "display") {
    return device.protocol === "airplay"
      ? `Mirror this computer's screen to ${device.name}.`
      : "Cast video is coming. NestCast can already find this display.";
  }
  if (device.protocol === "airplay") return "Play this computer's audio here.";
  return "Cast audio is coming. NestCast can already find this speaker.";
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
