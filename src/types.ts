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
};

export type DiscoveryStatus = {
  running: boolean;
  error: string | null;
  serviceType: string;
};

export type AppSettings = {
  theme: ThemePreference;
  startWithWindows: boolean;
  startMinimized: boolean;
  audioQuality: AudioQuality;
  defaultDeviceId: string | null;
};

export const defaultSettings: AppSettings = {
  theme: "system",
  startWithWindows: false,
  startMinimized: false,
  audioQuality: "standard",
  defaultDeviceId: null,
};
