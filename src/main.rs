#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;
use vrc_ignition::handoff::RuntimeHandoff;
use vrc_ignition::PRODUCT_NAME;
use vrc_ignition::{app, headless, instance, platform};

// Opt-in allocator swap for the Private WS A/B (SPEC revision 47).
// Only `--features memory-mimalloc` builds use it; default builds
// keep the system allocator.
#[cfg(feature = "memory-mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Debug, PartialEq, Eq)]
enum StartupMode {
    Gui {
        wait_for_parent: Option<u32>,
        handoff: Option<RuntimeHandoff>,
    },
    Headless {
        wait_for_parent: Option<u32>,
        handoff: Option<RuntimeHandoff>,
    },
    Help,
}

fn parse_startup_mode(args: &[String]) -> Result<StartupMode, String> {
    let mut headless = false;
    let mut wait_for_parent = None;
    let mut handoff = None;
    let mut iter = args.iter();

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--headless" if !headless => headless = true,
            "--wait-for-parent" if wait_for_parent.is_none() => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--wait-for-parent needs a process ID".to_string())?;
                let pid = value
                    .parse::<u32>()
                    .ok()
                    .filter(|pid| *pid != 0)
                    .ok_or_else(|| "invalid process ID for --wait-for-parent".to_string())?;
                wait_for_parent = Some(pid);
            }
            "--handoff-state" if handoff.is_none() => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--handoff-state needs a value".to_string())?;
                handoff = Some(RuntimeHandoff::decode(value)?);
            }
            "--help" | "-h" if args.len() == 1 => return Ok(StartupMode::Help),
            _ => return Err(format!("unknown or duplicate argument: {arg}")),
        }
    }

    if handoff.is_some() && wait_for_parent.is_none() {
        return Err("--handoff-state requires --wait-for-parent".to_string());
    }

    if headless {
        Ok(StartupMode::Headless {
            wait_for_parent,
            handoff,
        })
    } else {
        Ok(StartupMode::Gui {
            wait_for_parent,
            handoff,
        })
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = match parse_startup_mode(&args) {
        Ok(mode) => mode,
        Err(err) => {
            platform::attach_parent_console();
            eprintln!("{err}. Use --help for usage.");
            std::process::exit(2);
        }
    };

    // Create/open the persistent Setup exit event before waiting for a
    // handoff parent or doing any slower runtime initialization.
    if !matches!(&mode, StartupMode::Help) {
        instance::prepare_exit_request_event();
    }

    let wait_for_parent = match &mode {
        StartupMode::Gui {
            wait_for_parent, ..
        }
        | StartupMode::Headless {
            wait_for_parent, ..
        } => *wait_for_parent,
        StartupMode::Help => None,
    };
    if let Some(pid) = wait_for_parent {
        if let Err(err) = instance::wait_for_process_exit(pid) {
            platform::attach_parent_console();
            eprintln!("could not wait for the previous process to exit: {err}");
            std::process::exit(1);
        }
    }

    // A normal fresh launch has no adopted runtime to clean up, so it
    // can honor an early Setup request before creating a GUI or services.
    // Handoff launches must enter their runtime path to adopt and clean up
    // the processes handed over by the previous process.
    let has_handoff = match &mode {
        StartupMode::Gui { handoff, .. } | StartupMode::Headless { handoff, .. } => {
            handoff.is_some()
        }
        StartupMode::Help => false,
    };
    if !matches!(&mode, StartupMode::Help) && !has_handoff && instance::exit_request_is_signaled() {
        return;
    }

    match mode {
        StartupMode::Gui { handoff, .. } => {
            // A headless-to-GUI handoff may race with Setup asking the
            // runtime to exit. The child still has to adopt and stop the
            // handed-off apps, but should not initialize the GUI just to
            // close it immediately afterward.
            let setup_exit_pending = handoff.is_some() && instance::exit_request_is_signaled();
            let result = if vrc_ignition::exit_lifecycle::should_cleanup_gui_handoff_headlessly(
                handoff.is_some(),
                setup_exit_pending,
            ) {
                headless::run(handoff)
            } else {
                run_gui(handoff).map_err(|err| err.to_string())
            };
            if let Err(err) = result {
                platform::attach_parent_console();
                eprintln!("{err}");
                std::process::exit(1);
            }
        }
        StartupMode::Headless { handoff, .. } => {
            if let Err(err) = headless::run(handoff) {
                eprintln!("{err}");
                std::process::exit(1);
            }
        }
        StartupMode::Help => {
            platform::attach_parent_console();
            println!(
                "{}\n\nUsage:\n  VRCIgnition.exe              Start the windowed app\n  VRCIgnition.exe --headless   Run monitoring and automation without a window\n  VRCIgnition.exe --help       Show this help",
                PRODUCT_NAME
            );
        }
    }
}

fn run_gui(handoff: Option<RuntimeHandoff>) -> eframe::Result<()> {
    match instance::check_single_instance() {
        instance::SingleInstance::Acquired => {}
        instance::SingleInstance::AlreadyRunning => {
            if !instance::request_open_gui() {
                instance::notify_already_running();
            }
            return Ok(());
        }
        instance::SingleInstance::Failed(message) => {
            platform::attach_parent_console();
            eprintln!("{message}");
            std::process::exit(1);
        }
    }
    // Capture the window the user is on now, before this process
    // creates its own window, as the tray focus hand-off's first
    // candidate (see tray.rs). At tray start the app's window may
    // already be the foreground, so this cannot wait until then.
    #[cfg(windows)]
    vrc_ignition::tray::capture_startup_foreground();
    let viewport = egui::ViewportBuilder::default().with_title(PRODUCT_NAME);
    // The app icon (assets/icon.ico, embedded in the binary); a
    // decode failure leaves the platform default instead of
    // blocking the launch.
    let viewport = match vrc_ignition::icon::window_icon() {
        Some(icon) => viewport.with_icon(icon),
        None => viewport,
    };
    let options = eframe::NativeOptions {
        viewport: viewport
            .with_inner_size([960.0, 640.0])
            // The app rows anchor their fixed controls to the
            // right edge and give the name field the width that
            // remains, so no window width pushes the row's tail
            // out of the box; 960 px is the design minimum the
            // rows are sized around.
            .with_min_inner_size([960.0, 420.0]),
        ..Default::default()
    };

    eframe::run_native(
        PRODUCT_NAME,
        options,
        Box::new(move |cc| Ok(Box::new(app::OscRelayApp::new(cc, handoff)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use vrc_ignition::handoff::HandoffEntryId;

    #[test]
    fn no_arguments_keep_the_gui_as_default() {
        assert_eq!(
            parse_startup_mode(&[]),
            Ok(StartupMode::Gui {
                wait_for_parent: None,
                handoff: None,
            })
        );
    }

    #[test]
    fn headless_argument_selects_non_gui_mode() {
        assert_eq!(
            parse_startup_mode(&["--headless".to_string()]),
            Ok(StartupMode::Headless {
                wait_for_parent: None,
                handoff: None,
            })
        );
    }

    #[test]
    fn internal_handoff_arguments_select_the_requested_mode() {
        assert_eq!(
            parse_startup_mode(&[
                "--headless".to_string(),
                "--wait-for-parent".to_string(),
                "123".to_string(),
                "--handoff-state".to_string(),
                "fixed|d6170702d31:456".to_string(),
            ]),
            Ok(StartupMode::Headless {
                wait_for_parent: Some(123),
                handoff: Some(RuntimeHandoff {
                    relay_mode: Some(vrc_ignition::relay::RelayMode::Fixed),
                    processes: vec![(HandoffEntryId::Destination("app-1".to_string()), 456, None)],
                }),
            })
        );
    }

    #[test]
    fn help_and_invalid_arguments_are_handled() {
        assert_eq!(
            parse_startup_mode(&["--help".to_string()]),
            Ok(StartupMode::Help)
        );
        assert!(parse_startup_mode(&["--unknown".to_string()]).is_err());
        assert!(parse_startup_mode(&["--headless".to_string(), "--headless".to_string()]).is_err());
        assert!(parse_startup_mode(&["--wait-for-parent".to_string(), "0".to_string()]).is_err());
        assert!(parse_startup_mode(&["--headless".to_string(), "extra".to_string()]).is_err());
        assert!(parse_startup_mode(&["--help".to_string(), "--headless".to_string()]).is_err());
        assert!(parse_startup_mode(&["--handoff-state".to_string(), "off|".to_string()]).is_err());
    }
}
