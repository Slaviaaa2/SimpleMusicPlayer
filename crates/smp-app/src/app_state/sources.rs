use std::path::Path;

use slint::ComponentHandle;
use smp_core::{LoopMode, PlaybackItem, media_file_types, source_collector};
use smp_playback::{YouTubeMix, YtDlpPlaylistResult};
use tokio_util::sync::CancellationToken;

use super::mix::MixSession;
use super::{AppState, with_state};

impl AppState {
    pub fn apply_initial_sources(
        &mut self,
        sources: Vec<String>,
        shuffle: bool,
        start_index: Option<i32>,
        loop_mode: LoopMode,
        has_explicit_loop: bool,
    ) {
        self.loop_mode = loop_mode;
        self.has_user_loop_preference = has_explicit_loop;
        self.update_loop_button();

        if sources.is_empty() {
            self.apply_default_loop_mode_for_queue();
            self.refresh_ui();
            return;
        }

        if self.add_if_playlist(&sources, false, true) {
            return;
        }

        self.add_sources_async(sources, false, shuffle, move |state, added| {
            if added.is_empty() {
                return;
            }
            let clamped = start_index.unwrap_or(0).clamp(0, added.len() as i32 - 1) as usize;
            state.start_track(clamped);
        });
    }

    /// Runs the potentially slow source collection (directory scans stat
    /// every entry, which can take seconds on large folders or network
    /// drives) off the UI thread, then applies the result and calls
    /// `on_collected` back on it. `is_busy` stays set for the whole span so
    /// the buttons stay locked while the event loop keeps pumping.
    pub(super) fn add_sources_async(
        &mut self,
        raw_sources: Vec<String>,
        append: bool,
        shuffle: bool,
        on_collected: impl FnOnce(&mut AppState, Vec<PlaybackItem>) + Send + 'static,
    ) {
        self.is_busy = true;
        let cancellation = CancellationToken::new();
        self.source_request = Some(cancellation.clone());
        self.with_window(|w| w.set_status("Loading sources...".into()));
        self.refresh_ui();

        let ytdlp = self.ytdlp.clone();
        self.tokio_handle.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                source_collector::collect(raw_sources, |s| ytdlp.is_supported_url(s), shuffle)
            })
            .await;

            let _ = slint::invoke_from_event_loop(move || {
                with_state(move |state| {
                    if cancellation.is_cancelled() {
                        return;
                    }
                    state.source_request = None;
                    state.is_busy = false;
                    match result {
                        Ok(collected) => {
                            let added = state.apply_collected_sources(collected, append);
                            on_collected(state, added);
                        }
                        Err(join_error) => {
                            eprintln!("Source collection failed: {join_error}");
                            state.with_window(|w| w.set_status("Could not add source.".into()));
                            state.refresh_ui();
                        }
                    }
                });
            });
        });
    }

    fn apply_collected_sources(
        &mut self,
        result: source_collector::PlaybackSourceCollectionResult,
        append: bool,
    ) -> Vec<PlaybackItem> {
        if result.items.is_empty() {
            self.refresh_ui();
            self.with_window(|w| w.set_status("No playable media found.".into()));
            return result.items;
        }

        for album in &result.albums {
            self.history.record_album(&album.path, album.track_count as i32, None);
        }

        self.enqueue(&result.items, append);
        self.load_history_into_ui();
        self.load_queue_into_ui();
        self.refresh_ui();
        result.items
    }

    /// Adds `items` after the current queue, or replaces it.
    fn enqueue(&mut self, items: &[PlaybackItem], append: bool) {
        if !append {
            self.cancel_track_preparation();
            self.stop_playback(true);
            self.cancel_prefetch();
            self.stop_after = false;
            self.queue.clear();
            self.mix = None;
            self.current_index = if items.is_empty() { -1 } else { 0 };
        }
        self.queue.extend_from_slice(items);
        self.apply_default_loop_mode_for_queue();
    }

    /// Ties the native file/folder dialog to our window as its true OS-level
    /// parent, making it application-modal: the OS disables our window while
    /// the dialog is open, so stray clicks are rejected outright instead of
    /// reaching the (still-running) event loop and bouncing off `is_busy`.
    fn parented_dialog(&self, dialog: rfd::AsyncFileDialog) -> rfd::AsyncFileDialog {
        match self.window.upgrade() {
            Some(window) => dialog.set_parent(&window.window().window_handle()),
            None => dialog,
        }
    }

    /// Sources forwarded from a second process launch (e.g. double-clicking
    /// a file in the file manager while the player is already running): surface the
    /// window, then append them to the queue and start the first new track.
    pub fn handle_external_open(&mut self, paths: Vec<String>, activation_token: Option<&str>) {
        self.activate_window(activation_token);

        if self.is_busy || paths.is_empty() {
            return;
        }

        let append = !self.queue.is_empty();
        if self.add_if_playlist(&paths, append, true) {
            return;
        }
        self.add_sources_async(paths, append, false, move |state, added| {
            if !added.is_empty() {
                let start_index = if append { state.queue.len() - added.len() } else { 0 };
                state.start_track(start_index);
            }
        });
    }

    pub fn handle_dropped_paths(&mut self, paths: Vec<String>) {
        if self.is_busy || paths.is_empty() || self.add_if_playlist(&paths, false, true) {
            return;
        }

        let append = !self.queue.is_empty() && paths.iter().any(|p| Path::new(p).is_dir());
        self.add_sources_async(paths, append, false, move |state, added| {
            if !added.is_empty() && (state.current_index < 0 || !append) {
                let start_index = if append { state.queue.len() - added.len() } else { 0 };
                state.start_track(start_index);
            }
        });
    }

    pub fn open_files(&mut self) {
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        self.refresh_ui();

        let extensions: Vec<String> = media_file_types::supported_extensions().map(str::to_string).collect();

        let dialog = self.parented_dialog(
            rfd::AsyncFileDialog::new()
                .set_title("Select audio or video files")
                .add_filter("Media files", &extensions),
        );
        let picked = dialog.pick_files();
        let _ = slint::spawn_local(async move {
            let picked = picked.await;
            with_state(|state| state.handle_open_files_picked(picked));
        });
    }

    fn handle_open_files_picked(&mut self, picked: Option<Vec<rfd::FileHandle>>) {
        let Some(handles) = picked else {
            self.is_busy = false;
            self.refresh_ui();
            return;
        };

        let sources: Vec<String> = handles
            .iter()
            .map(|handle| handle.path().to_string_lossy().to_string())
            .collect();
        self.add_sources_async(sources, false, false, |state, added| {
            if !added.is_empty() {
                state.start_track(0);
            }
        });
    }

    pub fn add_album(&mut self) {
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        self.refresh_ui();

        let dialog = self
            .parented_dialog(rfd::AsyncFileDialog::new().set_title("Select an album folder to append to the queue"));
        let picked = dialog.pick_folder();
        let _ = slint::spawn_local(async move {
            let picked = picked.await;
            with_state(|state| state.handle_album_folder_picked(picked));
        });
    }

    fn handle_album_folder_picked(&mut self, picked: Option<rfd::FileHandle>) {
        let Some(folder) = picked else {
            self.is_busy = false;
            self.refresh_ui();
            return;
        };

        let had_current_track = self.current_index >= 0;
        let sources = vec![folder.path().to_string_lossy().to_string()];
        self.add_sources_async(sources, true, false, move |state, added| {
            if !added.is_empty() && !had_current_track {
                state.start_track(0);
            }
        });
    }

    pub fn add_source_from_input_from_ui(&mut self) {
        let raw_input = self
            .window
            .upgrade()
            .map(|w| w.get_source_input().to_string())
            .unwrap_or_default();
        self.add_source_from_input(raw_input);
    }

    fn add_source_from_input(&mut self, raw_input: String) {
        if self.is_busy {
            return;
        }

        let source = raw_input.trim().trim_matches('"').to_string();

        if source.is_empty() {
            self.with_window(|w| w.set_status("Enter a URL, file path, or folder path.".into()));
            return;
        }

        let is_url = self.ytdlp.is_supported_url(&source);
        let is_dir = Path::new(&source).is_dir();
        let is_file = Path::new(&source).is_file();
        let is_supported_file = is_file && media_file_types::is_supported(&source);

        if !is_url && !is_dir && !is_supported_file {
            let message = if is_file {
                "That file exists, but its extension is not supported for playback."
            } else {
                "Enter a valid URL, existing file path, or existing folder path."
            };
            self.with_window(|w| w.set_status(message.into()));
            return;
        }

        self.with_window(|w| w.set_source_input("".into()));

        if self.ytdlp.is_playlist_url(&source) {
            let append = !self.queue.is_empty();
            self.add_youtube_playlist_source(source, append, !append);
            return;
        }

        let append = !self.queue.is_empty();
        self.add_sources_async(vec![source], append, false, |state, added| {
            let should_start = !added.is_empty()
                && (state.current_index < 0 || (!state.is_playing && state.queue.len() == added.len()));
            if should_start {
                state.start_track(0);
            }
        });
    }

    /// Handles a lone playlist or mix link; those need a request to expand.
    fn add_if_playlist(&mut self, sources: &[String], append: bool, start: bool) -> bool {
        match sources {
            [source] if self.ytdlp.is_playlist_url(source) => {
                self.add_youtube_playlist_source(source.clone(), append, start);
                true
            }
            _ => false,
        }
    }

    pub(super) fn add_youtube_playlist_source(&mut self, playlist_url: String, append: bool, start: bool) {
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        let cancellation = CancellationToken::new();
        self.source_request = Some(cancellation.clone());
        self.with_window(|w| w.set_status("Fetching playlist...".into()));
        self.refresh_ui();

        let ytdlp = self.ytdlp.clone();
        self.tokio_handle.spawn(async move {
            let mix = YouTubeMix::from_url(&playlist_url);
            let result = match &mix {
                Some(mix) => ytdlp.get_mix(mix, &cancellation).await,
                None => ytdlp.get_playlist(&playlist_url, &cancellation).await,
            };
            let _ = slint::invoke_from_event_loop(move || {
                if !cancellation.is_cancelled() {
                    with_state(|state| {
                        state.source_request = None;
                        state.handle_playlist_resolved(append, start, result);
                    });
                }
            });
        });
    }

    fn handle_playlist_resolved(
        &mut self,
        append: bool,
        start: bool,
        result: Result<YtDlpPlaylistResult, smp_playback::YtDlpError>,
    ) {
        self.is_busy = false;

        let playlist = match result {
            Ok(playlist) => playlist,
            Err(err) => {
                self.with_window(|w| w.set_status("Could not add source.".into()));
                eprintln!("Playlist error: {err}");
                self.refresh_ui();
                return;
            }
        };

        let group = PlaybackItem::new_group();
        let added_items: Vec<PlaybackItem> = playlist
            .entries
            .iter()
            .map(|entry| {
                PlaybackItem::from_playlist_track(entry.url.clone(), &playlist.title, entry.title.clone())
                    .grouped(group)
            })
            .collect();

        let first_added = if append { self.queue.len() } else { 0 };
        self.enqueue(&added_items, append);
        if let Some(mix) = YouTubeMix::from_url(&playlist.url) {
            self.mix = MixSession::new(&mix, playlist.title.clone(), &added_items);
        }
        self.history
            .record_album(&playlist.url, added_items.len() as i32, Some(&playlist.title));
        self.load_history_into_ui();
        self.load_queue_into_ui();

        let status = if added_items.is_empty() {
            "Playlist is empty."
        } else {
            "Playlist added."
        };
        self.with_window(|w| w.set_status(status.into()));
        self.refresh_ui();

        if start && !added_items.is_empty() {
            self.start_track(first_added);
        }
    }
}
