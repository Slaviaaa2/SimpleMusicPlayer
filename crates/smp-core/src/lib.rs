mod cli_options;
pub mod history;
mod loop_mode;
pub mod media_file_types;
mod playback_item;
mod process_output;
mod queue_navigator;
mod settings;
mod setup_state;
pub mod source_collector;
mod source_uri;

pub use cli_options::CliOptions;
pub use loop_mode::LoopMode;
pub use playback_item::{PlaybackItem, PlaybackSourceKind};
pub use process_output::{build_failure_details, build_failure_details_with_max_lines};
pub use queue_navigator::{get_next_index, get_previous_index};
pub use settings::{DiscordHeadline, DiscordSettings, Settings, SettingsStore};
pub use setup_state::{AppSetupState, AppSetupStateStore, normalize_path};
pub use source_uri::{parse_uri_list, source_from_uri};

pub const APP_NAME: &str = "Simple Music Player";

/// Reverse-DNS id shared by the Linux `.desktop` file, the window's app id,
/// the icon name and MPRIS. The desktop environment matches them by equality.
pub const APP_ID: &str = "io.github.slaviaaa2.SimpleMusicPlayer";
