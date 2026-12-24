//! The player's state and everything that changes it. `mod.rs` holds the data;
//! the behaviour is split by concern into the submodules.

use std::cell::RefCell;
use std::sync::Arc;

use slint::Timer;
use smp_core::history::PlaybackHistoryService;
use smp_core::{LoopMode, PlaybackItem};
use smp_discord::DiscordPresenceService;
use smp_playback::{FfmpegAudioCache, PlaybackController, YtDlpAudioCache};
use tokio_util::sync::CancellationToken;

use crate::AppWindow;
use crate::media_session::MediaSession;
use crate::platform::WindowIntegration;

mod dialogs;
mod history;
mod playback;
mod sources;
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
    STATE.with(|s| drop(s.borrow_mut().take()));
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
    is_busy: bool,
    pending_dialog: PendingDialog,
    loop_mode: LoopMode,
    has_user_loop_preference: bool,
    /// 0-200 (100 = 0dB); above 100 libvlc software-amplifies.
    volume_percent: i32,
    is_muted: bool,
    history: PlaybackHistoryService,
    discord: DiscordPresenceService,
    media_session: MediaSession,
    window_integration: Option<WindowIntegration>,
    ytdlp: Arc<YtDlpAudioCache>,
    ffmpeg: Arc<FfmpegAudioCache>,
    playback_controller: Option<PlaybackController>,
    track_load_cancellation: Option<CancellationToken>,
    track_load_generation: u64,
    position_timer: Timer,
}

impl AppState {
    fn new(window: slint::Weak<AppWindow>, tokio_handle: tokio::runtime::Handle) -> Self {
        let state = Self {
            window,
            tokio_handle,
            queue: Vec::new(),
            current_index: -1,
            is_preparing_track: false,
            is_media_loaded: false,
            is_playing: false,
            is_dragging_seek_bar: false,
            is_busy: false,
            pending_dialog: PendingDialog::None,
            loop_mode: LoopMode::All,
            has_user_loop_preference: false,
            volume_percent: 100,
            is_muted: false,
            history: PlaybackHistoryService::load(),
            discord: DiscordPresenceService::new(),
            media_session: MediaSession::new(),
            window_integration: None,
            ytdlp: Arc::new(YtDlpAudioCache::new()),
            ffmpeg: Arc::new(FfmpegAudioCache::new()),
            playback_controller: None,
            track_load_cancellation: None,
            track_load_generation: 0,
            position_timer: Timer::default(),
        };
        state.load_history_into_ui();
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
