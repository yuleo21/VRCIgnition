//! VRChat launching: building the documented launch options into an
//! argument list, and finding VRChat's launcher through the Steam
//! install.
//!
//! The option set and its semantics follow the official VRChat
//! documentation ("Launch Options", docs.vrchat.com/docs/launch-options)
//! and the official VRChat wiki page of the same name. Only options
//! listed there get dedicated handling; anything else goes through
//! the free-text extra arguments.

use std::path::PathBuf;

use crate::config::VrchatArgs;
use crate::launcher::split_args;

pub const VRCHAT_STEAM_APP_ID: u32 = 438100;

/// Builds the VRChat argument list from one launch setup, in a fixed
/// order. Options that are not set produce no argument.
///
/// When the same option appears both in a dedicated control and in
/// the free-text extra arguments, the extra arguments win: the
/// dedicated argument is dropped, so the option reaches VRChat once,
/// with the value written in Extra. Duplicates inside Extra itself
/// are the user's own text and are passed through untouched.
pub fn build_vrchat_args(args: &VrchatArgs) -> Vec<String> {
    let extra = split_args(&args.extra_args);
    let mut out: Vec<String> = Vec::new();

    if args.desktop_mode && !extra_has_flag(&extra, "--no-vr") {
        out.push("--no-vr".to_string());
    }
    if let Some(fps) = args.fps {
        if !extra_has_option(&extra, "--fps") {
            out.push(format!("--fps={fps}"));
        }
    }
    if let Some(profile) = args.profile {
        if !extra_has_option(&extra, "--profile") {
            out.push(format!("--profile={profile}"));
        }
    }
    if args.osc_override && !extra_has_option(&extra, "--osc") {
        out.push(format!(
            "--osc={}:{}:{}",
            args.osc_in_port,
            args.osc_out_ip.trim(),
            args.osc_out_port
        ));
    }
    if let Some(priority) = valid_priority(args.process_priority) {
        if !extra_has_option(&extra, "--process-priority") {
            out.push(format!("--process-priority={priority}"));
        }
    }
    if let Some(priority) = valid_priority(args.main_thread_priority) {
        if !extra_has_option(&extra, "--main-thread-priority") {
            out.push(format!("--main-thread-priority={priority}"));
        }
    }
    if args.debug_gui && !extra_has_flag(&extra, "--enable-debug-gui") {
        out.push("--enable-debug-gui".to_string());
    }
    if args.sdk_log_levels && !extra_has_flag(&extra, "--enable-sdk-log-levels") {
        out.push("--enable-sdk-log-levels".to_string());
    }
    if args.udon_debug_logging && !extra_has_flag(&extra, "--enable-udon-debug-logging") {
        out.push("--enable-udon-debug-logging".to_string());
    }
    let midi = args.midi_device.trim();
    if !midi.is_empty() && !extra_has_option(&extra, "--midi") {
        out.push(format!("--midi={midi}"));
    }
    if args.watch_worlds && !extra_has_flag(&extra, "--watch-worlds") {
        out.push("--watch-worlds".to_string());
    }
    if args.watch_avatars && !extra_has_flag(&extra, "--watch-avatars") {
        out.push("--watch-avatars".to_string());
    }
    if let Some(width) = args.screen_width {
        if !extra_has_option(&extra, "-screen-width") {
            out.push("-screen-width".to_string());
            out.push(width.to_string());
        }
    }
    if let Some(height) = args.screen_height {
        if !extra_has_option(&extra, "-screen-height") {
            out.push("-screen-height".to_string());
            out.push(height.to_string());
        }
    }
    if let Some(fullscreen) = args.fullscreen {
        if !extra_has_option(&extra, "-screen-fullscreen") {
            out.push("-screen-fullscreen".to_string());
            out.push(if fullscreen { "1" } else { "0" }.to_string());
        }
    }
    out.extend(extra);
    if let Some(link) = normalize_world_link(&args.world_link) {
        // A vrchat:// link in Extra wins over the world field, so two
        // launch links are never passed.
        let extra_has_link = out.iter().any(|t| t.starts_with("vrchat://"));
        if !(link.starts_with("vrchat://") && extra_has_link) {
            out.push(link);
        }
    }
    out
}

/// Whether the setup's Extra field carries its own --osc. When it
/// does, the dedicated OSC values never reach VRChat (the extra
/// arguments win, see build_vrchat_args), so a per-instance offset
/// of those values cannot take effect either: the launcher checks
/// this before allocating ports for an instance (SPEC 2.8).
pub fn extra_has_osc(args: &VrchatArgs) -> bool {
    extra_has_option(&split_args(&args.extra_args), "--osc")
}

/// Whether the extra arguments already carry the named value option,
/// in either form VRChat accepts: `--name=value`, or the bare name
/// token followed by a separate value token. Also used for the Unity
/// `-screen-*` options, whose dedicated form is a name/value pair.
fn extra_has_option(extra: &[String], name: &str) -> bool {
    let with_eq = format!("{name}=");
    extra.iter().any(|t| t == name || t.starts_with(&with_eq))
}

/// Whether the extra arguments already carry the named flag, which
/// matches only as a whole token.
fn extra_has_flag(extra: &[String], flag: &str) -> bool {
    extra.iter().any(|t| t == flag)
}

/// The documented priority range is -2..=2. A value outside it (only
/// possible through a hand-edited config) is dropped, not passed on.
fn valid_priority(value: Option<i32>) -> Option<i32> {
    value.filter(|v| (-2..=2).contains(v))
}

/// Normalizes the world field into the vrchat://launch argument
/// VRChat registers for itself. A full vrchat:// link passes through,
/// a bare world ID (wrld_...) is wrapped, a vrchat.com launch URL
/// (the form the website's Launch button produces) is converted, and
/// anything else is passed as typed. Empty input means no world
/// argument.
pub fn normalize_world_link(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("wrld_") {
        return Some(format!("vrchat://launch?id={trimmed}"));
    }
    if let Some(link) = convert_web_launch_url(trimmed) {
        return Some(link);
    }
    Some(trimmed.to_string())
}

/// Converts a vrchat.com launch URL
/// (https://vrchat.com/launch?worldId=wrld_...&instanceId=...) into
/// the equivalent vrchat://launch?id=wrld_...:... argument. The
/// website splits the instance id into worldId and instanceId query
/// parameters; the protocol form joins them with a colon, which is
/// also how the VRChat API writes a full instance id. Returns None
/// when the input is not such a URL, so the caller passes it through
/// as typed.
fn convert_web_launch_url(input: &str) -> Option<String> {
    let rest = input
        .strip_prefix("https://")
        .or_else(|| input.strip_prefix("http://"))?;
    let (host, after_host) = rest.split_once('/')?;
    if !matches!(
        host,
        "vrchat.com" | "www.vrchat.com" | "vrchat.net" | "www.vrchat.net"
    ) {
        return None;
    }
    let (path, query) = match after_host.split_once('?') {
        Some((path, query)) => (path, query),
        None => (after_host, ""),
    };
    if path != "launch" && path != "home/launch" {
        return None;
    }
    let mut world_id: Option<String> = None;
    let mut instance_id: Option<String> = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        match key {
            "worldId" => world_id = Some(percent_decode(value)),
            "instanceId" => instance_id = Some(percent_decode(value)),
            _ => {}
        }
    }
    let world_id = world_id?;
    if !world_id.starts_with("wrld_") {
        return None;
    }
    match instance_id {
        Some(instance) if !instance.is_empty() => {
            Some(format!("vrchat://launch?id={world_id}:{instance}"))
        }
        _ => Some(format!("vrchat://launch?id={world_id}")),
    }
}

/// Decodes %XX escapes in a URL query value. A malformed escape is
/// kept as typed; "+" is left alone (instance ids use neither, and
/// the website does not encode spaces in these parameters).
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| -> Option<u8> {
                match b {
                    b'0'..=b'9' => Some(b - b'0'),
                    b'a'..=b'f' => Some(b - b'a' + 10),
                    b'A'..=b'F' => Some(b - b'A' + 10),
                    _ => None,
                }
            };
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(hi * 16 + lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The Steam protocol URL that launches VRChat, with the arguments
/// appended after "//" in Steam's URL format. Arguments are quoted
/// the Windows way (the same helper the shell launches use), so an
/// argument containing spaces, such as a MIDI device name, stays one
/// argument. How Steam itself splits the string afterwards is not
/// documented and is unverified. With no arguments the plain
/// rungameid URL is used.
pub fn steam_launch_url(args: &[String]) -> String {
    let base = format!("steam://rungameid/{VRCHAT_STEAM_APP_ID}");
    if args.is_empty() {
        base
    } else {
        format!("{base}//{}", crate::launcher::join_params(args))
    }
}

/// Extracts the library root paths from a Steam libraryfolders.vdf.
/// The modern format nests one block per library, each with a "path"
/// key; escaped backslashes in the values are unescaped.
pub fn parse_library_folders(vdf: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for line in vdf.lines() {
        let tokens: Vec<&str> = line.split('"').collect();
        // A "path" line splits into ["", "path", "", value, ...].
        if tokens.len() >= 4 && tokens[1] == "path" {
            let raw = tokens[3].replace("\\\\", "\\");
            let path = PathBuf::from(raw);
            if !out.contains(&path) {
                out.push(path);
            }
        }
    }
    out
}

/// The launch target each library would hold, in library order.
/// The install folder contains both launch.exe and VRChat.exe:
/// launch.exe is the Easy Anti-Cheat bootstrapper Steam itself runs
/// (it shows the EAC splash and starts VRChat.exe with anti-cheat
/// active), while VRChat.exe started directly runs in offline
/// testing mode. The bootstrapper is therefore preferred wherever
/// both exist; VRChat.exe is the fallback for folders that only
/// have the client (for example a local build).
pub fn vrchat_exe_candidates(libraries: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for lib in libraries {
        let folder = lib.join("steamapps").join("common").join("VRChat");
        out.push(folder.join("launch.exe"));
        out.push(folder.join("VRChat.exe"));
    }
    out
}

fn find_vrchat_exe(libraries: &[PathBuf]) -> Option<PathBuf> {
    vrchat_exe_candidates(libraries)
        .into_iter()
        .find(|candidate| candidate.is_file())
}

/// The exe to actually start for a VRChat.exe path: when the EAC
/// bootstrapper launch.exe sits in the same folder, it is the
/// correct target (see vrchat_exe_candidates); any other file,
/// including launch.exe itself and exes in folders without a
/// bootstrapper, is used as given.
pub fn preferred_launch_exe(vrchat_exe: &std::path::Path) -> PathBuf {
    let is_client = vrchat_exe
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("VRChat.exe"));
    if is_client {
        if let Some(folder) = vrchat_exe.parent() {
            let bootstrapper = folder.join("launch.exe");
            if bootstrapper.is_file() {
                return bootstrapper;
            }
        }
    }
    vrchat_exe.to_path_buf()
}

/// Finds the VRChat launch target: the manual override when it
/// names an existing file (with the bootstrapper preference of
/// preferred_launch_exe applied), otherwise through the Steam
/// install (registry SteamPath, then every library in
/// steamapps/libraryfolders.vdf). Returns None when VRChat cannot
/// be located; the caller falls back to the steam:// protocol.
pub fn detect_vrchat_exe(override_path: &str) -> Option<PathBuf> {
    let override_path = override_path.trim();
    if !override_path.is_empty() {
        let path = PathBuf::from(override_path);
        if path.is_file() {
            return Some(preferred_launch_exe(&path));
        }
        // A set-but-missing override does not block auto-detection:
        // the panel shows both values, and a stale override (VRChat
        // moved by a Steam library change) should not break launching.
    }
    let steam = steam_path()?;
    let mut libraries = vec![steam.clone()];
    if let Ok(vdf) = std::fs::read_to_string(steam.join("steamapps").join("libraryfolders.vdf")) {
        for library in parse_library_folders(&vdf) {
            if !libraries.contains(&library) {
                libraries.push(library);
            }
        }
    }
    find_vrchat_exe(&libraries)
}

/// The Steam install folder from the per-user registry value
/// HKCU\Software\Valve\Steam "SteamPath". Windows only.
#[cfg(windows)]
fn steam_path() -> Option<PathBuf> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
    };

    let key_path = crate::platform::wide("Software\\Valve\\Steam");
    let mut key: HKEY = std::ptr::null_mut();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            key_path.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut key,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let value_name = crate::platform::wide("SteamPath");
    let mut size: u32 = 0;
    let status = unsafe {
        RegQueryValueExW(
            key,
            value_name.as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    let value = if status == ERROR_SUCCESS && size >= 2 {
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        let status = unsafe {
            RegQueryValueExW(
                key,
                value_name.as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status == ERROR_SUCCESS {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let text = String::from_utf16_lossy(&buf[..len]);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                // The registry stores the path with forward slashes.
                Some(PathBuf::from(trimmed.replace('/', "\\")))
            }
        } else {
            None
        }
    } else {
        None
    };
    unsafe { RegCloseKey(key) };
    value
}

#[cfg(not(windows))]
fn steam_path() -> Option<PathBuf> {
    None
}

/// Opens a steam:// URL through the shell. Used only when VRChat.exe
/// was not found, so the launch cannot be tracked or stopped here.
#[cfg(windows)]
pub fn open_steam_url(url: &str) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;

    let verb = crate::platform::wide("open");
    let url_w: Vec<u16> = OsStr::new(url)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            url_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1, // SW_SHOWNORMAL
        )
    };
    if (result as usize) > 32 {
        Ok(())
    } else {
        Err(crate::i18n::tf(
            "vrchat.steam_open_failed",
            &[("code", &(result as usize).to_string())],
        ))
    }
}

#[cfg(not(windows))]
pub fn open_steam_url(_url: &str) -> Result<(), String> {
    Err(crate::i18n::t("vrchat.steam_windows_only").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_SCRATCH_DIR: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn empty_setup_builds_no_arguments() {
        assert_eq!(
            build_vrchat_args(&VrchatArgs::default()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn full_setup_builds_the_exact_argument_string() {
        let args = VrchatArgs {
            desktop_mode: true,
            fps: Some(60),
            profile: Some(1),
            osc_override: true,
            osc_in_port: 9001,
            osc_out_ip: "127.0.0.1".to_string(),
            osc_out_port: 9002,
            process_priority: Some(2),
            main_thread_priority: Some(1),
            debug_gui: true,
            sdk_log_levels: true,
            udon_debug_logging: true,
            midi_device: "Launchpad".to_string(),
            watch_worlds: true,
            watch_avatars: true,
            screen_width: Some(1920),
            screen_height: Some(1080),
            fullscreen: Some(false),
            world_link: "wrld_ba913a96-fac5-4042-a725-9f2010211327".to_string(),
            extra_args: "--verbose \"two words\"".to_string(),
        };
        let built = build_vrchat_args(&args);
        let expected: Vec<String> = [
            "--no-vr",
            "--fps=60",
            "--profile=1",
            "--osc=9001:127.0.0.1:9002",
            "--process-priority=2",
            "--main-thread-priority=1",
            "--enable-debug-gui",
            "--enable-sdk-log-levels",
            "--enable-udon-debug-logging",
            "--midi=Launchpad",
            "--watch-worlds",
            "--watch-avatars",
            "-screen-width",
            "1920",
            "-screen-height",
            "1080",
            "-screen-fullscreen",
            "0",
            "--verbose",
            // The extra args are split the Windows way: the quoted
            // group arrives as one argument, quotes removed.
            "two words",
            "vrchat://launch?id=wrld_ba913a96-fac5-4042-a725-9f2010211327",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(built, expected);
        assert_eq!(
            built.join(" "),
            "--no-vr --fps=60 --profile=1 --osc=9001:127.0.0.1:9002 \
             --process-priority=2 --main-thread-priority=1 \
             --enable-debug-gui --enable-sdk-log-levels --enable-udon-debug-logging \
             --midi=Launchpad --watch-worlds --watch-avatars \
             -screen-width 1920 -screen-height 1080 -screen-fullscreen 0 \
             --verbose two words \
             vrchat://launch?id=wrld_ba913a96-fac5-4042-a725-9f2010211327"
        );
    }

    #[test]
    fn extra_wins_over_dedicated_fps() {
        // Both the "--fps=value" form and the two-token form in Extra
        // drop the dedicated value; only the Extra one is passed.
        let args = VrchatArgs {
            fps: Some(60),
            extra_args: "--fps=144".to_string(),
            ..Default::default()
        };
        assert_eq!(build_vrchat_args(&args), vec!["--fps=144".to_string()]);
        let args = VrchatArgs {
            fps: Some(60),
            extra_args: "--fps 90".to_string(),
            ..Default::default()
        };
        assert_eq!(
            build_vrchat_args(&args),
            vec!["--fps".to_string(), "90".to_string()]
        );
    }

    #[test]
    fn extra_wins_over_dedicated_flag() {
        let args = VrchatArgs {
            desktop_mode: true,
            extra_args: "--no-vr".to_string(),
            ..Default::default()
        };
        let built = build_vrchat_args(&args);
        assert_eq!(built.iter().filter(|a| *a == "--no-vr").count(), 1);
    }

    #[test]
    fn extra_wins_over_dedicated_screen_width() {
        // The dedicated -screen-width pair is dropped as a pair; only
        // the pair written in Extra reaches VRChat.
        let args = VrchatArgs {
            screen_width: Some(1920),
            extra_args: "-screen-width 1280".to_string(),
            ..Default::default()
        };
        assert_eq!(
            build_vrchat_args(&args),
            vec!["-screen-width".to_string(), "1280".to_string()]
        );
    }

    #[test]
    fn extra_without_conflicts_passes_through_unchanged() {
        // No overlap: the dedicated arguments are built as before and
        // Extra is appended untouched, duplicates inside Extra
        // included.
        let args = VrchatArgs {
            fps: Some(60),
            desktop_mode: true,
            extra_args: "--verbose --verbose".to_string(),
            ..Default::default()
        };
        assert_eq!(
            build_vrchat_args(&args),
            vec![
                "--no-vr".to_string(),
                "--fps=60".to_string(),
                "--verbose".to_string(),
                "--verbose".to_string()
            ]
        );
    }

    #[test]
    fn extra_launch_link_wins_over_world_field() {
        let args = VrchatArgs {
            world_link: "wrld_11111111-2222-3333-4444-555555555555".to_string(),
            extra_args: "vrchat://launch?id=wrld_aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_string(),
            ..Default::default()
        };
        assert_eq!(
            build_vrchat_args(&args),
            vec!["vrchat://launch?id=wrld_aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_string()]
        );
    }

    #[test]
    fn osc_argument_uses_documented_in_ip_out_order() {
        // docs.vrchat.com: --osc=inPort:outIP:outPort.
        let args = VrchatArgs {
            osc_override: true,
            osc_in_port: 9000,
            osc_out_ip: "192.168.1.5".to_string(),
            osc_out_port: 9001,
            ..Default::default()
        };
        assert_eq!(
            build_vrchat_args(&args),
            vec!["--osc=9000:192.168.1.5:9001".to_string()]
        );
    }

    #[test]
    fn out_of_range_priorities_are_dropped() {
        let args = VrchatArgs {
            process_priority: Some(3),
            main_thread_priority: Some(-3),
            ..Default::default()
        };
        assert_eq!(build_vrchat_args(&args), Vec::<String>::new());
        let args = VrchatArgs {
            process_priority: Some(-2),
            main_thread_priority: Some(2),
            ..Default::default()
        };
        assert_eq!(
            build_vrchat_args(&args),
            vec![
                "--process-priority=-2".to_string(),
                "--main-thread-priority=2".to_string()
            ]
        );
    }

    #[test]
    fn world_link_normalization() {
        assert_eq!(normalize_world_link(""), None);
        assert_eq!(normalize_world_link("   "), None);
        assert_eq!(
            normalize_world_link("wrld_1234"),
            Some("vrchat://launch?id=wrld_1234".to_string())
        );
        assert_eq!(
            normalize_world_link("vrchat://launch?id=wrld_1234:56789"),
            Some("vrchat://launch?id=wrld_1234:56789".to_string())
        );
        assert_eq!(
            normalize_world_link("  wrld_1234  "),
            Some("vrchat://launch?id=wrld_1234".to_string())
        );
    }

    #[test]
    fn steam_url_appends_arguments_after_double_slash() {
        assert_eq!(steam_launch_url(&[]), "steam://rungameid/438100");
        assert_eq!(
            steam_launch_url(&["--no-vr".to_string(), "--fps=60".to_string()]),
            "steam://rungameid/438100//--no-vr --fps=60"
        );
    }

    #[test]
    fn library_folders_fixture_parses_all_libraries() {
        // The modern libraryfolders.vdf layout, with escaped
        // backslashes as Steam writes them.
        let vdf = r#""libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"label"		""
		"contentid"		"123"
	}
	"1"
	{
		"path"		"D:\\SteamLibrary"
		"label"		"Games"
	}
}
"#;
        assert_eq!(
            parse_library_folders(vdf),
            vec![
                PathBuf::from(r"C:\Program Files (x86)\Steam"),
                PathBuf::from(r"D:\SteamLibrary"),
            ]
        );
    }

    #[test]
    fn library_folders_ignores_other_keys_and_duplicates() {
        let vdf = r#""libraryfolders"
{
	"0"
	{
		"path"		"E:\\Steam"
		"path"		"E:\\Steam"
		"label"		"path"
	}
}
"#;
        assert_eq!(parse_library_folders(vdf), vec![PathBuf::from(r"E:\Steam")]);
        assert!(parse_library_folders("").is_empty());
    }

    #[test]
    fn exe_candidates_prefer_the_bootstrapper_in_each_library() {
        let libraries = vec![
            PathBuf::from(r"C:\Steam"),
            PathBuf::from(r"D:\SteamLibrary"),
        ];
        assert_eq!(
            vrchat_exe_candidates(&libraries),
            vec![
                PathBuf::from(r"C:\Steam").join("steamapps/common/VRChat/launch.exe"),
                PathBuf::from(r"C:\Steam").join("steamapps/common/VRChat/VRChat.exe"),
                PathBuf::from(r"D:\SteamLibrary").join("steamapps/common/VRChat/launch.exe"),
                PathBuf::from(r"D:\SteamLibrary").join("steamapps/common/VRChat/VRChat.exe"),
            ]
        );
    }

    #[test]
    fn web_launch_urls_convert_to_protocol_links() {
        // The website's Launch button form: worldId and instanceId
        // as separate query parameters, joined with a colon.
        assert_eq!(
            normalize_world_link(
                "https://vrchat.com/launch?worldId=wrld_ba913a96-fac5-4042-a725-9f2010211327&instanceId=12345~hidden(usr_00000000-0000-0000-0000-000000000000)"
            ),
            Some(
                "vrchat://launch?id=wrld_ba913a96-fac5-4042-a725-9f2010211327:12345~hidden(usr_00000000-0000-0000-0000-000000000000)"
                    .to_string()
            )
        );
        // No instance: just the world. Extra parameters are ignored,
        // percent escapes are decoded, the old vrchat.net host and
        // the /home/launch path also convert.
        assert_eq!(
            normalize_world_link(
                "https://www.vrchat.net/home/launch?worldId=wrld_1234&ref=vrchat.com"
            ),
            Some("vrchat://launch?id=wrld_1234".to_string())
        );
        assert_eq!(
            normalize_world_link(
                "https://vrchat.com/launch?worldId=wrld_1234&instanceId=42%7Eprivate"
            ),
            Some("vrchat://launch?id=wrld_1234:42~private".to_string())
        );
        // Not a VRChat launch URL: passed through as typed.
        assert_eq!(
            normalize_world_link("https://example.com/launch?worldId=wrld_1234"),
            Some("https://example.com/launch?worldId=wrld_1234".to_string())
        );
        assert_eq!(
            normalize_world_link("https://vrchat.com/home/worlds"),
            Some("https://vrchat.com/home/worlds".to_string())
        );
    }

    #[test]
    fn steam_url_quotes_arguments_with_spaces() {
        assert_eq!(
            steam_launch_url(&["--midi=Launchpad Mini".to_string()]),
            "steam://rungameid/438100//\"--midi=Launchpad Mini\""
        );
    }

    /// A scratch folder with the given empty files in it, removed on
    /// drop. Used by the exe-preference tests, which stat real files.
    struct ScratchDir(PathBuf);

    impl ScratchDir {
        fn with_files(names: &[&str]) -> Self {
            let id = NEXT_SCRATCH_DIR.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "vrc-ignition-vrchat-test-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create scratch dir");
            for name in names {
                std::fs::write(dir.join(name), b"").expect("create scratch file");
            }
            Self(dir)
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn find_prefers_bootstrapper_then_client() {
        // The library layout find_vrchat_exe walks: the scratch dir
        // plays the library root.
        let scratch = ScratchDir::with_files(&[]);
        let game_folder = scratch.0.join("steamapps").join("common").join("VRChat");
        std::fs::create_dir_all(&game_folder).expect("create game folder");
        std::fs::write(game_folder.join("VRChat.exe"), b"").expect("write client");
        let libraries = vec![scratch.0.clone()];
        assert_eq!(
            find_vrchat_exe(&libraries),
            Some(game_folder.join("VRChat.exe"))
        );
        std::fs::write(game_folder.join("launch.exe"), b"").expect("write bootstrapper");
        assert_eq!(
            find_vrchat_exe(&libraries),
            Some(game_folder.join("launch.exe"))
        );
    }

    #[test]
    fn preferred_launch_exe_swaps_in_a_sibling_bootstrapper() {
        let scratch = ScratchDir::with_files(&["VRChat.exe"]);
        let client = scratch.0.join("VRChat.exe");
        // No bootstrapper next to it: used as given.
        assert_eq!(preferred_launch_exe(&client), client);
        std::fs::write(scratch.0.join("launch.exe"), b"").expect("write bootstrapper");
        assert_eq!(preferred_launch_exe(&client), scratch.0.join("launch.exe"));
        // A file that is not the client is never swapped.
        let other = scratch.0.join("CustomBuild.exe");
        std::fs::write(&other, b"").expect("write other");
        assert_eq!(preferred_launch_exe(&other), other);
    }
}
