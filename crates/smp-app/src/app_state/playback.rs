use std::time::Duration;

use slint::TimerMode;
use smp_core::{LoopMode, get_next_index, get_previous_index, media_file_types};
use smp_discord::NowPlaying;
use smp_playback::{PlaybackController, PlaybackEvent};
use tokio_util::sync::CancellationToken;

use super::video::VideoState;
use super::{AppState, with_state};
use crate::media_session::{Snapshot, Status, Track};
use crate::resolve::{self, ResolveError, ResolvedPlayback};
use crate::ui_bridge;

/// A URL being downloaded ahead of time.
#[derive(Debug)]
pub(super) struct Prefetch {
    url: String,
    with_video: bool,
    cancellation: CancellationToken,
}

impl AppState {
    pub fn start_track(&mut self, index: usize) {
        if index >= self.queue.len() {
            return;
        }

        self.cancel_track_preparation();
        let cancellation = CancellationToken::new();
        self.track_load_cancellation = Some(cancellation.clone());
        self.track_load_generation += 1;
        let generation = self.track_load_generation;

        self.current_index = index as i32;
        self.is_preparing_track = true;
        self.is_media_loaded = false;
        self.is_playing = false;
        self.is_dragging_seek_bar = false;

        self.position_timer.stop();
        self.reset_transport_ui();
        self.stop_playback_controller(true);
        self.set_video(VideoState::Off);

        let item = self.queue[index].clone();
        // Keep a download that this track is about to use.
        if self.prefetch.as_ref().is_some_and(|prefetch| prefetch.url != item.path) {
            self.cancel_prefetch();
        }
        self.stop_waiting_for_mix();
        self.extend_mix_if_needed();
        let track_title = item.display_name.clone();
        let queue_info = ui_bridge::build_queue_text(&item, index, self.queue.len());
        let status = resolve::preparation_status(item.is_url_source, item.is_album_source).to_string();
        self.with_window(move |w| {
            w.set_track_title(track_title.into());
            w.set_queue_info(queue_info.into());
            w.set_status(status.into());
        });
        self.refresh_ui();
        self.load_artwork();

        let ytdlp = self.ytdlp.clone();
        let ffmpeg = self.ffmpeg.clone();
        let window = self.window.clone();
        let request = resolve::TrackResolveRequest {
            item_path: item.path.clone(),
            item_kind: item.kind,
            is_url_source: item.is_url_source,
            prefer_video: self.settings.show_video,
            current_index: index,
            queue_len: self.queue.len(),
        };

        self.tokio_handle.spawn(async move {
            let result = resolve::resolve_playback_path(request, ytdlp, ffmpeg, cancellation, window).await;

            let _ = slint::invoke_from_event_loop(move || {
                with_state(|state| state.handle_track_resolved(generation, index, result));
            });
        });
    }

    fn handle_track_resolved(&mut self, generation: u64, index: usize, result: Result<ResolvedPlayback, ResolveError>) {
        if generation != self.track_load_generation {
            return;
        }

        match result {
            Ok(resolved) => {
                let mut resolved_title = None;
                if let Some(item) = self.queue.get_mut(index)
                    && let Some(metadata) = resolved.metadata
                {
                    item.update_display_name(Some(&metadata.title));
                    item.artist = metadata.artist;
                    item.thumbnail_url = metadata.thumbnail_url;
                    resolved_title = Some(item.display_name.clone());
                }
                // The big title was set from the pre-resolve display name in
                // start_track (the raw URL for URL sources); push the
                // resolved one now instead of waiting for the next track.
                if let Some(title) = resolved_title {
                    self.with_window(move |w| w.set_track_title(title.into()));
                }
                if let Some(queue_info) = resolved.queue_info_override.clone() {
                    self.with_window(move |w| w.set_queue_info(queue_info.into()));
                }
                self.load_queue_into_ui();
                self.load_artwork();

                // Video may have been switched off while the track was loading.
                let with_video = resolved.has_video && self.settings.show_video;
                self.play_source(&resolved.playback_path, with_video, Duration::ZERO);
            }
            Err(ResolveError::Cancelled) => {}
            Err(ResolveError::Message(message)) => self.handle_playback_failure(message),
        }

        if !self.is_media_loaded {
            self.is_preparing_track = false;
            self.refresh_ui();
        }
    }

    pub(super) fn play_source(&mut self, path: &str, with_video: bool, start_position: Duration) {
        let started = self
            .ensure_playback_controller()
            .map(|controller| controller.play(path, with_video, start_position));
        match started {
            Ok(true) if with_video => self.set_video(VideoState::Showing),
            Ok(true) => {}
            Ok(false) => self.handle_playback_failure("Could not start playback with LibVLC.".to_string()),
            Err(message) => self.handle_playback_failure(message),
        }
    }

    fn ensure_playback_controller(&mut self) -> Result<&mut PlaybackController, String> {
        if self.playback_controller.is_none() {
            let (mut controller, mut receiver) = PlaybackController::new(self.latest_frame.receiver())?;
            controller.set_volume(self.volume_percent);
            controller.set_mute(self.is_muted);
            self.tokio_handle.spawn(async move {
                while let Some(event) = receiver.recv().await {
                    let _ = slint::invoke_from_event_loop(move || {
                        with_state(|state| state.handle_playback_event(event));
                    });
                }
            });
            self.playback_controller = Some(controller);
        }
        Ok(self.playback_controller.as_mut().unwrap())
    }

    fn handle_playback_event(&mut self, event: PlaybackEvent) {
        match event {
            PlaybackEvent::Started => {
                self.is_preparing_track = false;
                self.is_media_loaded = true;
                self.is_playing = true;
                // Volume/mute set before the audio output existed is dropped
                // by libvlc, so re-apply them now that playback has started.
                let (volume, muted) = (self.volume_percent, self.is_muted);
                if let Some(controller) = self.playback_controller.as_mut() {
                    controller.set_volume(volume);
                    controller.set_mute(muted);
                }
                self.known_duration = self
                    .playback_controller
                    .as_ref()
                    .map_or(Duration::ZERO, |controller| controller.duration());
                self.start_position_timer();
                self.on_position_tick();
                self.record_track_history();
                self.update_discord_presence();
                self.request_video();
                self.prefetch_next_track();
                self.refresh_ui();
            }
            PlaybackEvent::Ended => self.continue_after_media_ended(),
            PlaybackEvent::Failed(message) => self.handle_playback_failure(message),
        }
    }

    fn continue_after_media_ended(&mut self) {
        self.position_timer.stop();

        if self.loop_mode == LoopMode::One {
            self.start_track(self.current_index.max(0) as usize);
            return;
        }

        if self.wait_for_mix() {
            self.is_playing = false;
            self.is_media_loaded = false;
        } else {
            self.play_next_or_finish();
        }
    }

    pub(super) fn play_next_or_finish(&mut self) {
        let next_index = get_next_index(self.current_index, self.queue.len() as i32, self.loop_mode);
        if next_index >= 0 {
            self.start_track(next_index as usize);
            return;
        }

        self.is_playing = false;
        self.is_media_loaded = false;
        self.discord.clear();
        self.refresh_ui();
    }

    /// Downloads the next URL while the current track plays, so there is no
    /// gap between the two.
    pub(super) fn prefetch_next_track(&mut self) {
        // The current track's video has priority; this runs again after it.
        if matches!(self.video, VideoState::Loading(_)) {
            return;
        }
        let next_index = get_next_index(self.current_index, self.queue.len() as i32, self.loop_mode);
        let next = usize::try_from(next_index)
            .ok()
            .filter(|_| self.loop_mode != LoopMode::One && next_index != self.current_index)
            .and_then(|index| self.queue.get(index))
            .filter(|item| item.is_url_source)
            .map(|item| item.path.clone());
        let with_video = self.settings.show_video;
        let is_running =
            |prefetch: &Prefetch| Some(prefetch.url.as_str()) == next.as_deref() && prefetch.with_video == with_video;
        if self.prefetch.as_ref().is_some_and(is_running) {
            return;
        }

        self.cancel_prefetch();
        if let Some(url) = next {
            let cancellation = CancellationToken::new();
            self.prefetch = Some(Prefetch {
                url: url.clone(),
                with_video,
                cancellation: cancellation.clone(),
            });
            let ytdlp = self.ytdlp.clone();
            // Failures surface when the track is actually played.
            self.tokio_handle.spawn(async move {
                let audio = ytdlp.get_or_download(&url, &cancellation).await;
                if audio.is_ok() && with_video {
                    let _ = ytdlp.get_or_download_video(&url, &cancellation).await;
                }
            });
        }
    }

    pub(super) fn cancel_prefetch(&mut self) {
        if let Some(prefetch) = self.prefetch.take() {
            prefetch.cancellation.cancel();
        }
    }

    pub fn toggle_playback(&mut self) {
        if self.is_busy || self.queue.is_empty() || self.is_preparing_track {
            return;
        }

        if self.current_index < 0 {
            self.start_track(0);
            return;
        }

        if !self.is_media_loaded {
            self.start_track(self.current_index as usize);
            return;
        }

        if self.is_playing {
            if let Some(controller) = self.playback_controller.as_mut() {
                controller.pause();
            }
            self.position_timer.stop();
            self.is_playing = false;
        } else {
            if !self.switch_to_waiting_video()
                && let Some(controller) = self.playback_controller.as_mut()
            {
                controller.resume();
            }
            self.start_position_timer();
            self.is_playing = true;
        }

        self.update_discord_presence();
        self.refresh_ui();
    }

    pub fn go_to_previous_track(&mut self) {
        if self.is_busy || self.queue.is_empty() {
            return;
        }

        let restart_threshold = Duration::from_secs(3);
        if self.is_media_loaded
            && self
                .playback_controller
                .as_ref()
                .is_some_and(|controller| controller.position() > restart_threshold)
        {
            self.seek_to(Duration::ZERO);
            return;
        }

        if self.current_index < 0 || self.queue.len() == 1 {
            self.start_track(0);
            return;
        }

        let previous_index = get_previous_index(self.current_index, self.queue.len() as i32, self.loop_mode);
        self.start_track(previous_index.max(0) as usize);
    }

    pub fn go_to_next_track(&mut self) {
        if self.is_busy || self.queue.is_empty() {
            return;
        }
        if self.current_index < 0 {
            self.start_track(0);
            return;
        }
        if self.wait_for_mix() {
            return;
        }
        let next_index = get_next_index(self.current_index, self.queue.len() as i32, self.loop_mode);
        if next_index >= 0 {
            self.start_track(next_index as usize);
        }
    }

    pub fn reverse_queue(&mut self) {
        if self.is_busy || self.queue.len() < 2 || self.is_preparing_track {
            return;
        }

        let current_item = self.current_item().cloned();
        self.queue.reverse();
        self.current_index = match &current_item {
            Some(item) => self
                .queue
                .iter()
                .position(|candidate| candidate == item)
                .map(|i| i as i32)
                .unwrap_or(-1),
            None => -1,
        };

        self.load_queue_into_ui();
        self.with_window(|w| w.set_status("Queue order reversed.".into()));
        self.refresh_ui();
    }

    pub fn seek_by(&mut self, offset_seconds: f64) {
        if let Some(controller) = self.playback_controller.as_ref() {
            let target = controller.position().as_secs_f64() + offset_seconds;
            self.seek_to(Duration::try_from_secs_f64(target).unwrap_or_default());
        }
    }

    pub fn seek_to(&mut self, position: Duration) {
        if !self.is_media_loaded {
            return;
        }
        let Some(controller) = self.playback_controller.as_mut() else {
            return;
        };
        let duration = controller.duration();
        if duration.is_zero() {
            return;
        }

        let position = position.min(duration);
        controller.set_position(position);
        self.media_session.seeked(position);
        self.on_position_tick();
        self.update_discord_presence();
    }

    pub fn seek_drag_started(&mut self) {
        self.is_dragging_seek_bar = true;
    }

    pub fn set_volume(&mut self, volume: f64) {
        let clamped = volume.round().clamp(0.0, 200.0) as i32;
        self.volume_percent = clamped;
        if let Some(controller) = self.playback_controller.as_mut() {
            controller.set_volume(clamped);
        }
        self.publish_session();
        self.save_volume_soon();
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.is_muted = muted;
        if let Some(controller) = self.playback_controller.as_mut() {
            controller.set_mute(muted);
        }
    }

    pub fn seek_drag_finished(&mut self, value: f64) {
        self.is_dragging_seek_bar = false;
        self.seek_to(Duration::try_from_secs_f64(value).unwrap_or_default());
    }

    pub fn cycle_loop_mode(&mut self) {
        self.set_loop_mode(self.loop_mode.next());
    }

    pub fn set_loop_mode(&mut self, loop_mode: LoopMode) {
        if self.is_busy {
            return;
        }
        self.has_user_loop_preference = true;
        self.loop_mode = loop_mode;
        self.update_loop_button();
        self.refresh_ui();
    }

    pub fn queue_item_double_clicked(&mut self, index: usize) {
        if self.is_busy {
            return;
        }
        if index < self.queue.len() {
            self.start_track(index);
        }
    }

    fn on_position_tick(&mut self) {
        let (duration, position) = match self.playback_controller.as_ref() {
            Some(controller) if controller.duration() > Duration::ZERO => {
                (controller.duration(), controller.position())
            }
            _ => {
                self.with_window(|w| {
                    w.set_elapsed_text("00:00".into());
                    w.set_remaining_text("00:00".into());
                    w.set_seek_value(0.0);
                    w.set_seek_maximum(1.0);
                });
                return;
            }
        };

        let duration_secs = duration.as_secs_f64();
        let position_secs = position.as_secs_f64();

        if !self.is_dragging_seek_bar {
            let seek_maximum = duration_secs.max(1.0);
            let seek_value = position_secs.clamp(0.0, seek_maximum);
            self.with_window(move |w| {
                w.set_seek_maximum(seek_maximum as f32);
                w.set_seek_value(seek_value as f32);
            });
        }

        if duration != self.known_duration {
            self.known_duration = duration;
            self.update_discord_presence();
        }
        self.media_session.set_position(position);
        self.publish_session();

        let elapsed = ui_bridge::format_time(position_secs);
        let remaining = format!("-{}", ui_bridge::format_time((duration_secs - position_secs).max(0.0)));
        self.with_window(move |w| {
            w.set_elapsed_text(elapsed.into());
            w.set_remaining_text(remaining.into());
        });
    }

    fn start_position_timer(&self) {
        self.position_timer
            .start(TimerMode::Repeated, Duration::from_millis(250), || {
                with_state(|state| state.on_position_tick());
            });
    }

    pub(super) fn publish_session(&mut self) {
        let status = if self.is_playing || self.is_preparing_track {
            Status::Playing
        } else if self.is_media_loaded {
            Status::Paused
        } else {
            Status::Stopped
        };
        let track = self
            .current_item()
            .filter(|_| status != Status::Stopped)
            .map(|item| Track {
                id: self.track_load_generation,
                title: item.display_name.clone(),
                context: item.context_text.clone(),
                source: item.path.clone(),
                thumbnail_url: item.thumbnail_url.clone(),
                artist: item.artist.clone(),
                duration: self
                    .playback_controller
                    .as_ref()
                    .filter(|_| self.is_media_loaded)
                    .map_or(Duration::ZERO, |controller| controller.duration()),
            });

        self.media_session.publish(Snapshot {
            status,
            track,
            loop_mode: self.loop_mode,
            volume: f64::from(self.volume_percent) / 100.0,
            can_play: !self.queue.is_empty(),
            can_change_track: !self.queue.is_empty(),
        });
    }

    pub(super) fn update_discord_presence(&mut self) {
        let Some(item) = self.current_item().filter(|_| self.is_media_loaded).cloned() else {
            self.discord.clear();
            return;
        };

        let controller = self.playback_controller.as_ref();
        self.discord.update(
            &NowPlaying {
                item: &item,
                queue_index: self.current_index as usize,
                queue_len: self.queue.len(),
                is_playing: self.is_playing,
                position: controller.map_or(Duration::ZERO, |c| c.position()),
                duration: controller.map_or(Duration::ZERO, |c| c.duration()),
            },
            &self.settings.discord,
        );
    }

    fn handle_playback_failure(&mut self, message: String) {
        self.position_timer.stop();
        self.set_video(VideoState::Off);
        self.is_preparing_track = false;
        self.is_media_loaded = false;
        self.is_playing = false;
        self.discord.clear();

        let detailed_message = self.augment_failure_message(message);
        eprintln!("Playback error: {detailed_message}");
        self.with_window(|w| w.set_status("Playback failed.".into()));
        self.refresh_ui();
        self.show_info_dialog("Playback error", &format!("Could not play media.\n{detailed_message}"));
    }

    fn augment_failure_message(&self, message: String) -> String {
        if let Some(item) = self.current_item() {
            if self.ytdlp.is_supported_url(&item.path) && !self.ytdlp.is_available() {
                return "yt-dlp was not found in PATH or the bundled tools directory, so this URL could not be fetched."
                    .to_string();
            }
            if media_file_types::requires_transcode(&item.path) && !self.ffmpeg.is_available() {
                return "ffmpeg was not found in PATH or the bundled tools directory, so this file could not be decoded."
                    .to_string();
            }
        }
        message
    }

    pub(super) fn apply_default_loop_mode_for_queue(&mut self) {
        if self.has_user_loop_preference {
            return;
        }

        let is_single_track = self.queue.len() == 1 && !self.queue[0].is_album_source;
        let default_mode =
            self.settings
                .default_loop_mode
                .unwrap_or(if is_single_track { LoopMode::None } else { LoopMode::All });

        if self.loop_mode != default_mode {
            self.loop_mode = default_mode;
            self.update_loop_button();
        }
    }

    pub(super) fn cancel_track_preparation(&mut self) {
        if let Some(token) = self.track_load_cancellation.take() {
            token.cancel();
        }
    }

    pub(super) fn stop_playback(&mut self, clear_source: bool) {
        self.position_timer.stop();
        self.is_dragging_seek_bar = false;
        self.is_preparing_track = false;
        self.is_media_loaded = false;
        self.is_playing = false;
        self.stop_playback_controller(clear_source);
        self.set_video(VideoState::Off);
        self.reset_transport_ui();
        self.discord.clear();
    }

    fn stop_playback_controller(&mut self, clear_media: bool) {
        if let Some(controller) = self.playback_controller.as_mut() {
            controller.stop(clear_media);
        }
    }
}

/// Commands that only the MPRIS interface issues.
#[cfg(target_os = "linux")]
impl AppState {
    pub fn play(&mut self) {
        if !self.is_playing {
            self.toggle_playback();
        }
    }

    pub fn pause(&mut self) {
        if self.is_playing {
            self.toggle_playback();
        }
    }

    pub fn stop(&mut self) {
        self.stop_waiting_for_mix();
        self.cancel_track_preparation();
        self.stop_playback(true);
        self.refresh_ui();
    }

    /// For volume changes that did not originate from the window's slider.
    pub fn set_volume_from_outside(&mut self, volume: f64) {
        self.set_volume(volume);
        let volume = self.volume_percent as f32;
        self.with_window(|w| w.set_volume_value(volume));
    }
}
