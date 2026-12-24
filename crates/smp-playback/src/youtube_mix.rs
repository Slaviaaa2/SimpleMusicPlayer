use url::Url;

use crate::ytdlp_cache::is_likely_youtube_url;

/// A position in a YouTube mix ("radio").
///
/// Mixes are not stored lists: YouTube makes them up per request, around the
/// list id and the video being watched. Asking again from a later video
/// yields what would follow it, so there is always more to get.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YouTubeMix {
    list_id: String,
    video_id: String,
}

impl YouTubeMix {
    pub fn from_url(source: &str) -> Option<Self> {
        if !is_likely_youtube_url(source) {
            return None;
        }
        let url = Url::parse(source).ok()?;
        let list_id = url
            .query_pairs()
            .find(|(key, _)| key == "list")
            .map(|(_, id)| id.into_owned())
            .filter(|id| id.starts_with("RD"))?;
        // Links to the bare list name the first video at the end of the id.
        let video_id =
            youtube_video_id(source).or_else(|| list_id.get(list_id.len().checked_sub(11)?..).map(str::to_string))?;
        Some(Self { list_id, video_id })
    }

    /// The mix YouTube would start from this video.
    pub fn started_by(video_url: &str) -> Option<Self> {
        let video_id = youtube_video_id(video_url)?;
        Some(Self {
            list_id: format!("RD{video_id}"),
            video_id,
        })
    }

    /// The same mix, further along.
    pub fn continued_from(&self, video_url: &str) -> Option<Self> {
        Some(Self {
            list_id: self.list_id.clone(),
            video_id: youtube_video_id(video_url)?,
        })
    }

    pub fn url(&self) -> String {
        format!(
            "https://www.youtube.com/watch?v={}&list={}",
            self.video_id, self.list_id
        )
    }
}

pub(crate) fn youtube_video_id(source_url: &str) -> Option<String> {
    if !is_likely_youtube_url(source_url) {
        return None;
    }
    let url = Url::parse(source_url).ok()?;
    let id = url
        .query_pairs()
        .find(|(key, _)| key == "v")
        .map(|(_, id)| id.into_owned())
        .or_else(|| url.path_segments()?.next_back().map(str::to_string))?;
    let is_video_id = id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    is_video_id.then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIDEO: &str = "dQw4w9WgXcQ";

    #[test]
    fn recognizes_every_way_to_link_a_mix() {
        let expected = Some(format!("https://www.youtube.com/watch?v={VIDEO}&list=RD{VIDEO}"));
        for source in [
            format!("https://www.youtube.com/watch?v={VIDEO}&list=RD{VIDEO}&start_radio=1&index=3"),
            format!("https://youtu.be/{VIDEO}?list=RD{VIDEO}"),
            format!("https://www.youtube.com/playlist?list=RD{VIDEO}"),
        ] {
            assert_eq!(YouTubeMix::from_url(&source).map(|mix| mix.url()), expected, "{source}");
        }
    }

    #[test]
    fn ordinary_videos_and_playlists_are_not_mixes() {
        for source in [
            format!("https://www.youtube.com/watch?v={VIDEO}"),
            format!("https://www.youtube.com/watch?v={VIDEO}&list=PLabc"),
            format!("https://example.com/watch?v={VIDEO}&list=RD{VIDEO}"),
            "https://www.youtube.com/playlist?list=RD".to_string(),
        ] {
            assert_eq!(YouTubeMix::from_url(&source), None, "{source}");
        }
    }

    #[test]
    fn continuing_keeps_the_mix_and_moves_the_video() {
        let mix = YouTubeMix::started_by(&format!("https://youtu.be/{VIDEO}")).unwrap();
        let next = mix
            .continued_from("https://www.youtube.com/watch?v=oNjQXmoxiQ8")
            .unwrap();
        assert_eq!(
            next.url(),
            format!("https://www.youtube.com/watch?v=oNjQXmoxiQ8&list=RD{VIDEO}")
        );
    }
}
