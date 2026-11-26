//! The quick window's "launcher": apps, Settings pages, Control Panel items, system tools, Totality's own commands and
//! a "run this text" mode. A small catalog kept in memory next to the file index; only entries from the catalog
//! (or text typed after `>`) are ever launched.
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// kind, name, extra search words, what to open, arguments
type Row = (&'static str, &'static str, &'static str, &'static str, &'static str);

const S: &str = "setting";
const C: &str = "control";
const T: &str = "tool";
const F: &str = "folder";
const B: &str = "totality";

/// Built-in entries. Settings pages are `ms-settings:` addresses (they exist on Windows 10 and 11).
const CATALOG: &[Row] = &[
    // Settings: System
    (S, "Display settings", "screen resolution brightness scale monitor night light hdr", "ms-settings:display", ""),
    (S, "Sound settings", "audio volume speakers microphone output input", "ms-settings:sound", ""),
    (S, "Notifications settings", "alerts toasts do not disturb", "ms-settings:notifications", ""),
    (S, "Focus assist", "do not disturb quiet hours", "ms-settings:quiethours", ""),
    (S, "Power and sleep settings", "battery screen timeout", "ms-settings:powersleep", ""),
    (S, "Battery settings", "battery saver", "ms-settings:batterysaver", ""),
    (S, "Storage settings", "disk space storage sense cleanup free up space", "ms-settings:storagesense", ""),
    (S, "Multitasking settings", "snap windows virtual desktops", "ms-settings:multitasking", ""),
    (S, "Clipboard settings", "clipboard history", "ms-settings:clipboard", ""),
    (S, "About this PC", "pc name specs processor ram windows version system info device name", "ms-settings:about", ""),
    // Settings: Devices
    (S, "Bluetooth and devices", "bluetooth pair wireless devices", "ms-settings:bluetooth", ""),
    (S, "Printers and scanners", "printer scanner add printer", "ms-settings:printers", ""),
    (S, "Mouse settings", "pointer cursor speed scroll touchpad", "ms-settings:mousetouchpad", ""),
    (S, "Typing settings", "keyboard autocorrect spell check", "ms-settings:typing", ""),
    (S, "AutoPlay settings", "autoplay removable drives memory cards", "ms-settings:autoplay", ""),
    (S, "USB settings", "usb connected devices", "ms-settings:usb", ""),
    // Settings: Network
    (S, "Network and internet", "network status connection", "ms-settings:network", ""),
    (S, "Wi-Fi settings", "wifi wireless internet networks", "ms-settings:network-wifi", ""),
    (S, "Ethernet settings", "cable lan network", "ms-settings:network-ethernet", ""),
    (S, "VPN settings", "vpn virtual private network", "ms-settings:network-vpn", ""),
    (S, "Airplane mode", "flight mode wireless off", "ms-settings:network-airplanemode", ""),
    (S, "Mobile hotspot", "hotspot share internet tethering", "ms-settings:network-mobilehotspot", ""),
    (S, "Proxy settings", "proxy server", "ms-settings:network-proxy", ""),
    (S, "Data usage", "data limit network usage", "ms-settings:datausage", ""),
    // Settings: Personalization
    (S, "Personalization", "customize appearance", "ms-settings:personalization", ""),
    (S, "Background settings", "wallpaper desktop picture", "ms-settings:personalization-background", ""),
    (S, "Colors settings", "accent colour color dark mode light mode theme", "ms-settings:colors", ""),
    (S, "Themes settings", "theme desktop icons", "ms-settings:themes", ""),
    (S, "Lock screen settings", "lock screen picture", "ms-settings:lockscreen", ""),
    (S, "Taskbar settings", "taskbar icons tray", "ms-settings:taskbar", ""),
    (S, "Start menu settings", "start layout recommended", "ms-settings:personalization-start", ""),
    (S, "Fonts settings", "fonts typefaces install font", "ms-settings:fonts", ""),
    // Settings: Apps
    (S, "Apps and features", "uninstall programs remove software installed apps", "ms-settings:appsfeatures", ""),
    (S, "Default apps", "default browser default programs file associations open with", "ms-settings:defaultapps", ""),
    (S, "Optional features", "windows features add feature", "ms-settings:optionalfeatures", ""),
    (S, "Startup apps", "startup programs run at login boot", "ms-settings:startupapps", ""),
    // Settings: Accounts
    (S, "Your account info", "profile account picture microsoft account", "ms-settings:yourinfo", ""),
    (S, "Sign-in options", "password pin windows hello fingerprint face", "ms-settings:signinoptions", ""),
    (S, "Email and accounts", "email accounts add account", "ms-settings:emailandaccounts", ""),
    (S, "Other users and family", "users family add user accounts", "ms-settings:otherusers", ""),
    // Settings: Time & language
    (S, "Date and time settings", "clock time zone calendar", "ms-settings:dateandtime", ""),
    (S, "Language settings", "language keyboard layout input method display language", "ms-settings:regionlanguage", ""),
    (S, "Region settings", "country number format region", "ms-settings:regionformatting", ""),
    (S, "Speech settings", "voice speech recognition", "ms-settings:speech", ""),
    // Settings: Gaming, accessibility, privacy
    (S, "Game Bar settings", "xbox gaming recording", "ms-settings:gaming-gamebar", ""),
    (S, "Game Mode settings", "gaming performance", "ms-settings:gaming-gamemode", ""),
    (S, "Narrator settings", "screen reader accessibility", "ms-settings:easeofaccess-narrator", ""),
    (S, "Magnifier settings", "zoom accessibility", "ms-settings:easeofaccess-magnifier", ""),
    (S, "Keyboard accessibility", "sticky keys filter keys on-screen keyboard", "ms-settings:easeofaccess-keyboard", ""),
    (S, "Mouse pointer accessibility", "pointer size color accessibility", "ms-settings:easeofaccess-mousepointer", ""),
    (S, "Privacy settings", "privacy permissions", "ms-settings:privacy", ""),
    (S, "Camera privacy", "webcam camera permissions", "ms-settings:privacy-webcam", ""),
    (S, "Microphone privacy", "microphone permissions", "ms-settings:privacy-microphone", ""),
    (S, "Location privacy", "location gps permissions", "ms-settings:privacy-location", ""),
    // Settings: Update & security
    (S, "Windows Update", "updates check for updates patches", "ms-settings:windowsupdate", ""),
    (S, "Windows Security", "defender antivirus virus protection firewall", "ms-settings:windowsdefender", ""),
    (S, "Backup settings", "backup file history restore", "ms-settings:backup", ""),
    (S, "Troubleshoot", "troubleshooters fix problems", "ms-settings:troubleshoot", ""),
    (S, "Recovery settings", "reset this pc advanced startup go back", "ms-settings:recovery", ""),
    (S, "Activation", "product key license windows activation", "ms-settings:activation", ""),
    (S, "For developers", "developer mode", "ms-settings:developers", ""),
    (S, "Find my device", "locate lost device", "ms-settings:findmydevice", ""),
    (S, "Settings", "windows settings preferences", "ms-settings:", ""),
    // Control Panel
    (C, "Control Panel", "classic settings", "control.exe", ""),
    (C, "Programs and Features", "uninstall change program appwiz", "appwiz.cpl", ""),
    (C, "Network Connections", "adapters ncpa network adapter settings", "ncpa.cpl", ""),
    (C, "Power Options", "powercfg power plan sleep lid", "powercfg.cpl", ""),
    (C, "System Properties", "sysdm computer name advanced performance remote", "sysdm.cpl", ""),
    (C, "Environment Variables", "path env variables edit", "rundll32.exe", "sysdm.cpl,EditEnvironmentVariables"),
    (C, "Sound control panel", "mmsys recording playback devices", "mmsys.cpl", ""),
    (C, "Mouse properties", "main.cpl buttons double click", "main.cpl", ""),
    (C, "Internet Options", "inetcpl internet properties browser", "inetcpl.cpl", ""),
    (C, "Date and Time", "timedate clock", "timedate.cpl", ""),
    (C, "Windows Defender Firewall", "firewall allow app through firewall", "firewall.cpl", ""),
    (C, "User Accounts (netplwiz)", "netplwiz autologin users passwords", "netplwiz.exe", ""),
    (C, "Windows Features", "turn windows features on or off hyper-v wsl sandbox", "optionalfeatures.exe", ""),
    // Tools
    (T, "Task Manager", "taskmgr processes performance startup kill end task", "taskmgr.exe", ""),
    (T, "Device Manager", "devmgmt drivers hardware", "devmgmt.msc", ""),
    (T, "Disk Management", "diskmgmt partitions format drives volumes", "diskmgmt.msc", ""),
    (T, "Services", "services.msc windows services start stop", "services.msc", ""),
    (T, "Event Viewer", "eventvwr logs errors", "eventvwr.msc", ""),
    (T, "Registry Editor", "regedit registry keys", "regedit.exe", ""),
    (T, "Computer Management", "compmgmt manage", "compmgmt.msc", ""),
    (T, "Task Scheduler", "taskschd schedule tasks", "taskschd.msc", ""),
    (T, "Resource Monitor", "resmon cpu memory disk network usage", "resmon.exe", ""),
    (T, "Performance Monitor", "perfmon counters", "perfmon.msc", ""),
    (T, "System Information", "msinfo32 hardware summary", "msinfo32.exe", ""),
    (T, "System Configuration", "msconfig boot startup services", "msconfig.exe", ""),
    (T, "Disk Cleanup", "cleanmgr temporary files free space", "cleanmgr.exe", ""),
    (T, "Defragment and Optimize Drives", "dfrgui defrag trim optimize", "dfrgui.exe", ""),
    (T, "DirectX Diagnostic Tool", "dxdiag graphics sound", "dxdiag.exe", ""),
    (T, "Windows Memory Diagnostic", "mdsched ram test", "mdsched.exe", ""),
    (T, "Remote Desktop Connection", "mstsc rdp remote", "mstsc.exe", ""),
    (T, "Character Map", "charmap symbols special characters", "charmap.exe", ""),
    (T, "Certificate Manager", "certmgr certificates", "certmgr.msc", ""),
    (T, "Windows Firewall with Advanced Security", "wf.msc firewall rules inbound outbound", "wf.msc", ""),
    (T, "Shared Folders", "fsmgmt shares sessions open files", "fsmgmt.msc", ""),
    (T, "Command Prompt", "cmd terminal console shell", "cmd.exe", ""),
    (T, "Windows PowerShell", "powershell terminal console shell", "powershell.exe", ""),
    (T, "Notepad", "text editor", "notepad.exe", ""),
    (T, "Calculator", "calc", "calc.exe", ""),
    (T, "Paint", "mspaint draw image editor", "mspaint.exe", ""),
    // Folders
    // shown with their plain names (the row already says "Folder"); "… folder" still finds them
    (F, "This PC", "computer drives my computer folder", "shell:MyComputerFolder", ""),
    (F, "Recycle Bin", "trash deleted files folder", "shell:RecycleBinFolder", ""),
    (F, "Startup", "startup folder autostart shell:startup run at login", "shell:startup", ""),
    (F, "AppData", "appdata folder roaming application data", "shell:appdata", ""),
    (F, "Downloads", "downloads folder", "shell:Downloads", ""),
    (F, "Documents", "documents folder my documents", "shell:Personal", ""),
    (F, "Desktop", "desktop folder", "shell:Desktop", ""),
    // Totality itself (handled by the app window, not launched through the shell)
    (B, "Open Totality", "totality block file manager main window", "open", ""),
    (B, "Totality settings", "totality block settings preferences hotkey index", "settings", ""),
    (B, "Rescan Totality indexes", "rebuild search index refresh files", "rescan", ""),
    (B, "Quit Totality", "exit close totality block", "quit", ""),
];

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Hit {
    pub id: String,
    pub name: String,
    /// app | setting | control | tool | folder | block | run
    pub kind: String,
    /// the short type label shown in the list
    pub label: String,
    pub score: i64,
    /// an app with a file on disk (so "Open file location" can show it; Store apps have none)
    pub has_file: bool,
}

#[cfg(windows)]
fn has_file(e: &Entry) -> bool {
    e.kind == "app" && totality_win::actions::app_file(&e.target).is_some()
}
#[cfg(not(windows))]
fn has_file(_e: &Entry) -> bool {
    false
}

#[derive(Clone)]
struct Entry {
    id: String,
    name: String,
    kind: &'static str,
    words: String,
    target: String,
    params: String,
}

fn label(kind: &str) -> &'static str {
    match kind {
        "app" => "App",
        "setting" => "Settings",
        "control" => "Control Panel",
        "tool" => "Tool",
        "folder" => "Folder",
        "totality" => "Totality",
        _ => "",
    }
}

fn static_entries() -> Vec<Entry> {
    CATALOG
        .iter()
        .map(|&(kind, name, words, target, params)| Entry { id: format!("{kind}:{target}{}", if params.is_empty() { String::new() } else { format!(" {params}") }), name: name.into(), kind, words: words.to_lowercase(), target: target.into(), params: params.into() })
        .collect()
}

static APPS: Mutex<Option<(Instant, Vec<Entry>)>> = Mutex::new(None);
const APPS_FRESH: Duration = Duration::from_secs(600);

#[cfg(windows)]
fn read_apps() -> Vec<Entry> {
    totality_win::launcher::list_apps().into_iter().map(|a| Entry { id: format!("app:{}", a.target), name: a.name, kind: "app", words: String::new(), target: a.target, params: String::new() }).collect()
}
#[cfg(not(windows))]
fn read_apps() -> Vec<Entry> {
    Vec::new()
}

/// Apps known so far; a list older than ten minutes is refreshed in the background (the first call waits for it).
fn apps() -> Vec<Entry> {
    let (first, stale) = {
        let g = APPS.lock().unwrap();
        match &*g {
            Some((t, _)) => (false, t.elapsed() > APPS_FRESH),
            None => (true, true),
        }
    };
    if first {
        // One reader at a time, and nobody waits for it for long: the read happens on its own thread, a search waits up to
        // two seconds for it and then goes on with what it has (the built-in entries), so a slow Start menu cannot hold
        // searches up, however many keystrokes ask for the list meanwhile.
        static LOADING: AtomicBool = AtomicBool::new(false);
        if !LOADING.swap(true, Ordering::SeqCst) {
            std::thread::spawn(|| {
                let v = read_apps();
                *APPS.lock().unwrap() = Some((Instant::now(), v));
                LOADING.store(false, Ordering::SeqCst);
            });
        }
        for _ in 0..40 {
            if APPS.lock().unwrap().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    } else if stale {
        // keep serving the old list while a new one is read
        if let Some((t, _)) = APPS.lock().unwrap().as_mut() {
            *t = Instant::now();
        }
        std::thread::spawn(|| {
            let v = read_apps();
            *APPS.lock().unwrap() = Some((Instant::now(), v));
        });
    }
    APPS.lock().unwrap().as_ref().map(|(_, v)| v.clone()).unwrap_or_default()
}

/// The settings Windows Search knows (see `totality_win::settings_index`): read once in the background, then again only
/// when the file has changed (checked at most every ten minutes; it changes with some Windows updates).
static WIN_SETTINGS: Mutex<Option<(Instant, Option<std::time::SystemTime>, Vec<Entry>)>> = Mutex::new(None);

#[cfg(windows)]
fn read_win_settings() -> (Option<std::time::SystemTime>, Vec<Entry>) {
    let Some(path) = totality_win::settings_index::index_file() else { return (None, Vec::new()) };
    let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let v = totality_win::settings_index::read(&path)
        .into_iter()
        .map(|s| Entry { id: format!("win:{}", s.key), name: s.name, kind: if s.classic { C } else { S }, words: s.keywords, target: s.target, params: s.params })
        .collect();
    (mtime, v)
}
#[cfg(not(windows))]
fn read_win_settings() -> (Option<std::time::SystemTime>, Vec<Entry>) {
    (None, Vec::new())
}

fn win_settings() -> Vec<Entry> {
    static LOADING: AtomicBool = AtomicBool::new(false);
    let (first, check) = match &*WIN_SETTINGS.lock().unwrap() {
        Some((t, _, _)) => (false, t.elapsed() > APPS_FRESH),
        None => (true, false),
    };
    if (first || check) && !LOADING.swap(true, Ordering::SeqCst) {
        if let Some((t, _, _)) = WIN_SETTINGS.lock().unwrap().as_mut() {
            *t = Instant::now(); // checked now: the next look is in ten minutes
        }
        std::thread::spawn(move || {
            #[cfg(windows)]
            let changed = {
                let now = totality_win::settings_index::index_file().and_then(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
                WIN_SETTINGS.lock().unwrap().as_ref().map_or(true, |(_, m, _)| *m != now)
            };
            #[cfg(not(windows))]
            let changed = true;
            if changed {
                let (mtime, v) = read_win_settings();
                *WIN_SETTINGS.lock().unwrap() = Some((Instant::now(), mtime, v));
            }
            LOADING.store(false, Ordering::SeqCst);
        });
    }
    if first {
        // like the apps: the first search waits a little for the list, then goes on without it
        for _ in 0..40 {
            if WIN_SETTINGS.lock().unwrap().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    WIN_SETTINGS.lock().unwrap().as_ref().map(|(_, _, v)| v.clone()).unwrap_or_default()
}

/// Everything that can be launched (used to look an id up).
fn all_entries() -> Vec<Entry> {
    let mut v = apps();
    v.extend(static_entries());
    v.extend(win_settings());
    v
}

/// What the search shows. A built-in entry named like an app (Task Manager, Notepad...) would only appear twice,
/// so the app is listed (it has the real icon) and takes over the built-in entry's extra search words.
fn shown_entries() -> Vec<Entry> {
    let mut v = apps();
    let mut extra = Vec::new();
    for e in static_entries() {
        let name = e.name.to_lowercase();
        match v.iter_mut().find(|a| a.name.to_lowercase() == name) {
            Some(a) if e.kind != "totality" => a.words = format!("{} {}", a.words, e.words),
            _ => extra.push(e),
        }
    }
    // Windows' own settings, except where a built-in entry already has that name (it has the better aliases)
    let taken: std::collections::HashSet<String> = extra.iter().chain(v.iter()).map(|e| e.name.to_lowercase()).collect();
    extra.extend(win_settings().into_iter().filter(|w| !taken.contains(&w.name.to_lowercase())));
    v.extend(extra);
    v
}

/// How well `q` (already lower case, split into words) matches an entry; `None` when a word is not found at all.
fn score(e: &Entry, q: &str, words: &[&str]) -> Option<i64> {
    let name = e.name.to_lowercase();
    let mut total = 0i64;
    for w in words {
        let in_name = if name.starts_with(w) {
            60
        } else if name.split(|c: char| !c.is_alphanumeric()).any(|p| p.starts_with(w)) {
            40
        } else if name.contains(w) {
            15
        } else {
            0
        };
        let in_words = if e.words.split_whitespace().any(|p| p.starts_with(w)) {
            25
        } else if e.words.contains(w) {
            8
        } else {
            0
        };
        let s = in_name.max(in_words);
        if s == 0 {
            return None;
        }
        total += s;
    }
    if name == q {
        total += 100;
    }
    // an app you name is more likely wanted than a setting that merely mentions it
    if e.kind == "app" {
        total += 6;
    }
    Some(total)
}

fn usage_of(settings: &Value, id: &str) -> i64 {
    settings.pointer("/launcher/usage").and_then(|u| u.get(id)).and_then(Value::as_i64).unwrap_or(0)
}

/// Best matches for `query`, most relevant first. Apps and tools used often rise to the top.
pub fn search(query: &str, settings: &Value, limit: usize) -> Vec<Hit> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let words: Vec<&str> = q.split_whitespace().collect();
    let mut hits: Vec<(Hit, Entry)> = shown_entries()
        .into_iter()
        .filter_map(|e| {
            let s = score(&e, &q, &words)?;
            let used = usage_of(settings, &e.id).min(25);
            Some((Hit { score: s + used * 3, label: label(e.kind).into(), kind: e.kind.into(), name: e.name.clone(), id: e.id.clone(), has_file: false }, e))
        })
        .collect();
    hits.sort_by(|(a, _), (b, _)| b.score.cmp(&a.score).then_with(|| a.name.len().cmp(&b.name.len())).then_with(|| a.name.cmp(&b.name)));
    hits.truncate(limit);
    // only for the few shown: it looks at the disk
    hits.into_iter().map(|(h, e)| Hit { has_file: has_file(&e), ..h }).collect()
}

/// The address and arguments behind a hit id, or `None` when it is not in the catalog.
pub fn resolve(id: &str) -> Option<(String, String)> {
    all_entries().into_iter().find(|e| e.id == id).map(|e| (e.target, e.params))
}

/// Remember that `id` was launched (a count per entry in `settings.json`, key `launcher.usage`).
pub fn note_use(settings: &mut Value, id: &str) {
    if !settings.is_object() {
        *settings = json!({});
    }
    if !settings["launcher"].is_object() {
        settings["launcher"] = json!({});
    }
    if !settings["launcher"]["usage"].is_object() {
        settings["launcher"]["usage"] = json!({});
    }
    let n = settings["launcher"]["usage"].get(id).and_then(Value::as_i64).unwrap_or(0);
    settings["launcher"]["usage"][id] = json!(n + 1);
}

#[cfg(test)]
mod tests {
    #[test]
    fn block_commands_have_the_ids_the_app_handles() {
        // appshell.rs `launcher_run` takes `totality:<command>` with these commands
        let known = ["open", "settings", "rescan", "quit"];
        let ids: Vec<String> = static_entries().into_iter().filter(|e| e.kind == "totality").map(|e| e.id).collect();
        assert_eq!(ids.len(), known.len());
        for id in ids {
            let cmd = id.strip_prefix("totality:").unwrap_or_else(|| panic!("{id} does not start with totality:"));
            assert!(known.contains(&cmd), "{id}: the app does not know the command {cmd}");
        }
    }

    use super::*;

    fn names(q: &str) -> Vec<String> {
        search(q, &json!({}), 8).into_iter().map(|h| h.name).collect()
    }

    #[test]
    fn well_known_things_are_found_by_name_and_by_alias() {
        assert_eq!(names("task manager")[0], "Task Manager");
        assert_eq!(names("taskmgr")[0], "Task Manager");
        assert!(names("uninstall").contains(&"Apps and features".to_string()));
        assert!(names("wifi").contains(&"Wi-Fi settings".to_string()));
        assert!(names("device man").contains(&"Device Manager".to_string()));
        assert!(names("disk part").contains(&"Disk Management".to_string()));
        assert_eq!(names("quit block")[0], "Quit Totality");
    }

    #[test]
    fn every_word_has_to_match_and_nothing_matches_nonsense() {
        assert!(names("zzzzqq").is_empty());
        assert!(names("task zzzzqq").is_empty());
        assert!(names("   ").is_empty());
    }

    #[test]
    fn a_prefix_of_the_name_beats_a_word_in_the_aliases() {
        let n = names("power");
        assert!(n[0].starts_with("Power"), "{n:?}");
    }

    #[test]
    fn folders_have_plain_names_and_are_still_found_as_folders() {
        assert!(CATALOG.iter().filter(|r| r.0 == F).all(|r| !r.1.ends_with(" folder")), "a folder name still ends in \" folder\"");
        assert_eq!(names("downloads")[0], "Downloads");
        assert!(names("downloads folder").contains(&"Downloads".to_string()));
        assert!(names("startup folder").contains(&"Startup".to_string()));
        // the ids come from the target, so counts of earlier use still apply
        assert!(resolve("folder:shell:Downloads").is_some());
    }

    #[test]
    fn only_apps_say_they_have_a_file() {
        for q in ["settings", "network", "downloads", "task manager"] {
            for h in search(q, &json!({}), 8) {
                assert!(h.kind == "app" || !h.has_file, "{} ({}) says it has a file", h.name, h.kind);
            }
        }
    }

    /// What the quick window lists for a few searches on this PC: `cargo test -p totality-service -- --ignored launcher_sample --nocapture`
    #[test]
    #[ignore]
    fn launcher_sample() {
        for q in ["louder", "network connections", "proxy", "mouse pointer", "mic", "uninstall", "night light", "default apps", "environment"] {
            let hits = search(q, &json!({}), 5);
            println!("{q:20} -> {}", hits.iter().map(|h| format!("{} [{}] ({})", h.name, h.label, resolve(&h.id).map(|(t, p)| format!("{t} {p}")).unwrap_or_default().trim())).collect::<Vec<_>>().join(" | "));
        }
    }

    #[test]
    fn launched_things_rise() {
        let mut st = json!({});
        // the id the list really shows for Notepad (the Start menu app takes over the built-in entry where there is one)
        let id = search("notepad", &st, 8).into_iter().find(|h| h.name == "Notepad").expect("Notepad is listed").id;
        for _ in 0..5 {
            note_use(&mut st, &id);
        }
        let hits = search("pad", &st, 8);
        assert_eq!(hits[0].name, "Notepad", "{hits:?}");
        assert_eq!(usage_of(&st, &id), 5);
    }

    #[test]
    fn ids_resolve_and_unknown_ones_do_not() {
        assert_eq!(resolve("tool:taskmgr.exe"), Some(("taskmgr.exe".into(), String::new())));
        assert_eq!(resolve("control:rundll32.exe sysdm.cpl,EditEnvironmentVariables").unwrap().1, "sysdm.cpl,EditEnvironmentVariables");
        assert_eq!(resolve("tool:evil.exe"), None);
    }

    /// Reads this PC's real Start menu; prints what it found (run with --nocapture).
    #[cfg(windows)]
    #[test]
    fn this_pcs_start_menu_apps_are_listed() {
        let apps = apps();
        eprintln!("{} apps, e.g. {:?}", apps.len(), apps.iter().take(8).map(|a| a.name.as_str()).collect::<Vec<_>>());
        assert!(!apps.is_empty(), "no apps were found in the Start menu");
        assert!(apps.iter().all(|a| a.target.starts_with("shell:AppsFolder\\") || a.target.ends_with(".lnk")));
        assert!(apps.iter().all(|a| !a.name.to_lowercase().contains("uninstall")));
    }

    #[test]
    fn the_catalog_has_no_duplicate_ids() {
        let mut ids: Vec<String> = static_entries().into_iter().map(|e| e.id).collect();
        let n = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), n);
    }
}
