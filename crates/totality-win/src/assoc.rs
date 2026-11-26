//! "Open with" and Explorer's Details, through the shell's own COM objects:
//! - the apps Windows has registered for a file type (`SHAssocEnumHandlers`), with names and icons,
//! - opening a file with one of them (`IAssocHandler::Invoke`),
//! - Windows' Open with box (`SHOpenWithDialog`), which is also the only way Windows lets a program change
//!   the default app since Windows 10 (the user confirms the choice there),
//! - the Details list Explorer shows for a file (`System.PropList.FullDetails`), already formatted.
//! Every call runs on a short-lived apartment thread of its own, as these objects expect.
use crate::shell::{file_icon_at, Rgba};
use std::ffi::c_void;
use std::path::Path;
use windows_sys::core::{GUID, PWSTR};
use windows_sys::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
use windows_sys::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows_sys::Win32::UI::Shell::PropertiesSystem::{PSFormatForDisplayAlloc, PROPERTYKEY};
use windows_sys::Win32::UI::Shell::{AssocQueryStringW, SHAssocEnumHandlers, SHCreateItemFromParsingName, SHLoadIndirectString, SHOpenWithDialog, OPENASINFO};

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> GUID {
    GUID { data1: d1, data2: d2, data3: d3, data4: d4 }
}
const IID_ISHELLITEM: GUID = guid(0x43826d1e, 0xe718, 0x42ee, [0xbc, 0x55, 0xa1, 0xe2, 0x61, 0xc3, 0x7b, 0xfe]);
const IID_ISHELLITEM2: GUID = guid(0x7e9fb0d3, 0x919f, 0x4307, [0xab, 0x2e, 0x9b, 0x18, 0x60, 0x31, 0x0c, 0x93]);
const IID_IDATAOBJECT: GUID = guid(0x0000010e, 0, 0, [0xc0, 0, 0, 0, 0, 0, 0, 0x46]);
const BHID_DATAOBJECT: GUID = guid(0xb8c0bd9f, 0xed24, 0x455c, [0x83, 0xe6, 0xd5, 0x39, 0x0c, 0x4f, 0xe8, 0xc4]);
const IID_IPROPERTYSTORE: GUID = guid(0x886d8eeb, 0x8cf2, 0x4446, [0x8d, 0x02, 0xcd, 0xba, 0x1d, 0xbd, 0xcf, 0x99]);
const IID_IPROPERTYDESCRIPTIONLIST: GUID = guid(0x1f9fc1d0, 0xc39b, 0x4b26, [0x81, 0x7f, 0x01, 0x19, 0x67, 0xd3, 0x44, 0x0e]);
const IID_IPROPERTYDESCRIPTION: GUID = guid(0x6f79d558, 0x3e96, 0x4549, [0xa1, 0xd1, 0x7d, 0x75, 0xd2, 0x28, 0x88, 0x14]);
const PKEY_PROPLIST_FULLDETAILS: PROPERTYKEY = PROPERTYKEY { fmtid: guid(0xc9944a21, 0xa406, 0x48fe, [0x82, 0x25, 0xae, 0xc7, 0xe2, 0x4c, 0x21, 0x1b]), pid: 2 };

const ASSOC_FILTER_NONE: i32 = 0;
const ASSOC_FILTER_RECOMMENDED: i32 = 1;
const ASSOCSTR_EXECUTABLE: i32 = 2;
const ASSOCSTR_FRIENDLYAPPNAME: i32 = 4;
const OAIF_ALLOW_REGISTRATION: i32 = 0x1;
const OAIF_REGISTER_EXT: i32 = 0x2;
const OAIF_EXEC: i32 = 0x4;
const ERROR_CANCELLED_HR: i32 = 0x800704c7u32 as i32;

type Unused = usize;

#[repr(C)]
struct UnknownVtbl {
    query_interface: Unused,
    add_ref: Unused,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct EnumVtbl {
    base: UnknownVtbl,
    next: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void, *mut u32) -> i32,
}

#[repr(C)]
struct HandlerVtbl {
    base: UnknownVtbl,
    get_name: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> i32,
    get_ui_name: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> i32,
    get_icon_location: unsafe extern "system" fn(*mut c_void, *mut PWSTR, *mut i32) -> i32,
    is_recommended: Unused,
    make_default: Unused,
    invoke: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
}

#[repr(C)]
struct ShellItemVtbl {
    base: UnknownVtbl,
    bind_to_handler: unsafe extern "system" fn(*mut c_void, *mut c_void, *const GUID, *const GUID, *mut *mut c_void) -> i32,
    get_parent: Unused,
    get_display_name: Unused,
    get_attributes: Unused,
    compare: Unused,
    // IShellItem2
    get_property_store: unsafe extern "system" fn(*mut c_void, i32, *const GUID, *mut *mut c_void) -> i32,
    get_property_store_with_create_object: Unused,
    get_property_store_for_keys: Unused,
    get_property_description_list: unsafe extern "system" fn(*mut c_void, *const PROPERTYKEY, *const GUID, *mut *mut c_void) -> i32,
}

#[repr(C)]
struct DescListVtbl {
    base: UnknownVtbl,
    get_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
    get_at: unsafe extern "system" fn(*mut c_void, u32, *const GUID, *mut *mut c_void) -> i32,
}

#[repr(C)]
struct DescVtbl {
    base: UnknownVtbl,
    get_property_key: unsafe extern "system" fn(*mut c_void, *mut PROPERTYKEY) -> i32,
    get_canonical_name: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> i32,
    get_property_type: Unused,
    get_display_name: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> i32,
}

#[repr(C)]
struct StoreVtbl {
    base: UnknownVtbl,
    get_count: Unused,
    get_at: Unused,
    get_value: unsafe extern "system" fn(*mut c_void, *const PROPERTYKEY, *mut PROPVARIANT) -> i32,
}

unsafe fn vt<T>(p: *mut c_void) -> &'static T {
    &**(p as *const *const T)
}

unsafe fn release(p: *mut c_void) {
    if !p.is_null() {
        (vt::<UnknownVtbl>(p).release)(p);
    }
}

/// A CoTaskMem string, read and freed.
unsafe fn take(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
    CoTaskMemFree(p as *const c_void);
    s
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// Runs `f` on a new single-threaded-apartment thread and waits for it.
fn sta<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> Result<R, String> {
    std::thread::spawn(move || {
        let init = unsafe { CoInitializeEx(std::ptr::null(), 0x2) };
        let r = f();
        if init >= 0 {
            unsafe { CoUninitialize() };
        }
        r
    })
    .join()
    .map_err(|_| "the Windows shell call crashed".to_string())
}

/// `.pdf` from `report.pdf` (empty when there is no extension).
pub fn ext_of(name: &str) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => name[i..].to_lowercase(),
        _ => String::new(),
    }
}

/// An app's icon: pixels from an .exe/.dll, or the PNG file a Store app ships.
pub enum AppIcon {
    Rgba(Rgba),
    Png(Vec<u8>),
}

pub struct App {
    /// stable id to pass back to [`open_with`] (the program path, or the Store app's id)
    pub id: String,
    pub name: String,
    pub icon: Option<AppIcon>,
    pub default: bool,
    /// registered, but its program is no longer on this PC
    pub missing: bool,
    /// one Windows suggests for this type (the rest merely can open it)
    pub recommended: bool,
}

unsafe fn handlers(ext: &str, filter: i32) -> Vec<*mut c_void> {
    let mut en: *mut c_void = std::ptr::null_mut();
    let e = wide(ext);
    if SHAssocEnumHandlers(e.as_ptr(), filter, &mut en) < 0 || en.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    loop {
        let mut h: *mut c_void = std::ptr::null_mut();
        let mut got = 0u32;
        if (vt::<EnumVtbl>(en).next)(en, 1, &mut h, &mut got) != 0 || got == 0 || h.is_null() {
            break;
        }
        out.push(h);
        if out.len() >= 40 {
            break;
        }
    }
    release(en);
    out
}

unsafe fn handler_id(h: *mut c_void) -> String {
    let mut p: PWSTR = std::ptr::null_mut();
    if (vt::<HandlerVtbl>(h).get_name)(h, &mut p) < 0 {
        return String::new();
    }
    take(p)
}

unsafe fn handler_icon(h: *mut c_void) -> Option<AppIcon> {
    let mut p: PWSTR = std::ptr::null_mut();
    let mut idx = 0i32;
    if (vt::<HandlerVtbl>(h).get_icon_location)(h, &mut p, &mut idx) < 0 {
        return None;
    }
    let loc = take(p);
    if loc.starts_with('@') {
        // a Store app: "@{Package?ms-resource://...}" resolves to the path of a PNG
        let src = wide(&loc);
        let mut buf = vec![0u16; 1024];
        if SHLoadIndirectString(src.as_ptr(), buf.as_mut_ptr(), buf.len() as u32, std::ptr::null()) < 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]);
        let data = std::fs::read(&path).ok()?;
        return data.starts_with(b"\x89PNG").then_some(AppIcon::Png(data));
    }
    if loc.is_empty() {
        return None;
    }
    // browsers keep the program in a version folder that the next update deletes ("...\Application\137.0\msedge.exe");
    // the launcher one level up has the same icon
    let mut path = std::path::PathBuf::from(&loc);
    if !there(&path) {
        if let (Some(f), Some(up)) = (path.file_name().map(|f| f.to_owned()), path.parent().and_then(Path::parent)) {
            if there(&up.join(&f)) {
                path = up.join(f);
            }
        }
    }
    // app aliases (WindowsApps\...\x.exe) have no icon resources of their own, but the shell knows their icon
    file_icon_at(&path.to_string_lossy(), idx).or_else(|| crate::shell::shell_file_icon(&path, 32)).map(AppIcon::Rgba)
}

/// Also true for app aliases, which are reparse points that `exists()` cannot follow.
fn there(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// The app is still registered but its program is gone (uninstalled, or a broken update): opening with it fails.
unsafe fn handler_missing(h: *mut c_void, id: &str) -> bool {
    let mut p: PWSTR = std::ptr::null_mut();
    let mut idx = 0i32;
    let loc = if (vt::<HandlerVtbl>(h).get_icon_location)(h, &mut p, &mut idx) >= 0 { take(p) } else { String::new() };
    let program = if Path::new(id).is_absolute() { id.to_string() } else { loc };
    let path = Path::new(&program);
    if !path.is_absolute() || program.starts_with('@') {
        return false; // a Store app; Windows keeps those working itself
    }
    let launcher = path.file_name().zip(path.parent().and_then(Path::parent)).map(|(f, up)| up.join(f));
    !there(path) && !launcher.is_some_and(|l| there(&l))
}

fn assoc_string(ext: &str, what: i32) -> String {
    let e = wide(ext);
    let mut buf = vec![0u16; 1024];
    let mut n = buf.len() as u32;
    let hr = unsafe { AssocQueryStringW(0, what, e.as_ptr(), std::ptr::null(), buf.as_mut_ptr(), &mut n) };
    if hr < 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)])
}

/// (name, program) of the app that opens this file type now; empty when none is set (Windows then names its
/// own "Pick an app" box, OpenWith.exe).
fn default_of(ext: &str) -> (String, String) {
    let exe = assoc_string(ext, ASSOCSTR_EXECUTABLE);
    if exe.to_lowercase().ends_with("\\openwith.exe") {
        return (String::new(), String::new());
    }
    (assoc_string(ext, ASSOCSTR_FRIENDLYAPPNAME), exe)
}

/// The name of the app that opens this file type now ("" when none is set).
pub fn default_app_name(ext: &str) -> String {
    if ext.is_empty() {
        return String::new();
    }
    let ext = ext.to_string();
    sta(move || default_of(&ext).0).unwrap_or_default()
}

/// The apps Windows suggests for this file type (`.pdf`), the default one first. Like Explorer's Open with
/// sub-menu: the recommended ones; all registered ones when `all` or when none is recommended.
pub fn apps_for(ext: &str, all: bool) -> Vec<App> {
    if ext.is_empty() {
        return Vec::new();
    }
    let ext = ext.to_string();
    sta(move || unsafe {
        let (def_name, def_exe) = default_of(&ext);
        let (def_name, def_exe) = (def_name.to_lowercase(), def_exe.to_lowercase());
        let mut hs = handlers(&ext, ASSOC_FILTER_RECOMMENDED);
        let rec_n = hs.len();
        if all || hs.is_empty() {
            hs.extend(handlers(&ext, ASSOC_FILTER_NONE));
        }
        let mut out: Vec<App> = Vec::new();
        for (i, h) in hs.into_iter().enumerate() {
            let id = handler_id(h);
            let mut p: PWSTR = std::ptr::null_mut();
            let name = if (vt::<HandlerVtbl>(h).get_ui_name)(h, &mut p) >= 0 { take(p) } else { String::new() };
            if !id.is_empty() && !name.is_empty() && !out.iter().any(|a| a.id == id) {
                let lid = id.to_lowercase();
                let default = (!def_exe.is_empty() && lid == def_exe) || (!def_name.is_empty() && name.to_lowercase() == def_name);
                out.push(App { icon: handler_icon(h), missing: handler_missing(h, &id), recommended: i < rec_n, id, name, default });
            }
            release(h);
        }
        // only one can be the default (two entries may share a name)
        if let Some(i) = out.iter().position(|a| a.default) {
            for a in out.iter_mut().skip(i + 1) {
                a.default = false;
            }
            let d = out.remove(i);
            out.insert(0, d);
        }
        out
    })
    .unwrap_or_default()
}

/// Open `file` with the app `id` from [`apps_for`].
pub fn open_with(file: &Path, id: &str) -> Result<(), String> {
    let (file, id) = (file.to_path_buf(), id.to_string());
    sta(move || unsafe {
        let ext = ext_of(&file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        let mut hs = handlers(&ext, ASSOC_FILTER_RECOMMENDED);
        hs.extend(handlers(&ext, ASSOC_FILTER_NONE));
        let mut found: *mut c_void = std::ptr::null_mut();
        for h in hs {
            if found.is_null() && handler_id(h) == id {
                found = h;
            } else {
                release(h);
            }
        }
        if found.is_null() {
            return Err("That app is no longer registered for this file type.".to_string());
        }
        let r = invoke(found, &file);
        release(found);
        r
    })?
}

unsafe fn invoke(h: *mut c_void, file: &Path) -> Result<(), String> {
    let w = wide_path(file);
    let mut item: *mut c_void = std::ptr::null_mut();
    if SHCreateItemFromParsingName(w.as_ptr(), std::ptr::null_mut(), &IID_ISHELLITEM, &mut item) < 0 || item.is_null() {
        return Err("Windows could not find the file to open.".to_string());
    }
    let mut data: *mut c_void = std::ptr::null_mut();
    let hr = (vt::<ShellItemVtbl>(item).bind_to_handler)(item, std::ptr::null_mut(), &BHID_DATAOBJECT, &IID_IDATAOBJECT, &mut data);
    release(item);
    if hr < 0 || data.is_null() {
        return Err(format!("Windows could not prepare the file (0x{:08x}).", hr as u32));
    }
    let hr = (vt::<HandlerVtbl>(h).invoke)(h, data);
    release(data);
    if hr < 0 {
        return Err(format!("The app did not start (0x{:08x}).", hr as u32));
    }
    Ok(())
}

/// Windows' Open with box over `owner`. `set_default`: only choose the app for this file type (the "always"
/// box is ticked, the file is not opened); otherwise pick an app and open the file with it.
/// Returns false when the user cancelled.
pub fn open_with_dialog(file: &Path, owner: isize, set_default: bool) -> Result<bool, String> {
    let file = file.to_path_buf();
    let ext = ext_of(&file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let before = if set_default { default_app_name(&ext) } else { String::new() };
    let shown = sta(move || unsafe {
        let w = wide_path(&file);
        // Not OAIF_FORCE_REGISTRATION: with it Windows only says "change it in Settings" for protected types
        // (.pdf). Without it the box has the usual "Always use this app" box, and Windows' own code writes the choice.
        let flags = if set_default { OAIF_ALLOW_REGISTRATION | OAIF_REGISTER_EXT } else { OAIF_ALLOW_REGISTRATION | OAIF_REGISTER_EXT | OAIF_EXEC };
        let info = OPENASINFO { pcszFile: w.as_ptr(), pcszClass: std::ptr::null(), oaifInFlags: flags };
        match SHOpenWithDialog(owner as _, &info) {
            hr if hr >= 0 => Ok(true),
            ERROR_CANCELLED_HR => Ok(false),
            hr => Err(format!("Windows could not show the Open with box (0x{:08x}).", hr as u32)),
        }
    })??;
    // when only the default is wanted, "done" means it really changed
    Ok(if set_default { shown && default_app_name(&ext) != before } else { shown })
}

/// One row of Explorer's Details: a heading ("Description", "Origin"...) or a property and its value.
pub struct Detail {
    pub heading: bool,
    pub label: String,
    pub value: String,
}

/// The Details Explorer shows for this file or folder, in its order, values formatted the Windows way.
pub fn details(path: &Path) -> Vec<Detail> {
    let path = path.to_path_buf();
    sta(move || unsafe {
        let w = wide_path(&path);
        let mut item: *mut c_void = std::ptr::null_mut();
        if SHCreateItemFromParsingName(w.as_ptr(), std::ptr::null_mut(), &IID_ISHELLITEM2, &mut item) < 0 || item.is_null() {
            return Vec::new();
        }
        let iv = vt::<ShellItemVtbl>(item);
        let mut list: *mut c_void = std::ptr::null_mut();
        let mut store: *mut c_void = std::ptr::null_mut();
        let mut out = Vec::new();
        if (iv.get_property_description_list)(item, &PKEY_PROPLIST_FULLDETAILS, &IID_IPROPERTYDESCRIPTIONLIST, &mut list) >= 0
            && !list.is_null()
            && ((iv.get_property_store)(item, 0, &IID_IPROPERTYSTORE, &mut store) >= 0 || (iv.get_property_store)(item, 0x40, &IID_IPROPERTYSTORE, &mut store) >= 0)
            && !store.is_null()
        {
            let lv = vt::<DescListVtbl>(list);
            let mut n = 0u32;
            (lv.get_count)(list, &mut n);
            for i in 0..n.min(200) {
                let mut d: *mut c_void = std::ptr::null_mut();
                if (lv.get_at)(list, i, &IID_IPROPERTYDESCRIPTION, &mut d) < 0 || d.is_null() {
                    continue;
                }
                let dv = vt::<DescVtbl>(d);
                let mut key: PROPERTYKEY = std::mem::zeroed();
                let mut p: PWSTR = std::ptr::null_mut();
                let canon = if (dv.get_canonical_name)(d, &mut p) >= 0 { take(p) } else { String::new() };
                let mut p: PWSTR = std::ptr::null_mut();
                let label = if (dv.get_display_name)(d, &mut p) >= 0 { take(p) } else { String::new() };
                if canon.starts_with("System.PropGroup.") {
                    if !label.is_empty() {
                        out.push(Detail { heading: true, label, value: String::new() });
                    }
                } else if !label.is_empty() && (dv.get_property_key)(d, &mut key) >= 0 {
                    let mut pv: PROPVARIANT = std::mem::zeroed();
                    if (vt::<StoreVtbl>(store).get_value)(store, &key, &mut pv) >= 0 {
                        if pv.Anonymous.Anonymous.vt != 0 {
                            let mut s: PWSTR = std::ptr::null_mut();
                            if PSFormatForDisplayAlloc(&key, &pv, 0, &mut s) >= 0 {
                                let value = take(s);
                                // drop the invisible direction marks Windows puts around dates
                                let value: String = value.chars().filter(|c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}' | '\u{202c}')).collect();
                                if !value.trim().is_empty() {
                                    out.push(Detail { heading: false, label, value });
                                }
                            }
                        }
                        PropVariantClear(&mut pv);
                    }
                }
                release(d);
            }
        }
        release(store);
        release(list);
        release(item);
        // headings with nothing under them go
        let mut keep: Vec<Detail> = Vec::new();
        for d in out {
            if d.heading && keep.last().is_some_and(|l| l.heading) {
                keep.pop();
            }
            keep.push(d);
        }
        if keep.last().is_some_and(|l| l.heading) {
            keep.pop();
        }
        keep
    })
    .unwrap_or_default()
}

/// Bytes the file takes on its drive (compression and sparse files counted, rounded up to whole clusters).
pub fn size_on_disk(path: &Path) -> Option<u64> {
    use windows_sys::Win32::Storage::FileSystem::{GetCompressedFileSizeW, GetDiskFreeSpaceW};
    let w = wide_path(path);
    let mut hi = 0u32;
    let lo = unsafe { GetCompressedFileSizeW(w.as_ptr(), &mut hi) };
    if lo == u32::MAX && std::io::Error::last_os_error().raw_os_error().unwrap_or(0) != 0 {
        return None;
    }
    let size = (hi as u64) << 32 | lo as u64;
    let root: std::path::PathBuf = path.components().take(2).collect();
    let r = wide_path(&root);
    let (mut spc, mut bps, mut free, mut total) = (0u32, 0u32, 0u32, 0u32);
    let cluster = if unsafe { GetDiskFreeSpaceW(r.as_ptr(), &mut spc, &mut bps, &mut free, &mut total) } != 0 { spc as u64 * bps as u64 } else { 0 };
    Some(if cluster > 0 { size.div_ceil(cluster) * cluster } else { size })
}

/// Set or clear Read-only and Hidden, keeping the other attributes.
pub fn set_attributes(path: &Path, readonly: bool, hidden: bool) -> std::io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY};
    let cur = std::fs::metadata(path)?.file_attributes();
    let mut a = cur & !(FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_NORMAL);
    if readonly {
        a |= FILE_ATTRIBUTE_READONLY;
    }
    if hidden {
        a |= FILE_ATTRIBUTE_HIDDEN;
    }
    if a & !0x10 == 0 && cur & 0x10 == 0 {
        a = FILE_ATTRIBUTE_NORMAL; // a plain file with no attributes left
    }
    let w = wide_path(path);
    if unsafe { SetFileAttributesW(w.as_ptr(), a) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}
