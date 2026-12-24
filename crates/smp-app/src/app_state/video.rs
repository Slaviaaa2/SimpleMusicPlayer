//! The picture half of playback: artwork, and videos in place of the sound
//! alone.

use std::sync::{Arc, Mutex};

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use smp_core::media_file_types;
use smp_playback::{VideoFrame, YtDlpError, youtube_thumbnail_url};
use tokio_util::sync::CancellationToken;

use super::{AppState, with_state};

/// Where the current track stands with its video.
#[derive(Debug)]
pub(super) enum VideoState {
    Off,
    Loading(CancellationToken),
    /// Arrived while paused. Switching over would make a sound, so it waits.
    Waiting(String),
    Showing,
    Unavailable,
}

/// The newest picture, on its way from LibVLC's thread to the UI. Pictures the
/// UI is too busy for are replaced instead of queueing up.
#[derive(Default)]
pub(super) struct LatestFrame(Arc<Mutex<Option<SharedPixelBuffer<Rgba8Pixel>>>>);

impl LatestFrame {
    pub fn receiver(&self) -> impl Fn(VideoFrame) + Send + Sync + 'static {
        let slot = self.0.clone();
        move |frame| {
            let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(frame.width, frame.height);
            let row_length = frame.width as usize * size_of::<Rgba8Pixel>();
            let rows = buffer.make_mut_bytes().chunks_exact_mut(row_length);
            for (target, source) in rows.zip(frame.pixels.chunks_exact(frame.stride)) {
                target.copy_from_slice(&source[..row_length]);
            }

            let is_ui_notified = slot.lock().unwrap().replace(buffer).is_some();
            if !is_ui_notified {
                let _ = slint::invoke_from_event_loop(|| with_state(|state| state.show_latest_frame()));
            }
        }
    }

    fn take(&self) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
        self.0.lock().unwrap().take()
    }
}

impl AppState {
    pub fn toggle_video(&mut self) {
        let show_video = !self.settings.show_video;
        self.settings.show_video = show_video;
        self.save_settings();
        self.with_window(|w| w.set_video_enabled(show_video));

        if show_video {
            self.request_video();
        } else {
            if matches!(self.video, VideoState::Showing)
                && let Some(controller) = self.playback_controller.as_mut()
            {
                controller.disable_video();
            }
            self.set_video(VideoState::Off);
        }
        // The next track needs its video as well, or no longer does.
        if self.is_media_loaded {
            self.prefetch_next_track();
        }
    }

    /// Gets the current track's video, if it is wanted. The sound keeps
    /// playing meanwhile.
    pub(super) fn request_video(&mut self) {
        if !self.settings.show_video || !self.is_media_loaded || !matches!(self.video, VideoState::Off) {
            return;
        }
        let Some(item) = self.current_item() else {
            return;
        };
        let path = item.path.clone();

        if !item.is_url_source {
            if media_file_types::is_video(&path) {
                self.use_video(path);
            } else {
                self.set_video(VideoState::Unavailable);
            }
            return;
        }

        let cancellation = CancellationToken::new();
        self.set_video(VideoState::Loading(cancellation.clone()));
        let generation = self.track_load_generation;
        let ytdlp = self.ytdlp.clone();
        self.tokio_handle.spawn(async move {
            let result = ytdlp.get_or_download_video(&path, &cancellation).await;
            let _ = slint::invoke_from_event_loop(move || {
                with_state(|state| state.handle_video_downloaded(generation, result));
            });
        });
    }

    fn handle_video_downloaded(&mut self, generation: u64, result: Result<String, YtDlpError>) {
        if generation != self.track_load_generation || !matches!(self.video, VideoState::Loading(_)) {
            return;
        }
        match result {
            Ok(path) => self.use_video(path),
            Err(YtDlpError::Cancelled) => return,
            Err(YtDlpError::Message(message)) => {
                eprintln!("Video unavailable: {message}");
                self.set_video(VideoState::Unavailable);
            }
        }
        self.prefetch_next_track();
    }

    fn use_video(&mut self, path: String) {
        self.set_video(VideoState::Waiting(path));
        if self.is_playing {
            self.switch_to_waiting_video();
        }
    }

    /// Continues with the video from where the sound is. Returns whether there
    /// was one waiting.
    pub(super) fn switch_to_waiting_video(&mut self) -> bool {
        let VideoState::Waiting(path) = &self.video else {
            return false;
        };
        let path = path.clone();
        let position = self
            .playback_controller
            .as_ref()
            .map_or_default(|controller| controller.position());
        self.play_source(&path, true, position);
        true
    }

    pub(super) fn cancel_video_download(&mut self) {
        if matches!(self.video, VideoState::Loading(_)) {
            self.set_video(VideoState::Off);
        }
    }

    pub(super) fn set_video(&mut self, video: VideoState) {
        if let VideoState::Loading(cancellation) = std::mem::replace(&mut self.video, video) {
            cancellation.cancel();
        }
        self.latest_frame.take();
        let message = match self.video {
            VideoState::Loading(_) => "Loading video...",
            VideoState::Waiting(_) => "The video starts when you resume.",
            VideoState::Unavailable => "No video for this track.",
            VideoState::Off | VideoState::Showing => "",
        };
        self.with_window(|w| {
            w.set_video_message(message.into());
            w.set_has_video_frame(false);
            w.set_video_frame(Image::default());
        });
    }

    fn show_latest_frame(&self) {
        if let Some(frame) = self.latest_frame.take()
            && matches!(self.video, VideoState::Showing)
        {
            self.with_window(|w| {
                w.set_video_frame(Image::from_rgba8(frame));
                w.set_has_video_frame(true);
            });
        }
    }

    /// Shows the current track's picture. The previous one stays until the new
    /// one is there, so changing tracks doesn't make the layout jump.
    pub(super) fn load_artwork(&mut self) {
        let Some(source) = self.current_item().map(|item| {
            if item.is_url_source {
                item.thumbnail_url.clone().or_else(|| youtube_thumbnail_url(&item.path))
            } else {
                Some(item.path.clone())
            }
        }) else {
            return;
        };
        let current = self.artwork.as_ref().map(|(source, _)| source);
        if source.is_some() && source.as_ref() == current {
            return;
        }

        if let Some((_, cancellation)) = self.artwork.take() {
            cancellation.cancel();
        }
        let Some(source) = source else {
            self.show_artwork(None);
            return;
        };
        let cancellation = CancellationToken::new();
        self.artwork = Some((source.clone(), cancellation.clone()));
        let cache = self.artwork_cache.clone();
        self.tokio_handle.spawn(async move {
            let path = cache.get(&source, &cancellation).await;
            let _ = slint::invoke_from_event_loop(move || {
                with_state(|state| {
                    if !cancellation.is_cancelled() {
                        state.show_artwork(path.and_then(|path| Image::load_from_path(&path).ok()));
                    }
                });
            });
        });
    }

    fn show_artwork(&self, artwork: Option<Image>) {
        self.with_window(|w| {
            w.set_has_artwork(artwork.is_some());
            w.set_artwork(artwork.unwrap_or_default());
        });
    }
}
