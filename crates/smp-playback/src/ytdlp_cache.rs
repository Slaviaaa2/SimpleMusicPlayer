use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use url::Url;

use smp_core::build_failure_details;

use crate::external_process::{ExternalProcessRunner, RunError};
use crate::js_runtime_resolver::{self, JavaScriptRuntimeSelection};
use crate::paths::{cache_directory, is_usable_file, try_delete, try_delete_directory};
use crate::tool_path_resolver;
use crate::youtube_mix::{YouTubeMix, youtube_video_id};

const DOWNLOAD_FILE_PREFIX: &str = "audio";
const VIDEO_FILE_PREFIX: &str = "video";
const WORK_DIRECTORY_PREFIX: &str = "work-";
const VIDEO_WORK_DIRECTORY_PREFIX: &str = "video-work-";
/// Up to 720p, in the formats that are cheapest to decode.
const VIDEO_FORMAT_ORDER: &str = "res:720,vcodec:h264,acodec:m4a";
const METADATA_FILE_NAME: &str = "entry.json";
/// yt-dlp's full answer about a URL. Downloads start from it instead of asking
/// the site again.
const LOOKUP_FILE_NAME: &str = "info.json";
/// Enough to find new tracks behind the overlap; one request takes seconds.
const MIX_FETCH_LENGTH: usize = 50;
const BLOCKED_MESSAGE: &str = "YouTube is refusing requests from this network and asks to confirm that you're not a bot. \
    This is usually temporary, so try again later. Tracks that were downloaded before still play.";
const NOT_AVAILABLE_MESSAGE: &str = "yt-dlp was not found in PATH or the bundled tools directory.";

#[derive(Debug)]
pub enum YtDlpError {
    Cancelled,
    Message(String),
}

impl fmt::Display for YtDlpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            YtDlpError::Cancelled => write!(f, "the yt-dlp operation was cancelled"),
            YtDlpError::Message(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for YtDlpError {}

pub struct CachedAudioResult {
    pub file_path: String,
    pub title: String,
    pub artist: Option<String>,
    pub thumbnail_url: Option<String>,
    pub source_url: String,
    pub was_cached: bool,
}

pub struct YtDlpPlaylistEntry {
    pub url: String,
    pub title: Option<String>,
}

pub struct YtDlpPlaylistResult {
    pub url: String,
    pub title: String,
    pub entries: Vec<YtDlpPlaylistEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CachedAudioEntry {
    url: String,
    title: String,
    // Absent from entries written before 1.2.
    #[serde(default)]
    artist: Option<String>,
    #[serde(default)]
    thumbnail_url: Option<String>,
}

impl CachedAudioEntry {
    fn into_result(self, file_path: String, was_cached: bool) -> CachedAudioResult {
        CachedAudioResult {
            file_path,
            title: self.title,
            artist: self.artist,
            thumbnail_url: self.thumbnail_url.or_else(|| youtube_thumbnail_url(&self.url)),
            source_url: self.url,
            was_cached,
        }
    }
}

/// Which kind of address YouTube gets to see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddressFamily {
    SystemDefault,
    V4,
    V6,
}

impl AddressFamily {
    fn alternative(self) -> Self {
        match self {
            // The system prefers IPv6 where there is one.
            Self::SystemDefault | Self::V6 => Self::V4,
            Self::V4 => Self::V6,
        }
    }

    fn ytdlp_argument(self) -> Option<&'static str> {
        match self {
            Self::SystemDefault => None,
            Self::V4 => Some("--force-ipv4"),
            Self::V6 => Some("--force-ipv6"),
        }
    }
}

#[derive(Default)]
struct YtDlpMetadata {
    id: Option<String>,
    title: Option<String>,
    artist: Option<String>,
    thumbnail_url: Option<String>,
}

struct YtDlpProcessResult {
    exit_code: i32,
    stdout: String,
    stderr: String,
}

struct MetadataOutcome {
    success: bool,
    metadata: YtDlpMetadata,
    stdout: String,
    stderr: String,
}

struct PlaylistMetadataOutcome {
    success: bool,
    playlist: YtDlpPlaylistResult,
    stdout: String,
    stderr: String,
}

struct DownloadAttempt {
    result: YtDlpProcessResult,
    file_path: Option<String>,
}

pub struct YtDlpAudioCache {
    ytdlp_path: Option<PathBuf>,
    ffmpeg_path: Option<PathBuf>,
    js_runtime: Option<JavaScriptRuntimeSelection>,
    download_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    update_lock: tokio::sync::Mutex<()>,
    process_runner: ExternalProcessRunner,
    cache_directory: PathBuf,
    youtube_address_family: Mutex<AddressFamily>,
}

impl YtDlpAudioCache {
    pub fn new() -> Self {
        Self {
            ytdlp_path: tool_path_resolver::resolve_executable_path("yt-dlp"),
            ffmpeg_path: tool_path_resolver::resolve_executable_path("ffmpeg"),
            js_runtime: js_runtime_resolver::resolve_for_ytdlp(),
            download_locks: Mutex::new(HashMap::new()),
            update_lock: tokio::sync::Mutex::new(()),
            process_runner: ExternalProcessRunner::new(),
            cache_directory: cache_directory().join("yt-dlp"),
            youtube_address_family: Mutex::new(AddressFamily::SystemDefault),
        }
    }

    pub fn is_available(&self) -> bool {
        self.ytdlp_path.is_some()
    }

    pub fn has_supported_javascript_runtime(&self) -> bool {
        self.js_runtime.is_some()
    }

    pub fn is_supported_url(&self, source: &str) -> bool {
        Url::parse(source)
            .map(|url| url.scheme() == "http" || url.scheme() == "https")
            .unwrap_or(false)
    }

    pub fn is_youtube_playlist_page_url(&self, source: &str) -> bool {
        let Ok(url) = Url::parse(source) else {
            return false;
        };
        if !is_likely_youtube_url(source) {
            return false;
        }

        let has_playlist_id = url
            .query_pairs()
            .any(|(key, value)| key.eq_ignore_ascii_case("list") && !value.trim().is_empty());
        if !has_playlist_id {
            return false;
        }

        url.path().eq_ignore_ascii_case("/playlist")
    }

    /// Whether the URL stands for a list of tracks rather than one.
    pub fn is_playlist_url(&self, source: &str) -> bool {
        YouTubeMix::from_url(source).is_some() || self.is_youtube_playlist_page_url(source)
    }

    /// Fetches the next stretch of a mix. The result usually overlaps with
    /// what was fetched before.
    pub async fn get_mix(
        &self,
        mix: &YouTubeMix,
        cancellation: &CancellationToken,
    ) -> Result<YtDlpPlaylistResult, YtDlpError> {
        let url = mix.url();
        match self.fetch_playlist(&url, Some(MIX_FETCH_LENGTH), cancellation).await {
            // Personal mixes ("My Mix") need a login. The video's own mix is
            // the closest thing available without one.
            Err(YtDlpError::Message(message)) => match YouTubeMix::started_by(&url).filter(|own| own != mix) {
                Some(own) => {
                    self.fetch_playlist(&own.url(), Some(MIX_FETCH_LENGTH), cancellation)
                        .await
                }
                None => Err(YtDlpError::Message(message)),
            },
            result => result,
        }
    }

    pub async fn get_playlist(
        &self,
        source_url: &str,
        cancellation: &CancellationToken,
    ) -> Result<YtDlpPlaylistResult, YtDlpError> {
        self.fetch_playlist(source_url, None, cancellation).await
    }

    async fn fetch_playlist(
        &self,
        source_url: &str,
        limit: Option<usize>,
        cancellation: &CancellationToken,
    ) -> Result<YtDlpPlaylistResult, YtDlpError> {
        if !self.is_available() {
            return Err(YtDlpError::Message(NOT_AVAILABLE_MESSAGE.to_string()));
        }

        let normalized_url = normalize_url(source_url)?;
        let mut playlist_result = self.get_playlist_metadata(&normalized_url, limit, cancellation).await?;

        if !playlist_result.success {
            let update_result = if self.may_update_help(&normalized_url, &playlist_result.stderr) {
                let update_result = self.try_update_ytdlp(cancellation).await?;
                playlist_result = self.get_playlist_metadata(&normalized_url, limit, cancellation).await?;
                update_result
            } else {
                None
            };

            if !playlist_result.success {
                return Err(self.build_failure_message(
                    &normalized_url,
                    &playlist_result.stderr,
                    &playlist_result.stdout,
                    update_result.as_ref(),
                ));
            }
        }

        if playlist_result.playlist.entries.is_empty() {
            return Err(YtDlpError::Message(
                "yt-dlp found this playlist, but it did not contain playable entries.".to_string(),
            ));
        }

        Ok(playlist_result.playlist)
    }

    pub async fn get_or_download(
        &self,
        source_url: &str,
        cancellation: &CancellationToken,
    ) -> Result<CachedAudioResult, YtDlpError> {
        if !self.is_available() {
            return Err(YtDlpError::Message(NOT_AVAILABLE_MESSAGE.to_string()));
        }

        let normalized_url = normalize_url(source_url)?;
        let cache_key = build_url_cache_key(&normalized_url);
        let entry_directory = self.cache_directory.join(&cache_key);

        let lock = self.download_lock(cache_key);
        let _guard = lock.lock().await;

        std::fs::create_dir_all(&entry_directory).map_err(|err| YtDlpError::Message(err.to_string()))?;
        cleanup_stale_work_directories(&entry_directory, WORK_DIRECTORY_PREFIX);

        let metadata_path = entry_directory.join(METADATA_FILE_NAME);
        if let Some(cached_file_path) = find_downloaded_file(&entry_directory, DOWNLOAD_FILE_PREFIX) {
            let entry = read_metadata(&metadata_path).unwrap_or_else(|| CachedAudioEntry {
                title: normalized_url.clone(),
                url: normalized_url,
                artist: None,
                thumbnail_url: None,
            });
            return Ok(entry.into_result(cached_file_path, true));
        }

        let mut metadata_result = self.get_metadata(&normalized_url, cancellation).await?;
        if !metadata_result.success {
            let update_result = if self.may_update_help(&normalized_url, &metadata_result.stderr) {
                let update_result = self.try_update_ytdlp(cancellation).await?;
                metadata_result = self.get_metadata(&normalized_url, cancellation).await?;
                update_result
            } else {
                None
            };

            if !metadata_result.success {
                return Err(self.build_failure_message(
                    &normalized_url,
                    &metadata_result.stderr,
                    &metadata_result.stdout,
                    update_result.as_ref(),
                ));
            }
        }

        if let Some(id) = metadata_result
            .metadata
            .id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
        {
            cleanup_downloaded_files(&entry_directory, Some(id));
        }

        write_lookup(&entry_directory, &metadata_result.stdout);

        let metadata = metadata_result.metadata;
        let entry = CachedAudioEntry {
            title: metadata.title.unwrap_or_else(|| normalized_url.clone()),
            url: normalized_url.clone(),
            artist: metadata.artist,
            thumbnail_url: metadata.thumbnail_url,
        };
        let first_attempt = self
            .download_to_cache(&normalized_url, &entry_directory, cancellation)
            .await?;
        if let Some(file_path) = first_attempt.file_path {
            write_metadata(&metadata_path, &entry);
            return Ok(entry.into_result(file_path, false));
        }

        cleanup_downloaded_files(&entry_directory, None);

        if self.may_update_help(&normalized_url, &first_attempt.result.stderr) {
            let update_result = self.try_update_ytdlp(cancellation).await?;
            let retry_attempt = self
                .download_to_cache(&normalized_url, &entry_directory, cancellation)
                .await?;
            if let Some(file_path) = retry_attempt.file_path {
                write_metadata(&metadata_path, &entry);
                return Ok(entry.into_result(file_path, false));
            }

            cleanup_downloaded_files(&entry_directory, None);
            return Err(self.build_failure_message(
                &normalized_url,
                &retry_attempt.result.stderr,
                &retry_attempt.result.stdout,
                update_result.as_ref(),
            ));
        }

        Err(self.build_failure_message(
            &normalized_url,
            &first_attempt.result.stderr,
            &first_attempt.result.stdout,
            None,
        ))
    }

    /// The video behind a URL if it was downloaded before.
    pub fn cached_video(&self, source_url: &str) -> Option<String> {
        let normalized_url = normalize_url(source_url).ok()?;
        let entry_directory = self.cache_directory.join(build_url_cache_key(&normalized_url));
        find_downloaded_file(&entry_directory, VIDEO_FILE_PREFIX)
    }

    /// Downloads the video, sound included, next to the cached audio.
    pub async fn get_or_download_video(
        &self,
        source_url: &str,
        cancellation: &CancellationToken,
    ) -> Result<String, YtDlpError> {
        let normalized_url = normalize_url(source_url)?;
        let cache_key = build_url_cache_key(&normalized_url);
        let entry_directory = self.cache_directory.join(&cache_key);

        // Separate from the audio's lock, so a slow video never holds up the sound.
        let lock = self.download_lock(format!("{cache_key}-{VIDEO_FILE_PREFIX}"));
        let _guard = lock.lock().await;
        if let Some(cached) = find_downloaded_file(&entry_directory, VIDEO_FILE_PREFIX) {
            return Ok(cached);
        }

        std::fs::create_dir_all(&entry_directory).map_err(|err| YtDlpError::Message(err.to_string()))?;
        cleanup_stale_work_directories(&entry_directory, VIDEO_WORK_DIRECTORY_PREFIX);
        let work_directory = create_work_directory(&entry_directory, VIDEO_WORK_DIRECTORY_PREFIX)?;
        let outcome = self
            .run_video_download(&normalized_url, &entry_directory, &work_directory, cancellation)
            .await;
        let video = outcome.and_then(|result| {
            find_downloaded_file(&work_directory, VIDEO_FILE_PREFIX)
                .filter(|_| result.exit_code == 0)
                .and_then(|file| commit_downloaded_file(&file, &entry_directory, VIDEO_FILE_PREFIX).ok())
                .ok_or_else(|| self.build_failure_message(&normalized_url, &result.stderr, &result.stdout, None))
        });
        try_delete_directory(&work_directory);
        if video.is_ok() {
            // The sound came first, so nothing is left to download.
            try_delete(&entry_directory.join(LOOKUP_FILE_NAME));
        }
        video
    }

    async fn run_video_download(
        &self,
        normalized_url: &str,
        entry_directory: &Path,
        output_directory: &Path,
        cancellation: &CancellationToken,
    ) -> Result<YtDlpProcessResult, YtDlpError> {
        let mut args = vec![
            "--no-playlist".to_string(),
            "--no-progress".to_string(),
            "--format-sort".to_string(),
            VIDEO_FORMAT_ORDER.to_string(),
            "--output".to_string(),
            output_directory
                .join(format!("{VIDEO_FILE_PREFIX}.%(ext)s"))
                .to_string_lossy()
                .to_string(),
            "--format".to_string(),
        ];
        // Better qualities come as separate streams, which only ffmpeg can join.
        if let Some(ffmpeg_path) = &self.ffmpeg_path {
            args.push("bv*+ba/b[vcodec!=none]".to_string());
            args.push("--merge-output-format".to_string());
            args.push("mkv".to_string());
            args.push("--ffmpeg-location".to_string());
            args.push(ffmpeg_path.to_string_lossy().to_string());
        } else {
            args.push("b[vcodec!=none]".to_string());
        }

        self.run_download_on_site(args, entry_directory, normalized_url, cancellation)
            .await
    }

    fn download_lock(&self, key: String) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.download_locks.lock().unwrap();
        locks
            .entry(key)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    async fn get_metadata(
        &self,
        normalized_url: &str,
        cancellation: &CancellationToken,
    ) -> Result<MetadataOutcome, YtDlpError> {
        let mut args = vec!["--no-playlist".to_string(), "--dump-single-json".to_string()];
        args.push(normalized_url.to_string());

        let result = self.run_on_site(args, normalized_url, cancellation).await?;
        if result.exit_code != 0 {
            return Ok(MetadataOutcome {
                success: false,
                metadata: YtDlpMetadata::default(),
                stdout: result.stdout,
                stderr: result.stderr,
            });
        }

        Ok(MetadataOutcome {
            success: true,
            metadata: parse_metadata(&result.stdout),
            stdout: result.stdout,
            stderr: result.stderr,
        })
    }

    async fn get_playlist_metadata(
        &self,
        normalized_url: &str,
        limit: Option<usize>,
        cancellation: &CancellationToken,
    ) -> Result<PlaylistMetadataOutcome, YtDlpError> {
        let mut args = vec!["--flat-playlist".to_string(), "--dump-single-json".to_string()];
        if let Some(limit) = limit {
            args.push("--playlist-items".to_string());
            args.push(format!("1:{limit}"));
        }
        args.push(normalized_url.to_string());

        let result = self.run_on_site(args, normalized_url, cancellation).await?;
        if result.exit_code != 0 {
            return Ok(PlaylistMetadataOutcome {
                success: false,
                playlist: YtDlpPlaylistResult {
                    url: normalized_url.to_string(),
                    title: normalized_url.to_string(),
                    entries: Vec::new(),
                },
                stdout: result.stdout,
                stderr: result.stderr,
            });
        }

        Ok(PlaylistMetadataOutcome {
            success: true,
            playlist: parse_playlist_metadata(normalized_url, &result.stdout),
            stdout: result.stdout,
            stderr: result.stderr,
        })
    }

    async fn download_to_cache(
        &self,
        normalized_url: &str,
        entry_directory: &Path,
        cancellation: &CancellationToken,
    ) -> Result<DownloadAttempt, YtDlpError> {
        let work_directory = create_work_directory(entry_directory, WORK_DIRECTORY_PREFIX)?;

        let outcome = self
            .run_download(normalized_url, entry_directory, &work_directory, cancellation)
            .await;
        let attempt = outcome.map(|result| {
            if result.exit_code != 0 {
                return DownloadAttempt {
                    result,
                    file_path: None,
                };
            }

            match find_downloaded_file(&work_directory, DOWNLOAD_FILE_PREFIX) {
                Some(downloaded_file) => {
                    match commit_downloaded_file(&downloaded_file, entry_directory, DOWNLOAD_FILE_PREFIX) {
                        Ok(committed) => DownloadAttempt {
                            result,
                            file_path: Some(committed),
                        },
                        Err(_) => DownloadAttempt {
                            result,
                            file_path: None,
                        },
                    }
                }
                None => DownloadAttempt {
                    result,
                    file_path: None,
                },
            }
        });

        try_delete_directory(&work_directory);
        attempt
    }

    async fn run_download(
        &self,
        normalized_url: &str,
        entry_directory: &Path,
        output_directory: &Path,
        cancellation: &CancellationToken,
    ) -> Result<YtDlpProcessResult, YtDlpError> {
        let mut args = vec![
            "--no-playlist".to_string(),
            "--no-progress".to_string(),
            "--format".to_string(),
            "bestaudio/best".to_string(),
            "--output".to_string(),
            output_directory
                .join(format!("{DOWNLOAD_FILE_PREFIX}.%(ext)s"))
                .to_string_lossy()
                .to_string(),
        ];

        if let Some(ffmpeg_path) = &self.ffmpeg_path {
            args.push("--ffmpeg-location".to_string());
            args.push(ffmpeg_path.to_string_lossy().to_string());
            args.push("--extract-audio".to_string());
            args.push("--audio-format".to_string());
            args.push("mp3".to_string());
            args.push("--audio-quality".to_string());
            args.push("0".to_string());
            args.push("--embed-metadata".to_string());
        }

        self.run_download_on_site(args, entry_directory, normalized_url, cancellation)
            .await
    }

    async fn run_ytdlp(
        &self,
        args: Vec<String>,
        cancellation: &CancellationToken,
    ) -> Result<YtDlpProcessResult, YtDlpError> {
        let ytdlp_path = self
            .ytdlp_path
            .as_ref()
            .ok_or_else(|| YtDlpError::Message(NOT_AVAILABLE_MESSAGE.to_string()))?;

        match self
            .process_runner
            .run(&ytdlp_path.to_string_lossy(), args, None, cancellation)
            .await
        {
            Ok(result) => Ok(YtDlpProcessResult {
                exit_code: result.exit_code,
                stdout: result.stdout,
                stderr: result.stderr,
            }),
            Err(RunError::Cancelled) => Err(YtDlpError::Cancelled),
            Err(RunError::Io(err)) => Err(YtDlpError::Message(err.to_string())),
        }
    }

    /// Runs yt-dlp on something that makes it contact the site.
    ///
    /// YouTube blocks clients by address, and IPv4 and IPv6 are blocked
    /// separately. When one of them is, the other usually still works.
    async fn run_on_site(
        &self,
        mut args: Vec<String>,
        normalized_url: &str,
        cancellation: &CancellationToken,
    ) -> Result<YtDlpProcessResult, YtDlpError> {
        if let Some(js_runtime) = &self.js_runtime {
            args.push("--js-runtimes".to_string());
            args.push(js_runtime.to_ytdlp_argument());
        }
        if !is_likely_youtube_url(normalized_url) {
            return self.run_ytdlp(args, cancellation).await;
        }

        let family = *self.youtube_address_family.lock().unwrap();
        let result = self.run_ytdlp(with_address_family(&args, family), cancellation).await?;
        if result.exit_code == 0 || !is_blocked_by_youtube(&result.stderr) {
            return Ok(result);
        }

        let alternative = family.alternative();
        let retry = self
            .run_ytdlp(with_address_family(&args, alternative), cancellation)
            .await?;
        // Many networks have no IPv6, so any failure there says nothing new.
        let is_conclusive = alternative == AddressFamily::V4 && !is_blocked_by_youtube(&retry.stderr);
        if retry.exit_code != 0 && !is_conclusive {
            return Ok(result);
        }
        *self.youtube_address_family.lock().unwrap() = alternative;
        Ok(retry)
    }

    /// Downloads from the earlier lookup of this URL if there is one.
    async fn run_download_on_site(
        &self,
        mut args: Vec<String>,
        entry_directory: &Path,
        normalized_url: &str,
        cancellation: &CancellationToken,
    ) -> Result<YtDlpProcessResult, YtDlpError> {
        let lookup = entry_directory.join(LOOKUP_FILE_NAME);
        if is_usable_file(&lookup) {
            let mut args = args.clone();
            args.push("--load-info-json".to_string());
            args.push(lookup.to_string_lossy().to_string());
            let result = self.run_on_site(args, normalized_url, cancellation).await?;
            if result.exit_code == 0 {
                return Ok(result);
            }
            // The links in it expire after some hours.
            try_delete(&lookup);
        }

        args.push(normalized_url.to_string());
        self.run_on_site(args, normalized_url, cancellation).await
    }

    /// YouTube changes often enough that an outdated yt-dlp is a likely cause
    /// of failures, unless YouTube says it is something else.
    fn may_update_help(&self, normalized_url: &str, stderr: &str) -> bool {
        is_likely_youtube_url(normalized_url)
            && self.has_supported_javascript_runtime()
            && !is_blocked_by_youtube(stderr)
    }

    async fn try_update_ytdlp(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<Option<YtDlpProcessResult>, YtDlpError> {
        let Some(ytdlp_path) = self.ytdlp_path.as_ref() else {
            return Ok(None);
        };

        let _guard = self.update_lock.lock().await;
        match self
            .process_runner
            .run(&ytdlp_path.to_string_lossy(), ["-U"], None, cancellation)
            .await
        {
            Ok(result) => Ok(Some(YtDlpProcessResult {
                exit_code: result.exit_code,
                stdout: result.stdout,
                stderr: result.stderr,
            })),
            Err(RunError::Cancelled) => Err(YtDlpError::Cancelled),
            Err(RunError::Io(err)) => Ok(Some(YtDlpProcessResult {
                exit_code: -1,
                stdout: String::new(),
                stderr: err.to_string(),
            })),
        }
    }

    fn build_failure_message(
        &self,
        source_url: &str,
        stderr: &str,
        stdout: &str,
        update_result: Option<&YtDlpProcessResult>,
    ) -> YtDlpError {
        if is_blocked_by_youtube(stderr) {
            return YtDlpError::Message(BLOCKED_MESSAGE.to_string());
        }

        if is_missing_javascript_runtime_failure(stderr, stdout)
            || (is_likely_youtube_url(source_url) && !self.has_supported_javascript_runtime())
        {
            let details = build_failure_details(stderr, stdout);
            return YtDlpError::Message(format!(
                "yt-dlp needs a supported JavaScript runtime for this site. Install {}, or add one to PATH / bundled tools.{details}",
                js_runtime_resolver::supported_runtime_display_text()
            ));
        }

        let generic_details = build_failure_details(stderr, stdout);
        let update_details = build_update_details(update_result);
        YtDlpError::Message(format!(
            "yt-dlp could not fetch this URL.{generic_details}{update_details}"
        ))
    }
}

impl Default for YtDlpAudioCache {
    fn default() -> Self {
        Self::new()
    }
}

fn build_update_details(update_result: Option<&YtDlpProcessResult>) -> String {
    let Some(update_result) = update_result else {
        return String::new();
    };

    if update_result.exit_code == 0 {
        return " yt-dlp was updated and the URL was retried.".to_string();
    }

    let details = build_failure_details(&update_result.stderr, &update_result.stdout);
    if details.trim().is_empty() {
        " yt-dlp update was attempted but failed.".to_string()
    } else {
        format!(" yt-dlp update was attempted but failed: {details}")
    }
}

fn normalize_url(source_url: &str) -> Result<String, YtDlpError> {
    Url::parse(source_url)
        .map(|url| url.to_string())
        .map_err(|err| YtDlpError::Message(format!("'{source_url}' is not a valid URL: {err}")))
}

fn build_url_cache_key(source_url: &str) -> String {
    hex::encode(Sha256::digest(source_url.as_bytes()))
}

fn find_downloaded_file(entry_directory: &Path, prefix: &str) -> Option<String> {
    let entries = std::fs::read_dir(entry_directory).ok()?;
    let prefix = format!("{prefix}.");

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }

        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !file_name.starts_with(&prefix) {
            continue;
        }

        let lower = file_name.to_ascii_lowercase();
        if lower.ends_with(".json") || lower.ends_with(".part") {
            continue;
        }

        if is_usable_file(&path) {
            return Some(path.to_string_lossy().to_string());
        }
    }

    None
}

fn create_work_directory(entry_directory: &Path, prefix: &str) -> Result<PathBuf, YtDlpError> {
    let work_directory = entry_directory.join(format!("{prefix}{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&work_directory).map_err(|err| YtDlpError::Message(err.to_string()))?;
    Ok(work_directory)
}

fn commit_downloaded_file(downloaded_file_path: &str, entry_directory: &Path, prefix: &str) -> std::io::Result<String> {
    let extension = Path::new(downloaded_file_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| format!(".{ext}"))
        .unwrap_or_default();
    let target_path = entry_directory.join(format!("{prefix}{extension}"));
    try_delete(&target_path);
    std::fs::rename(downloaded_file_path, &target_path)?;
    Ok(target_path.to_string_lossy().to_string())
}

fn read_metadata(metadata_path: &Path) -> Option<CachedAudioEntry> {
    let content = std::fs::read_to_string(metadata_path).ok()?;
    serde_json::from_str(&content).ok()
}

fn write_metadata(metadata_path: &Path, entry: &CachedAudioEntry) {
    if let Ok(json) = serde_json::to_string_pretty(entry) {
        let _ = std::fs::write(metadata_path, json);
    }
}

/// Keeps yt-dlp's answer for the downloads that follow.
fn write_lookup(entry_directory: &Path, stdout: &str) {
    if let Ok(serde_json::Value::Object(mut lookup)) = serde_json::from_str(stdout) {
        // Most of the size, and never downloaded.
        lookup.remove("automatic_captions");
        if let Ok(json) = serde_json::to_string(&lookup) {
            let _ = std::fs::write(entry_directory.join(LOOKUP_FILE_NAME), json);
        }
    }
}

fn with_address_family(args: &[String], family: AddressFamily) -> Vec<String> {
    let family = family.ytdlp_argument().map(str::to_string);
    args.iter().cloned().chain(family).collect()
}

fn parse_metadata(stdout: &str) -> YtDlpMetadata {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(stdout) else {
        return YtDlpMetadata::default();
    };

    YtDlpMetadata {
        id: value.get("id").and_then(|v| v.as_str()).map(str::to_string),
        title: value.get("title").and_then(|v| v.as_str()).map(str::to_string),
        artist: parse_artist(&value),
        thumbnail_url: non_blank_str(&value, "thumbnail"),
    }
}

/// Music metadata when the site has it, otherwise whoever published it.
fn parse_artist(value: &serde_json::Value) -> Option<String> {
    let artists = value.get("artists").and_then(|v| v.as_array()).map(|artists| {
        let names: Vec<&str> = artists.iter().filter_map(|artist| artist.as_str()).collect();
        names.join(", ")
    });
    artists
        .filter(|names| !names.trim().is_empty())
        .or_else(|| {
            ["artist", "channel", "uploader"]
                .iter()
                .find_map(|key| non_blank_str(value, key))
        })
        // YouTube's auto-generated artist channels.
        .map(|name| name.trim_end_matches(" - Topic").to_string())
}

/// YouTube serves thumbnails at a fixed address, which covers entries that
/// were cached before thumbnails were recorded, and those not fetched yet.
pub fn youtube_thumbnail_url(source_url: &str) -> Option<String> {
    youtube_video_id(source_url).map(|id| format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"))
}

fn parse_playlist_metadata(source_url: &str, stdout: &str) -> YtDlpPlaylistResult {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(stdout) else {
        return YtDlpPlaylistResult {
            url: source_url.to_string(),
            title: source_url.to_string(),
            entries: Vec::new(),
        };
    };

    let title = value
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| source_url.to_string());

    let mut entries = Vec::new();
    if let Some(entries_value) = value.get("entries").and_then(|v| v.as_array()) {
        for entry_value in entries_value {
            let entry_title = entry_value.get("title").and_then(|v| v.as_str()).map(str::to_string);
            if let Some(entry_url) = build_playlist_entry_url(entry_value) {
                entries.push(YtDlpPlaylistEntry {
                    url: entry_url,
                    title: entry_title,
                });
            }
        }
    }

    YtDlpPlaylistResult {
        url: source_url.to_string(),
        title,
        entries,
    }
}

fn build_playlist_entry_url(entry_value: &serde_json::Value) -> Option<String> {
    if let Some(webpage_url) = non_blank_str(entry_value, "webpage_url") {
        return Some(webpage_url);
    }

    if let Some(original_url) = non_blank_str(entry_value, "original_url") {
        return Some(original_url);
    }

    if let Some(url) = non_blank_str(entry_value, "url") {
        return Some(if Url::parse(&url).is_ok() {
            url
        } else {
            format!("https://www.youtube.com/watch?v={url}")
        });
    }

    let id = non_blank_str(entry_value, "id")?;
    Some(format!("https://www.youtube.com/watch?v={id}"))
}

fn non_blank_str(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(crate) fn is_likely_youtube_url(source_url: &str) -> bool {
    let Ok(url) = Url::parse(source_url) else {
        return false;
    };
    let host = url.host_str().unwrap_or("").to_lowercase();
    host.contains("youtube.com") || host.contains("youtu.be")
}

fn is_blocked_by_youtube(stderr: &str) -> bool {
    stderr.contains("[youtube]") && stderr.contains("not a bot")
}

fn is_missing_javascript_runtime_failure(stderr: &str, stdout: &str) -> bool {
    let combined = format!("{stderr}\n{stdout}").to_lowercase();
    combined.contains("no supported javascript runtime could be found")
        || combined.contains("youtube extraction without a js runtime has been deprecated")
}

fn cleanup_downloaded_files(entry_directory: &Path, id: Option<&str>) {
    let Ok(entries) = std::fs::read_dir(entry_directory) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }

        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };

        let matches = match id {
            Some(id) if !id.trim().is_empty() => file_name.contains(id),
            _ => file_name.starts_with(DOWNLOAD_FILE_PREFIX),
        };

        if matches {
            try_delete(&path);
        }
    }
}

fn cleanup_stale_work_directories(entry_directory: &Path, prefix: &str) {
    let Ok(entries) = std::fs::read_dir(entry_directory) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir()
            && let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.starts_with(prefix)
        {
            try_delete_directory(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_supported_url_accepts_only_http_and_https() {
        let cache = YtDlpAudioCache::new();
        assert!(cache.is_supported_url("https://example.com"));
        assert!(cache.is_supported_url("http://example.com"));
        assert!(!cache.is_supported_url("D:\\Music\\track.mp3"));
        assert!(!cache.is_supported_url("ftp://example.com"));
    }

    #[test]
    fn is_youtube_playlist_page_url_requires_list_param_and_playlist_path() {
        let cache = YtDlpAudioCache::new();
        assert!(cache.is_youtube_playlist_page_url("https://www.youtube.com/playlist?list=PLxyz"));
        assert!(!cache.is_youtube_playlist_page_url("https://www.youtube.com/watch?v=abc&list=PLxyz"));
        assert!(!cache.is_youtube_playlist_page_url("https://example.com/playlist?list=PLxyz"));
    }

    #[test]
    fn parse_metadata_extracts_id_and_title() {
        let metadata = parse_metadata(r#"{"id":"abc123","title":"My Song"}"#);
        assert_eq!(metadata.id.as_deref(), Some("abc123"));
        assert_eq!(metadata.title.as_deref(), Some("My Song"));
    }

    #[test]
    fn parse_metadata_prefers_artists_over_the_channel() {
        let metadata =
            parse_metadata(r#"{"artists":["A","B"],"channel":"Someone","thumbnail":"https://i.ytimg.com/x.webp"}"#);
        assert_eq!(metadata.artist.as_deref(), Some("A, B"));
        assert_eq!(metadata.thumbnail_url.as_deref(), Some("https://i.ytimg.com/x.webp"));

        let metadata = parse_metadata(r#"{"artists":null,"artist":null,"channel":"Aimer - Topic"}"#);
        assert_eq!(metadata.artist.as_deref(), Some("Aimer"));
    }

    #[test]
    fn entries_cached_by_older_versions_still_get_a_youtube_thumbnail() {
        let load = |url: &str| {
            let json = format!(r#"{{"Url":"{url}","Title":"T"}}"#);
            let entry: CachedAudioEntry = serde_json::from_str(&json).unwrap();
            entry.into_result("audio.mp3".to_string(), true).thumbnail_url
        };
        let expected = Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg".to_string());

        assert_eq!(load("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=5"), expected);
        assert_eq!(load("https://youtu.be/dQw4w9WgXcQ"), expected);
        assert_eq!(load("https://www.youtube.com/shorts/dQw4w9WgXcQ"), expected);
        assert_eq!(load("https://example.com/watch?v=dQw4w9WgXcQ"), None);
        assert_eq!(load("https://www.youtube.com/@channel"), None);
    }

    #[test]
    fn audio_and_video_share_a_directory_without_mixing() {
        let directory = std::env::temp_dir().join(format!("smp-video-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&directory).unwrap();
        let video = directory.join("video.mkv");
        std::fs::write(&video, "x").unwrap();
        assert_eq!(find_downloaded_file(&directory, DOWNLOAD_FILE_PREFIX), None);
        assert_eq!(
            find_downloaded_file(&directory, VIDEO_FILE_PREFIX).as_deref(),
            video.to_str()
        );

        // One download tidies up only after its own kind.
        let audio_work = create_work_directory(&directory, WORK_DIRECTORY_PREFIX).unwrap();
        let video_work = create_work_directory(&directory, VIDEO_WORK_DIRECTORY_PREFIX).unwrap();
        cleanup_stale_work_directories(&directory, WORK_DIRECTORY_PREFIX);
        assert!(!audio_work.exists());
        assert!(video_work.exists());
        cleanup_downloaded_files(&directory, None);
        assert!(video.exists());
        try_delete_directory(&directory);
    }

    #[test]
    fn parse_metadata_falls_back_to_default_on_invalid_json() {
        let metadata = parse_metadata("not json");
        assert!(metadata.id.is_none());
        assert!(metadata.title.is_none());
    }

    #[test]
    fn parse_playlist_metadata_prefers_webpage_url_then_original_url_then_id() {
        let json = r#"{
            "title": "My Playlist",
            "entries": [
                {"title": "Track A", "webpage_url": "https://youtu.be/aaa"},
                {"title": "Track B", "original_url": "https://youtu.be/bbb"},
                {"title": "Track C", "id": "ccc"}
            ]
        }"#;

        let playlist = parse_playlist_metadata("https://www.youtube.com/playlist?list=x", json);
        assert_eq!(playlist.title, "My Playlist");
        assert_eq!(playlist.entries.len(), 3);
        assert_eq!(playlist.entries[0].url, "https://youtu.be/aaa");
        assert_eq!(playlist.entries[1].url, "https://youtu.be/bbb");
        assert_eq!(playlist.entries[2].url, "https://www.youtube.com/watch?v=ccc");
    }

    /// Stands in for yt-dlp: logs its arguments, then does what `body` says.
    #[cfg(unix)]
    fn cache_with_fake_ytdlp(directory: &Path, body: &str) -> YtDlpAudioCache {
        std::fs::create_dir_all(directory).unwrap();
        let log = directory.join("log");
        let source = directory.join("source");
        std::fs::write(
            &source,
            format!("#!/bin/sh\necho \"$*\" >> '{}'\n{body}\n", log.display()),
        )
        .unwrap();
        // Written by another process: a file this one has open for writing
        // could leak into a parallel test's child and then refuse to run.
        let program = directory.join("yt-dlp");
        let install = std::process::Command::new("install")
            .args(["-m", "755"])
            .args([&source, &program])
            .status();
        assert!(install.unwrap().success());
        YtDlpAudioCache {
            ytdlp_path: Some(program),
            ffmpeg_path: None,
            js_runtime: None,
            cache_directory: directory.join("cache"),
            ..YtDlpAudioCache::new()
        }
    }

    #[cfg(unix)]
    const BLOCKED: &str =
        "{ echo 'ERROR: [youtube] abc: Sign in to confirm you\u{2019}re not a bot. Use --cookies' >&2; exit 1; }";

    #[cfg(unix)]
    #[tokio::test]
    async fn a_blocked_address_family_is_swapped_and_one_lookup_serves_all_downloads() {
        let directory = std::env::temp_dir().join(format!("smp-blocked-{}", uuid::Uuid::new_v4().simple()));
        let cache = cache_with_fake_ytdlp(
            &directory,
            &format!(
                r#"case "$*" in *--force-ipv4*) ;; *) {BLOCKED} ;; esac
                case "$*" in *--dump-single-json*) echo '{{"id":"abc","title":"T","automatic_captions":{{}}}}'; exit ;; esac
                while [ "$1" != --output ]; do shift; done
                echo media > "$(echo "$2" | sed 's/%(ext)s/mkv/')""#
            ),
        );
        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let cancellation = CancellationToken::new();

        let audio = cache.get_or_download(url, &cancellation).await.ok().unwrap();
        assert_eq!(audio.title, "T");
        cache.get_or_download_video(url, &cancellation).await.unwrap();

        let log = std::fs::read_to_string(directory.join("log")).unwrap();
        let calls: Vec<&str> = log.lines().collect();
        assert_eq!(calls.len(), 4, "{log}");
        assert!(!calls[0].contains("--force-ipv"));
        assert!(calls[1..].iter().all(|call| call.contains("--force-ipv4")), "{log}");
        assert!(calls[2..].iter().all(|call| call.contains("--load-info-json")), "{log}");
        assert!(calls[2..].iter().all(|call| !call.contains(url)), "{log}");
        try_delete_directory(&directory);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_expired_lookup_is_replaced_by_a_new_one() {
        let directory = std::env::temp_dir().join(format!("smp-expired-{}", uuid::Uuid::new_v4().simple()));
        let cache = cache_with_fake_ytdlp(
            &directory,
            r#"case "$*" in *--load-info-json*) echo 'ERROR: HTTP Error 403: Forbidden' >&2; exit 1 ;; esac
            while [ "$1" != --output ]; do shift; done
            echo media > "$(echo "$2" | sed 's/%(ext)s/mkv/')""#,
        );
        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let entry_directory = cache.cache_directory.join(build_url_cache_key(url));
        std::fs::create_dir_all(&entry_directory).unwrap();
        write_lookup(&entry_directory, "{}");

        cache
            .get_or_download_video(url, &CancellationToken::new())
            .await
            .unwrap();

        let log = std::fs::read_to_string(directory.join("log")).unwrap();
        assert_eq!(log.lines().count(), 2, "{log}");
        assert!(log.lines().last().unwrap().contains(url), "{log}");
        try_delete_directory(&directory);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_block_on_both_address_families_is_reported_without_further_attempts() {
        let directory = std::env::temp_dir().join(format!("smp-blocked-{}", uuid::Uuid::new_v4().simple()));
        let cache = cache_with_fake_ytdlp(&directory, BLOCKED);

        let result = cache
            .get_or_download("https://youtu.be/dQw4w9WgXcQ", &CancellationToken::new())
            .await;

        assert_eq!(result.err().unwrap().to_string(), BLOCKED_MESSAGE);
        let log = std::fs::read_to_string(directory.join("log")).unwrap();
        assert_eq!(log.lines().count(), 2, "{log}");
        try_delete_directory(&directory);
    }

    #[test]
    fn is_likely_youtube_url_matches_both_domains() {
        assert!(is_likely_youtube_url("https://www.youtube.com/watch?v=1"));
        assert!(is_likely_youtube_url("https://youtu.be/1"));
        assert!(!is_likely_youtube_url("https://example.com"));
    }

    #[test]
    fn build_update_details_reports_success_and_failure() {
        let success = YtDlpProcessResult {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        };
        assert_eq!(
            build_update_details(Some(&success)),
            " yt-dlp was updated and the URL was retried."
        );

        let failure = YtDlpProcessResult {
            exit_code: 1,
            stdout: String::new(),
            stderr: "boom".to_string(),
        };
        assert_eq!(
            build_update_details(Some(&failure)),
            " yt-dlp update was attempted but failed:  boom"
        );

        assert_eq!(build_update_details(None), "");
    }
}
