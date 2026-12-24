use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::external_process::ExternalProcessRunner;
use crate::ffmpeg_cache::{build_source_cache_key, move_replacing};
use crate::paths::{cache_directory, is_usable_file, try_delete};
use crate::tool_path_resolver;

/// One small JPEG per source: a thumbnail URL, a cover embedded in an audio
/// file, or a frame of a video. ffmpeg reads all of them, webp included.
pub struct ArtworkCache {
    ffmpeg_path: Option<PathBuf>,
    cache_directory: PathBuf,
    process_runner: ExternalProcessRunner,
}

impl ArtworkCache {
    pub fn new() -> Self {
        Self {
            ffmpeg_path: tool_path_resolver::resolve_executable_path("ffmpeg"),
            cache_directory: cache_directory().join("artwork"),
            process_runner: ExternalProcessRunner::new(),
        }
    }

    /// `None` if the source has no picture or it can't be loaded.
    pub async fn get(&self, source: &str, cancellation: &CancellationToken) -> Option<PathBuf> {
        let cache_key = if is_remote(source) {
            hex::encode(Sha256::digest(source.as_bytes()))
        } else {
            build_source_cache_key(source).ok()?
        };
        let output_path = self.cache_directory.join(format!("{cache_key}.jpg"));
        if is_usable_file(&output_path) {
            return Some(output_path);
        }

        let ffmpeg_path = self.ffmpeg_path.as_ref()?;
        std::fs::create_dir_all(&self.cache_directory).ok()?;
        let temp_path = self
            .cache_directory
            .join(format!("{cache_key}.{}.tmp.jpg", uuid::Uuid::new_v4().simple()));
        let result = self
            .process_runner
            .run(
                &ffmpeg_path.to_string_lossy(),
                build_arguments(source, &temp_path),
                None,
                cancellation,
            )
            .await;

        let extracted = result.is_ok_and(|result| result.exit_code == 0) && is_usable_file(&temp_path);
        if extracted && move_replacing(&temp_path, &output_path).is_ok() {
            return Some(output_path);
        }
        try_delete(&temp_path);
        None
    }
}

impl Default for ArtworkCache {
    fn default() -> Self {
        Self::new()
    }
}

fn is_remote(source: &str) -> bool {
    source.starts_with("https://") || source.starts_with("http://")
}

fn build_arguments(source: &str, output_path: &Path) -> Vec<String> {
    // `thumbnail` skips past the black frames videos tend to open with.
    let mut filter = "thumbnail=50,scale='min(640,iw)':-2".to_string();
    // YouTube pads this one to 4:3 with black bars.
    if source.ends_with("/hqdefault.jpg") {
        filter.insert_str(0, "crop=iw:iw*9/16,");
    }

    let mut args = vec!["-y".to_string()];
    if is_remote(source) {
        args.extend(["-rw_timeout".to_string(), "15000000".to_string()]);
    }
    args.extend(
        [
            "-i",
            source,
            "-map",
            "0:v:0",
            "-vf",
            &filter,
            "-frames:v",
            "1",
            "-q:v",
            "3",
        ]
        .map(str::to_string),
    );
    args.push(output_path.to_string_lossy().to_string());
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_padded_thumbnails_are_cropped() {
        let output = Path::new("out.jpg");
        let padded = build_arguments("https://i.ytimg.com/vi/x/hqdefault.jpg", output).join(" ");
        assert!(padded.contains("crop="));
        assert!(padded.contains("-rw_timeout"));

        let local = build_arguments("/music/cover.mp3", output).join(" ");
        assert!(!local.contains("crop="));
        assert!(!local.contains("-rw_timeout"));
    }
}
