use std::sync::Arc;

use smp_playback::{FfmpegAudioCache, YtDlpAudioCache};

use super::{AppState, PendingDialog, with_state};

impl AppState {
    pub(super) fn show_info_dialog(&mut self, title: &str, message: &str) {
        self.pending_dialog = PendingDialog::Info;
        let (title, message) = (title.to_string(), message.to_string());
        self.with_window(move |w| {
            w.set_dialog_title(title.into());
            w.set_dialog_message(message.into());
            w.set_dialog_confirm_text("OK".into());
            w.set_dialog_cancel_text("".into());
            w.set_dialog_visible(true);
        });
    }

    fn hide_dialog(&mut self) {
        self.pending_dialog = PendingDialog::None;
        self.with_window(|w| w.set_dialog_visible(false));
    }

    /// Mirrors MainWindow.axaml.cs's OfferAppSetupIfNeededAsync (minus the
    /// PowerShell script; smp-setup does the work natively).
    pub fn offer_app_setup_if_needed(&mut self) {
        if !smp_setup::should_offer_setup() || self.pending_dialog != PendingDialog::None {
            return;
        }

        self.pending_dialog = PendingDialog::SetupOffer;
        self.with_window(|w| {
            w.set_dialog_title("Set up Simple Music Player".into());
            w.set_dialog_message(
                "Simple Music Player can finish setting itself up for this folder.\n\n\
                 It will add a Start Menu shortcut, Explorer menu entries, file association hints, \
                 and download optional playback tools if they are missing.\n\nRun setup now?"
                    .into(),
            );
            w.set_dialog_confirm_text("Run setup".into());
            w.set_dialog_cancel_text("Later".into());
            w.set_dialog_visible(true);
        });
    }

    pub fn dialog_confirmed(&mut self) {
        let pending = self.pending_dialog;
        self.hide_dialog();

        if pending == PendingDialog::SetupOffer {
            self.run_app_setup();
        }
    }

    pub fn dialog_cancelled(&mut self) {
        let pending = self.pending_dialog;
        self.hide_dialog();

        if pending == PendingDialog::SetupOffer {
            smp_setup::mark_dismissed();
        }
    }

    fn run_app_setup(&mut self) {
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        self.with_window(|w| w.set_status("Running first-time setup...".into()));
        self.refresh_ui();

        self.tokio_handle.spawn(async {
            let result = tokio::task::spawn_blocking(|| smp_setup::run_setup(false, env!("CARGO_PKG_VERSION")))
                .await
                .unwrap_or_else(|join_error| smp_setup::SetupRunResult {
                    success: false,
                    message: format!("Setup crashed: {join_error}"),
                });

            let _ = slint::invoke_from_event_loop(move || {
                with_state(|state| state.handle_setup_finished(result));
            });
        });
    }

    fn handle_setup_finished(&mut self, result: smp_setup::SetupRunResult) {
        self.is_busy = false;
        // Tools may have just been downloaded into tools/, so re-resolve
        // (mirrors ReloadExternalToolCaches in MainWindow.axaml.cs).
        self.ytdlp = Arc::new(YtDlpAudioCache::new());
        self.ffmpeg = Arc::new(FfmpegAudioCache::new());
        self.refresh_ui();

        if result.success {
            self.with_window(|w| w.set_status("Setup complete.".into()));
            self.show_info_dialog(
                "Setup complete",
                &format!(
                    "Setup finished. Shortcuts and optional tools are ready for this app folder.\n{}",
                    result.message
                ),
            );
        } else {
            self.with_window(|w| w.set_status("Setup incomplete.".into()));
            self.show_info_dialog("Setup error", &format!("Setup could not finish.\n{}", result.message));
        }
    }
}
