use std::time::{Duration, SystemTime, UNIX_EPOCH};

use discord_rich_presence::activity::{Activity, ActivityType, Assets, StatusDisplayType, Timestamps};
use discord_rich_presence::{DiscordIpc, DiscordIpcClient};
use smp_core::{DiscordHeadline, DiscordSettings, PlaybackItem};

const APPLICATION_ID: &str = "1504140042820522125";
/// Discord rejects the whole activity if a text or URL is out of bounds.
const TEXT_LENGTH: std::ops::RangeInclusive<usize> = 2..=128;
const MAX_URL_LENGTH: usize = 256;

pub struct NowPlaying<'a> {
    pub item: &'a PlaybackItem,
    pub queue_index: usize,
    pub queue_len: usize,
    pub is_playing: bool,
    pub position: Duration,
    pub duration: Duration,
}

/// Best effort only: if Discord isn't running (or the IPC connection fails),
/// presence updates are silently no-ops rather than errors.
pub struct DiscordPresenceService {
    client: Option<DiscordIpcClient>,
}

impl DiscordPresenceService {
    pub fn new() -> Self {
        Self { client: None }
    }

    pub fn update(&mut self, now_playing: &NowPlaying, settings: &DiscordSettings) {
        if !settings.enabled || !(now_playing.is_playing || settings.show_while_paused) {
            self.clear();
            return;
        }
        let activity = build_activity(now_playing, settings);

        // Discord may have been started or restarted since the last update.
        let sent = self
            .client
            .as_mut()
            .is_some_and(|client| client.set_activity(activity.clone()).is_ok());
        if !sent {
            self.client = connect();
            if let Some(client) = self.client.as_mut() {
                let _ = client.set_activity(activity);
            }
        }
    }

    pub fn clear(&mut self) {
        if let Some(client) = self.client.as_mut() {
            let _ = client.clear_activity();
        }
    }
}

fn connect() -> Option<DiscordIpcClient> {
    let mut client = DiscordIpcClient::new(APPLICATION_ID);
    client.connect().ok().map(|_| client)
}

impl Default for DiscordPresenceService {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for DiscordPresenceService {
    fn drop(&mut self) {
        if let Some(client) = self.client.as_mut() {
            let _ = client.clear_activity();
            let _ = client.close();
        }
    }
}

fn build_activity(now_playing: &NowPlaying, settings: &DiscordSettings) -> Activity<'static> {
    let item = now_playing.item;

    // Plain files carry their folder path as context, which stays private.
    let subtitle = item
        .artist
        .clone()
        .or_else(|| item.is_album_source.then(|| item.context_text.clone()))
        .unwrap_or_else(|| format!("Track {}/{}", now_playing.queue_index + 1, now_playing.queue_len));
    let state = if now_playing.is_playing {
        subtitle
    } else {
        format!("Paused \u{b7} {subtitle}")
    };

    let mut activity = Activity::new()
        .activity_type(ActivityType::Listening)
        .status_display_type(match settings.headline {
            DiscordHeadline::Title => StatusDisplayType::Details,
            DiscordHeadline::Artist => StatusDisplayType::State,
            DiscordHeadline::AppName => StatusDisplayType::Name,
        })
        .details(fit_text(&item.display_name))
        .state(fit_text(&state));

    if settings.link_to_source && item.is_url_source && item.path.len() <= MAX_URL_LENGTH {
        activity = activity.details_url(item.path.clone());
    }

    if settings.show_artwork
        && let Some(thumbnail) = item
            .thumbnail_url
            .clone()
            .filter(|url| url.starts_with("https://") && url.len() <= MAX_URL_LENGTH)
    {
        let mut assets = Assets::new().large_image(thumbnail);
        if item.is_album_source {
            assets = assets.large_text(fit_text(&item.context_text));
        }
        activity = activity.assets(assets);
    }

    if now_playing.is_playing
        && let Some(timestamps) = playback_timestamps(now_playing.position, now_playing.duration)
    {
        activity = activity.timestamps(timestamps);
    }
    activity
}

fn fit_text(text: &str) -> String {
    let length = text.chars().count();
    if length > *TEXT_LENGTH.end() {
        let mut shortened: String = text.chars().take(TEXT_LENGTH.end() - 1).collect();
        shortened.push('…');
        return shortened;
    }
    // Discord trims ordinary spaces before counting; this one survives.
    let padding = TEXT_LENGTH.start().saturating_sub(length);
    format!("{text}{}", "\u{2800}".repeat(padding))
}

fn playback_timestamps(position: Duration, duration: Duration) -> Option<Timestamps> {
    if duration.is_zero() {
        return None;
    }
    let bounded_position = position.min(duration);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    let start = now.checked_sub(bounded_position)?;
    let end = now.checked_add(duration - bounded_position)?;

    Some(
        Timestamps::new()
            .start(start.as_millis() as i64)
            .end(end.as_millis() as i64),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn activity_json(item: &PlaybackItem, is_playing: bool, settings: &DiscordSettings) -> Value {
        let now_playing = NowPlaying {
            item,
            queue_index: 0,
            queue_len: 3,
            is_playing,
            position: Duration::ZERO,
            duration: Duration::from_secs(60),
        };
        serde_json::to_value(build_activity(&now_playing, settings)).unwrap()
    }

    fn video() -> PlaybackItem {
        let mut item = PlaybackItem::from_url("https://youtu.be/x", Some("Song".to_string()));
        item.artist = Some("Singer".to_string());
        item.thumbnail_url = Some("https://i.ytimg.com/x.webp".to_string());
        item
    }

    #[test]
    fn videos_show_title_artist_and_thumbnail() {
        let activity = activity_json(&video(), true, &DiscordSettings::default());
        assert_eq!(activity["details"], "Song");
        assert_eq!(activity["details_url"], "https://youtu.be/x");
        assert_eq!(activity["state"], "Singer");
        assert_eq!(activity["status_display_type"], 2);
        assert_eq!(activity["assets"], json!({"large_image": "https://i.ytimg.com/x.webp"}));
    }

    #[test]
    fn settings_hide_artwork_and_link() {
        let settings = DiscordSettings {
            headline: DiscordHeadline::Artist,
            show_artwork: false,
            link_to_source: false,
            ..Default::default()
        };
        let activity = activity_json(&video(), false, &settings);
        assert_eq!(activity["state"], "Paused \u{b7} Singer");
        assert_eq!(activity["status_display_type"], 1);
        assert!(activity.get("assets").is_none());
        assert!(activity.get("details_url").is_none());
        assert!(activity.get("timestamps").is_none());
    }

    #[test]
    fn local_files_do_not_reveal_their_folder() {
        let item = PlaybackItem::from_file("/home/someone/secret/song.mp3");
        let activity = activity_json(&item, true, &DiscordSettings::default());
        assert_eq!(activity["state"], "Track 1/3");
        assert!(!activity.to_string().contains("secret"));
    }

    #[test]
    fn text_is_kept_within_discords_limits() {
        assert_eq!(fit_text("a").chars().count(), 2);
        assert_eq!(fit_text(&"曲".repeat(200)).chars().count(), 128);
        assert_eq!(fit_text("Song"), "Song");
    }
}
