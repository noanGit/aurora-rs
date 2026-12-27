//! Small platform integration helpers shared across the app.

/// Open a URL or local path with the user's default external application.
pub fn open_external(target: &str) {
    let target = target.trim();
    if target.is_empty() {
        return;
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let is_url = target.starts_with("http://")
            || target.starts_with("https://")
            || target.starts_with("file://");
        let mut cmd = if is_url {
            let mut c = Command::new("rundll32.exe");
            c.args(["url.dll,FileProtocolHandler", target]);
            c
        } else {
            let mut c = Command::new("explorer.exe");
            c.arg(target);
            c
        };
        let _ = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }

    #[cfg(not(target_os = "windows"))]
    {
        use std::process::{Command, Stdio};
        let _ = Command::new("xdg-open")
            .arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[cfg(target_os = "windows")]
static LAST_WINDOW_SIZE: AtomicU64 = AtomicU64::new(0);
#[cfg(target_os = "windows")]
static IN_SIZE_MOVE: AtomicBool = AtomicBool::new(false);

/// Keep native window moves from turning into a repaint storm on Windows.
///
/// winit reports every `WM_WINDOWPOSCHANGED` with a new position as
/// `WindowEvent::Moved`, and egui-winit marks that event as needing a repaint.
/// During a titlebar drag Windows also sends `WM_MOUSEMOVE` (reported as
/// `CursorMoved`, also repaint-worthy) for every mouse sample. Eframe then
/// re-renders the full UI and blocks presenting a frame inside the OS move
/// loop, making the window trail the cursor. During a move let the default
/// window procedure move the existing frame and skip those winit
/// notifications; resizes and DPI/state changes still go through.
#[cfg(target_os = "windows")]
pub fn skip_move_repaints(hwnd: isize) {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, WINDOWPOS, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_MOUSEMOVE,
        WM_WINDOWPOSCHANGED,
    };

    unsafe extern "system" fn subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        match msg {
            WM_ENTERSIZEMOVE => {
                IN_SIZE_MOVE.store(true, Ordering::Relaxed);
            }
            WM_EXITSIZEMOVE => {
                IN_SIZE_MOVE.store(false, Ordering::Relaxed);
            }
            WM_MOUSEMOVE if IN_SIZE_MOVE.load(Ordering::Relaxed) => {
                // Cursor moves inside the modal move loop are irrelevant to the
                // captured window content; winit would report CursorMoved and
                // trigger a repaint on every mouse sample.
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            WM_WINDOWPOSCHANGED if lparam != 0 => {
                let pos = unsafe { &*(lparam as *const WINDOWPOS) };
                let size = ((pos.cx.max(0) as u64) << 32)
                    | (pos.cy.max(0) as u64 & 0xffff_ffff);
                let previous = LAST_WINDOW_SIZE.load(Ordering::Relaxed);
                if size != 0 && size == previous {
                    return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
                }
                if size != 0 {
                    LAST_WINDOW_SIZE.store(size, Ordering::Relaxed);
                }
            }
            _ => {}
        }
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    unsafe {
        SetWindowSubclass(hwnd as HWND, Some(subclass_proc), 0x4155_524f, 0);
    }
}
