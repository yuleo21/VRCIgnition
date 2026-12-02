//! Notification-area (tray) icon, hand-rolled on windows-sys.
//!
//! A dedicated thread owns a hidden top-level window (never shown) and
//! blocks in GetMessageW. It never polls. A top-level window is used
//! instead of a message-only window so the window can become the
//! foreground window, which the tray menu needs for reliable dismissal.
//! Show/Exit are sent straight to the egui
//! context from the tray thread: egui viewport commands are thread-safe,
//! and the app's close handler consults the shared `allow_exit` flag so
//! a tray Exit is not mistaken for a window close (which would hide the
//! window again instead of exiting).

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
#[cfg(windows)]
use std::thread::JoinHandle;

/// Non-Windows stub: there is no notification area integration, so no
/// tray icon is ever created and closing the window exits as usual.
#[cfg(not(windows))]
pub struct TrayIcon;

#[cfg(not(windows))]
impl TrayIcon {
    pub fn spawn(_ctx: eframe::egui::Context, _allow_exit: Arc<AtomicBool>) -> Option<Self> {
        None
    }

    pub fn show_balloon(&self, _title: &str, _text: &str) {}

    pub fn shutdown(self) {}
}

#[cfg(windows)]
pub struct TrayIcon {
    hwnd: usize,
    handle: Option<JoinHandle<()>>,
}

#[cfg(windows)]
struct TrayShared {
    ctx: eframe::egui::Context,
    allow_exit: Arc<AtomicBool>,
}

#[cfg(windows)]
impl TrayIcon {
    pub fn spawn(ctx: eframe::egui::Context, allow_exit: Arc<AtomicBool>) -> Option<Self> {
        use std::sync::mpsc;

        let (ready_tx, ready_rx) = mpsc::channel::<usize>();
        let shared = Box::new(TrayShared { ctx, allow_exit });
        let shared_ptr = Box::into_raw(shared) as usize;
        let handle = std::thread::Builder::new()
            .name("tray-icon".to_string())
            .spawn(move || {
                tray_thread(shared_ptr, ready_tx);
            })
            .ok()?;
        let hwnd = ready_rx.recv().ok()?;
        if hwnd == 0 {
            let _ = handle.join();
            return None;
        }
        Some(Self {
            hwnd,
            handle: Some(handle),
        })
    }

    /// Asks the tray thread to remove the icon and end. The icon is
    /// also deleted directly from here: Shell_NotifyIcon identifies
    /// the icon by window handle and id, so the call is valid from
    /// this thread, and doing it now means the icon is gone even when
    /// the process exits before the tray thread processes the
    /// shutdown message (the thread's own delete then finds nothing).
    /// The thread is not joined: it could be inside the menu's modal
    /// loop, and joining here would block the UI until the menu
    /// closes. The thread ends itself on the message; dropping the
    /// handle detaches it.
    /// Shows a balloon tip on the tray icon (used for the update
    /// notification, SPEC 2.11). Clicking the balloon raises the
    /// main window (NIN_BALLOONUSERCLICK in the window proc). The
    /// call is valid from this thread for the same reason as the
    /// delete in shutdown(): the icon is identified by window
    /// handle and id.
    pub fn show_balloon(&self, title: &str, text: &str) {
        use windows_sys::Win32::UI::Shell::{
            Shell_NotifyIconW, NIM_MODIFY, NIF_INFO, NIIF_INFO, NOTIFYICONDATAW,
        };

        fn copy_into<const N: usize>(dst: &mut [u16; N], text: &str) {
            let units: Vec<u16> = text.encode_utf16().collect();
            let count = units.len().min(N - 1);
            dst[..count].copy_from_slice(&units[..count]);
        }

        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = self.hwnd as windows_sys::Win32::Foundation::HWND;
        data.uID = TRAY_UID;
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_INFO;
        copy_into(&mut data.szInfoTitle, title);
        copy_into(&mut data.szInfo, text);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &mut data) };
    }

    pub fn shutdown(mut self) {
        use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

        remove_tray_icon(self.hwnd as windows_sys::Win32::Foundation::HWND);
        unsafe {
            PostMessageW(
                self.hwnd as windows_sys::Win32::Foundation::HWND,
                MSG_TRAY_SHUTDOWN,
                0,
                0,
            );
        }
        let _ = self.handle.take();
    }
}

/// The registered "TaskbarCreated" message id, set by the tray thread
/// before its window exists. The shell broadcasts it to every window
/// when Explorer (re)starts, which is when the icon must be re-added.
#[cfg(windows)]
static TASKBAR_CREATED_MSG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The tray icon handle (HICON as usize), set by the tray thread once
/// the icon is created. The window proc needs it to re-register the
/// icon after an Explorer restart; the thread keeps owning the handle
/// and destroys it when it ends.
#[cfg(windows)]
static TRAY_ICON_HANDLE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(windows)]
const TRAY_CALLBACK: u32 = 0x8000 + 1; // WM_APP + 1
#[cfg(windows)]
const MSG_TRAY_SHUTDOWN: u32 = 0x8000 + 2; // WM_APP + 2
#[cfg(windows)]
const TRAY_UID: u32 = 1;
#[cfg(windows)]
const MENU_SHOW: usize = 1;
#[cfg(windows)]
const MENU_EXIT: usize = 2;

#[cfg(windows)]
fn tray_thread(shared_ptr: usize, ready: std::sync::mpsc::Sender<usize>) {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, GetMessageW, RegisterClassExW, TranslateMessage, MSG,
        WNDCLASSEXW,
    };

    extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        tray_wnd_proc(hwnd, msg, wparam, lparam)
    }

    // Register the shell's TaskbarCreated broadcast once, before the
    // window exists, so no early broadcast is missed.
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW;

        let name: Vec<u16> = "TaskbarCreated"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let id = unsafe { RegisterWindowMessageW(name.as_ptr()) };
        TASKBAR_CREATED_MSG.store(id, std::sync::atomic::Ordering::SeqCst);
    }

    let class_name: Vec<u16> = "VRCIgnitionTrayWindow"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: std::ptr::null_mut(),
        hCursor: std::ptr::null_mut(),
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: std::ptr::null_mut(),
    };
    // A repeated registration (class already exists) is fine.
    unsafe { RegisterClassExW(&class) };

    // No parent: a hidden top-level window that is never shown. It
    // stays out of the taskbar and Alt-Tab, but unlike a message-only
    // window it can be the foreground window for the tray menu.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            std::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        let _ = ready.send(0);
        // Reclaim the shared state.
        unsafe { drop(Box::from_raw(shared_ptr as *mut TrayShared)) };
        return;
    }

    use windows_sys::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW;
    unsafe { SetWindowLongPtrW(hwnd, -21 /* GWLP_USERDATA */, shared_ptr as isize) };

    // The icon is created once, stays alive while it is registered
    // with the shell, and is destroyed when the thread ends.
    let icon = create_app_icon();
    TRAY_ICON_HANDLE.store(icon as usize, std::sync::atomic::Ordering::SeqCst);
    if !add_tray_icon(hwnd, icon) {
        let _ = ready.send(0);
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
            if !icon.is_null() {
                windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon(icon);
            }
            drop(Box::from_raw(shared_ptr as *mut TrayShared));
        }
        return;
    }
    let _ = ready.send(hwnd as usize);

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let ret = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
        if ret <= 0 {
            break;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    remove_tray_icon(hwnd);
    unsafe {
        if !icon.is_null() {
            windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon(icon);
        }
        drop(Box::from_raw(shared_ptr as *mut TrayShared));
    }
}

#[cfg(windows)]
fn tray_wnd_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    use eframe::egui::ViewportCommand;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, DestroyWindow, GetWindowLongPtrW, PostQuitMessage, SetWindowLongPtrW,
        WM_DESTROY, WM_LBUTTONDBLCLK, WM_NCDESTROY, WM_RBUTTONUP,
    };

    let shared_ptr =
        unsafe { GetWindowLongPtrW(hwnd, -21 /* GWLP_USERDATA */) } as *mut TrayShared;

    // When Explorer restarts, the notification area loses the icon and
    // the shell broadcasts TaskbarCreated to every window. Re-register
    // with the same icon handle the thread created at startup.
    let taskbar_created = TASKBAR_CREATED_MSG.load(std::sync::atomic::Ordering::SeqCst);
    if taskbar_created != 0 && msg == taskbar_created {
        let icon = TRAY_ICON_HANDLE.load(std::sync::atomic::Ordering::SeqCst)
            as windows_sys::Win32::UI::WindowsAndMessaging::HICON;
        if !icon.is_null() {
            add_tray_icon(hwnd, icon);
        }
        return 0;
    }

    match msg {
        m if m == TRAY_CALLBACK => {
            let event = lparam as u32;
            if event == windows_sys::Win32::UI::Shell::NIN_BALLOONUSERCLICK {
                if let Some(shared) = unsafe { shared_ptr.as_ref() } {
                    show_main_window(&shared.ctx);
                }
            } else if event == WM_LBUTTONDBLCLK {
                if let Some(shared) = unsafe { shared_ptr.as_ref() } {
                    show_main_window(&shared.ctx);
                }
            } else if event == WM_RBUTTONUP {
                if let Some(shared) = unsafe { shared_ptr.as_ref() } {
                    match show_tray_menu(hwnd) {
                        Some(MENU_SHOW) => show_main_window(&shared.ctx),
                        Some(MENU_EXIT) => {
                            shared
                                .allow_exit
                                .store(true, std::sync::atomic::Ordering::SeqCst);
                            shared.ctx.send_viewport_cmd(ViewportCommand::Close);
                        }
                        _ => {}
                    }
                }
            }
            0
        }
        m if m == MSG_TRAY_SHUTDOWN => {
            remove_tray_icon(hwnd);
            // Stop handing out the shared pointer before the window
            // goes away: destroying the window can still run this proc
            // (and a menu modal loop can re-enter it), and those calls
            // must see no shared state. The Box itself is dropped by
            // the thread after its message loop ends.
            unsafe {
                SetWindowLongPtrW(hwnd, -21 /* GWLP_USERDATA */, 0);
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            0
        }
        WM_NCDESTROY => {
            // Last message for this window: clear the pointer, then
            // let the default handling run.
            unsafe {
                SetWindowLongPtrW(hwnd, -21 /* GWLP_USERDATA */, 0);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(windows)]
fn show_main_window(ctx: &eframe::egui::Context) {
    use eframe::egui::ViewportCommand;

    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(ViewportCommand::Focus);
    ctx.request_repaint();
}

/// Shows the tray context menu and returns the picked command id.
#[cfg(windows)]
fn show_tray_menu(hwnd: windows_sys::Win32::Foundation::HWND) -> Option<usize> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, SetForegroundWindow,
        TrackPopupMenu, MF_STRING, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        return None;
    }
    let show_text = wide(crate::i18n::t("tray.show"));
    let exit_text = wide(crate::i18n::t("tray.exit"));
    unsafe {
        AppendMenuW(menu, MF_STRING, MENU_SHOW, show_text.as_ptr());
        AppendMenuW(menu, MF_STRING, MENU_EXIT, exit_text.as_ptr());
        SetForegroundWindow(hwnd);
    }
    let mut point = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut point) };
    let picked = unsafe {
        TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            0,
            hwnd,
            std::ptr::null(),
        )
    };
    unsafe {
        // Recommended by the notification-icon guidance so the menu
        // dismisses correctly on the next click elsewhere.
        windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
            hwnd,
            0, // WM_NULL
            0,
            0,
        );
        DestroyMenu(menu);
    }
    if picked == 0 {
        None
    } else {
        Some(picked as usize)
    }
}

#[cfg(windows)]
fn add_tray_icon(
    hwnd: windows_sys::Win32::Foundation::HWND,
    icon: windows_sys::Win32::UI::WindowsAndMessaging::HICON,
) -> bool {
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIM_ADD, NIF_ICON, NIF_MESSAGE, NIF_TIP, NOTIFYICONDATAW,
    };

    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = TRAY_UID;
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = TRAY_CALLBACK;
    data.hIcon = icon;
    let tip: Vec<u16> = "VRC Ignition".encode_utf16().collect();
    let count = tip.len().min(data.szTip.len() - 1);
    data.szTip[..count].copy_from_slice(&tip[..count]);
    unsafe { Shell_NotifyIconW(NIM_ADD, &mut data) != 0 }
}

#[cfg(windows)]
fn remove_tray_icon(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::Shell::{Shell_NotifyIconW, NIM_DELETE, NOTIFYICONDATAW};

    // Deleting only needs the window handle and id; no icon is built.
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = TRAY_UID;
    unsafe { Shell_NotifyIconW(NIM_DELETE, &mut data) };
}

/// A small generated icon: a green square with six white dots, echoing
/// the grip handle in the app list. Built at runtime so the exe needs
/// no icon resource; a real icon can replace this later.
#[cfg(windows)]
fn create_app_icon() -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};

    const SIZE: i32 = 32;
    // BGRA pixels. Transparent outside the rounded square.
    let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];
    // 1-bpp mask rows, padded to a 16-bit boundary (32 px = 4 bytes).
    let mut mask = vec![0u8; (SIZE * 4) as usize];
    let set_transparent = |mask: &mut Vec<u8>, x: i32, y: i32| {
        let idx = (y * 4 + x / 8) as usize;
        mask[idx] |= 0x80 >> (x % 8);
    };
    for y in 0..SIZE {
        for x in 0..SIZE {
            let in_square = (2..SIZE - 2).contains(&x) && (2..SIZE - 2).contains(&y);
            let corner_cut = (x < 5 && y < 5 && (5 - x) + (5 - y) > 6)
                || (x > SIZE - 6 && y < 5 && (x - (SIZE - 6)) + (5 - y) > 6)
                || (x < 5 && y > SIZE - 6 && (5 - x) + (y - (SIZE - 6)) > 6)
                || (x > SIZE - 6 && y > SIZE - 6 && (x - (SIZE - 6)) + (y - (SIZE - 6)) > 6);
            let i = ((y * SIZE + x) * 4) as usize;
            if !in_square || corner_cut {
                set_transparent(&mut mask, x, y);
                continue;
            }
            // Green background (BGRA).
            pixels[i] = 120;
            pixels[i + 1] = 200;
            pixels[i + 2] = 80;
            pixels[i + 3] = 255;
            // Six white dots in two columns and three rows.
            for cx in [11_i32, 20] {
                for cy in [9_i32, 15, 21] {
                    let dx = x - cx;
                    let dy = y - cy;
                    if dx * dx + dy * dy <= 4 {
                        pixels[i] = 255;
                        pixels[i + 1] = 255;
                        pixels[i + 2] = 255;
                    }
                }
            }
        }
    }

    let color = unsafe {
        CreateBitmap(
            SIZE,
            SIZE,
            1,
            32,
            pixels.as_ptr().cast(),
        )
    };
    if color.is_null() {
        return std::ptr::null_mut();
    }
    let mask_bitmap = unsafe { CreateBitmap(SIZE, SIZE, 1, 1, mask.as_ptr().cast()) };
    if mask_bitmap.is_null() {
        unsafe { DeleteObject(color) };
        return std::ptr::null_mut();
    }
    let mut info: ICONINFO = unsafe { std::mem::zeroed() };
    info.fIcon = 1;
    info.hbmMask = mask_bitmap;
    info.hbmColor = color;
    let icon = unsafe { CreateIconIndirect(&info) };
    unsafe {
        DeleteObject(color);
        DeleteObject(mask_bitmap);
    }
    icon
}
