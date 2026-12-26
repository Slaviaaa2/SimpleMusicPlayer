use std::collections::HashSet;

use smp_core::PlaybackItem;
use smp_playback::{YouTubeMix, YtDlpError, YtDlpPlaylistResult};
use tokio_util::sync::CancellationToken;

use super::{AppState, with_state};

/// Fetch more once at most this many tracks are left after the current one.
const REFILL_THRESHOLD: usize = 5;

/// A YouTube mix at the end of the queue, extended while it is being played.
pub(super) struct MixSession {
    pub(super) group: u64,
    seen: HashSet<String>,
    title: String,
    position: YouTubeMix,
    /// Set while a request is running.
    refill: Option<CancellationToken>,
    /// Playback reached the end of the queue before the refill arrived.
    is_waiting: bool,
}

impl Drop for MixSession {
    fn drop(&mut self) {
        if let Some(refill) = self.refill.take() {
            refill.cancel();
        }
    }
}

impl MixSession {
    /// `mix` is what the queued `items` were fetched from.
    pub(super) fn new(mix: &YouTubeMix, title: String, items: &[PlaybackItem]) -> Option<Self> {
        let position = mix.continued_from(&items.last()?.path)?;
        Some(Self {
            group: items.last()?.group?,
            seen: items.iter().map(|item| item.path.clone()).collect(),
            title,
            position,
            refill: None,
            is_waiting: false,
        })
    }
}

impl AppState {
    pub(super) fn extend_mix_if_needed(&mut self) {
        let remaining = self.queue.len().saturating_sub(self.current_index.max(0) as usize + 1);
        let Some(mix) = self.mix.as_mut() else {
            return;
        };
        if remaining > REFILL_THRESHOLD || mix.refill.is_some() {
            return;
        }

        let cancellation = CancellationToken::new();
        mix.refill = Some(cancellation.clone());
        let position = mix.position.clone();
        let mut known = mix.seen.clone();
        known.extend(self.queue.iter().map(|item| item.path.clone()));
        let ytdlp = self.ytdlp.clone();

        self.tokio_handle.spawn(async move {
            let mut result = ytdlp.get_mix(&position, &cancellation).await;
            // A mix revolves around a few hundred tracks. Once it has nothing
            // new, move on to the mix of its latest track.
            if let Ok(playlist) = &result
                && playlist.entries.iter().all(|entry| known.contains(&entry.url))
                && let Some(fresh) = YouTubeMix::started_by(&position.url())
            {
                result = ytdlp.get_mix(&fresh, &cancellation).await;
            }

            let _ = slint::invoke_from_event_loop(move || {
                with_state(|state| {
                    if !cancellation.is_cancelled() {
                        state.handle_mix_refill(result);
                    }
                });
            });
        });
    }

    fn handle_mix_refill(&mut self, result: Result<YtDlpPlaylistResult, YtDlpError>) {
        let Some(mix) = self.mix.as_mut() else {
            return;
        };
        mix.refill = None;
        let was_waiting = std::mem::take(&mut mix.is_waiting);

        match result {
            Ok(playlist) => {
                let known: HashSet<String> = self.queue.iter().map(|item| item.path.clone()).collect();
                let items: Vec<PlaybackItem> = playlist
                    .entries
                    .into_iter()
                    .filter(|entry| !known.contains(&entry.url) && mix.seen.insert(entry.url.clone()))
                    .map(|entry| {
                        PlaybackItem::from_playlist_track(entry.url, &mix.title, entry.title).grouped(mix.group)
                    })
                    .collect();
                if let Some(position) = YouTubeMix::from_url(&playlist.url)
                    && let Some(last) = items.last()
                    && let Some(next) = position.continued_from(&last.path)
                {
                    mix.position = next;
                }
                self.queue.extend(items);
                self.load_queue_into_ui();
                self.refresh_ui();
            }
            // Tried again when the next track starts.
            Err(err) => eprintln!("Could not extend the mix: {err}"),
        }

        if was_waiting {
            self.play_next_or_finish();
        } else {
            self.prefetch_next_track();
        }
    }

    /// At the end of the queue, holds playback until the running refill
    /// arrives instead of looping back to the start.
    pub(super) fn wait_for_mix(&mut self) -> bool {
        let is_last = self.current_index + 1 >= self.queue.len() as i32;
        let Some(mix) = self.mix.as_mut().filter(|mix| is_last && mix.refill.is_some()) else {
            return false;
        };
        mix.is_waiting = true;
        self.with_window(|w| w.set_status("Fetching more of the mix...".into()));
        true
    }

    /// The user moved on; the refill must not change the track anymore.
    pub(super) fn stop_waiting_for_mix(&mut self) {
        if let Some(mix) = self.mix.as_mut() {
            mix.is_waiting = false;
        }
    }
}
