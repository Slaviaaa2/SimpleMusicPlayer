use std::ffi::CString;
use std::time::Duration;

use smp_core::{APP_ID, APP_NAME};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use url::Url;
use vlc::{EventType, Instance, Media, MediaPlayer, MediaPlayerAudioEx, MediaPlayerVideoEx};

use crate::video_output::{VideoFrame, VideoOutput};

/// Forwarded from libvlc's internal event thread; the receiver is expected to
/// marshal these onto the UI thread (mirrors `Dispatcher.UIThread.Post` around
/// PlaybackController.cs's `PlaybackStarted`/`PlaybackEnded`/`PlaybackFailed`).
pub enum PlaybackEvent {
    Started,
    Ended,
    Failed(String),
}

pub struct PlaybackController {
    instance: Instance,
    media_player: MediaPlayer,
    current_media: Option<Media>,
    /// Where playback began, for as long as LibVLC doesn't report a time.
    start_position: Duration,
    /// Declared after the player, which has to go first.
    _video_output: Box<VideoOutput>,
}

impl PlaybackController {
    /// `on_frame` receives the pictures of media played with video, on a
    /// LibVLC thread.
    pub fn new(
        on_frame: impl Fn(VideoFrame) + Send + Sync + 'static,
    ) -> Result<(Self, UnboundedReceiver<PlaybackEvent>), String> {
        let options = ["--quiet", "--no-video-title-show"].map(str::to_string);
        let instance =
            Instance::with_args(Some(options.to_vec())).ok_or_else(|| "Could not initialize LibVLC.".to_string())?;
        // What volume mixers show for the audio stream; otherwise it is "VLC".
        let version = env!("CARGO_PKG_VERSION");
        instance.set_user_agent(APP_NAME, &format!("SimpleMusicPlayer/{version}"));
        instance.set_app_id(APP_ID, version, APP_ID);
        let media_player =
            MediaPlayer::new(&instance).ok_or_else(|| "Could not create a LibVLC media player.".to_string())?;

        let (sender, receiver) = unbounded_channel();
        attach_events(&media_player, sender);
        let video_output = VideoOutput::attach(&media_player, on_frame);

        Ok((
            Self {
                instance,
                media_player,
                current_media: None,
                start_position: Duration::ZERO,
                _video_output: video_output,
            },
            receiver,
        ))
    }

    pub fn duration(&self) -> Duration {
        self.media_player
            .get_media()
            .and_then(|media| media.duration())
            .filter(|ms| *ms > 0)
            .map(|ms| Duration::from_millis(ms as u64))
            .unwrap_or_default()
    }

    pub fn position(&self) -> Duration {
        self.media_player
            .get_time()
            .filter(|ms| *ms > 0)
            .map_or(self.start_position, |ms| Duration::from_millis(ms as u64))
    }

    pub fn set_position(&mut self, position: Duration) {
        let millis = i64::try_from(position.as_millis()).unwrap_or(i64::MAX).max(0);
        self.start_position = Duration::ZERO;
        self.media_player.set_time(millis);
    }

    pub fn play(&mut self, source_path: &str, with_video: bool, start_position: Duration) -> bool {
        let Some(media) = create_media(&self.instance, source_path) else {
            return false;
        };

        if with_video {
            // Pictures end up in main memory anyway, so the GPU decoders only
            // add a round trip and more ways to fail.
            add_option(&media, ":avcodec-hw=none");
        } else {
            add_option(&media, ":no-video");
        }
        if !start_position.is_zero() {
            add_option(&media, &format!(":start-time={:.3}", start_position.as_secs_f64()));
        }
        self.start_position = start_position;

        self.media_player.set_media(&media);
        self.current_media = Some(media);

        let started = self.media_player.play().is_ok();
        if !started {
            self.current_media = None;
        }
        started
    }

    /// Stops decoding pictures while the sound carries on.
    pub fn disable_video(&mut self) {
        self.media_player.set_video_track(-1);
    }

    /// 0-200; libvlc software-amplifies anything above 100. Fails silently
    /// before the audio output exists, so callers re-apply it on Started.
    pub fn set_volume(&mut self, volume_percent: i32) {
        let _ = self.media_player.set_volume(volume_percent.max(0));
    }

    pub fn set_mute(&mut self, muted: bool) {
        self.media_player.set_mute(muted);
    }

    pub fn pause(&mut self) {
        self.media_player.set_pause(true);
    }

    pub fn resume(&mut self) {
        self.media_player.set_pause(false);
    }

    pub fn stop(&mut self, clear_media: bool) {
        self.media_player.stop();
        self.start_position = Duration::ZERO;
        if clear_media {
            self.current_media = None;
        }
    }
}

fn attach_events(media_player: &MediaPlayer, sender: UnboundedSender<PlaybackEvent>) {
    let playing_sender = sender.clone();
    let _ = media_player
        .event_manager()
        .attach(EventType::MediaPlayerPlaying, move |_, _| {
            let _ = playing_sender.send(PlaybackEvent::Started);
        });

    let ended_sender = sender.clone();
    let _ = media_player
        .event_manager()
        .attach(EventType::MediaPlayerEndReached, move |_, _| {
            let _ = ended_sender.send(PlaybackEvent::Ended);
        });

    let _ = media_player
        .event_manager()
        .attach(EventType::MediaPlayerEncounteredError, move |_, _| {
            let _ = sender.send(PlaybackEvent::Failed("LibVLC could not decode this media.".to_string()));
        });
}

fn add_option(media: &Media, option: &str) {
    let option = CString::new(option).expect("options contain no NUL");
    unsafe { vlc_sys::libvlc_media_add_option(media.raw(), option.as_ptr()) };
}

fn create_media(instance: &Instance, source_path: &str) -> Option<Media> {
    if let Ok(url) = Url::parse(source_path)
        && (url.scheme() == "http" || url.scheme() == "https")
    {
        return Media::new_location(instance, source_path);
    }

    Media::new_path(instance, source_path)
}
