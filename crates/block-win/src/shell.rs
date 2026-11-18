//! Explorer's own thumbnails and file-type icons, through `IShellItemImageFactory` (so HEIC, PDF, video,
//! Office files... look exactly like in Explorer, with whatever codecs this PC has installed).
//! No process is spawned; COM is called directly. Everything here needs a real file path.
use std::cell::Cell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::SIZE;
use windows_sys::Win32::Graphics::Gdi::{DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP};
use windows_sys::Win32::System::Com::{CoCreateInstance, CoInitializeEx};
use windows_sys::Win32::UI::Shell::SHCreateItemFromParsingName;

const IID_FACTORY: GUID = GUID { data1: 0xbcc18b79, data2: 0xba16, data3: 0x442f, data4: [0x80, 0xc4, 0x8a, 0x59, 0xc3, 0x0c, 0x46, 0x3b] };
const ICON_ONLY: i32 = 0x4;
const THUMBNAIL_ONLY: i32 = 0x8;

#[repr(C)]
struct FactoryVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_image: unsafe extern "system" fn(*mut c_void, SIZE, i32, *mut HBITMAP) -> i32,
}

/// Straight (not premultiplied) RGBA, rows top to bottom.
pub struct Rgba {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

thread_local! {
    static COM_READY: Cell<bool> = const { Cell::new(false) };
}

fn com() {
    COM_READY.with(|c| {
        if !c.get() {
            // apartment-threaded, as shell thumbnail handlers expect; S_FALSE / RPC_E_CHANGED_MODE are fine
            unsafe { CoInitializeEx(std::ptr::null(), 0x2) };
            c.set(true);
        }
    });
}

fn shell_image(path: &Path, px: u32, flags: i32) -> Option<Rgba> {
    com();
    let wide: Vec<u16> = path.as_os_str().encode_wide_nul();
    unsafe {
        let mut item: *mut c_void = std::ptr::null_mut();
        if SHCreateItemFromParsingName(wide.as_ptr(), std::ptr::null_mut(), &IID_FACTORY, &mut item) < 0 || item.is_null() {
            return None;
        }
        image_from_factory_item(item, px, flags)
    }
}

/// The shared tail of [`shell_image`] and the Recycle Bin's own thumbnail lookup: both end up with an
/// `IShellItemImageFactory` item (one from a real path, the other from a bin item's PIDL) and read it the same way.
unsafe fn image_from_factory_item(item: *mut c_void, px: u32, flags: i32) -> Option<Rgba> {
    let vtbl = *(item as *const *const FactoryVtbl);
    let mut hbm: HBITMAP = std::ptr::null_mut();
    let hr = ((*vtbl).get_image)(item, SIZE { cx: px as i32, cy: px as i32 }, flags, &mut hbm);
    let out = if hr >= 0 && !hbm.is_null() { bitmap_rgba(hbm) } else { None };
    if !hbm.is_null() {
        DeleteObject(hbm);
    }
    ((*vtbl).release)(item);
    out
}

trait WideNul {
    fn encode_wide_nul(&self) -> Vec<u16>;
}
impl WideNul for std::ffi::OsStr {
    fn encode_wide_nul(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().chain(std::iter::once(0)).collect()
    }
}

unsafe fn bitmap_rgba(hbm: HBITMAP) -> Option<Rgba> {
    let mut bm: BITMAP = std::mem::zeroed();
    if GetObjectW(hbm, std::mem::size_of::<BITMAP>() as i32, &mut bm as *mut _ as *mut c_void) == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
        return None;
    }
    let (w, h) = (bm.bmWidth as usize, bm.bmHeight as usize);
    let mut info: BITMAPINFO = std::mem::zeroed();
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        biHeight: -(h as i32), // top-down
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        ..std::mem::zeroed()
    };
    let mut data = vec![0u8; w * h * 4];
    let dc = GetDC(std::ptr::null_mut());
    let lines = GetDIBits(dc, hbm, 0, h as u32, data.as_mut_ptr() as *mut c_void, &mut info, DIB_RGB_COLORS);
    ReleaseDC(std::ptr::null_mut(), dc);
    if lines == 0 {
        return None;
    }
    // BGRA premultiplied -> RGBA straight. A bitmap without any alpha is opaque.
    let any_alpha = data.chunks_exact(4).any(|p| p[3] != 0);
    for p in data.chunks_exact_mut(4) {
        let (b, g, r, a) = (p[0], p[1], p[2], p[3]);
        if !any_alpha {
            p.copy_from_slice(&[r, g, b, 255]);
        } else if a == 0 || a == 255 {
            p.copy_from_slice(&[r, g, b, a]);
        } else {
            let un = |c: u8| ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
            p.copy_from_slice(&[un(r), un(g), un(b), a]);
        }
    }
    Some(Rgba { w: w as u32, h: h as u32, data })
}

/// The thumbnail Explorer would show for this file (`None` when it has no thumbnail handler / codec).
pub fn shell_thumbnail(path: &Path, px: u32) -> Option<Rgba> {
    shell_image(path, px, THUMBNAIL_ONLY)
}

/// The icon Explorer shows for this very file (an app's own icon for an .exe).
pub fn shell_file_icon(path: &Path, px: u32) -> Option<Rgba> {
    shell_image(path, px, ICON_ONLY)
}

/// The file-type icon Explorer shows for files with this extension (an empty placeholder file is used to ask).
pub fn shell_icon(ext: &str, px: u32) -> Option<Rgba> {
    let ext: String = ext.chars().filter(char::is_ascii_alphanumeric).take(12).collect();
    if ext.is_empty() {
        return None;
    }
    let dir: PathBuf = std::env::temp_dir().join("block-icons");
    std::fs::create_dir_all(&dir).ok()?;
    let p = dir.join(format!("x.{ext}"));
    if !p.exists() {
        std::fs::write(&p, b"").ok()?;
    }
    shell_image(&p, px, ICON_ONLY)
}

/// ShellExecute a verb on a file: "open" (default app), "openas" (the Open with dialog), "properties".
pub fn execute(verb: &str, file: &str, params: Option<&str>) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    let w = |s: &str| -> Vec<u16> { std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect() };
    let (v, f, p) = (w(verb), w(file), params.map(w));
    let r = unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            std::ptr::null_mut(),
            v.as_ptr(),
            f.as_ptr(),
            p.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
            std::ptr::null(),
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    };
    if (r as isize) <= 32 {
        Err(format!("Windows could not {verb} this file (code {})", r as isize))
    } else {
        Ok(())
    }
}

/// Show a file selected in an Explorer window.
pub fn reveal(path: &str) -> Result<(), String> {
    execute("open", "explorer.exe", Some(&format!("/select,\"{path}\"")))
}

/// (item count, total bytes) across every drive's Recycle Bin, or `None` if Windows won't say.
pub fn recycle_bin_status() -> Option<(u64, u64)> {
    use windows_sys::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};
    let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, i64Size: 0, i64NumItems: 0 };
    // a null root asks for every drive's bin combined, not just one
    if unsafe { SHQueryRecycleBinW(std::ptr::null(), &mut info) } < 0 {
        return None;
    }
    Some((info.i64NumItems.max(0) as u64, info.i64Size.max(0) as u64))
}

/// Open Explorer's own Recycle Bin window (an escape hatch alongside Block's own list, below).
pub fn open_recycle_bin() -> Result<(), String> {
    execute("open", "shell:RecycleBinFolder", None)
}

// -- Recycle Bin: Block's own list, no Explorer hand-off --------------------------------------------------
// The bin's children are virtual PIDLs, not real paths, so they're read and acted on through COM. A listing
// is read fresh each time rather than kept open between calls; (name, original location, deleted time) is
// enough to find the same item again a moment later, for a restore or a permanent delete.
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Variant::{VariantClear, VARIANT};
use windows_sys::Win32::UI::Shell::Common::STRRET;
use windows_sys::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
use windows_sys::Win32::UI::Shell::{SHCreateItemFromIDList, SHGetDesktopFolder, SHGetSpecialFolderLocation, ILCombine, CSIDL_BITBUCKET, SHGDN_NORMAL};

const PSGUID_DISPLACED: GUID = GUID { data1: 0x9b174b33, data2: 0x40ff, data3: 0x11d2, data4: [0xa2, 0x7e, 0x00, 0xc0, 0x4f, 0xc3, 0x08, 0x71] };
const PKEY_DISPLACED_FROM: PROPERTYKEY = PROPERTYKEY { fmtid: PSGUID_DISPLACED, pid: 2 };
const PKEY_DISPLACED_DATE: PROPERTYKEY = PROPERTYKEY { fmtid: PSGUID_DISPLACED, pid: 3 };
const SFGAO_FOLDER: u32 = 0x2000_0000;
const SHCONTF_ALL: u32 = 0x20 | 0x40 | 0x80; // FOLDERS | NONFOLDERS | INCLUDEHIDDEN

/// IShellFolder, with EnumObjects, GetAttributesOf and GetDisplayNameOf typed too (the context-menu code
/// above never calls those, so its own `SfVtbl` leaves them as opaque slots; same memory layout, more of it read).
#[repr(C)]
struct SfVtbl2 {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    parse_display_name: usize,
    enum_objects: unsafe extern "system" fn(*mut c_void, HWND, u32, *mut *mut c_void) -> i32,
    bind_to_object: unsafe extern "system" fn(*mut c_void, *const ITEMIDLIST, *mut c_void, *const GUID, *mut *mut c_void) -> i32,
    bind_to_storage: usize,
    compare_ids: usize,
    create_view_object: usize,
    get_attributes_of: unsafe extern "system" fn(*mut c_void, u32, *const *const ITEMIDLIST, *mut u32) -> i32,
    get_ui_object_of: unsafe extern "system" fn(*mut c_void, HWND, u32, *const *const ITEMIDLIST, *const GUID, *mut u32, *mut *mut c_void) -> i32,
    get_display_name_of: unsafe extern "system" fn(*mut c_void, *const ITEMIDLIST, u32, *mut STRRET) -> i32,
}

/// IShellFolder2: same head as `SfVtbl2`, plus `GetDetailsEx` a few slots further along — the one route that
/// actually hands back the Recycle Bin's own "original location" / "date deleted" columns (IShellItem2's
/// generic property store comes back ERROR_NOT_FOUND for them; this is the older, column-provider-backed API
/// Explorer itself uses to paint those exact columns).
#[repr(C)]
struct Sf2Vtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    parse_display_name: usize,
    enum_objects: usize,
    bind_to_object: usize,
    bind_to_storage: usize,
    compare_ids: usize,
    create_view_object: usize,
    get_attributes_of: usize,
    get_ui_object_of: usize,
    get_display_name_of: usize,
    set_name_of: usize,
    get_default_search_guid: usize,
    enum_searches: usize,
    get_default_column: usize,
    get_default_column_state: usize,
    get_details_ex: unsafe extern "system" fn(*mut c_void, *const ITEMIDLIST, *const PROPERTYKEY, *mut VARIANT) -> i32,
}

#[repr(C)]
struct EnumVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    next: unsafe extern "system" fn(*mut c_void, u32, *mut *mut ITEMIDLIST, *mut u32) -> i32,
}

/// One item sitting in the Recycle Bin.
pub struct BinItem {
    pub name: String,
    /// the folder it was deleted from (Explorer's own "Original location" column); empty if Windows won't say
    pub original: String,
    /// when it was deleted, ms since the Unix epoch
    pub deleted: Option<i64>,
    pub is_dir: bool,
}

unsafe fn widestr_to_string(p: windows_sys::core::PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *p.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
}

fn ole_date_to_unix_ms(date: f64) -> i64 {
    ((date - 25569.0) * 86_400_000.0) as i64 // OLE date: days since 1899-12-30 -> ms since 1970-01-01
}

unsafe fn display_name(sf: *mut c_void, pidl: *const ITEMIDLIST) -> String {
    let vt = *(sf as *const *const SfVtbl2);
    let mut sr: STRRET = std::mem::zeroed();
    if ((*vt).get_display_name_of)(sf, pidl, SHGDN_NORMAL, &mut sr) < 0 {
        return String::new();
    }
    match sr.uType {
        2 => {
            let bytes = &sr.Anonymous.cStr;
            let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
            String::from_utf8_lossy(&bytes[..len]).into_owned()
        }
        _ => {
            let p = sr.Anonymous.pOleStr;
            let s = widestr_to_string(p);
            CoTaskMemFree(p as *const c_void);
            s
        }
    }
}

/// Original location + delete time, through `IShellFolder2::GetDetailsEx` — the column-provider route
/// Explorer itself uses to paint those exact columns (best-effort: left blank if Windows won't say, which
/// still leaves the item itself listed).
unsafe fn details_ex(bin_sf: *mut c_void, pidl: *const ITEMIDLIST, key: &PROPERTYKEY) -> Option<VARIANT> {
    let vt = *(bin_sf as *const *const Sf2Vtbl);
    let mut v: VARIANT = std::mem::zeroed();
    (((*vt).get_details_ex)(bin_sf, pidl, key, &mut v) >= 0).then_some(v)
}

unsafe fn bin_props(bin_sf: *mut c_void, pidl: *const ITEMIDLIST) -> (String, Option<i64>) {
    let mut original = String::new();
    if let Some(mut v) = details_ex(bin_sf, pidl, &PKEY_DISPLACED_FROM) {
        let u = v.Anonymous.Anonymous;
        if matches!(u.vt, 8 | 31) {
            original = widestr_to_string(u.Anonymous.bstrVal as *mut u16); // VT_BSTR or VT_LPWSTR: both a plain wide string here
        }
        VariantClear(&mut v);
    }
    let mut deleted = None;
    if let Some(mut v) = details_ex(bin_sf, pidl, &PKEY_DISPLACED_DATE) {
        let u = v.Anonymous.Anonymous;
        deleted = match u.vt {
            7 => Some(ole_date_to_unix_ms(u.Anonymous.date)),                               // VT_DATE
            64 => Some((u.Anonymous.llVal as u64 / 10_000) as i64 - 11_644_473_600_000), // VT_FILETIME
            _ => None,
        };
        VariantClear(&mut v);
    }
    (original, deleted)
}

unsafe fn bin_folder() -> Option<*mut c_void> {
    com();
    let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
    if SHGetSpecialFolderLocation(std::ptr::null_mut(), CSIDL_BITBUCKET as i32, &mut pidl) < 0 || pidl.is_null() {
        return None;
    }
    let mut desktop: *mut c_void = std::ptr::null_mut();
    SHGetDesktopFolder(&mut desktop);
    let mut bin_sf: *mut c_void = std::ptr::null_mut();
    if !desktop.is_null() {
        let dvt = *(desktop as *const *const SfVtbl2);
        ((*dvt).bind_to_object)(desktop, pidl, std::ptr::null_mut(), &IID_ISHELLFOLDER, &mut bin_sf);
        release(desktop);
    }
    ILFree(pidl);
    (!bin_sf.is_null()).then_some(bin_sf)
}

/// Every item currently in the Recycle Bin.
pub fn list_recycle_bin() -> Result<Vec<BinItem>, String> {
    unsafe {
        let bin_sf = bin_folder().ok_or("could not open the Recycle Bin")?;
        let vt = *(bin_sf as *const *const SfVtbl2);
        let mut penum: *mut c_void = std::ptr::null_mut();
        if ((*vt).enum_objects)(bin_sf, std::ptr::null_mut(), SHCONTF_ALL, &mut penum) < 0 || penum.is_null() {
            release(bin_sf);
            return Err("the Recycle Bin would not enumerate".into());
        }
        let evt = *(penum as *const *const EnumVtbl);
        let mut out = Vec::new();
        loop {
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            let mut fetched = 0u32;
            if ((*evt).next)(penum, 1, &mut pidl, &mut fetched) != 0 || fetched == 0 || pidl.is_null() {
                break;
            }
            let name = display_name(bin_sf, pidl);
            let (original, deleted) = bin_props(bin_sf, pidl);
            let kids = [pidl as *const ITEMIDLIST];
            let mut attrs = SFGAO_FOLDER;
            let is_dir = ((*vt).get_attributes_of)(bin_sf, 1, kids.as_ptr(), &mut attrs) >= 0 && attrs & SFGAO_FOLDER != 0;
            ILFree(pidl);
            if !name.is_empty() {
                out.push(BinItem { name, original, deleted, is_dir });
            }
        }
        let ert = *(penum as *const *const CmVtbl);
        ((*ert).release)(penum);
        release(bin_sf);
        Ok(out)
    }
}

/// Re-find an item by the identity a [`list_recycle_bin`] row gave the caller (its own PIDL isn't kept open
/// between calls): the one match left after walking every child looking for the same name + original + deleted.
unsafe fn find_in_bin(bin_sf: *mut c_void, name: &str, original: &str, deleted: Option<i64>) -> Result<*mut ITEMIDLIST, String> {
    let vt = *(bin_sf as *const *const SfVtbl2);
    let mut penum: *mut c_void = std::ptr::null_mut();
    if ((*vt).enum_objects)(bin_sf, std::ptr::null_mut(), SHCONTF_ALL, &mut penum) < 0 || penum.is_null() {
        return Err("the Recycle Bin would not enumerate".into());
    }
    let evt = *(penum as *const *const EnumVtbl);
    let mut found: *mut ITEMIDLIST = std::ptr::null_mut();
    loop {
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        let mut fetched = 0u32;
        if ((*evt).next)(penum, 1, &mut pidl, &mut fetched) != 0 || fetched == 0 || pidl.is_null() {
            break;
        }
        if display_name(bin_sf, pidl) == name {
            let (orig, del) = bin_props(bin_sf, pidl);
            if orig == original && del == deleted {
                found = pidl;
                break;
            }
        }
        ILFree(pidl);
    }
    let ert = *(penum as *const *const CmVtbl);
    ((*ert).release)(penum);
    if found.is_null() {
        Err("that item is no longer in the Recycle Bin".into())
    } else {
        Ok(found)
    }
}

/// The thumbnail Explorer would show for a bin item, re-found the same way as [`recycle_bin_action`].
pub fn recycle_item_thumbnail(name: &str, original: &str, deleted: Option<i64>, px: u32) -> Option<Rgba> {
    com();
    unsafe {
        let mut abs_bin: *mut ITEMIDLIST = std::ptr::null_mut();
        if SHGetSpecialFolderLocation(std::ptr::null_mut(), CSIDL_BITBUCKET as i32, &mut abs_bin) < 0 || abs_bin.is_null() {
            return None;
        }
        let bin_sf = match bin_folder() {
            Some(sf) => sf,
            None => {
                ILFree(abs_bin);
                return None;
            }
        };
        let found = find_in_bin(bin_sf, name, original, deleted);
        let out = match found {
            Ok(pidl) => {
                let abs_item = ILCombine(abs_bin, pidl);
                ILFree(pidl);
                if abs_item.is_null() {
                    None
                } else {
                    let mut item: *mut c_void = std::ptr::null_mut();
                    let hr = SHCreateItemFromIDList(abs_item, &IID_FACTORY, &mut item);
                    ILFree(abs_item);
                    if hr < 0 || item.is_null() { None } else { image_from_factory_item(item, px, THUMBNAIL_ONLY) }
                }
            }
            Err(_) => None,
        };
        release(bin_sf);
        ILFree(abs_bin);
        out
    }
}

/// Erase one bin item for good through `IFileOperation`. Explorer's own "delete" verb on the bin always shows
/// Windows' "are you sure" box (it ignores the no-UI flag); the file-operation API honours `FOF_NOCONFIRMATION`,
/// and Block has already asked with its own dialog.
fn recycle_bin_erase(name: &str, original: &str, deleted: Option<i64>) -> Result<(), String> {
    const CLSID_FILE_OPERATION: GUID = GUID { data1: 0x3ad05575, data2: 0x8857, data3: 0x4850, data4: [0x92, 0x77, 0x11, 0xb8, 0x5b, 0xdb, 0x8e, 0x09] };
    const IID_FILE_OPERATION: GUID = GUID { data1: 0x947aab5f, data2: 0x0a5c, data3: 0x4c13, data4: [0xb4, 0xd6, 0x4b, 0xf7, 0x83, 0x6f, 0xc9, 0xf8] };
    const IID_ISHELLITEM: GUID = GUID { data1: 0x43826d1e, data2: 0xe718, data3: 0x42ee, data4: [0xbc, 0x55, 0xa1, 0xe2, 0x61, 0xc3, 0x7b, 0xfe] };
    // IUnknown (3) + Advise, Unadvise, SetOperationFlags, ... DeleteItem is slot 18, PerformOperations 21, GetAnyOperationsAborted 22
    #[repr(C)]
    struct FileOpVtbl {
        _iunknown: [usize; 2],
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        _advise_unadvise: [usize; 2],
        set_operation_flags: unsafe extern "system" fn(*mut c_void, u32) -> i32,
        _between: [usize; 12], // SetProgressMessage .. CopyItems (slots 6-17)
        delete_item: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> i32,
        _delete_items_new_item: [usize; 2],
        perform_operations: unsafe extern "system" fn(*mut c_void) -> i32,
        any_aborted: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32,
    }
    com();
    unsafe {
        let mut abs_bin: *mut ITEMIDLIST = std::ptr::null_mut();
        if SHGetSpecialFolderLocation(std::ptr::null_mut(), CSIDL_BITBUCKET as i32, &mut abs_bin) < 0 || abs_bin.is_null() {
            return Err("could not open the Recycle Bin".into());
        }
        let bin_sf = match bin_folder() {
            Some(sf) => sf,
            None => {
                ILFree(abs_bin);
                return Err("could not open the Recycle Bin".into());
            }
        };
        let found = find_in_bin(bin_sf, name, original, deleted);
        release(bin_sf);
        let pidl = match found {
            Ok(p) => p,
            Err(e) => {
                ILFree(abs_bin);
                return Err(e);
            }
        };
        let abs_item = ILCombine(abs_bin, pidl);
        ILFree(pidl);
        ILFree(abs_bin);
        if abs_item.is_null() {
            return Err("could not address that item".into());
        }
        let mut item: *mut c_void = std::ptr::null_mut();
        let hr = SHCreateItemFromIDList(abs_item, &IID_ISHELLITEM, &mut item);
        ILFree(abs_item);
        if hr < 0 || item.is_null() {
            return Err(format!("could not open the item (0x{:08x})", hr as u32));
        }
        let mut op: *mut c_void = std::ptr::null_mut();
        let hr = CoCreateInstance(&CLSID_FILE_OPERATION, std::ptr::null_mut(), 1, &IID_FILE_OPERATION, &mut op);
        if hr < 0 || op.is_null() {
            release(item);
            return Err(format!("Windows' file operation is unavailable (0x{:08x})", hr as u32));
        }
        let vt = *(op as *const *const FileOpVtbl);
        // FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI: no progress box, no "are you sure", no error box
        ((*vt).set_operation_flags)(op, 0x4 | 0x10 | 0x400);
        let mut hr = ((*vt).delete_item)(op, item, std::ptr::null_mut());
        if hr >= 0 {
            hr = ((*vt).perform_operations)(op);
        }
        let mut aborted = 0i32;
        ((*vt).any_aborted)(op, &mut aborted);
        ((*vt).release)(op);
        release(item);
        if hr < 0 {
            Err(format!("the delete failed (0x{:08x})", hr as u32))
        } else if aborted != 0 {
            Err("Windows did not delete the item".into())
        } else {
            Ok(())
        }
    }
}

/// Restore or permanently erase one bin item. `verb` is `"undelete"` or `"delete"` — the exact verbs Explorer's
/// own Recycle Bin context menu uses, so a permanent delete still shows Windows' own confirmation.
pub fn recycle_bin_action(name: &str, original: &str, deleted: Option<i64>, verb: &str) -> Result<(), String> {
    if verb == "delete" {
        return recycle_bin_erase(name, original, deleted);
    }
    unsafe {
        let bin_sf = bin_folder().ok_or("could not open the Recycle Bin")?;
        let vt = *(bin_sf as *const *const SfVtbl2);
        let found = match find_in_bin(bin_sf, name, original, deleted) {
            Ok(p) => p,
            Err(e) => {
                release(bin_sf);
                return Err(e);
            }
        };
        let kids = [found as *const ITEMIDLIST];
        let mut cm: *mut c_void = std::ptr::null_mut();
        let hr = ((*vt).get_ui_object_of)(bin_sf, std::ptr::null_mut(), 1, kids.as_ptr(), &IID_ICONTEXTMENU, std::ptr::null_mut(), &mut cm);
        ILFree(found);
        release(bin_sf);
        if hr < 0 || cm.is_null() {
            return Err("Explorer has no command for this item".into());
        }
        let cvt = *(cm as *const *const CmVtbl);
        let vw: Vec<u16> = verb.encode_utf16().chain(std::iter::once(0)).collect();
        let vb: Vec<u8> = verb.bytes().chain(std::iter::once(0)).collect();
        let mut info: CMINVOKECOMMANDINFOEX = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32;
        // CMIC_MASK_UNICODE | CMIC_MASK_FLAG_NO_UI: Block's own confirm dialog already asked, so Windows' own
        // "are you sure" (and any other prompt the verb might otherwise show) is skipped here.
        info.fMask = 0x0000_0020 | 0x0000_0400;
        info.lpVerb = vb.as_ptr();
        info.lpVerbW = vw.as_ptr();
        info.nShow = 1;
        let r = ((*cvt).invoke_command)(cm, &info);
        ((*cvt).release)(cm);
        if r < 0 {
            Err(format!("the command failed (0x{:08x})", r as u32))
        } else {
            Ok(())
        }
    }
}

// -- Explorer's right-click entries, merged into the app's own menu -------------------------------------------
// Send to, Open with, 7-Zip, Git, Share, ... : whatever shell extensions this PC has registered. The shell
// builds a real HMENU; we read its items (text, icon, sub-menus) and hand them to the UI, which draws them in
// its own menu. The COM objects must live on one apartment thread, so a worker thread owns the current menu
// until the next one is built; picking an entry sends its id back to that thread to be invoked.
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
use windows_sys::Win32::UI::Shell::{ILFree, SHBindToParent, SHParseDisplayName, CMINVOKECOMMANDINFOEX};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMenuItemCount, GetMenuItemInfoW, PeekMessageW, RegisterClassW, SetForegroundWindow, TranslateMessage, MENUITEMINFOW, MSG, PM_REMOVE,
    WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR, WNDCLASSW,
};

const IID_ICONTEXTMENU: GUID = GUID { data1: 0x000214e4, data2: 0, data3: 0, data4: [0xc0, 0, 0, 0, 0, 0, 0, 0x46] };
const IID_ICONTEXTMENU3: GUID = GUID { data1: 0xbcfce0a0, data2: 0xec17, data3: 0x11d0, data4: [0x8d, 0x10, 0x00, 0xa0, 0xc9, 0x0f, 0x27, 0x19] };
const IID_ISHELLFOLDER: GUID = GUID { data1: 0x000214e6, data2: 0, data3: 0, data4: [0xc0, 0, 0, 0, 0, 0, 0, 0x46] };
const FIRST_ID: u32 = 1;

#[repr(C)]
struct SfVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    parse_display_name: usize,
    enum_objects: usize,
    bind_to_object: unsafe extern "system" fn(*mut c_void, *const ITEMIDLIST, *mut c_void, *const GUID, *mut *mut c_void) -> i32,
    bind_to_storage: usize,
    compare_ids: usize,
    create_view_object: unsafe extern "system" fn(*mut c_void, HWND, *const GUID, *mut *mut c_void) -> i32,
    get_attributes_of: usize,
    get_ui_object_of: unsafe extern "system" fn(*mut c_void, HWND, u32, *const *const ITEMIDLIST, *const GUID, *mut u32, *mut *mut c_void) -> i32,
}

/// IContextMenu, IContextMenu2 and IContextMenu3 share the head of one vtable.
#[repr(C)]
struct CmVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    query_context_menu: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32, u32) -> i32,
    invoke_command: unsafe extern "system" fn(*mut c_void, *const CMINVOKECOMMANDINFOEX) -> i32,
    get_command_string: unsafe extern "system" fn(*mut c_void, usize, u32, *mut u32, *mut u8, u32) -> i32,
    handle_menu_msg: usize,
    handle_menu_msg2: unsafe extern "system" fn(*mut c_void, u32, WPARAM, LPARAM, *mut LRESULT) -> i32,
}

thread_local! {
    static MENU3: Cell<*mut c_void> = const { Cell::new(std::ptr::null_mut()) };
}

unsafe extern "system" fn menu_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        let cm = MENU3.with(Cell::get);
        if !cm.is_null() {
            let vt = *(cm as *const *const CmVtbl);
            let mut res: LRESULT = 0;
            if ((*vt).handle_menu_msg2)(cm, msg, wp, lp, &mut res) >= 0 {
                return res;
            }
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

unsafe fn release(p: *mut c_void) {
    if !p.is_null() {
        let vt = *(p as *const *const CmVtbl);
        ((*vt).release)(p);
    }
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(std::iter::once(0)).collect()
}

unsafe fn parse(path: &Path) -> Option<*mut ITEMIDLIST> {
    let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
    let w = wide(path.as_os_str());
    (SHParseDisplayName(w.as_ptr(), std::ptr::null_mut(), &mut pidl, 0, std::ptr::null_mut()) >= 0 && !pidl.is_null()).then_some(pidl)
}

/// One entry of the shell's menu.
#[derive(Default, Clone)]
pub struct MenuItem {
    /// pass to [`invoke_shell_item`]; 0 for separators and sub-menu parents
    pub id: u32,
    pub label: String,
    pub separator: bool,
    pub disabled: bool,
    pub verb: String,
    pub icon: Option<Rgba>,
    pub sub: Vec<MenuItem>,
    /// non-zero: a sub-menu to be read on demand with [`shell_menu_expand`]
    pub expand: u32,
}

impl Clone for Rgba {
    fn clone(&self) -> Self {
        Rgba { w: self.w, h: self.h, data: self.data.clone() }
    }
}

/// The menu currently owned by the worker thread.
struct Session {
    id: u64,
    hwnd: HWND,
    cm: *mut c_void,
    cm3: *mut c_void,
    folder_sf: *mut c_void,
    parent_sf: *mut c_void,
    hmenu: *mut c_void,
    pidls: Vec<*mut ITEMIDLIST>,
    /// sub-menus seen so far (handle, position in its parent), addressed by index + 1
    subs: Vec<(*mut c_void, i32)>,
}

impl Session {
    unsafe fn free(self) {
        MENU3.with(|c| c.set(std::ptr::null_mut()));
        if !self.hmenu.is_null() {
            DestroyMenu(self.hmenu);
        }
        release(self.cm3);
        release(self.cm);
        release(self.folder_sf);
        release(self.parent_sf);
        for p in self.pidls {
            ILFree(p);
        }
    }
}

enum Req {
    Build(PathBuf, Vec<String>, Sender<Result<(u64, Vec<MenuItem>), String>>),
    Invoke(u64, u32, Sender<Result<Option<String>, String>>),
    Expand(u64, u32, Sender<Result<Vec<MenuItem>, String>>),
}

fn worker() -> &'static Mutex<Sender<Req>> {
    static W: OnceLock<Mutex<Sender<Req>>> = OnceLock::new();
    W.get_or_init(|| {
        let (tx, rx) = channel::<Req>();
        std::thread::Builder::new()
            .name("shell-menu".into())
            .spawn(move || unsafe {
                com();
                let class = wide(std::ffi::OsStr::new("BlockShellMenuHost"));
                let hinst = GetModuleHandleW(std::ptr::null());
                let wc = WNDCLASSW { lpfnWndProc: Some(menu_proc), hInstance: hinst, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
                RegisterClassW(&wc);
                let hwnd = CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null());
                let (mut cur, mut next_id): (Option<Session>, u64) = (None, 1);
                loop {
                    match rx.recv_timeout(std::time::Duration::from_millis(15)) {
                        Ok(Req::Build(folder, names, reply)) => {
                            if let Some(old) = cur.take() {
                                old.free();
                            }
                            let r = build(hwnd, &folder, &names, next_id);
                            next_id += 1;
                            match r {
                                Ok((sess, items)) => {
                                    let id = sess.id;
                                    cur = Some(sess);
                                    let _ = reply.send(Ok((id, items)));
                                }
                                Err(e) => {
                                    let _ = reply.send(Err(e));
                                }
                            }
                        }
                        Ok(Req::Invoke(session, id, reply)) => {
                            let r = match &cur {
                                Some(s) if s.id == session => invoke(s, id),
                                _ => Err("that menu is no longer open".to_string()),
                            };
                            let _ = reply.send(r);
                        }
                        Ok(Req::Expand(session, idx, reply)) => {
                            let r = match &mut cur {
                                Some(s) if s.id == session => expand(s, idx),
                                _ => Err("that menu is no longer open".to_string()),
                            };
                            let _ = reply.send(r);
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(_) => break,
                    }
                    let mut msg: MSG = std::mem::zeroed();
                    while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                if let Some(s) = cur.take() {
                    s.free();
                }
                DestroyWindow(hwnd);
            })
            .expect("shell menu thread");
        Mutex::new(tx)
    })
}

unsafe fn build(hwnd: HWND, folder: &Path, names: &[String], id: u64) -> Result<(Session, Vec<MenuItem>), String> {
    let mut s = Session { id, hwnd, cm: std::ptr::null_mut(), cm3: std::ptr::null_mut(), folder_sf: std::ptr::null_mut(), parent_sf: std::ptr::null_mut(), hmenu: std::ptr::null_mut(), pidls: Vec::new(), subs: Vec::new() };
    let r = (|s: &mut Session| -> Result<Vec<MenuItem>, String> {
        let mut kids: Vec<*const ITEMIDLIST> = Vec::new();
        let targets: Vec<PathBuf> = if names.is_empty() { vec![folder.to_path_buf()] } else { names.iter().map(|n| folder.join(n)).collect() };
        for t in &targets {
            let pidl = parse(t).ok_or_else(|| format!("{} is not a shell item", t.display()))?;
            s.pidls.push(pidl);
            let (mut sf, mut last): (*mut c_void, *mut ITEMIDLIST) = (std::ptr::null_mut(), std::ptr::null_mut());
            if SHBindToParent(pidl, &IID_ISHELLFOLDER, &mut sf, &mut last) < 0 || sf.is_null() {
                return Err("could not bind to the folder".into());
            }
            if s.parent_sf.is_null() {
                s.parent_sf = sf;
            } else {
                release(sf);
            }
            kids.push(last as *const ITEMIDLIST);
        }
        let sf_vt = *(s.parent_sf as *const *const SfVtbl);
        let hr = if names.is_empty() {
            if ((*sf_vt).bind_to_object)(s.parent_sf, kids[0], std::ptr::null_mut(), &IID_ISHELLFOLDER, &mut s.folder_sf) < 0 {
                return Err("could not open the folder".into());
            }
            let fvt = *(s.folder_sf as *const *const SfVtbl);
            ((*fvt).create_view_object)(s.folder_sf, s.hwnd, &IID_ICONTEXTMENU, &mut s.cm)
        } else {
            ((*sf_vt).get_ui_object_of)(s.parent_sf, s.hwnd, kids.len() as u32, kids.as_ptr(), &IID_ICONTEXTMENU, std::ptr::null_mut(), &mut s.cm)
        };
        if hr < 0 || s.cm.is_null() {
            return Err("Explorer has no menu for this item".into());
        }
        let vt = *(s.cm as *const *const CmVtbl);
        if ((*vt).query_interface)(s.cm, &IID_ICONTEXTMENU3, &mut s.cm3) >= 0 && !s.cm3.is_null() {
            MENU3.with(|c| c.set(s.cm3));
        }
        s.hmenu = CreatePopupMenu();
        // CMF_NORMAL: no extended (Shift) verbs, no Rename
        if ((*vt).query_context_menu)(s.cm, s.hmenu, 0, FIRST_ID, 0x7fff, 0) < 0 {
            return Err("Explorer could not build the menu".into());
        }
        let h = s.hmenu;
        Ok(read_menu(s, h))
    })(&mut s);
    match r {
        Ok(items) => Ok((s, items)),
        Err(e) => {
            s.free();
            Err(e)
        }
    }
}

unsafe fn read_menu(s: &mut Session, hmenu: *mut c_void) -> Vec<MenuItem> {
    const MFT_SEPARATOR: u32 = 0x800;
    const MFT_OWNERDRAW: u32 = 0x100;
    const MFS_DISABLED: u32 = 0x3;
    const MIIM_STATE: u32 = 0x1;
    const MIIM_ID: u32 = 0x2;
    const MIIM_SUBMENU: u32 = 0x4;
    const MIIM_STRING: u32 = 0x40;
    const MIIM_BITMAP: u32 = 0x80;
    const MIIM_FTYPE: u32 = 0x100;
    let mut out = Vec::new();
    let n = GetMenuItemCount(hmenu);
    for pos in 0..n.max(0) {
        let mut mii: MENUITEMINFOW = std::mem::zeroed();
        mii.cbSize = std::mem::size_of::<MENUITEMINFOW>() as u32;
        mii.fMask = MIIM_STATE | MIIM_ID | MIIM_SUBMENU | MIIM_STRING | MIIM_BITMAP | MIIM_FTYPE;
        if GetMenuItemInfoW(hmenu, pos as u32, 1, &mut mii) == 0 {
            continue;
        }
        if mii.fType & MFT_SEPARATOR != 0 {
            out.push(MenuItem { separator: true, ..Default::default() });
            continue;
        }
        let mut label = String::new();
        if mii.fType & MFT_OWNERDRAW == 0 && mii.cch > 0 {
            let mut buf = vec![0u16; mii.cch as usize + 1];
            let mut m2: MENUITEMINFOW = std::mem::zeroed();
            m2.cbSize = std::mem::size_of::<MENUITEMINFOW>() as u32;
            m2.fMask = MIIM_STRING;
            m2.dwTypeData = buf.as_mut_ptr();
            m2.cch = buf.len() as u32;
            if GetMenuItemInfoW(hmenu, pos as u32, 1, &mut m2) != 0 {
                label = String::from_utf16_lossy(&buf[..m2.cch as usize]);
            }
        }
        let label = clean_label(&label);
        let mut item = MenuItem { id: 0, label, disabled: mii.fState & MFS_DISABLED != 0, ..Default::default() };
        let bmp = mii.hbmpItem as usize;
        if bmp > 0x1000 && bmp != usize::MAX {
            item.icon = bitmap_rgba(mii.hbmpItem);
        }
        if !mii.hSubMenu.is_null() {
            // opened (and its entries read) only when the user expands it: that is what keeps the menu quick
            s.subs.push((mii.hSubMenu, pos));
            item.expand = s.subs.len() as u32;
        } else if mii.wID >= FIRST_ID {
            item.id = mii.wID;
            let vt = *(s.cm as *const *const CmVtbl);
            let mut verb = [0u16; 96];
            if ((*vt).get_command_string)(s.cm, (mii.wID - FIRST_ID) as usize, 4, std::ptr::null_mut(), verb.as_mut_ptr() as *mut u8, 96) >= 0 {
                item.verb = String::from_utf16_lossy(&verb[..verb.iter().position(|&c| c == 0).unwrap_or(0)]).to_lowercase();
            }
        }
        if item.label.is_empty() {
            continue; // owner-drawn entries we cannot read
        }
        out.push(item);
    }
    out
}

/// Open sub-menu `idx` (1-based, from [`MenuItem::expand`]) and read its entries.
unsafe fn expand(s: &mut Session, idx: u32) -> Result<Vec<MenuItem>, String> {
    let (hsub, pos) = *s.subs.get((idx as usize).wrapping_sub(1)).ok_or("unknown sub-menu")?;
    if !s.cm3.is_null() {
        let vt = *(s.cm3 as *const *const CmVtbl);
        let mut res: LRESULT = 0;
        ((*vt).handle_menu_msg2)(s.cm3, WM_INITMENUPOPUP, hsub as WPARAM, pos as LPARAM, &mut res);
        // some handlers (Send to) fill the menu from a background task: pump messages until its size settles
        let t0 = std::time::Instant::now();
        let (mut last, mut stable) = (-1, 0);
        while stable < 2 && t0.elapsed() < std::time::Duration::from_millis(500) {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let c = GetMenuItemCount(hsub);
            stable = if c == last && c > 0 { stable + 1 } else { 0 };
            last = c;
            if stable < 2 {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
    Ok(read_menu(s, hsub))
}

/// "&Open\tEnter" -> "Open"
fn clean_label(s: &str) -> String {
    let s = s.split('\t').next().unwrap_or("");
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '&' {
            if it.peek() == Some(&'&') {
                out.push('&');
                it.next();
            }
        } else {
            out.push(c);
        }
    }
    out.trim().to_string()
}

unsafe fn invoke(s: &Session, id: u32) -> Result<Option<String>, String> {
    let vt = *(s.cm as *const *const CmVtbl);
    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    SetForegroundWindow(s.hwnd);
    let mut info: CMINVOKECOMMANDINFOEX = std::mem::zeroed();
    info.cbSize = std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32;
    info.fMask = 0x0000_0020 | 0x0000_4000; // CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE
    info.hwnd = s.hwnd;
    info.lpVerb = (id - FIRST_ID) as usize as *const u8;
    info.lpVerbW = (id - FIRST_ID) as usize as *const u16;
    info.nShow = 1;
    info.ptInvoke = pt;
    let hr = ((*vt).invoke_command)(s.cm, &info);
    if hr < 0 {
        return Err(format!("the command failed (0x{:08x})", hr as u32));
    }
    Ok(Some(String::new()))
}

/// Read Explorer's context-menu entries for `names` inside `folder` (empty `names` = the folder background).
/// Returns a session id for [`invoke_shell_item`] and the items.
pub fn shell_menu_items(folder: &Path, names: &[String]) -> Result<(u64, Vec<MenuItem>), String> {
    let (tx, rx) = channel();
    worker().lock().unwrap().send(Req::Build(folder.to_path_buf(), names.to_vec(), tx)).map_err(|_| "shell menu thread stopped".to_string())?;
    rx.recv_timeout(std::time::Duration::from_secs(20)).map_err(|_| "Explorer's menu took too long".to_string())?
}

/// Run one entry of the menu built by [`shell_menu_items`]. May show the command's own window.
pub fn invoke_shell_item(session: u64, id: u32) -> Result<(), String> {
    let (tx, rx) = channel();
    worker().lock().unwrap().send(Req::Invoke(session, id, tx)).map_err(|_| "shell menu thread stopped".to_string())?;
    rx.recv_timeout(std::time::Duration::from_secs(120)).map_err(|_| "the command did not finish".to_string())?.map(|_| ())
}

/// Read the entries of a sub-menu returned by [`shell_menu_items`] (items with a non-zero `expand`).
pub fn shell_menu_expand(session: u64, idx: u32) -> Result<Vec<MenuItem>, String> {
    let (tx, rx) = channel();
    worker().lock().unwrap().send(Req::Expand(session, idx, tx)).map_err(|_| "shell menu thread stopped".to_string())?;
    rx.recv_timeout(std::time::Duration::from_secs(20)).map_err(|_| "Explorer's menu took too long".to_string())?
}

/// The icon stored in `file` (`"C:\app.exe,0"`-style location, already split) as RGBA, large size.
pub fn file_icon_at(file: &str, index: i32) -> Option<Rgba> {
    use windows_sys::Win32::UI::Shell::ExtractIconExW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
    let w: Vec<u16> = file.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut big: HICON = std::ptr::null_mut();
        if ExtractIconExW(w.as_ptr(), index, &mut big, std::ptr::null_mut(), 1) < 1 || big.is_null() {
            return None;
        }
        let mut info: ICONINFO = std::mem::zeroed();
        let out = if GetIconInfo(big, &mut info) != 0 && !info.hbmColor.is_null() { bitmap_rgba(info.hbmColor) } else { None };
        if !info.hbmColor.is_null() {
            DeleteObject(info.hbmColor);
        }
        if !info.hbmMask.is_null() {
            DeleteObject(info.hbmMask);
        }
        DestroyIcon(big);
        out
    }
}
