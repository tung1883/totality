//! The quick window's file actions refuse what they cannot do before Windows is asked anything: items that are not on
//! this PC, paths that leave their drive, files that are gone, files that cannot run elevated. (The successful
//! paths open windows or a UAC prompt, so they are checked by hand, see the quick window plan's QA list.)
use totality_service::*;
use std::path::PathBuf;
use std::sync::Arc;

struct Env {
    dir: PathBuf,
    svc: Service,
    events: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Drop for Env {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

fn setup(tag: &str) -> Env {
    let dir = std::env::temp_dir().join(format!("totality-qa-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("files")).unwrap();
    std::fs::write(dir.join("files").join("notes.txt"), b"x").unwrap();
    let events: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let ev = events.clone();
    let svc = Service::new(dir.join("app"), Arc::new(move |n, _| ev.lock().unwrap().push(n.to_string())));
    Env { dir, svc, events }
}

/// The temp folder as (location, path inside the drive).
fn pc(env: &Env, sub: &str) -> (String, String) {
    let t = env.dir.join(sub).to_string_lossy().replace('\\', "/");
    let (drive, rest) = t.split_at(2);
    (format!("pc:{}", drive.to_uppercase()), rest.trim_start_matches('/').to_string())
}

fn kind<T: std::fmt::Debug>(r: Result<T, ServiceError>) -> String {
    match r {
        Ok(v) => panic!("expected an error, got {v:?}"),
        Err(e) => e.kind,
    }
}

#[test]
fn only_files_on_this_pc() {
    let env = setup("loc");
    assert_eq!(kind(env.svc.run_item_as_admin("cloud:1", "a", "setup.exe")), "Unsupported");
    assert_eq!(kind(env.svc.edit_item("disk:1:2", "a", "notes.txt")), "Unsupported");
    assert_eq!(kind(env.svc.show_in_explorer("cloud:1", "a", Some("x.txt"))), "Unsupported");
    assert_eq!(kind(env.svc.open_terminal("disk:1:2", "a", false)), "Unsupported");
    assert_eq!(kind(env.svc.copy_files_to_clipboard("cloud:1", "a", &["x".into()])), "Unsupported");
}

#[test]
fn paths_cannot_leave_their_drive() {
    let env = setup("dots");
    let (l, _) = pc(&env, "files");
    assert!(env.svc.edit_item(&l, "a/../../x", "notes.txt").is_err());
    assert!(env.svc.show_in_explorer(&l, "../x", None).is_err());
    assert!(env.svc.open_terminal(&l, "a/../b", false).is_err());
}

#[test]
fn missing_items_are_reported_before_windows_is_asked() {
    let env = setup("gone");
    let (l, p) = pc(&env, "files");
    assert_eq!(kind(env.svc.run_item_as_admin(&l, &p, "nope.exe")), "NotFound");
    assert_eq!(kind(env.svc.edit_item(&l, &p, "nope.txt")), "NotFound");
    assert_eq!(kind(env.svc.show_in_explorer(&l, &p, Some("nope.txt"))), "NotFound");
    assert_eq!(kind(env.svc.show_in_explorer(&l, &format!("{p}/nope-dir"), None)), "NotFound");
    assert_eq!(kind(env.svc.open_terminal(&l, &format!("{p}/nope-dir"), false)), "NotFound");
    // a file is not a folder to open a terminal in
    assert_eq!(kind(env.svc.open_terminal(&l, &format!("{p}/notes.txt"), false)), "NotFound");
    assert_eq!(kind(env.svc.copy_files_to_clipboard(&l, &p, &["notes.txt".into(), "nope.txt".into()])), "NotFound");
}

#[test]
fn only_programs_and_scripts_run_as_administrator() {
    let env = setup("admin");
    let (l, p) = pc(&env, "files");
    // refused for its type even though the file exists: no UAC prompt is ever shown for it
    assert_eq!(kind(env.svc.run_item_as_admin(&l, &p, "notes.txt")), "Unsupported");
}

#[test]
fn nothing_to_copy_is_an_error() {
    let env = setup("empty");
    let (l, p) = pc(&env, "files");
    assert_eq!(kind(env.svc.copy_files_to_clipboard(&l, &p, &[])), "Unsupported");
}

#[test]
fn copy_link_gives_what_a_launcher_entry_opens() {
    let env = setup("link");
    assert_eq!(env.svc.launcher_target("setting:ms-settings:network-proxy").unwrap(), "ms-settings:network-proxy");
    assert_eq!(env.svc.launcher_target("control:ncpa.cpl").unwrap(), "ncpa.cpl");
    assert_eq!(env.svc.launcher_target("control:rundll32.exe sysdm.cpl,EditEnvironmentVariables").unwrap(), "rundll32.exe sysdm.cpl,EditEnvironmentVariables");
    assert_eq!(kind(env.svc.launcher_target("setting:ms-settings:nothing-like-this")), "NotFound");
    assert_eq!(kind(env.svc.launcher_show_location("app:not-an-app")), "NotFound");
}

fn pinned(env: &Env) -> Vec<(String, String)> {
    env.svc.quick_access().into_iter().filter(|q| q["kind"] == "pin").map(|q| (q["location"].as_str().unwrap().to_string(), q["path"].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect::<Vec<_>>().join("/"))).collect()
}

#[test]
fn folders_pin_to_the_sidebar_once_and_come_off_again() {
    let env = setup("pin");
    let (l, p) = pc(&env, "files");
    assert!(env.svc.add_pin(&l, &p).unwrap());
    assert!(!env.svc.add_pin(&l, &p).unwrap()); // already there
    assert!(!env.svc.add_pin(&l, &p.to_uppercase()).unwrap()); // the same folder, as Windows sees it
    assert_eq!(pinned(&env), [(l.clone(), p.clone())]);
    let q = env.svc.quick_access().into_iter().find(|q| q["kind"] == "pin").unwrap();
    assert_eq!(q["label"], "files");
    assert!(env.events.lock().unwrap().iter().any(|e| e == "sidebar:changed"));
    env.svc.remove_pin(&l, &p).unwrap();
    assert!(pinned(&env).is_empty());
    env.svc.remove_pin(&l, &p).unwrap(); // gone already: nothing to do
}

#[test]
fn only_existing_folders_are_pinned() {
    let env = setup("pin-missing");
    let (l, p) = pc(&env, "files");
    assert_eq!(kind(env.svc.add_pin(&l, &format!("{p}/nope"))), "NotFound");
    assert_eq!(kind(env.svc.add_pin(&l, &format!("{p}/notes.txt"))), "NotFound"); // a file
    assert!(env.svc.add_pin(&l, "a/../../x").is_err());
}

/// A window saves its whole copy of the settings when a view option changes: an older copy must not take pins away
/// (or bring removed ones back).
#[test]
fn an_older_copy_of_the_settings_keeps_the_pins() {
    let env = setup("pin-stale");
    let (l, p) = pc(&env, "files");
    let stale = env.svc.get_settings(); // taken before the pin
    env.svc.add_pin(&l, &p).unwrap();
    let mut s = stale.clone();
    s["view"] = serde_json::json!({"grid": true});
    env.svc.set_settings(s).unwrap();
    assert_eq!(pinned(&env).len(), 1);
    assert_eq!(env.svc.get_settings()["view"]["grid"], true); // the page's own change is kept
    let with_pin = env.svc.get_settings();
    env.svc.remove_pin(&l, &p).unwrap();
    env.svc.set_settings(with_pin).unwrap(); // a copy from before the removal
    assert!(pinned(&env).is_empty());
}

#[test]
fn a_shortcut_target_needs_a_shortcut_that_is_there() {
    let env = setup("lnk");
    let (l, p) = pc(&env, "files");
    assert_eq!(kind(env.svc.show_shortcut_target(&l, &p, "notes.txt")), "Unsupported");
    assert_eq!(kind(env.svc.show_shortcut_target(&l, &p, "nope.lnk")), "NotFound");
    assert_eq!(kind(env.svc.show_shortcut_target("cloud:1", "a", "x.lnk")), "Unsupported");
}
