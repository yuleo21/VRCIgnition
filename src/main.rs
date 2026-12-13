#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;
use vrc_ignition::app::{BackgroundExit, CloseIntent, GuiSession, OscRelayApp};
use vrc_ignition::PRODUCT_NAME;
use vrc_ignition::{exit_lifecycle, instance, platform};

// Opt-in allocator swap for the Private WS A/B (SPEC revision 47).
// Only `--features memory-mimalloc` builds use it; default builds
// keep the system allocator.
#[cfg(feature = "memory-mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

// Default builds count live allocated bytes for the diagnostic
// memory line (see platform::CountingAllocator).
#[cfg(not(feature = "memory-mimalloc"))]
#[global_allocator]
static GLOBAL: platform::CountingAllocator = platform::CountingAllocator;

#[derive(Debug, PartialEq, Eq)]
enum StartupMode {
    Gui,
    Headless,
    Help,
}

fn parse_startup_mode(args: &[String]) -> Result<StartupMode, String> {
    let mut headless = false;

    for arg in args {
        match arg.as_str() {
            "--headless" if !headless => headless = true,
            "--help" | "-h" if args.len() == 1 => return Ok(StartupMode::Help),
            _ => return Err(format!("unknown or duplicate argument: {arg}")),
        }
    }

    if headless {
        Ok(StartupMode::Headless)
    } else {
        Ok(StartupMode::Gui)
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
    if matches!(&mode, StartupMode::Help) {
        platform::attach_parent_console();
        println!(
            "{}\n\nUsage:\n  VRCIgnition.exe              Start the windowed app\n  VRCIgnition.exe --headless   Run monitoring and automation without a window\n  VRCIgnition.exe --help       Show this help",
            PRODUCT_NAME
        );
        return;
    }

    // Create/open the persistent Setup exit event before doing any
    // slower runtime initialization.
    instance::prepare_exit_request_event();
    // A normal fresh launch honors an early Setup request before
    // creating a window or services.
    if exit_lifecycle::should_exit_before_startup(instance::exit_request_is_signaled()) {
        return;
    }
    match instance::check_single_instance() {
        instance::SingleInstance::Acquired => {}
        instance::SingleInstance::AlreadyRunning => {
            if !instance::request_open_gui() {
                instance::notify_already_running();
            }
            return;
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

    let headless = matches!(&mode, StartupMode::Headless);
    let mut app = match OscRelayApp::new(headless) {
        Ok(app) => app,
        Err(err) => {
            platform::attach_parent_console();
            eprintln!("{err}");
            std::process::exit(1);
        }
    };

    // One process, two phases: a window phase (eframe owns the
    // window) and a background phase (the window is destroyed and
    // the runtime keeps working windowless, in this process). The
    // phases hand the same app state back and forth until the app
    // exits for good; the process ID never changes.
    let mut background = headless;
    loop {
        if background {
            match app.run_background() {
                BackgroundExit::ShowWindow => background = false,
                BackgroundExit::Quit => {
                    app.shutdown_runtime();
                    break;
                }
            }
        } else {
            match run_window(&mut app) {
                Ok(()) => match app.close_intent() {
                    CloseIntent::Background => background = true,
                    CloseIntent::Exit => break,
                },
                Err(err) => {
                    platform::attach_parent_console();
                    eprintln!("{err}");
                    std::process::exit(1);
                }
            }
        }
    }
}

/// Runs one window over the app state: the creation closure
/// attaches the new window's context to the runtime and hands
/// eframe a session borrowing the app. Returns when the window
/// is gone — destroyed for a background phase, or closed for
/// good; OscRelayApp::close_intent says which.
fn run_window(app: &mut OscRelayApp) -> Result<(), String> {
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
            .with_inner_size([1280.0, 720.0])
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
        Box::new(move |cc| {
            app.attach_window(cc);
            Ok(Box::new(GuiSession::new(app)))
        }),
    )
    .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_arguments_keep_the_gui_as_default() {
        assert_eq!(parse_startup_mode(&[]), Ok(StartupMode::Gui));
    }

    #[test]
    fn headless_argument_selects_a_background_start() {
        assert_eq!(
            parse_startup_mode(&["--headless".to_string()]),
            Ok(StartupMode::Headless)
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
        assert!(parse_startup_mode(&["--headless".to_string(), "extra".to_string()]).is_err());
        assert!(parse_startup_mode(&["--help".to_string(), "--headless".to_string()]).is_err());
        // The two-process handoff's arguments are gone with it.
        assert!(parse_startup_mode(&["--wait-for-parent".to_string(), "123".to_string()]).is_err());
        assert!(parse_startup_mode(&["--handoff-state".to_string(), "off|".to_string()]).is_err());
    }
}
