//! Start with Windows: the `Block` value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
//! No shell, no scheduled task, no elevation: Block starts hidden in the tray with the user's own rights.
use std::io;
use std::path::Path;
use windows_sys::Win32::System::Registry::{RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const VALUE: &str = "Block";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The command stored in the Run value (what Windows will launch), if any.
pub fn autostart_command() -> Option<String> {
    unsafe {
        let mut key: HKEY = std::ptr::null_mut();
        if RegCreateKeyExW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), 0, std::ptr::null(), REG_OPTION_NON_VOLATILE, KEY_READ, std::ptr::null(), &mut key, std::ptr::null_mut()) != 0 {
            return None;
        }
        let (mut ty, mut len) = (0u32, 0u32);
        let name = wide(VALUE);
        let mut out = None;
        if RegQueryValueExW(key, name.as_ptr(), std::ptr::null(), &mut ty, std::ptr::null_mut(), &mut len) == 0 && ty == REG_SZ && len >= 2 {
            let mut buf = vec![0u8; len as usize];
            if RegQueryValueExW(key, name.as_ptr(), std::ptr::null(), &mut ty, buf.as_mut_ptr(), &mut len) == 0 {
                let w: Vec<u16> = buf.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                out = Some(String::from_utf16_lossy(&w).trim_end_matches('\0').to_string());
            }
        }
        RegCloseKey(key);
        out
    }
}

pub fn autostart_enabled() -> bool {
    autostart_command().is_some()
}

/// Turn start-with-Windows on (`"<exe>" --background`) or off.
pub fn set_autostart(enabled: bool, exe: &Path) -> io::Result<()> {
    unsafe {
        let mut key: HKEY = std::ptr::null_mut();
        let rc = RegCreateKeyExW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), 0, std::ptr::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, std::ptr::null(), &mut key, std::ptr::null_mut());
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc as i32));
        }
        let name = wide(VALUE);
        let rc = if enabled {
            let cmd = wide(&format!("\"{}\" --background", exe.display()));
            RegSetValueExW(key, name.as_ptr(), 0, REG_SZ, cmd.as_ptr() as *const u8, (cmd.len() * 2) as u32)
        } else {
            let rc = RegDeleteValueW(key, name.as_ptr());
            if rc == 2 { 0 } else { rc } // ERROR_FILE_NOT_FOUND: already off
        };
        RegCloseKey(key);
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc as i32));
        }
    }
    Ok(())
}
