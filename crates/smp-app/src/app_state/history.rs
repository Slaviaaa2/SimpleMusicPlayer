use std::path::Path;

use super::AppState;

impl AppState {
    pub fn remove_album_history(&mut self, index: usize) {
        if self.is_busy {
            return;
        }
        let Some(entry) = self.history.albums().get(index).cloned() else {
            return;
        };
        if self.history.remove_album(&entry.album_path) {
            self.load_history_into_ui();
            self.with_window(|w| w.set_status("Removed album from history.".into()));
        }
    }

    pub fn remove_track_history(&mut self, index: usize) {
        if self.is_busy {
            return;
        }
        let Some(entry) = self.history.tracks().get(index).cloned() else {
            return;
        };
        if self.history.remove_track(&entry.source_path) {
            self.load_history_into_ui();
            self.with_window(|w| w.set_status("Removed track from history.".into()));
        }
    }

    pub fn replay_album_history(&mut self, index: usize) {
        if self.is_busy {
            return;
        }
        let Some(entry) = self.history.albums().get(index).cloned() else {
            return;
        };

        if self.ytdlp.is_youtube_playlist_page_url(&entry.album_path) {
            self.add_youtube_playlist_source(entry.album_path, false);
            return;
        }

        if !Path::new(&entry.album_path).is_dir() {
            self.with_window(|w| w.set_status("Album folder was not found.".into()));
            return;
        }

        self.add_sources_async(vec![entry.album_path], false, false, |state, added| {
            if !added.is_empty() {
                state.start_track(0);
            }
        });
    }

    pub fn replay_track_history(&mut self, index: usize) {
        if self.is_busy {
            return;
        }
        let Some(entry) = self.history.tracks().get(index).cloned() else {
            return;
        };

        let is_url = self.ytdlp.is_supported_url(&entry.source_path);
        if !is_url && !Path::new(&entry.source_path).is_file() {
            self.with_window(|w| w.set_status("Track file was not found.".into()));
            return;
        }

        self.add_sources_async(vec![entry.source_path], false, false, |state, added| {
            if !added.is_empty() {
                state.start_track(0);
            }
        });
    }

    pub(super) fn record_track_history(&mut self) {
        if let Some(item) = self.current_item().cloned() {
            self.history.record_track(&item);
            self.load_history_into_ui();
        }
    }
}
