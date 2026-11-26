//! Capture a shortcut the person presses, for the "search hotkey" setting. The web page cannot do this for every
//! combination: Windows and the browser engine handle some themselves (Alt+Space opens the window menu) and the page
//! never sees them. So the keys are read from Windows' raw keyboard input instead, through a hidden window that only
//! exists while waiting. (A low-level keyboard hook was tried first: it saw nothing while Totality's own window was the
//! active one, which is exactly when the setting is used.)
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::UI::Input::{GetRawInputData, RegisterRawInputDevices, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RIDEV_INPUTSINK, RIDEV_REMOVE, RID_INPUT, RIM_TYPEKEYBOARD};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer, PostQuitMessage, RegisterClassW, SetTimer, TranslateMessage, HWND_MESSAGE, MSG, WM_TIMER, WNDCLASSW,
};

const WM_INPUT: u32 = 0x00FF;

static RESULT: Mutex<Option<Option<String>>> = Mutex::new(None);
/// Modifiers held: bit 0 Ctrl, 1 Alt, 2 Shift, 3 Win.
static HELD: AtomicU8 = AtomicU8::new(0);

fn down(vk: i32) -> bool {
    unsafe { GetAsyncKeyState(vk) as u16 & 0x8000 != 0 }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The name the shortcut plugin understands for a virtual-key code, `None` for keys that cannot be a hotkey.
fn key_name(vk: u32) -> Option<String> {
    Some(match vk {
        0x41..=0x5A | 0x30..=0x39 => (vk as u8 as char).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x20 => "Space".into(),
        0x0D => "Enter".into(),
        0x09 => "Tab".into(),
        0x08 => "Backspace".into(),
        0x2E => "Delete".into(),
        0x2D => "Insert".into(),
        0x24 => "Home".into(),
        0x23 => "End".into(),
        0x21 => "PageUp".into(),
        0x22 => "PageDown".into(),
        0x26 => "ArrowUp".into(),
        0x28 => "ArrowDown".into(),
        0x25 => "ArrowLeft".into(),
        0x27 => "ArrowRight".into(),
        _ => return None,
    })
}

fn mod_bit(vk: u32) -> u8 {
    match vk {
        0x11 | 0xA2 | 0xA3 => 1,
        0x12 | 0xA4 | 0xA5 => 2,
        0x10 | 0xA0 | 0xA1 => 4,
        0x5B | 0x5C => 8,
        _ => 0,
    }
}

/// One key event. Returns true when the capture is finished.
fn on_key(vk: u32, is_down: bool) -> bool {
    if !is_down {
        HELD.fetch_and(!mod_bit(vk), Ordering::SeqCst);
        return false;
    }
    if mod_bit(vk) != 0 {
        HELD.fetch_or(mod_bit(vk), Ordering::SeqCst);
        return false;
    }
    let held = HELD.load(Ordering::SeqCst);
    let mods: Vec<&str> = [(held & 1 != 0, "Ctrl"), (held & 2 != 0, "Alt"), (held & 4 != 0, "Shift"), (held & 8 != 0, "Super")].into_iter().filter(|m| m.0).map(|m| m.1).collect();
    if vk == 0x1B && mods.is_empty() {
        *RESULT.lock().unwrap() = Some(None); // Escape cancels
        return true;
    }
    if let Some(k) = key_name(vk) {
        if !mods.is_empty() {
            *RESULT.lock().unwrap() = Some(Some(format!("{}+{}", mods.join("+"), k)));
            return true;
        }
    }
    false
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_INPUT {
        let mut raw: RAWINPUT = std::mem::zeroed();
        let mut size = std::mem::size_of::<RAWINPUT>() as u32;
        let got = GetRawInputData(l as _, RID_INPUT, &mut raw as *mut _ as *mut _, &mut size, std::mem::size_of::<RAWINPUTHEADER>() as u32);
        if got != u32::MAX && raw.header.dwType == RIM_TYPEKEYBOARD {
            let k = raw.data.keyboard;
            if on_key(k.VKey as u32, k.Flags & 1 == 0) {
                PostQuitMessage(0);
            }
        }
    }
    DefWindowProcW(h, msg, w, l)
}

/// Wait (up to `secs`) for a modifier + key press and return it as `Ctrl+Alt+Space` text. `None` when Escape was
/// pressed, nothing came in time or the input could not be opened. Blocks, so call it off the UI thread.
pub fn capture(secs: u32) -> Option<String> {
    std::thread::spawn(move || capture_here(secs)).join().ok().flatten()
}

fn capture_here(secs: u32) -> Option<String> {
    *RESULT.lock().unwrap() = None;
    // keys already held when the capture starts (the person may have Ctrl down already)
    let now = (down(0x11) as u8) | (down(0x12) as u8) << 1 | (down(0x10) as u8) << 2 | ((down(0x5B) || down(0x5C)) as u8) << 3;
    HELD.store(now, Ordering::SeqCst);
    unsafe {
        let inst = GetModuleHandleW(std::ptr::null());
        let class = wide("BlockHotkeyCapture");
        let wc = WNDCLASSW { style: 0, lpfnWndProc: Some(wndproc), cbClsExtra: 0, cbWndExtra: 0, hInstance: inst, hIcon: std::ptr::null_mut(), hCursor: std::ptr::null_mut(), hbrBackground: std::ptr::null_mut(), lpszMenuName: std::ptr::null(), lpszClassName: class.as_ptr() };
        RegisterClassW(&wc); // fails harmlessly when it already exists
        let win = CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), inst, std::ptr::null());
        if win.is_null() {
            return None;
        }
        // every keyboard, also while another window (or this program's own) is the active one
        let dev = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 6, dwFlags: RIDEV_INPUTSINK, hwndTarget: win };
        if RegisterRawInputDevices(&dev, 1, std::mem::size_of::<RAWINPUTDEVICE>() as u32) == 0 {
            DestroyWindow(win);
            return None;
        }
        let timer = SetTimer(std::ptr::null_mut(), 0, secs * 1000, None);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if msg.message == WM_TIMER {
                break;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        KillTimer(std::ptr::null_mut(), timer);
        let off = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 6, dwFlags: RIDEV_REMOVE, hwndTarget: std::ptr::null_mut() };
        RegisterRawInputDevices(&off, 1, std::mem::size_of::<RAWINPUTDEVICE>() as u32);
        DestroyWindow(win);
    }
    RESULT.lock().unwrap().take().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYEVENTF_KEYUP};

    fn press(keys: &'static [u8]) -> Option<String> {
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(600));
            unsafe {
                for k in keys {
                    keybd_event(*k, 0, 0, 0);
                }
                for k in keys.iter().rev() {
                    keybd_event(*k, 0, KEYEVENTF_KEYUP, 0);
                }
            }
        });
        let got = capture(5);
        t.join().unwrap();
        got
    }

    #[test]
    fn combinations_are_captured() {
        // not Alt+Space or Ctrl+Alt+Space: a running Totality may own those, and Windows gives an owned hotkey only to its owner
        assert_eq!(press(&[0x12, 0x10, 0x20]).as_deref(), Some("Alt+Shift+Space"));
        assert_eq!(press(&[0xA2, 0xA4, 0x7B]).as_deref(), Some("Ctrl+Alt+F12"));
        assert_eq!(press(&[0x10, 0x11, 0x46]).as_deref(), Some("Ctrl+Shift+F"));
    }

    #[test]
    fn keys_get_the_names_the_plugin_expects() {
        assert_eq!(key_name(0x20).as_deref(), Some("Space"));
        assert_eq!(key_name(0x41).as_deref(), Some("A"));
        assert_eq!(key_name(0x70).as_deref(), Some("F1"));
        assert_eq!(key_name(0x87).as_deref(), Some("F24"));
        assert_eq!(key_name(0x10), None); // Shift alone is not a key
    }
}
