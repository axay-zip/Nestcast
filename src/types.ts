export type ThemePreference = "system" | "light" | "dark";
export type AudioQuality = "standard" | "high";
export type Page = "speakers" | "settings";

export type CastDevice = {
  id: string;
  fullname: string;
  name: string;
  model: string | null;
  host: string;
  ip: string;
  port: number;
  online: boolean;
  lastSeenMs: number;
  protocol: "cast" | "airplay";
  role: "audio" | "display";
  kind: string;
};

export type DiscoveryStatus = {
  running: boolean;
  error: string | null;
  serviceType: string;
};

export type PlaybackStatus = {
  state: "idle" | "pairing" | "streaming" | "error";
  deviceId: string | null;
  error: string | null;
  detail?: string | null;
  needsPin: boolean;
};

export type PlaybackMetrics = {
  elapsedSec: number;
  rttMs: number | null;
  retransmits: number;
  underruns: number;
  quality: "good" | "fair" | "unstable";
  audioLevel: number;
  supportsVolume: boolean;
};

export type ActivityEntry = {
  id: number;
  timestamp: string;
  level: string;
  message: string;
  detail: string | null;
};

export const idlePlayback: PlaybackStatus = {
  state: "idle",
  deviceId: null,
  error: null,
  detail: null,
  needsPin: false,
};

export type LocalPlayback = "both" | "speaker";

export type AppSettings = {
  theme: ThemePreference;
  startWithWindows: boolean;
  startMinimized: boolean;
  audioQuality: AudioQuality;
  defaultDeviceId: string | null;
  localPlayback: LocalPlayback;
};

export const defaultSettings: AppSettings = {
  theme: "system",
  startWithWindows: false,
  startMinimized: false,
  audioQuality: "standard",
  defaultDeviceId: null,
  localPlayback: "both",
};
