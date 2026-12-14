//! Self-update: version checks against the GitHub Releases of
//! yuleo21/VRCIgnition and the installer download that follows.
//!
//! The network half is WinHTTP through windows-sys (no HTTP crate),
//! called only from worker threads. The parsing half — the release
//! JSON, the version comparison, and the installer sanity check —
//! is pure and unit-tested. No token is embedded anywhere: the
//! checks are anonymous API reads, which only work once the
//! repository and its releases are public (SPEC section 2.11).

use std::cmp::Ordering;
use std::path::Path;

/// The release list whose tags and files are the source of truth.
/// The list form (not releases/latest, which never returns a
/// prerelease) so beta builds can see newer prereleases.
pub const RELEASES_URL: &str =
    "https://api.github.com/repos/yuleo21/VRCIgnition/releases?per_page=10";

/// One published release that is newer than the running version.
/// A byte count for the download progress line: megabytes with
/// one decimal once the amount reaches a megabyte, kilobytes
/// below that, plain bytes below a kilobyte. Raw byte counts
/// (eight-digit numbers) told the user nothing about how far
/// along a download was.
pub fn format_byte_amount(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1_024 {
        format!("{} KB", bytes / 1_024)
    } else {
        format!("{bytes} B")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub installer_name: String,
    pub installer_url: String,
    pub installer_size: Option<u64>,
}

/// The file name a release publishes for `version` (SPEC section 9).
pub fn installer_file_name(version: &str) -> String {
    format!("VRCIgnition-Setup-{version}.exe")
}

/// Compares two versions ("1.2" vs "1.10.0", "1.0.0-beta.1" vs
/// "1.0.0"). The numeric core compares dotted, with missing
/// components counting as 0; a core component that does not parse
/// as a number counts as 0 too, so a malformed tag degrades to a
/// plain comparison instead of an error. A prerelease suffix
/// (after the first "-") sorts before the same core without one,
/// and two suffixes compare identifier by identifier: numeric
/// identifiers numerically and below alphanumeric ones,
/// alphanumeric ones lexically, and a suffix that is a prefix of
/// a longer one first — the semver ordering.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let (core_a, pre_a) = split_version(a);
    let (core_b, pre_b) = split_version(b);
    let ord = compare_cores(core_a, core_b);
    if ord != Ordering::Equal {
        return ord;
    }
    match (pre_a, pre_b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => compare_prereleases(x, y),
    }
}

/// Splits a version into its numeric core and its prerelease
/// suffix (the text after the first "-"), if it has one.
fn split_version(v: &str) -> (&str, Option<&str>) {
    match v.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (v, None),
    }
}

fn compare_cores(a: &str, b: &str) -> Ordering {
    let parts = |v: &str| -> Vec<u64> {
        v.split('.')
            .map(|part| part.trim().parse::<u64>().unwrap_or(0))
            .collect()
    };
    let (pa, pb) = (parts(a), parts(b));
    for i in 0..pa.len().max(pb.len()) {
        let ord = pa
            .get(i)
            .copied()
            .unwrap_or(0)
            .cmp(&pb.get(i).copied().unwrap_or(0));
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}

fn compare_prereleases(a: &str, b: &str) -> Ordering {
    let (ia, ib): (Vec<&str>, Vec<&str>) = (a.split('.').collect(), b.split('.').collect());
    for i in 0..ia.len().max(ib.len()) {
        let (Some(x), Some(y)) = (ia.get(i), ib.get(i)) else {
            // One suffix ran out: the shorter one is a prefix of
            // the longer one and sorts first.
            return ia.len().cmp(&ib.len());
        };
        let ord = compare_identifier(x, y);
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}

fn compare_identifier(a: &str, b: &str) -> Ordering {
    match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(x), Ok(y)) => x.cmp(&y),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        (Err(_), Err(_)) => a.cmp(b),
    }
}

/// True when `candidate` is strictly newer than `current`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    compare_versions(candidate, current) == Ordering::Greater
}

/// Parses a `releases` list response body and picks the best
/// update for `current_version`: among the non-draft releases
/// whose tag (a leading "v" is stripped) is strictly newer and
/// which publish the installer file for their version, the
/// greatest by `compare_versions`. Prereleases count as
/// candidates only while `current_version` itself has a
/// prerelease suffix; a stable install is never offered one.
/// Ok(None) when no release in the list is an update.
pub fn parse_latest_release(
    body: &str,
    current_version: &str,
) -> Result<Option<ReleaseInfo>, String> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|err| format!("invalid release JSON: {err}"))?;
    let releases = value.as_array().ok_or("release JSON is not a list")?;
    let mut best: Option<ReleaseInfo> = None;
    for release in releases {
        let Some(info) = parse_release(release, current_version) else {
            continue;
        };
        let better = match &best {
            None => true,
            Some(current_best) => {
                compare_versions(&info.version, &current_best.version) == Ordering::Greater
            }
        };
        if better {
            best = Some(info);
        }
    }
    Ok(best)
}

/// One list entry as an update candidate, or None when it is a
/// draft, not newer than `current_version`, a prerelease offered
/// to a stable install, or publishes no installer file for its
/// own version.
fn parse_release(release: &serde_json::Value, current_version: &str) -> Option<ReleaseInfo> {
    if release.get("draft").and_then(|v| v.as_bool()) == Some(true) {
        return None;
    }
    let tag = release.get("tag_name").and_then(|v| v.as_str())?;
    let version = tag.strip_prefix('v').unwrap_or(tag).trim().to_string();
    let is_prerelease = release.get("prerelease").and_then(|v| v.as_bool()) == Some(true);
    if is_prerelease && split_version(current_version).1.is_none() {
        return None;
    }
    if !is_newer(&version, current_version) {
        return None;
    }
    let wanted = installer_file_name(&version);
    let assets = release.get("assets").and_then(|v| v.as_array())?;
    for asset in assets {
        if asset.get("name").and_then(|v| v.as_str()) == Some(wanted.as_str()) {
            let url = asset.get("browser_download_url").and_then(|v| v.as_str())?;
            return Some(ReleaseInfo {
                version: version.clone(),
                installer_name: wanted,
                installer_url: url.to_string(),
                installer_size: asset.get("size").and_then(|v| v.as_u64()),
            });
        }
    }
    None
}

/// Sanity check for a downloaded installer: when the release named
/// a size, the length must match it; the file must start with the
/// MZ magic and carry a PE signature at the offset its header
/// names. This is a truncation/corruption check, not a signature
/// verification.
pub fn verify_installer(path: &Path, expected_size: Option<u64>) -> bool {
    use std::io::{Read, Seek, SeekFrom};

    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    let len = metadata.len();
    if let Some(expected) = expected_size {
        if len != expected {
            return false;
        }
    }
    if len < 0x40 {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 0x40];
    if file.read_exact(&mut header).is_err() || &header[0..2] != b"MZ" {
        return false;
    }
    let pe_offset =
        u32::from_le_bytes([header[0x3c], header[0x3d], header[0x3e], header[0x3f]]) as u64;
    if len < pe_offset + 4 || file.seek(SeekFrom::Start(pe_offset)).is_err() {
        return false;
    }
    let mut signature = [0u8; 4];
    file.read_exact(&mut signature).is_ok() && &signature == b"PE\0\0"
}

/// The largest release response body `read_body` accepts. The
/// release list is a few kilobytes; the cap only stops a broken
/// or hostile response from growing the buffer without limit.
pub const MAX_BODY_BYTES: usize = 1024 * 1024;

/// Appends one chunk to a response body, rejecting the body once
/// it would pass `MAX_BODY_BYTES`. Split out of `read_body` so the
/// cap is testable without a Windows request handle.
pub fn append_body_chunk(body: &mut Vec<u8>, chunk: &[u8]) -> Result<(), String> {
    if body.len() + chunk.len() > MAX_BODY_BYTES {
        return Err(format!(
            "response body exceeds the {MAX_BODY_BYTES} byte limit"
        ));
    }
    body.extend_from_slice(chunk);
    Ok(())
}

/// Fetches the release list over HTTPS. Blocking; call from a
/// worker thread. Ok(None) means no update is available. The HTTP
/// call itself is Windows-only (WinHTTP); elsewhere this returns
/// an error, which the caller logs like any failed check.
pub fn check_latest() -> Result<Option<ReleaseInfo>, String> {
    let body = http_get(RELEASES_URL)?;
    let text = String::from_utf8_lossy(&body);
    parse_latest_release(&text, env!("CARGO_PKG_VERSION"))
}

/// Downloads `url` to `dest`, reporting (bytes read, total when the
/// server named one) through `progress` at most every ~256 KiB.
/// Blocking; call from a worker thread. Returns the byte count.
#[cfg(windows)]
pub fn download(
    url: &str,
    dest: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<u64, String> {
    use std::io::Write;

    let (status, total, mut read) = http_open_download(url)?;
    if status != 200 {
        return Err(format!("download failed with HTTP status {status}"));
    }
    let mut file = std::fs::File::create(dest)
        .map_err(|err| format!("failed to create {}: {err}", dest.display()))?;
    let mut done: u64 = 0;
    let mut last_report: u64 = 0;
    loop {
        let chunk = read()?;
        if chunk.is_empty() {
            break;
        }
        file.write_all(&chunk)
            .map_err(|err| format!("failed to write {}: {err}", dest.display()))?;
        done += chunk.len() as u64;
        if done - last_report >= 256 * 1024 {
            last_report = done;
            progress(done, total);
        }
    }
    progress(done, total);
    Ok(done)
}

#[cfg(not(windows))]
pub fn download(
    _url: &str,
    _dest: &Path,
    _progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<u64, String> {
    Err("update downloads are only available on Windows".to_string())
}

// WinHTTP plumbing (Windows only).

#[cfg(windows)]
type HInternet = *mut std::ffi::c_void;

/// The three WinHTTP handles of one request. Closed together when
/// the request is done; WinHTTP does not require a close order for
/// a one-shot request like this.
#[cfg(windows)]
struct HttpRequest {
    session: HInternet,
    connection: HInternet,
    request: HInternet,
}

#[cfg(windows)]
impl Drop for HttpRequest {
    fn drop(&mut self) {
        use windows_sys::Win32::Networking::WinHttp::WinHttpCloseHandle;
        for handle in [self.request, self.connection, self.session] {
            if !handle.is_null() {
                unsafe { WinHttpCloseHandle(handle) };
            }
        }
    }
}

#[cfg(windows)]
use crate::platform::wide;

/// Splits an https URL into (host, port, path with query).
#[cfg(windows)]
fn split_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| format!("not an https URL: {url}"))?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = match host_port.split_once(':') {
        Some((host, port)) => (
            host.to_string(),
            port.parse::<u16>()
                .map_err(|_| format!("bad port in URL: {url}"))?,
        ),
        None => (host_port.to_string(), 443),
    };
    Ok((host, port, path.to_string()))
}

/// Opens a GET request and returns it once the response headers
/// are in. Redirects are followed by WinHTTP's default policy.
#[cfg(windows)]
fn http_open(url: &str) -> Result<HttpRequest, String> {
    use windows_sys::Win32::Networking::WinHttp::{
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
        WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
        WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE,
    };

    fn last_error(step: &str) -> String {
        format!("{step} failed: {}", std::io::Error::last_os_error())
    }

    let (host, port, path) = split_url(url)?;
    let agent = wide(&format!(
        "{}/{}",
        crate::PRODUCT_NAME,
        env!("CARGO_PKG_VERSION")
    ));
    let session = unsafe {
        WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        )
    };
    if session.is_null() {
        return Err(last_error("WinHttpOpen"));
    }
    // Explicit finite timeouts on every stage (milliseconds:
    // resolve, connect, send, receive): WinHTTP waits indefinitely
    // on some stages by default, so a half-open connection could
    // otherwise hold the update worker forever. The receive value
    // bounds one read, not the whole transfer, so a slow but
    // progressing download is not cut off.
    if unsafe { WinHttpSetTimeouts(session, 10_000, 10_000, 30_000, 30_000) } == 0 {
        unsafe { WinHttpCloseHandle(session) };
        return Err(last_error("WinHttpSetTimeouts"));
    }
    // The request struct owns the handles from here on (its Drop
    // skips null handles), so a failed step just returns and lets
    // the drop close whatever was opened.
    let mut opened = HttpRequest {
        session,
        connection: std::ptr::null_mut(),
        request: std::ptr::null_mut(),
    };
    let host_w = wide(&host);
    opened.connection = unsafe { WinHttpConnect(session, host_w.as_ptr(), port, 0) };
    if opened.connection.is_null() {
        return Err(last_error("WinHttpConnect"));
    }
    let verb = wide("GET");
    let path_w = wide(&path);
    opened.request = unsafe {
        WinHttpOpenRequest(
            opened.connection,
            verb.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    };
    if opened.request.is_null() {
        return Err(last_error("WinHttpOpenRequest"));
    }
    if unsafe {
        WinHttpSendRequest(
            opened.request,
            std::ptr::null(),
            0,
            std::ptr::null(),
            0,
            0,
            0,
        )
    } == 0
    {
        return Err(last_error("WinHttpSendRequest"));
    }
    if unsafe { WinHttpReceiveResponse(opened.request, std::ptr::null_mut()) } == 0 {
        return Err(last_error("WinHttpReceiveResponse"));
    }
    Ok(opened)
}

#[cfg(windows)]
fn query_number(request: &HttpRequest, info: u32) -> Option<u32> {
    use windows_sys::Win32::Networking::WinHttp::{WinHttpQueryHeaders, WINHTTP_QUERY_FLAG_NUMBER};
    let mut value: u32 = 0;
    let mut len = std::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        WinHttpQueryHeaders(
            request.request,
            info | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            &mut value as *mut u32 as *mut std::ffi::c_void,
            &mut len,
            std::ptr::null_mut(),
        )
    };
    if ok != 0 {
        Some(value)
    } else {
        None
    }
}

/// GETs `url` and returns the whole body. Used for the release
/// JSON, which is small.
#[cfg(not(windows))]
fn http_get(_url: &str) -> Result<Vec<u8>, String> {
    Err("update checks are only available on Windows".to_string())
}

#[cfg(windows)]
fn http_get(url: &str) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Networking::WinHttp::WINHTTP_QUERY_STATUS_CODE;

    let request = http_open(url)?;
    let status = query_number(&request, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
    if status != 200 {
        return Err(http_status_error(&request, status));
    }
    read_body(&request)
}

/// The error for a non-200 answer. A 403 or 429 from the
/// GitHub API is usually the unauthenticated rate limit (60
/// requests an hour per source address, shared behind a
/// VPN's exit address), so the reset and retry headers are
/// read into the message: the log then says why, not just
/// the status number.
#[cfg(windows)]
fn http_status_error(request: &HttpRequest, status: u32) -> String {
    if status == 403 || status == 429 {
        let mut note = String::new();
        if let Some(reset) = query_header(request, "x-ratelimit-reset") {
            note.push_str(&format!(", rate limit resets at unix {reset}"));
        }
        if let Some(retry) = query_header(request, "retry-after") {
            note.push_str(&format!(", retry after {retry} seconds"));
        }
        if !note.is_empty() {
            return format!("request failed with HTTP status {status}{note}");
        }
    }
    format!("request failed with HTTP status {status}")
}

/// Reads one response header by name (WinHTTP custom query).
#[cfg(windows)]
fn query_header(request: &HttpRequest, name: &str) -> Option<String> {
    use windows_sys::Win32::Networking::WinHttp::{WinHttpQueryHeaders, WINHTTP_QUERY_CUSTOM};

    let name_wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut len: u32 = 0;
    unsafe {
        WinHttpQueryHeaders(
            request.request,
            WINHTTP_QUERY_CUSTOM,
            name_wide.as_ptr(),
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
        )
    };
    if len == 0 {
        return None;
    }
    let mut buffer = vec![0u16; (len as usize).div_ceil(2)];
    let ok = unsafe {
        WinHttpQueryHeaders(
            request.request,
            WINHTTP_QUERY_CUSTOM,
            name_wide.as_ptr(),
            buffer.as_mut_ptr() as *mut std::ffi::c_void,
            &mut len,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return None;
    }
    let units = (len as usize) / 2;
    let text = String::from_utf16_lossy(&buffer[..units.min(buffer.len())]);
    let text = text.trim_end_matches('\0').trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Opens a download: returns the HTTP status, the total length
/// when the server named one, and a reader for the body chunks.
#[cfg(windows)]
fn http_open_download(
    url: &str,
) -> Result<
    (
        u32,
        Option<u64>,
        Box<dyn FnMut() -> Result<Vec<u8>, String>>,
    ),
    String,
> {
    use windows_sys::Win32::Networking::WinHttp::{
        WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_STATUS_CODE,
    };

    let request = http_open(url)?;
    let status = query_number(&request, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
    let total = query_number(&request, WINHTTP_QUERY_CONTENT_LENGTH).map(u64::from);
    // The reader owns the request: moving it into the closure
    // keeps the handles alive for exactly the download's lifetime,
    // and its drop closes them when the reader goes away.
    let reader = move || read_chunk(&request);
    Ok((status, total, Box::new(reader)))
}

#[cfg(windows)]
fn read_chunk(request: &HttpRequest) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Networking::WinHttp::{WinHttpQueryDataAvailable, WinHttpReadData};
    let mut available: u32 = 0;
    if unsafe { WinHttpQueryDataAvailable(request.request, &mut available) } == 0 {
        return Err(format!(
            "WinHttpQueryDataAvailable failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    if available == 0 {
        return Ok(Vec::new());
    }
    let mut buffer = vec![0u8; available as usize];
    let mut read: u32 = 0;
    if unsafe {
        WinHttpReadData(
            request.request,
            buffer.as_mut_ptr() as *mut std::ffi::c_void,
            available,
            &mut read,
        )
    } == 0
    {
        return Err(format!(
            "WinHttpReadData failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    buffer.truncate(read as usize);
    Ok(buffer)
}

#[cfg(windows)]
fn read_body(request: &HttpRequest) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    loop {
        let chunk = read_chunk(request)?;
        if chunk.is_empty() {
            break;
        }
        append_body_chunk(&mut body, &chunk)?;
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare_is_numeric_and_padded() {
        assert_eq!(compare_versions("1.0.0", "1.0.0"), Ordering::Equal);
        assert_eq!(compare_versions("1.0", "1.0.0"), Ordering::Equal);
        assert_eq!(compare_versions("1.10.0", "1.9.9"), Ordering::Greater);
        assert_eq!(compare_versions("0.1.0", "1.0.0"), Ordering::Less);
        assert_eq!(compare_versions("2", "1.9.9"), Ordering::Greater);
        assert!(is_newer("1.0.1", "1.0.0"));
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("0.9.9", "1.0.0"));
    }

    #[test]
    fn version_compare_handles_prerelease_suffixes() {
        assert_eq!(compare_versions("0.1.0", "1.0.0-beta.1"), Ordering::Less);
        assert_eq!(compare_versions("1.0.0-beta.1", "1.0.0"), Ordering::Less);
        assert_eq!(compare_versions("1.0.0", "1.0.0-beta.1"), Ordering::Greater);
        assert_eq!(
            compare_versions("1.0.0-beta.1", "1.0.0-beta.2"),
            Ordering::Less
        );
        assert_eq!(
            compare_versions("1.0.0-beta.2", "1.0.0-beta.1"),
            Ordering::Greater
        );
        assert_eq!(
            compare_versions("1.0.0-beta.1", "1.0.0-beta.1"),
            Ordering::Equal
        );
        assert_eq!(
            compare_versions("1.0.0-beta", "1.0.0-beta.1"),
            Ordering::Less
        );
        assert!(is_newer("1.0.0", "1.0.0-beta.1"));
        assert!(!is_newer("1.0.0-beta.1", "1.0.0"));
        assert!(is_newer("1.0.0-beta.2", "1.0.0-beta.1"));
    }

    /// One release-list entry as JSON text. `installer` adds the
    /// installer asset for the entry's own version.
    fn release_entry(tag: &str, prerelease: bool, draft: bool, installer: bool) -> String {
        let version = tag.strip_prefix('v').unwrap_or(tag);
        let assets = if installer {
            format!(
                r#"[{{"name": "VRCIgnition-Setup-{version}.exe", "browser_download_url": "https://example.com/setup-{version}", "size": 12345}}]"#
            )
        } else {
            "[]".to_string()
        };
        format!(
            r#"{{"tag_name": "{tag}", "prerelease": {prerelease}, "draft": {draft}, "assets": {assets}}}"#
        )
    }

    fn release_list(entries: &[String]) -> String {
        format!("[{}]", entries.join(","))
    }

    #[test]
    fn release_parse_finds_the_installer_for_a_newer_tag() {
        let body = r#"[{
            "tag_name": "v1.2.0",
            "prerelease": false,
            "draft": false,
            "assets": [
                {"name": "notes.txt", "browser_download_url": "https://example.com/notes", "size": 3},
                {"name": "VRCIgnition-Setup-1.2.0.exe", "browser_download_url": "https://example.com/setup", "size": 12345}
            ]
        }]"#;
        let info = parse_latest_release(body, "1.0.0")
            .expect("parse")
            .expect("newer release is an update");
        assert_eq!(info.version, "1.2.0");
        assert_eq!(info.installer_name, "VRCIgnition-Setup-1.2.0.exe");
        assert_eq!(info.installer_url, "https://example.com/setup");
        assert_eq!(info.installer_size, Some(12345));
    }

    #[test]
    fn release_parse_ignores_older_and_installerless_releases() {
        let older = release_list(&[release_entry("0.9.0", false, false, true)]);
        assert_eq!(parse_latest_release(&older, "1.0.0").expect("parse"), None);
        let same = release_list(&[release_entry("1.0.0", false, false, true)]);
        assert_eq!(parse_latest_release(&same, "1.0.0").expect("parse"), None);
        // Newer, but it publishes no installer for its own version.
        let no_installer = r#"[{
            "tag_name": "2.0.0",
            "assets": [{"name": "VRCIgnition-Setup-1.0.0.exe", "browser_download_url": "https://example.com/x", "size": 1}]
        }]"#;
        assert_eq!(
            parse_latest_release(no_installer, "1.0.0").expect("parse"),
            None
        );
        assert!(parse_latest_release("not json", "1.0.0").is_err());
        assert!(parse_latest_release("{}", "1.0.0").is_err());
    }

    #[test]
    fn release_parse_offers_a_newer_prerelease_to_a_beta_install() {
        let body = release_list(&[release_entry("v1.0.0-beta.2", true, false, true)]);
        let info = parse_latest_release(&body, "1.0.0-beta.1")
            .expect("parse")
            .expect("newer prerelease is an update for a beta install");
        assert_eq!(info.version, "1.0.0-beta.2");
        assert_eq!(info.installer_name, "VRCIgnition-Setup-1.0.0-beta.2.exe");
    }

    #[test]
    fn release_parse_prefers_the_stable_release_over_a_newer_beta() {
        // The beta comes first in the list; the pick is by version,
        // not by list position.
        let body = release_list(&[
            release_entry("v1.0.0-beta.2", true, false, true),
            release_entry("v1.0.0", false, false, true),
        ]);
        let info = parse_latest_release(&body, "1.0.0-beta.1")
            .expect("parse")
            .expect("stable release is an update");
        assert_eq!(info.version, "1.0.0");
    }

    #[test]
    fn release_parse_excludes_prereleases_for_a_stable_install() {
        let body = release_list(&[
            release_entry("v1.1.0-beta.1", true, false, true),
            release_entry("v1.0.1", false, false, true),
        ]);
        let info = parse_latest_release(&body, "1.0.0")
            .expect("parse")
            .expect("stable patch is an update");
        assert_eq!(info.version, "1.0.1");
        let only_beta = release_list(&[release_entry("v1.1.0-beta.1", true, false, true)]);
        assert_eq!(
            parse_latest_release(&only_beta, "1.0.0").expect("parse"),
            None
        );
    }

    #[test]
    fn release_parse_skips_drafts() {
        let body = release_list(&[
            release_entry("v2.0.0", false, true, true),
            release_entry("v1.5.0", false, false, true),
        ]);
        let info = parse_latest_release(&body, "1.0.0")
            .expect("parse")
            .expect("published release is an update");
        assert_eq!(info.version, "1.5.0");
        let only_draft = release_list(&[release_entry("v2.0.0", false, true, true)]);
        assert_eq!(
            parse_latest_release(&only_draft, "1.0.0").expect("parse"),
            None
        );
    }

    #[test]
    fn release_parse_passes_over_an_installerless_newer_release() {
        let body = release_list(&[
            release_entry("v2.0.0", false, false, false),
            release_entry("v1.5.0", false, false, true),
        ]);
        let info = parse_latest_release(&body, "1.0.0")
            .expect("parse")
            .expect("older valid release is an update");
        assert_eq!(info.version, "1.5.0");
    }

    #[test]
    fn release_parse_returns_none_when_nothing_is_newer() {
        let body = release_list(&[
            release_entry("v1.0.0", false, false, true),
            release_entry("v0.9.0", false, false, true),
        ]);
        assert_eq!(parse_latest_release(&body, "1.0.0").expect("parse"), None);
        assert_eq!(parse_latest_release("[]", "1.0.0").expect("parse"), None);
    }

    #[test]
    fn installer_verification_checks_size_and_pe_signature() {
        let dir =
            std::env::temp_dir().join(format!("vrc_ignition_update_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("fake-setup.exe");
        // Minimal MZ + PE layout: magic at 0, e_lfanew at 0x3c
        // pointing at 0x80, "PE\0\0" there.
        let mut bytes = vec![0u8; 0x100];
        bytes[0] = b'M';
        bytes[1] = b'Z';
        bytes[0x3c] = 0x80;
        bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
        std::fs::write(&path, &bytes).expect("write fake installer");
        assert!(verify_installer(&path, Some(0x100)));
        assert!(verify_installer(&path, None));
        assert!(!verify_installer(&path, Some(0x101)));
        // Corrupt the signature.
        bytes[0x80] = b'X';
        std::fs::write(&path, &bytes).expect("rewrite");
        assert!(!verify_installer(&path, None));
        // Not an exe at all.
        std::fs::write(&path, b"hello").expect("rewrite");
        assert!(!verify_installer(&path, None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn body_accumulation_enforces_the_size_cap() {
        let mut body = Vec::new();
        let chunk = vec![0u8; MAX_BODY_BYTES / 2];
        append_body_chunk(&mut body, &chunk).expect("first half fits");
        append_body_chunk(&mut body, &chunk).expect("second half reaches the cap exactly");
        assert_eq!(body.len(), MAX_BODY_BYTES);
        // One more byte is over the cap, and the body is unchanged.
        assert!(append_body_chunk(&mut body, &[0]).is_err());
        assert_eq!(body.len(), MAX_BODY_BYTES);
        // A single chunk larger than the cap is rejected outright.
        let oversized = vec![0u8; MAX_BODY_BYTES + 1];
        assert!(append_body_chunk(&mut Vec::new(), &oversized).is_err());
    }
    #[test]
    fn byte_amount_formats_by_size() {
        assert_eq!(format_byte_amount(0), "0 B");
        assert_eq!(format_byte_amount(512), "512 B");
        assert_eq!(format_byte_amount(2_048), "2 KB");
        assert_eq!(format_byte_amount(1_048_576), "1.0 MB");
        assert_eq!(format_byte_amount(1_572_864), "1.5 MB");
        assert_eq!(format_byte_amount(12_582_912), "12.0 MB");
    }
}
