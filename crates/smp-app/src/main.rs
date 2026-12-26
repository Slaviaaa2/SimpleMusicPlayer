// GUI subsystem for release builds: without this, Windows opens a console window alongside the app. Debug
// builds keep the console so eprintln diagnostics stay visible during dev.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

slint::include_modules!();

mod app_state;
mod media_session;
mod platform;
mod resolve;
mod single_instance;
mod ui_bridge;

use smp_core::{APP_ID, APP_NAME, CliOptions};

const USAGE: &str = "\
Usage: SimpleMusicPlayer [OPTIONS] [SOURCE]...

SOURCE is an audio or video file, an album folder, or an http(s) URL.

Options:
      --album <FOLDER>       Load the supported files in a folder, sorted by name
      --shuffle              Shuffle the loaded tracks
      --index <N>            Start at track N, counting from 0
      --loop <none|all|one>  Initial loop mode
  -h, --help                 Show this help
  -V, --version              Show the version";

fn main() -> Result<(), slint::PlatformError> {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if raw_args.iter().any(|arg| arg == "--uninstall") {
        run_uninstall_and_exit(&raw_args);
    }
    if raw_args.iter().any(|arg| arg == "--help" || arg == "-h") {
        attach_parent_console();
        println!("{USAGE}");
        return Ok(());
    }
    if raw_args.iter().any(|arg| arg == "--version" || arg == "-V") {
        attach_parent_console();
        println!("{APP_NAME} {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start the background async runtime");
    let tokio_handle = runtime.handle().clone();

    let options = CliOptions::parse(raw_args);

    // Opening a file while the player is already running must not spawn a
    // second window: hand the sources to the running instance and quit.
    let request = single_instance::OpenRequest {
        sources: single_instance::absolutize_sources(&options.sources),
        activation_token: std::env::var("XDG_ACTIVATION_TOKEN").ok(),
    };
    let instance_listener = match single_instance::acquire(&runtime, &request) {
        single_instance::Acquire::Forwarded => return Ok(()),
        single_instance::Acquire::Primary(listener) => Some(listener),
        single_instance::Acquire::Standalone => None,
    };

    let window = AppWindow::new()?;
    slint::set_xdg_app_id(APP_ID)?;
    app_state::init(window.as_weak(), tokio_handle);

    wire_callbacks(&window);

    let initial_sources = resolve_initial_sources(&options);
    let shuffle = options.shuffle;
    let start_index = options.start_index;
    let loop_mode = options.loop_mode;
    let has_explicit_loop_mode = options.has_explicit_loop_mode;

    app_state::with_state(|state| {
        state.apply_initial_sources(initial_sources, shuffle, start_index, loop_mode, has_explicit_loop_mode);
    });

    window.show()?;
    attach_window_integration(window.as_weak(), 20);

    // Let the window paint first, then offer.
    slint::Timer::single_shot(std::time::Duration::from_millis(300), || {
        app_state::with_state(|s| s.offer_app_setup_if_needed());
    });

    if let Some(listener) = instance_listener {
        single_instance::spawn_listener(runtime.handle(), listener, |request| {
            let _ = slint::invoke_from_event_loop(move || {
                app_state::with_state(|s| s.handle_external_open(request.sources, request.activation_token.as_deref()));
            });
        });
    }

    let result = slint::run_event_loop();
    app_state::shutdown();
    result?;
    window.hide()
}

/// Release builds for Windows run in the GUI subsystem (no console), so when
/// started from a terminal, reattach to it to make printed output visible.
fn attach_parent_console() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

/// Console entry point for `--uninstall` (what the registry UninstallString
/// invokes).
fn run_uninstall_and_exit(args: &[String]) -> ! {
    attach_parent_console();

    let options = smp_setup::UninstallOptions {
        remove_user_data: args.iter().any(|a| a == "--remove-user-data"),
        remove_cache: args.iter().any(|a| a == "--remove-cache"),
        remove_bundled_tools: args.iter().any(|a| a == "--remove-bundled-tools"),
        remove_app_directory: args.iter().any(|a| a == "--remove-app-directory"),
    };

    let result = smp_setup::run_uninstall(options);
    if result.success {
        println!("{}", result.message);
        std::process::exit(0);
    } else {
        eprintln!("{}", result.message);
        std::process::exit(1);
    }
}

/// The native window only exists once winit has created it, which does not
/// reliably happen within a single timer tick after `show()`, so retry on a
/// short interval instead of making one deferred attempt.
fn attach_window_integration(window: slint::Weak<AppWindow>, remaining_attempts: u32) {
    slint::Timer::single_shot(std::time::Duration::from_millis(50), move || {
        let Some(strong_window) = window.upgrade() else {
            return;
        };

        let result = platform::WindowIntegration::attach(strong_window.window(), |paths| {
            let _ = slint::invoke_from_event_loop(move || {
                app_state::with_state(|s| s.handle_dropped_paths(paths));
            });
        });

        match result {
            Ok(integration) => app_state::with_state(|s| s.set_window_integration(integration)),
            Err(_) if remaining_attempts > 0 => attach_window_integration(window, remaining_attempts - 1),
            Err(err) => eprintln!("Drag and drop is unavailable: {err}"),
        }
    });
}

/// Without arguments, plays the folder the player was started in. Desktop
/// launchers start it in the home directory, which says nothing about intent.
fn resolve_initial_sources(options: &CliOptions) -> Vec<String> {
    if !options.sources.is_empty() {
        return options.sources.clone();
    }

    let current_dir = std::env::current_dir().unwrap_or_default();
    if std::env::home_dir().is_some_and(|home| home == current_dir) {
        return Vec::new();
    }
    let has_media = std::fs::read_dir(&current_dir)
        .map(|entries| {
            entries.flatten().any(|entry| {
                entry.path().is_file() && smp_core::media_file_types::is_supported(&entry.path().to_string_lossy())
            })
        })
        .unwrap_or(false);

    if has_media {
        vec![current_dir.to_string_lossy().to_string()]
    } else {
        Vec::new()
    }
}

fn wire_callbacks(window: &AppWindow) {
    window.on_open_clicked(|| app_state::with_state(|s| s.open_files()));
    window.on_add_album_clicked(|| app_state::with_state(|s| s.add_album()));
    window.on_edit_queue(|action, index| app_state::with_state(|s| s.edit_queue(action, index)));
    window.on_reverse_queue_clicked(|| app_state::with_state(|s| s.reverse_queue()));
    window.on_previous_clicked(|| app_state::with_state(|s| s.go_to_previous_track()));
    window.on_play_pause_clicked(|| app_state::with_state(|s| s.toggle_playback()));
    window.on_next_clicked(|| app_state::with_state(|s| s.go_to_next_track()));
    window.on_loop_clicked(|| app_state::with_state(|s| s.cycle_loop_mode()));
    window.on_add_source_clicked(|| app_state::with_state(|s| s.add_source_from_input_from_ui()));

    window.on_remove_album_history_clicked(|index| {
        app_state::with_state(|s| s.remove_album_history(index as usize));
    });
    window.on_remove_track_history_clicked(|index| {
        app_state::with_state(|s| s.remove_track_history(index as usize));
    });
    window.on_queue_item_double_clicked(|index| {
        app_state::with_state(|s| s.queue_item_double_clicked(index as usize));
    });
    window.on_album_history_double_clicked(|index| {
        app_state::with_state(|s| s.replay_album_history(index as usize));
    });
    window.on_track_history_double_clicked(|index| {
        app_state::with_state(|s| s.replay_track_history(index as usize));
    });

    window.on_settings_opened(|| app_state::with_state(|s| s.refresh_cache_size()));
    window.on_settings_changed(|settings| app_state::with_state(|s| s.apply_settings(settings)));
    window.on_clear_cache_clicked(|| app_state::with_state(|s| s.clear_cache()));

    window.on_dialog_confirmed(|| app_state::with_state(|s| s.dialog_confirmed()));
    window.on_dialog_cancelled(|| app_state::with_state(|s| s.dialog_cancelled()));

    window.on_seek_drag_started(|| app_state::with_state(|s| s.seek_drag_started()));
    window.on_seek_drag_finished(|value| {
        app_state::with_state(|s| s.seek_drag_finished(value as f64));
    });

    window.on_volume_changed(|value| {
        app_state::with_state(|s| s.set_volume(value as f64));
    });
    window.on_video_toggled(|| app_state::with_state(|s| s.toggle_video()));
    window.on_mute_changed(|muted| {
        app_state::with_state(|s| s.set_muted(muted));
    });

    window.on_key_space(|| app_state::with_state(|s| s.toggle_playback()));
    window.on_key_seek(|offset| {
        app_state::with_state(|s| s.seek_by(offset as f64));
    });
    window.on_key_track_nav(|forward| {
        app_state::with_state(|s| {
            if forward {
                s.go_to_next_track();
            } else {
                s.go_to_previous_track();
            }
        });
    });
}
