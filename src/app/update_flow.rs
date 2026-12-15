//! The self-update flow's state and per-frame work: the periodic
//! and manual checks, the download, and event polling.

use super::*;

/// Self-update state (SPEC 2.11). All network work runs on
/// worker threads; their results arrive as UpdateEvents through
/// a channel and are applied in update(), like the watcher's
/// status changes.
pub(super) enum UpdateState {
    Idle,
    Checking,
    Available(ReleaseInfo),
    Downloading {
        // Kept with the state: the version being downloaded, for
        // the banner text and any later step that needs it.
        #[allow(dead_code)]
        info: ReleaseInfo,
        done: u64,
        total: Option<u64>,
    },
    Launching,
}

pub(super) enum UpdateEvent {
    CheckDone {
        manual: bool,
        result: Result<Option<ReleaseInfo>, String>,
    },
    Progress {
        done: u64,
        total: Option<u64>,
    },
    DownloadDone(PathBuf),
    DownloadFailed(String),
    DownloadBadInstaller,
}

/// The state after a failed installer download (SPEC 2.11): back
/// to the offer when the release info is still in hand — it is,
/// in the Downloading state — so Update now retries the download
/// directly instead of forcing a fresh check first. Any other
/// state is left as it is.
fn after_download_failure(state: UpdateState) -> UpdateState {
    match state {
        UpdateState::Downloading { info, .. } => UpdateState::Available(info),
        other => other,
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// How often the automatic update check runs (SPEC 2.11).
const UPDATE_CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
/// How long the automatic check waits after a failure before
/// retrying: a failing check (a private repository, a
/// rate-limited shared address) must not run on every window
/// open, spending the very quota that is failing it.
const UPDATE_CHECK_RETRY_SECS: u64 = 6 * 60 * 60;

/// Whether the automatic check is due, from the last success
/// and the last failure: due when the last success is over
/// the interval old (or never happened) and the last failure
/// is over the retry interval old.
fn update_check_due_at(now: u64, last_success: u64, last_failure: u64) -> bool {
    (last_success == 0 || now.saturating_sub(last_success) >= UPDATE_CHECK_INTERVAL_SECS)
        && (last_failure == 0 || now.saturating_sub(last_failure) >= UPDATE_CHECK_RETRY_SECS)
}

/// Whether the startup check runs: a pending "Remind me next
/// launch" forces it regardless of the automatic-check
/// setting and both intervals — the user asked for it — and
/// otherwise the automatic check's own due rule decides.
fn startup_update_check_due(
    remind_next_launch: bool,
    auto_check: bool,
    now: u64,
    last_success: u64,
    last_failure: u64,
) -> bool {
    remind_next_launch || (auto_check && update_check_due_at(now, last_success, last_failure))
}

impl OscRelayApp {
    /// True when the startup update check runs: a pending
    /// reminder forces it, or the automatic check is enabled
    /// and due (last success over 24 hours old, last failure
    /// over the retry interval old).
    pub(super) fn update_check_due(&self) -> bool {
        startup_update_check_due(
            self.config.remind_update_next_launch,
            self.config.auto_update_check,
            now_unix(),
            self.config.last_update_check_unix,
            self.config.last_update_check_failed_unix,
        )
    }

    /// Starts a version check on a worker thread. `manual` checks
    /// report their outcome next to the button as well as in the
    /// log. Does nothing while a check or download is in flight.
    pub(super) fn start_update_check(&mut self, manual: bool, ctx: &egui::Context) {
        if !matches!(
            self.update_state,
            UpdateState::Idle | UpdateState::Available(_)
        ) {
            return;
        }
        // The reminder is spent once a check actually runs,
        // whichever check it is.
        if self.config.remind_update_next_launch {
            self.config.remind_update_next_launch = false;
            self.mark_config_dirty();
        }
        let (tx, rx) = std::sync::mpsc::channel::<UpdateEvent>();
        self.update_rx = Some(rx);
        self.update_state = UpdateState::Checking;
        if manual {
            self.update_status = Some(i18n::t("update.status_checking").to_string());
        }
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("update-check".to_string())
            .spawn(move || {
                let result = crate::update::check_latest();
                let _ = tx.send(UpdateEvent::CheckDone { manual, result });
                ctx.request_repaint();
            });
        if spawned.is_err() {
            self.update_state = UpdateState::Idle;
            self.update_rx = None;
            if manual {
                self.update_status = Some(i18n::t("update.status_failed").to_string());
            }
        }
    }

    /// Downloads the available installer on a worker thread,
    /// verifies it, and reports back; the launch itself happens
    /// in poll_update_events so it can close the window cleanly.
    pub(super) fn start_update_download(&mut self, ctx: &egui::Context) {
        let UpdateState::Available(info) = &self.update_state else {
            return;
        };
        let info = info.clone();
        let (tx, rx) = std::sync::mpsc::channel::<UpdateEvent>();
        self.update_rx = Some(rx);
        self.update_state = UpdateState::Downloading {
            info: info.clone(),
            done: 0,
            total: info.installer_size,
        };
        let ctx = ctx.clone();
        let dest = std::env::temp_dir().join(&info.installer_name);
        // Kept outside the worker closure: if the thread cannot
        // even start, the offer returns with this copy (SPEC 2.11).
        let retry_info = info.clone();
        let spawned = std::thread::Builder::new()
            .name("update-download".to_string())
            .spawn(move || {
                let progress_tx = tx.clone();
                let progress_ctx = ctx.clone();
                let mut progress = move |done: u64, total: Option<u64>| {
                    let _ = progress_tx.send(UpdateEvent::Progress { done, total });
                    progress_ctx.request_repaint();
                };
                let event = match crate::update::download(&info.installer_url, &dest, &mut progress)
                {
                    Ok(_) => {
                        if crate::update::verify_installer(&dest, info.installer_size) {
                            UpdateEvent::DownloadDone(dest)
                        } else {
                            UpdateEvent::DownloadBadInstaller
                        }
                    }
                    Err(err) => UpdateEvent::DownloadFailed(err),
                };
                let _ = tx.send(event);
                ctx.request_repaint();
            });
        if let Err(err) = spawned {
            // The release info is already in hand and the failure
            // is transient, so the offer stays: Update now retries
            // the download directly (SPEC 2.11).
            self.update_state = UpdateState::Available(retry_info);
            self.update_rx = None;
            self.logger.push(i18n::tf(
                "log.update.thread_spawn_failed",
                &[("error", &err.to_string())],
            ));
            self.update_status = Some(i18n::t("update.status_failed").to_string());
        }
    }

    /// Applies worker results. Runs every frame; the channel is
    /// empty almost always, so this costs one try_recv per event.
    pub(super) fn poll_update_events(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.update_rx else {
            return;
        };
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        for event in events {
            match event {
                UpdateEvent::CheckDone { manual, result } => {
                    self.update_rx = None;
                    self.update_state = UpdateState::Idle;
                    match result {
                        Ok(info) => {
                            self.config.last_update_check_unix = now_unix();
                            self.mark_config_dirty();
                            match info {
                                Some(info) => {
                                    self.logger.push(i18n::tf(
                                        "log.update.found",
                                        &[("version", &info.version)],
                                    ));
                                    if manual {
                                        self.update_status = Some(i18n::tf(
                                            "update.available",
                                            &[("version", &info.version)],
                                        ));
                                        // A manual check is the user
                                        // asking about this version, so
                                        // a dismissal of it no longer
                                        // applies: without this, the
                                        // status said the version was
                                        // available while no banner or
                                        // update action ever appeared.
                                        if info.version == self.config.dismissed_update_version
                                            && !self.config.dismissed_update_version.is_empty()
                                        {
                                            self.config.dismissed_update_version.clear();
                                            self.mark_config_dirty();
                                        }
                                    }
                                    if info.version != self.config.dismissed_update_version {
                                        if self.balloon_shown_for.as_deref()
                                            != Some(info.version.as_str())
                                        {
                                            if let Some(tray) = &self.tray {
                                                tray.show_balloon(
                                                    i18n::t("update.balloon_title"),
                                                    &i18n::tf(
                                                        "update.balloon_text",
                                                        &[("version", &info.version)],
                                                    ),
                                                );
                                            }
                                            self.balloon_shown_for = Some(info.version.clone());
                                        }
                                        self.update_state = UpdateState::Available(info);
                                    }
                                }
                                None => {
                                    if manual {
                                        self.logger.push(i18n::tf(
                                            "log.update.up_to_date",
                                            &[("version", env!("CARGO_PKG_VERSION"))],
                                        ));
                                        self.update_status =
                                            Some(i18n::t("update.status_latest").to_string());
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            // Record the attempt so the automatic
                            // check waits out the retry interval
                            // instead of running on every window
                            // open; the manual check is unaffected.
                            self.config.last_update_check_failed_unix = now_unix();
                            self.mark_config_dirty();
                            self.logger
                                .push(i18n::tf("log.update.check_failed", &[("error", &err)]));
                            if manual {
                                self.update_status =
                                    Some(i18n::t("update.status_failed").to_string());
                            }
                        }
                    }
                }
                UpdateEvent::Progress { done, total } => {
                    if let UpdateState::Downloading {
                        done: d, total: t, ..
                    } = &mut self.update_state
                    {
                        *d = done;
                        if total.is_some() {
                            *t = total;
                        }
                    }
                }
                UpdateEvent::DownloadDone(path) => {
                    self.update_rx = None;
                    match std::process::Command::new(&path).arg("/UPDATE").spawn() {
                        Ok(_) => {
                            self.update_state = UpdateState::Launching;
                            // The installer waits for this process to
                            // exit (the single-instance mutex), then
                            // installs over the current copy and
                            // relaunches it. Flush pending config
                            // changes first; on_exit runs as usual.
                            self.flush_config_save();
                            self.allow_exit = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        Err(err) => {
                            self.update_state = UpdateState::Idle;
                            self.logger.push(i18n::tf(
                                "log.update.launch_failed",
                                &[("error", &err.to_string())],
                            ));
                            self.update_status =
                                Some(i18n::t("update.status_launch_failed").to_string());
                        }
                    }
                }
                UpdateEvent::DownloadFailed(err) => {
                    self.update_rx = None;
                    // Back to the offer (see after_download_failure):
                    // the failure is transient and the release info
                    // is already in hand. The failed status stays
                    // next to the button so the reason remains
                    // visible behind the returning banner.
                    let state = std::mem::replace(&mut self.update_state, UpdateState::Idle);
                    self.update_state = after_download_failure(state);
                    self.logger
                        .push(i18n::tf("log.update.download_failed", &[("error", &err)]));
                    self.update_status = Some(i18n::t("update.status_download_failed").to_string());
                }
                UpdateEvent::DownloadBadInstaller => {
                    self.update_rx = None;
                    self.update_state = UpdateState::Idle;
                    self.logger.push(i18n::t("log.update.bad_installer"));
                    self.update_status = Some(i18n::t("update.status_bad_installer").to_string());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_check_waits_out_the_retry_interval() {
        let now = 1_000_000;
        // Never checked: due.
        assert!(update_check_due_at(now, 0, 0));
        // Success inside the interval: not due.
        assert!(!update_check_due_at(now, now - 60, 0));
        // Success over the interval: due.
        assert!(update_check_due_at(
            now,
            now - UPDATE_CHECK_INTERVAL_SECS,
            0
        ));
        // A fresh failure holds the check back even with no
        // success on record.
        assert!(!update_check_due_at(now, 0, now - 60));
        // Once the retry interval passes, due again.
        assert!(update_check_due_at(now, 0, now - UPDATE_CHECK_RETRY_SECS));
    }

    #[test]
    fn a_pending_reminder_forces_the_startup_check() {
        let now = 1_000_000;
        // Reminder set: due even with the automatic check off
        // and a check just done.
        assert!(startup_update_check_due(true, false, now, now, now));
        // No reminder and the automatic check off: never due.
        assert!(!startup_update_check_due(false, false, now, 0, 0));
        // No reminder, automatic check on: the interval rule.
        assert!(startup_update_check_due(false, true, now, 0, 0));
        assert!(!startup_update_check_due(false, true, now, now, 0));
    }

    #[test]
    fn download_failure_returns_to_the_offer_with_the_same_release() {
        let info = ReleaseInfo {
            version: "1.2.0".to_string(),
            installer_name: "VRCIgnition-Setup-1.2.0.exe".to_string(),
            installer_url: "https://example.invalid/dl".to_string(),
            installer_size: Some(42),
        };
        let state = after_download_failure(UpdateState::Downloading {
            info: info.clone(),
            done: 10,
            total: Some(42),
        });
        match state {
            UpdateState::Available(back) => {
                assert_eq!(back.version, info.version);
                assert_eq!(back.installer_name, info.installer_name);
                assert_eq!(back.installer_url, info.installer_url);
                assert_eq!(back.installer_size, info.installer_size);
            }
            _ => panic!("a failed download must return to the offer"),
        }
        // Outside a download there is nothing to restore.
        assert!(matches!(
            after_download_failure(UpdateState::Idle),
            UpdateState::Idle
        ));
        assert!(matches!(
            after_download_failure(UpdateState::Checking),
            UpdateState::Checking
        ));
    }
}
