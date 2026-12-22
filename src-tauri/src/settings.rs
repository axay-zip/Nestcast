use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use tauri::{AppHandle, Manager};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub theme: String,
    pub start_with_windows: bool,
    pub start_minimized: bool,
    pub audio_quality: String,
    pub default_device_id: Option<String>,
    #[serde(default = "default_local_playback")]
    pub local_playback: String,
}

fn default_local_playback() -> String {
    "both".into()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            start_with_windows: false,
            start_minimized: false,
            audio_quality: "standard".into(),
            default_device_id: None,
            local_playback: default_local_playback(),
        }
    }
}

pub fn load(app: &AppHandle) -> Result<Settings, String> {
    let path = settings_path(app)?;
    if !path.exists() {
        return Ok(Settings::default());
    }
    let raw = fs::read_to_string(&path).map_err(|err| err.to_string())?;
    let parsed = serde_json::from_str(&raw).map_err(|err| {
        format!("Settings file could not be read: {err}")
    })?;
    Ok(normalize(parsed))
}

pub fn save(app: &AppHandle, settings: Settings) -> Result<(), String> {
    let settings = normalize(settings);
    let path = settings_path(app)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let raw = serde_json::to_string_pretty(&settings).map_err(|err| err.to_string())?;
    fs::write(path, raw).map_err(|err| err.to_string())
}

pub fn config_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_config_dir()
        .map_err(|err| err.to_string())
}

fn settings_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(config_dir(app)?.join("settings.json"))
}

pub fn normalize(mut settings: Settings) -> Settings {
    if !matches!(settings.theme.as_str(), "light" | "dark" | "system") {
        settings.theme = "system".into();
    }
    if !matches!(settings.audio_quality.as_str(), "standard" | "high") {
        settings.audio_quality = "standard".into();
    }
    if !matches!(settings.local_playback.as_str(), "both" | "speaker") {
        settings.local_playback = default_local_playback();
    }
    if settings
        .default_device_id
        .as_deref()
        .is_some_and(|id| id.trim().is_empty())
    {
        settings.default_device_id = None;
    }
    settings
}

#[cfg(test)]
mod tests {
    use super::{normalize, Settings};

    #[test]
    fn unknown_theme_and_quality_fall_back() {
        let settings = normalize(Settings {
            theme: "neon".into(),
            audio_quality: "lossless".into(),
            default_device_id: Some("  ".into()),
            ..Settings::default()
        });
        assert_eq!(settings.theme, "system");
        assert_eq!(settings.audio_quality, "standard");
        assert_eq!(settings.default_device_id, None);
        assert_eq!(settings.local_playback, "both");
    }

    #[test]
    fn unknown_local_playback_falls_back() {
        let settings = normalize(Settings {
            local_playback: "headphones".into(),
            ..Settings::default()
        });
        assert_eq!(settings.local_playback, "both");
    }
}
