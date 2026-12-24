use std::path::{Path, PathBuf};

const DATA_DIRECTORY_NAME: &str = "SimpleMusicPlayer";

/// Windows ships as a self-contained folder, so the cache lives next to the
/// executable. Elsewhere the executable sits in a shared `bin` directory and
/// the cache belongs in the platform's cache location.
pub(crate) fn cache_directory() -> PathBuf {
    if cfg!(windows) {
        return app_base_directory().join("cache");
    }
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(DATA_DIRECTORY_NAME)
}

/// Where tools managed by the app or its installer are looked up, in order.
pub(crate) fn tool_directories() -> Vec<PathBuf> {
    let mut directories = vec![app_base_directory().join("tools")];
    if !cfg!(windows)
        && let Some(data) = dirs::data_local_dir()
    {
        directories.push(data.join(DATA_DIRECTORY_NAME).join("tools"));
    }
    directories
}

/// The directory the running executable lives in.
fn app_base_directory() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub(crate) fn is_usable_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.len() > 0)
        .unwrap_or(false)
}

pub(crate) fn try_delete(path: &Path) {
    let _ = std::fs::remove_file(path);
}

pub(crate) fn try_delete_directory(path: &Path) {
    let _ = std::fs::remove_dir_all(path);
}

/// The cache's subdirectories. Only these are measured and cleared, never the
/// directory around them.
const CACHE_SECTIONS: [&str; 3] = ["yt-dlp", "transcoded", "artwork"];

pub fn cache_size() -> u64 {
    fn size_of(directory: &Path) -> u64 {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return 0;
        };
        entries
            .flatten()
            .map(|entry| match entry.metadata() {
                Ok(metadata) if metadata.is_dir() => size_of(&entry.path()),
                Ok(metadata) => metadata.len(),
                Err(_) => 0,
            })
            .sum()
    }
    CACHE_SECTIONS
        .iter()
        .map(|section| size_of(&cache_directory().join(section)))
        .sum()
}

pub fn clear_cache() -> std::io::Result<()> {
    for section in CACHE_SECTIONS {
        match std::fs::remove_dir_all(cache_directory().join(section)) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
    }
    Ok(())
}
