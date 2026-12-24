//! Publishes playback to the desktop's media controls (media keys, the Plasma
//! and GNOME media widgets, `playerctl`) through MPRIS on Linux.

use std::time::Duration;

use smp_core::LoopMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Playing,
    Paused,
    Stopped,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub status: Status,
    pub track: Option<Track>,
    pub loop_mode: LoopMode,
    /// 1.0 is 100%.
    pub volume: f64,
    pub can_play: bool,
    pub can_change_track: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    /// Changes whenever a track is (re)started.
    pub id: u64,
    pub title: String,
    pub context: String,
    pub source: String,
    pub artist: Option<String>,
    pub thumbnail_url: Option<String>,
    pub duration: Duration,
}

#[cfg(target_os = "linux")]
pub use mpris::MediaSession;

#[cfg(not(target_os = "linux"))]
pub struct MediaSession;

#[cfg(not(target_os = "linux"))]
impl MediaSession {
    pub fn new() -> Self {
        Self
    }

    pub fn publish(&mut self, _snapshot: Snapshot) {}

    pub fn set_position(&self, _position: Duration) {}

    pub fn seeked(&self, _position: Duration) {}
}

#[cfg(target_os = "linux")]
mod mpris {
    use std::cell::RefCell;
    use std::future::poll_fn;
    use std::pin::Pin;
    use std::rc::Rc;
    use std::task::Poll;
    use std::time::Duration;

    use mpris_server::{LoopStatus, Metadata, PlaybackStatus, Player, Time, TrackId, zbus};
    use smp_core::{APP_ID, APP_NAME, LoopMode, source_from_uri};
    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

    use super::{Snapshot, Status, Track};
    use crate::app_state::with_state;

    enum Update {
        Snapshot(Snapshot),
        Position(Duration),
        Seeked(Duration),
    }

    /// Everything runs on the Slint event loop: updates are queued here and
    /// applied by a local task that owns the D-Bus object.
    pub struct MediaSession {
        updates: UnboundedSender<Update>,
        last: Option<Snapshot>,
        task: TaskSlot,
        /// Keeps the task's waker from being the last reference to it.
        _handle: Option<slint::JoinHandle<()>>,
    }

    type TaskSlot = Rc<RefCell<Option<Pin<Box<dyn Future<Output = ()>>>>>>;

    /// Drops the task right here. Slint's `abort` only marks it, leaving the
    /// drop to thread teardown, where a wake-up can trigger it from inside the
    /// task's own channel lock and hang the process instead of exiting.
    impl Drop for MediaSession {
        fn drop(&mut self) {
            let task = self.task.borrow_mut().take();
            drop(task);
        }
    }

    impl MediaSession {
        pub fn new() -> Self {
            let (updates, receiver) = unbounded_channel();
            let task: TaskSlot = Rc::new(RefCell::new(Some(Box::pin(async move {
                // No session bus (or a name clash) only costs the media keys.
                if let Err(err) = serve(receiver).await {
                    eprintln!("Media controls are unavailable: {err}");
                }
            }))));

            let slot = task.clone();
            let handle = slint::spawn_local(poll_fn(move |cx| match slot.borrow_mut().as_mut() {
                Some(task) => task.as_mut().poll(cx),
                None => Poll::Ready(()),
            }));
            Self {
                updates,
                last: None,
                task,
                _handle: handle.ok(),
            }
        }

        pub fn publish(&mut self, snapshot: Snapshot) {
            if self.last.as_ref() != Some(&snapshot) {
                let _ = self.updates.send(Update::Snapshot(snapshot.clone()));
                self.last = Some(snapshot);
            }
        }

        pub fn set_position(&self, position: Duration) {
            let _ = self.updates.send(Update::Position(position));
        }

        pub fn seeked(&self, position: Duration) {
            let _ = self.updates.send(Update::Seeked(position));
        }
    }

    async fn serve(updates: UnboundedReceiver<Update>) -> zbus::Result<()> {
        let player = Player::builder(APP_ID)
            .identity(APP_NAME)
            .desktop_entry(APP_ID)
            .supported_uri_schemes(["file", "http", "https"])
            .can_quit(true)
            .can_raise(true)
            .build()
            .await?;
        connect(&player);
        tokio::select! {
            () = player.run() => Ok(()),
            result = apply_updates(&player, updates) => result,
        }
    }

    async fn apply_updates(player: &Player, mut updates: UnboundedReceiver<Update>) -> zbus::Result<()> {
        while let Some(update) = updates.recv().await {
            match update {
                Update::Snapshot(snapshot) => apply(player, snapshot).await?,
                Update::Position(position) => player.set_position(to_time(position)),
                Update::Seeked(position) => {
                    player.set_position(to_time(position));
                    player.seeked(to_time(position)).await?;
                }
            }
        }
        Ok(())
    }

    fn connect(player: &Player) {
        player.connect_raise(|_| with_state(|s| s.activate_window(None)));
        player.connect_quit(|_| {
            let _ = slint::quit_event_loop();
        });
        player.connect_play_pause(|_| with_state(|s| s.toggle_playback()));
        player.connect_play(|_| with_state(|s| s.play()));
        player.connect_pause(|_| with_state(|s| s.pause()));
        player.connect_stop(|_| with_state(|s| s.stop()));
        player.connect_next(|_| with_state(|s| s.go_to_next_track()));
        player.connect_previous(|_| with_state(|s| s.go_to_previous_track()));
        player.connect_seek(|_, offset| with_state(|s| s.seek_by(offset.as_micros() as f64 / 1e6)));
        player.connect_set_position(|player, track_id, position| {
            // The spec asks to ignore requests aimed at a previous track.
            if player.metadata().trackid().as_ref() == Some(track_id)
                && let Ok(micros) = u64::try_from(position.as_micros())
            {
                with_state(|s| s.seek_to(Duration::from_micros(micros)));
            }
        });
        player.connect_open_uri(|_, uri| {
            let source = source_from_uri(uri);
            with_state(|s| s.handle_external_open(vec![source], None));
        });
        player.connect_set_loop_status(|_, status| {
            with_state(|s| {
                s.set_loop_mode(match status {
                    LoopStatus::None => LoopMode::None,
                    LoopStatus::Track => LoopMode::One,
                    LoopStatus::Playlist => LoopMode::All,
                });
            });
        });
        player.connect_set_volume(|_, volume| with_state(|s| s.set_volume_from_outside(volume * 100.0)));
    }

    async fn apply(player: &Player, snapshot: Snapshot) -> zbus::Result<()> {
        let has_track = snapshot.track.is_some();
        player
            .set_metadata(snapshot.track.map_or_else(Metadata::new, to_metadata))
            .await?;
        player
            .set_playback_status(match snapshot.status {
                Status::Playing => PlaybackStatus::Playing,
                Status::Paused => PlaybackStatus::Paused,
                Status::Stopped => PlaybackStatus::Stopped,
            })
            .await?;
        player
            .set_loop_status(match snapshot.loop_mode {
                LoopMode::None => LoopStatus::None,
                LoopMode::One => LoopStatus::Track,
                LoopMode::All => LoopStatus::Playlist,
            })
            .await?;
        player.set_volume(snapshot.volume).await?;
        player.set_can_play(snapshot.can_play).await?;
        player.set_can_pause(snapshot.can_play).await?;
        player.set_can_seek(has_track).await?;
        player.set_can_go_next(snapshot.can_change_track).await?;
        player.set_can_go_previous(snapshot.can_change_track).await
    }

    fn to_metadata(track: Track) -> Metadata {
        let mut metadata = Metadata::builder().title(track.title).album(track.context).build();
        let path = format!("/{}/track/{}", APP_ID.replace('.', "/"), track.id);
        metadata.set_trackid(TrackId::try_from(path).ok());
        metadata.set_length((!track.duration.is_zero()).then(|| to_time(track.duration)));
        let url = url::Url::from_file_path(&track.source).map_or(track.source, |url| url.to_string());
        metadata.set_url(Some(url));
        metadata.set_artist(track.artist.map(|artist| [artist]));
        metadata.set_art_url(track.thumbnail_url);
        metadata
    }

    fn to_time(duration: Duration) -> Time {
        Time::from_micros(duration.as_micros() as i64)
    }
}
