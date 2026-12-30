//! The icon beside the clock while the PC is being shared: it says whether a
//! TV is watching, and is where sharing is stopped.

use super::wifi;
use crate::text::text;
use anyhow::{Result, anyhow};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

/// The user wants to stop sharing.
pub static QUIT: AtomicBool = AtomicBool::new(false);
/// The user moved house: the current network is to become the home network.
pub static NEW_HOME: AtomicBool = AtomicBool::new(false);

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static STATUS: Mutex<String> = Mutex::new(String::new());

const ICON_EVENT: u32 = WM_APP + 1;
const COMMAND_NEW_HOME: usize = 1;
const COMMAND_QUIT: usize = 2;
const COMMAND_WIFI: usize = 3;

fn copy(into: &mut [u16], text: &str) {
    let room = into.len() - 1;
    for (slot, unit) in into[..room].iter_mut().zip(text.encode_utf16()) {
        *slot = unit;
    }
}

fn window() -> Option<HWND> {
    match WINDOW.load(Ordering::Acquire) {
        0 => None,
        handle => Some(HWND(handle as *mut _)),
    }
}

fn icon_data(window: HWND) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        uFlags: NIF_TIP,
        ..Default::default()
    };
    copy(&mut data.szTip, &STATUS.lock().unwrap());
    data
}

/// Changes what the icon says; with `announce`, also in a notification.
pub fn set_status(status: &str, announce: bool) {
    crate::status!("[host] {status}");
    *STATUS.lock().unwrap() = format!("Mestream Host: {status}");
    let Some(window) = window() else { return };
    let mut data = icon_data(window);
    if announce {
        data.uFlags |= NIF_INFO;
        copy(&mut data.szInfoTitle, "Mestream Host");
        copy(&mut data.szInfo, status);
        data.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
    }
    // SAFETY: `data` describes the icon added in `open`.
    let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
}

unsafe fn show_menu(window: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let t = text();
        let status = HSTRING::from(STATUS.lock().unwrap().as_str());
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &status);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, COMMAND_NEW_HOME, &HSTRING::from(t.host_here));
        let checked = if wifi::is_allowed() { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | checked, COMMAND_WIFI, &HSTRING::from(t.host_wifi_allow));
        let _ = AppendMenuW(menu, MF_STRING, COMMAND_QUIT, &HSTRING::from(t.stop_sharing));
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // Without this the menu would stay open when the user clicks elsewhere.
        let _ = SetForegroundWindow(window);
        let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON, at.x, at.y, None, window, None);
        let _ = DestroyMenu(menu);
    }
}

/// Allows the TV to restart the Wi-Fi, or takes that back. On a thread of its
/// own, since Windows first asks the user.
fn switch_wifi_permission() {
    std::thread::spawn(|| {
        let allow = !wifi::is_allowed();
        match wifi::ask_to_allow(allow) {
            Ok(()) if allow => set_status(text().host_wifi_allowed, true),
            Ok(()) => set_status(text().host_wifi_forbidden, true),
            Err(error) => crate::status!("[wifi] permission unchanged: {error:#}"),
        }
    });
}

unsafe extern "system" fn handle(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        ICON_EVENT if matches!(lparam.0 as u32, WM_LBUTTONUP | WM_RBUTTONUP) => unsafe { show_menu(window) },
        WM_COMMAND => match wparam.0 & 0xffff {
            COMMAND_NEW_HOME => NEW_HOME.store(true, Ordering::Relaxed),
            COMMAND_QUIT => QUIT.store(true, Ordering::Relaxed),
            COMMAND_WIFI => switch_wifi_permission(),
            _ => {}
        },
        // Signing out or shutting down: leave like any other exit.
        WM_QUERYENDSESSION => {
            QUIT.store(true, Ordering::Relaxed);
            return LRESULT(1);
        }
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    LRESULT(0)
}

unsafe fn open() -> Result<HWND> {
    unsafe {
        let module = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(handle),
            hInstance: module.into(),
            lpszClassName: w!("MestreamHost"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class.lpszClassName,
            w!("Mestream Host"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(module.into()),
            None,
        )?;
        let mut data = icon_data(window);
        data.uFlags = NIF_TIP | NIF_ICON | NIF_MESSAGE;
        data.uCallbackMessage = ICON_EVENT;
        // The program's own icon is resource 1; a build without it gets Windows' plain one.
        data.hIcon = LoadIconW(Some(module.into()), PCWSTR(std::ptr::without_provenance(1))).or_else(|_| LoadIconW(None, IDI_APPLICATION))?;
        if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
            return Err(anyhow!("the icon could not be added"));
        }
        Ok(window)
    }
}

/// Shows the icon until the process ends or `remove` is called. Runs on a thread of its own.
pub fn start() {
    std::thread::spawn(|| unsafe {
        match open() {
            Ok(window) => WINDOW.store(window.0 as isize, Ordering::Release),
            Err(error) => {
                crate::status!("[host] no icon beside the clock: {error:#}");
                return;
            }
        }
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    });
}

/// Takes the icon away; Windows would leave it until the mouse passes over it.
pub fn remove() {
    if let Some(window) = window() {
        // SAFETY: removes the icon added in `open`.
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &icon_data(window)) };
    }
}

/// Says something that needs reading before the program ends.
pub fn alert(message: &str) {
    // SAFETY: both strings live for the call.
    unsafe { MessageBoxW(None, &HSTRING::from(message), w!("Mestream Host"), MB_OK | MB_ICONINFORMATION) };
}
