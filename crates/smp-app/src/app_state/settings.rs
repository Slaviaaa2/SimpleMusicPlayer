use std::time::Duration;

use slint::TimerMode;
use smp_core::{DiscordHeadline, DiscordSettings, LoopMode, Settings};

use super::{AppState, with_state};
use crate::{SettingsData, ui_bridge};

/// Combo box entries, in the order the settings panel lists them.
const HEADLINES: [DiscordHeadline; 3] = [
    DiscordHeadline::Title,
    DiscordHeadline::Artist,
    DiscordHeadline::AppName,
];
const LOOP_MODES: [Option<LoopMode>; 4] = [None, Some(LoopMode::None), Some(LoopMode::All), Some(LoopMode::One)];

impl AppState {
    pub(super) fn load_settings_into_ui(&self) {
        let data = to_ui(&self.settings);
        let volume = self.volume_percent as f32;
        self.with_window(|w| {
            w.set_settings(data);
            w.set_volume_value(volume);
            w.set_app_version(env!("CARGO_PKG_VERSION").into());
        });
    }

    pub fn apply_settings(&mut self, data: SettingsData) {
        let previous = std::mem::replace(&mut self.settings, from_ui(&data, self.volume_percent));
        self.save_settings();

        if self.settings.default_loop_mode != previous.default_loop_mode {
            self.has_user_loop_preference = false;
            self.apply_default_loop_mode_for_queue();
            self.publish_session();
        }
        if self.settings.discord != previous.discord {
            self.update_discord_presence();
        }
    }

    pub(super) fn save_settings(&mut self) {
        self.settings.volume = self.volume_percent;
        self.settings_store.save(&self.settings);
    }

    /// Dragging the slider changes the volume many times per second.
    pub(super) fn save_volume_soon(&self) {
        if self.settings.remember_volume {
            self.volume_save_timer
                .start(TimerMode::SingleShot, Duration::from_millis(500), || {
                    with_state(|state| state.save_settings());
                });
        }
    }

    /// Measuring walks the whole cache, so it happens off the UI thread.
    pub fn refresh_cache_size(&self) {
        self.with_window(|w| w.set_cache_size_text("...".into()));
        self.tokio_handle.spawn_blocking(|| {
            let text = ui_bridge::format_size(smp_playback::cache_size());
            let _ = slint::invoke_from_event_loop(move || {
                with_state(|state| state.with_window(|w| w.set_cache_size_text(text.into())));
            });
        });
    }

    pub fn clear_cache(&mut self) {
        // A download or conversion in progress is writing to it.
        if self.is_busy || self.is_preparing_track {
            return;
        }
        self.cancel_prefetch();
        self.is_busy = true;
        self.refresh_ui();
        self.tokio_handle.spawn_blocking(|| {
            let result = smp_playback::clear_cache();
            let _ = slint::invoke_from_event_loop(move || {
                with_state(|state| {
                    state.is_busy = false;
                    state.refresh_ui();
                    state.refresh_cache_size();
                    if let Err(err) = result {
                        state.show_info_dialog("Cache", &format!("Could not clear the whole cache.\n{err}"));
                    }
                });
            });
        });
    }
}

fn to_ui(settings: &Settings) -> SettingsData {
    SettingsData {
        discord_enabled: settings.discord.enabled,
        discord_headline: index_of(&HEADLINES, &settings.discord.headline),
        discord_artwork: settings.discord.show_artwork,
        discord_link: settings.discord.link_to_source,
        discord_paused: settings.discord.show_while_paused,
        remember_volume: settings.remember_volume,
        default_loop: index_of(&LOOP_MODES, &settings.default_loop_mode),
    }
}

fn from_ui(data: &SettingsData, volume: i32) -> Settings {
    Settings {
        discord: DiscordSettings {
            enabled: data.discord_enabled,
            headline: at(&HEADLINES, data.discord_headline),
            show_artwork: data.discord_artwork,
            link_to_source: data.discord_link,
            show_while_paused: data.discord_paused,
        },
        remember_volume: data.remember_volume,
        volume,
        default_loop_mode: at(&LOOP_MODES, data.default_loop),
    }
}

fn index_of<T: PartialEq>(options: &[T], value: &T) -> i32 {
    options.iter().position(|option| option == value).unwrap_or(0) as i32
}

fn at<T: Copy>(options: &[T], index: i32) -> T {
    let index = usize::try_from(index).unwrap_or(0);
    options.get(index).copied().unwrap_or(options[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_option_survives_the_trip_through_the_panel() {
        for headline in HEADLINES {
            for default_loop_mode in LOOP_MODES {
                let settings = Settings {
                    discord: DiscordSettings {
                        headline,
                        show_artwork: false,
                        ..Default::default()
                    },
                    default_loop_mode,
                    volume: 42,
                    ..Default::default()
                };
                assert_eq!(from_ui(&to_ui(&settings), 42), settings);
            }
        }
    }
}
