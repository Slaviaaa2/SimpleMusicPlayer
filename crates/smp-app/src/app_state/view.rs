use slint::ComponentHandle;

use super::AppState;
use crate::AppWindow;
use crate::ui_bridge;

impl AppState {
    pub fn activate_window(&self, activation_token: Option<&str>) {
        if let Some(integration) = &self.window_integration {
            self.with_window(|w| integration.activate(w.window(), activation_token));
        }
    }

    pub(super) fn update_loop_button(&self) {
        let text = self.loop_mode.display_text();
        let button_text = text.replace("Loop ", "Loop: ");
        let badge_text = text.to_string();
        self.with_window(move |w| {
            w.set_loop_button_content(button_text.into());
            w.set_loop_mode_badge(badge_text.into());
        });
    }

    pub(super) fn reset_transport_ui(&self) {
        self.with_window(|w| {
            w.set_seek_value(0.0);
            w.set_seek_maximum(1.0);
            w.set_elapsed_text("00:00".into());
            w.set_remaining_text("00:00".into());
        });
    }

    pub(super) fn load_queue_into_ui(&self) {
        self.with_window(|w| w.set_queue(ui_bridge::queue_model(&self.queue).into()));
    }

    pub(super) fn load_history_into_ui(&self) {
        self.with_window(|w| {
            w.set_album_history(ui_bridge::album_history_model(self.history.albums()).into());
            w.set_track_history(ui_bridge::track_history_model(self.history.tracks()).into());
        });
    }

    pub fn refresh_ui(&mut self) {
        self.publish_session();

        let queue_len = self.queue.len();

        let play_pause_content = if self.is_preparing_track {
            "Loading"
        } else if self.is_playing {
            "Pause"
        } else {
            "Play"
        };
        let is_play_pause_enabled = queue_len > 0 && !self.is_busy;
        let is_reverse_queue_enabled = queue_len > 1 && !self.is_preparing_track && !self.is_busy;
        let is_seek_enabled = self.is_media_loaded && !self.is_preparing_track;
        let is_preparation_visible = self.is_preparing_track;
        let is_open_enabled = !self.is_busy;
        let is_add_album_enabled = !self.is_busy;
        let is_add_source_enabled = !self.is_busy;
        let is_loop_enabled = !self.is_busy;
        let is_source_input_enabled = !self.is_busy;

        let queue_summary = if queue_len == 0 {
            "0 queued".to_string()
        } else if self.mix.is_some() {
            format!("{queue_len} queued, endless mix")
        } else {
            format!("{queue_len} queued")
        };
        let queue_count_text = if queue_len == 0 {
            "Queue empty".to_string()
        } else {
            queue_summary.clone()
        };
        let current_index_text = if self.current_index >= 0 && (self.current_index as usize) < queue_len {
            format!("Track {}/{}", self.current_index + 1, queue_len)
        } else {
            "Track --".to_string()
        };
        let source_badge = self
            .current_item()
            .map(|item| item.source_label.to_string())
            .unwrap_or_else(|| "Standby".to_string());

        let mut track_title = None;
        let mut queue_info = None;
        let mut status = None;

        if queue_len == 0 {
            track_title = Some("Drop files or use Open.".to_string());
            queue_info = Some("Load a folder, pick files, or paste a URL to start playback.".to_string());
            status = Some("Ready for local files, albums, and URL playback.".to_string());
        } else if self.current_index >= 0 && (self.current_index as usize) < queue_len {
            let item = &self.queue[self.current_index as usize];
            queue_info = Some(ui_bridge::build_queue_text(
                item,
                self.current_index as usize,
                queue_len,
            ));

            if !self.is_preparing_track {
                status = Some(if self.is_playing {
                    "Playing.".to_string()
                } else if self.is_media_loaded {
                    "Paused.".to_string()
                } else {
                    "Queue ready.".to_string()
                });
            }
        }

        self.with_window(move |w| {
            w.set_play_pause_content(play_pause_content.into());
            w.set_is_play_pause_enabled(is_play_pause_enabled);
            w.set_is_previous_enabled(is_play_pause_enabled);
            w.set_is_next_enabled(is_play_pause_enabled);
            w.set_is_reverse_queue_enabled(is_reverse_queue_enabled);
            w.set_is_seek_enabled(is_seek_enabled);
            w.set_is_preparation_visible(is_preparation_visible);
            w.set_is_open_enabled(is_open_enabled);
            w.set_is_add_album_enabled(is_add_album_enabled);
            w.set_is_add_source_enabled(is_add_source_enabled);
            w.set_is_loop_enabled(is_loop_enabled);
            w.set_is_source_input_enabled(is_source_input_enabled);
            w.set_queue_summary(queue_summary.into());
            w.set_queue_count_text(queue_count_text.into());
            w.set_current_index_text(current_index_text.into());
            w.set_source_badge(source_badge.into());

            if let Some(title) = track_title {
                w.set_track_title(title.into());
            }
            if let Some(info) = queue_info {
                w.set_queue_info(info.into());
            }
            if let Some(status) = status {
                w.set_status(status.into());
            }
        });
    }

    pub(super) fn with_window(&self, f: impl FnOnce(&AppWindow)) {
        if let Some(window) = self.window.upgrade() {
            f(&window);
        }
    }
}
