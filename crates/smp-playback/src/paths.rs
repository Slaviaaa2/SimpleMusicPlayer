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
