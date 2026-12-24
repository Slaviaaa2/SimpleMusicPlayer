use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::LoopMode;
use crate::history::JsonFileStore;

/// User preferences. Missing fields take their defaults, so files written by
/// older versions keep loading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct Settings {
    pub discord: DiscordSettings,
    pub remember_volume: bool,
    /// Last used volume in percent (0-200), applied if `remember_volume`.
    pub volume: i32,
    /// Loop mode for a new queue. `None` picks one from what was queued.
    pub default_loop_mode: Option<LoopMode>,
    /// Play the picture along with the sound where there is one.
    pub show_video: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct DiscordSettings {
    pub enabled: bool,
    pub headline: DiscordHeadline,
    pub show_artwork: bool,
    pub link_to_source: bool,
    pub show_while_paused: bool,
}

/// What follows "Listening to" where Discord has room for a single line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiscordHeadline {
    Title,
    Artist,
    AppName,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            discord: DiscordSettings::default(),
            remember_volume: true,
            volume: 100,
            default_loop_mode: None,
            show_video: false,
        }
    }
}

impl Default for DiscordSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            headline: DiscordHeadline::Title,
            show_artwork: true,
            link_to_source: true,
            show_while_paused: true,
        }
    }
}

pub struct SettingsStore {
    store: JsonFileStore<Settings>,
}

impl SettingsStore {
    pub fn new() -> Self {
        Self::at_path(
            dirs::data_local_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("SimpleMusicPlayer")
                .join("settings.json"),
        )
    }

    pub fn at_path(file_path: impl Into<PathBuf>) -> Self {
        Self {
            store: JsonFileStore::new(file_path),
        }
    }

    pub fn load(&self) -> Settings {
        let mut settings = self.store.load();
        settings.volume = settings.volume.clamp(0, 200);
        settings
    }

    pub fn save(&self, settings: &Settings) {
        self.store.save(settings);
    }
}

impl Default for SettingsStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip() {
        let path = std::env::temp_dir().join(format!("smp-core-settings-{}.json", std::process::id()));
        let store = SettingsStore::at_path(&path);
        let settings = Settings {
            discord: DiscordSettings {
                headline: DiscordHeadline::Artist,
                show_artwork: false,
                ..Default::default()
            },
            volume: 35,
            default_loop_mode: Some(LoopMode::None),
            show_video: true,
            ..Default::default()
        };

        store.save(&settings);
        assert_eq!(store.load(), settings);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn partial_files_fall_back_to_defaults_per_field() {
        let settings: Settings = serde_json::from_str(r#"{"Volume": 20, "Discord": {"Enabled": false}}"#).unwrap();
        assert_eq!(settings.volume, 20);
        assert!(!settings.discord.enabled);
        assert!(settings.discord.show_artwork);
        assert!(settings.remember_volume);
    }
}
