//! The player's state and everything that changes it. `mod.rs` holds the data;
//! the behaviour is split by concern into the submodules.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use slint::Timer;
use smp_core::history::PlaybackHistoryService;
use smp_core::{LoopMode, PlaybackItem, Settings, SettingsStore};
use smp_discord::DiscordPresenceService;
use smp_playback::{ArtworkCache, FfmpegAudioCache, PlaybackController, YtDlpAudioCache};
use tokio_util::sync::CancellationToken;

use crate::AppWindow;
use crate::media_session::MediaSession;
use crate::platform::WindowIntegration;

mod dialogs;
mod history;
mod mix;
mod playback;
mod queue;
mod settings;
mod sources;
mod video;
mod view;

thread_local! {
    static STATE: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

pub fn init(window: slint::Weak<AppWindow>, tokio_handle: tokio::runtime::Handle) {
    let state = AppState::new(window, tokio_handle);
    STATE.with(|s| *s.borrow_mut() = Some(state));
}

/// All Slint callbacks and the background-task continuations funnel through
/// here: since `AppState` is thread-confined (owns `!Send` LibVLC handles),
/// it lives in a thread-local instead of an `Rc<RefCell<_>>` that would need
/// to be smuggled across the `invoke_from_event_loop` boundary.
pub fn with_state(f: impl FnOnce(&mut AppState)) {
    STATE.with(|s| {
        if let Some(state) = s.borrow_mut().as_mut() {
            f(state);
        }
    });
}

/// Releases everything tied to the window. Must run while Slint still holds
/// its connection to the window system.
pub fn shutdown() {
    STATE.with(|s| {
        if let Some(mut state) = s.borrow_mut().take() {
            state.save_settings();
        }
    });
}

/// Which decision the currently visible modal dialog is asking about, so
/// the shared confirmed/cancelled callbacks know what to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingDialog {
    None,
    Info,
    SetupOffer,
}

pub struct AppState {
    window: slint::Weak<AppWindow>,
    tokio_handle: tokio::runtime::Handle,
    stop_after: bool,
    queue: Vec<PlaybackItem>,
    current_index: i32,
    is_preparing_track: bool,
    is_media_loaded: bool,
    is_playing: bool,
    is_dragging_seek_bar: bool,
    /// True while a native dialog (file/folder picker) is open, a source
    /// collection is running on a background thread, or a playlist fetch is
    /// in flight. Guards Open/Add Album/Add Source (and queue/history
    /// interactions) against re-entrant calls while the async work completes;
    /// the UI event loop keeps running the whole time, so clicks are
    /// dispatched immediately and rejected here instead of piling up.
    source_request: Option<CancellationToken>,
    is_busy: bool,
    pending_dialog: PendingDialog,
    loop_mode: LoopMode,
    has_user_loop_preference: bool,
    /// 0-200 (100 = 0dB); above 100 libvlc software-amplifies.
    volume_percent: i32,
    is_muted: bool,
    settings: Settings,
    settings_store: SettingsStore,
    volume_save_timer: Timer,
    mix: Option<mix::MixSession>,
    prefetch: Option<playback::Prefetch>,
    video: video::VideoState,
    latest_frame: video::LatestFrame,
    /// What the artwork on screen, or on its way there, belongs to.
    artwork: Option<(String, CancellationToken)>,
    history: PlaybackHistoryService,
    discord: DiscordPresenceService,
    media_session: MediaSession,
    window_integration: Option<WindowIntegration>,
    ytdlp: Arc<YtDlpAudioCache>,
    ffmpeg: Arc<FfmpegAudioCache>,
    artwork_cache: Arc<ArtworkCache>,
    playback_controller: Option<PlaybackController>,
    track_load_cancellation: Option<CancellationToken>,
    track_load_generation: u64,
    position_timer: Timer,
    /// Last duration LibVLC reported; it can arrive after playback started.
    known_duration: Duration,
}

impl AppState {
    fn new(window: slint::Weak<AppWindow>, tokio_handle: tokio::runtime::Handle) -> Self {
        let settings_store = SettingsStore::new();
        let settings = settings_store.load();
        let volume_percent = if settings.remember_volume { settings.volume } else { 100 };

        let state = Self {
            window,
            tokio_handle,
            stop_after: false,
            queue: Vec::new(),
            current_index: -1,
            is_preparing_track: false,
            is_media_loaded: false,
            is_playing: false,
            is_dragging_seek_bar: false,
            source_request: None,
            is_busy: false,
            pending_dialog: PendingDialog::None,
            loop_mode: LoopMode::All,
            has_user_loop_preference: false,
            volume_percent,
            is_muted: false,
            settings,
            settings_store,
            volume_save_timer: Timer::default(),
            mix: None,
            prefetch: None,
            video: video::VideoState::Off,
            latest_frame: video::LatestFrame::default(),
            artwork: None,
            history: PlaybackHistoryService::load(),
            discord: DiscordPresenceService::new(),
            media_session: MediaSession::new(),
            window_integration: None,
            ytdlp: Arc::new(YtDlpAudioCache::new()),
            ffmpeg: Arc::new(FfmpegAudioCache::new()),
            artwork_cache: Arc::new(ArtworkCache::new()),
            playback_controller: None,
            track_load_cancellation: None,
            track_load_generation: 0,
            position_timer: Timer::default(),
            known_duration: Duration::ZERO,
        };
        state.load_history_into_ui();
        state.load_settings_into_ui();
        state
    }

    pub fn set_window_integration(&mut self, integration: WindowIntegration) {
        self.window_integration = Some(integration);
    }

    fn current_item(&self) -> Option<&PlaybackItem> {
        if self.current_index >= 0 {
            self.queue.get(self.current_index as usize)
        } else {
            None
        }
    }
}
