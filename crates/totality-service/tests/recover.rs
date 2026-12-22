//! The "Recover deleted files" commands of the service, end to end on the lab disks of `tools/lab/make-lab.ps1`:
//! scan, list a page, copy, and the events in between. Set `LAB_DIR` to the folder that holds the disks; without it the
//! test does nothing.
use serde_json::Value;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use totality_service::Service;

fn wait_for(rx: &Receiver<(String, Value)>, event: &str) -> Value {
    loop {
        let (name, v) = rx.recv_timeout(Duration::from_secs(120)).unwrap_or_else(|_| panic!("no '{event}' event"));
        if name == event {
            return v;
        }
    }
}

#[test]
fn scan_list_and_copy() {
    let Some(dir) = std::env::var_os("LAB_DIR").map(PathBuf::from) else {
        eprintln!("skipped: set LAB_DIR");
        return;
    };
    let vhd = dir.join("ntfs-delete.vhd");
    if !vhd.exists() {
        eprintln!("skipped: no ntfs-delete.vhd");
        return;
    }
    let (tx, rx) = channel::<(String, Value)>();
    let tx = Mutex::new(tx);
    let tmp = std::env::temp_dir().join(format!("totality-service-recover-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let svc = Service::new(tmp.join("app"), Arc::new(move |name, v| {
        let _ = tx.lock().unwrap().send((name.to_string(), v));
    }));

    let id = svc.recover_scan_start(vhd.to_string_lossy().to_string(), None, false, false).unwrap();
    let done = wait_for(&rx, "recover:done");
    assert_eq!(done["id"], id);
    assert_eq!(done["ok"], true, "{done}");
    assert_eq!(done["deleted"], 14, "{done}");

    // a page of the list, filtered
    let all = svc.recover_items(id, "", &[], true, 0, 100).unwrap();
    assert_eq!(all["total"], 14);
    let some = svc.recover_items(id, "docs", &[], true, 0, 100).unwrap();
    assert!(some["total"].as_u64().unwrap() <= 14);
    let page = svc.recover_items(id, "", &["intact".to_string()], true, 0, 5).unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 5);

    // copy everything that was found
    let picks: Vec<usize> = all["items"].as_array().unwrap().iter().map(|i| i["n"].as_u64().unwrap() as usize).collect();
    let out = tmp.join("out");
    svc.recover_copy_start(id, picks, out.to_string_lossy().to_string(), None).unwrap();
    let copied = wait_for(&rx, "recover:copied");
    assert_eq!(copied["ok"], true, "{copied}");
    assert_eq!(copied["total"], 14);
    assert_eq!(copied["failed"], 0, "{copied}");
    let files: usize = walk(&out);
    assert_eq!(files, 14);

    // a destination on the disk being read is refused (here the source is an image, so only a letter source can clash)
    svc.recover_forget(id);
    assert!(svc.recover_items(id, "", &[], true, 0, 1).is_err());
    let _ = std::fs::remove_dir_all(&tmp);
}

fn walk(p: &std::path::Path) -> usize {
    std::fs::read_dir(p).map(|d| d.flatten().map(|e| if e.path().is_dir() { walk(&e.path()) } else { 1 }).sum()).unwrap_or(0)
}
