//! End-to-end sync through a real rclone, using its on-the-fly `:local:` backend as the "cloud".
//! Skipped (passes) when rclone is not installed.
use totality_cloud::{CloudRemote, Rclone};
use totality_core::session::{CancelToken, NoProgress};
use totality_sync::{plan, run, Pair, RunOptions};
use std::fs;
use std::path::Path;

fn sync(remote: &mut CloudRemote, pair: &Pair) -> totality_sync::Plan {
    let (p, l, r) = plan(remote, pair, false).unwrap();
    let cancel = CancelToken::new();
    let mut log = |_: &str| {};
    run(remote, pair, &p, &l, &r, &mut RunOptions { progress: &NoProgress, cancel: &cancel, log: &mut log }).unwrap();
    p
}

fn write(p: &Path, s: &str) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, s).unwrap();
}

#[test]
fn two_way_sync_with_rclone() {
    let Some(rc) = Rclone::find(None) else {
        eprintln!("rclone not installed: skipped");
        return;
    };
    let tmp = std::env::temp_dir().join(format!("totality-cloud-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let (local, cloud, state) = (tmp.join("pc"), tmp.join("cloud"), tmp.join("state.json"));
    fs::create_dir_all(&cloud).unwrap();
    let mut remote = CloudRemote::new(rc, &format!(":local:{}", cloud.to_string_lossy().replace('\\', "/")));
    let pair = Pair::new(&local, "work", &state).unwrap();

    write(&local.join("a.txt"), "one");
    write(&local.join("d/b.txt"), "two");
    let p = sync(&mut remote, &pair);
    assert_eq!(p.push.len() + p.mkdir_remote.len(), 3, "{p:?}");
    assert_eq!(fs::read_to_string(cloud.join("work/d/b.txt")).unwrap(), "two");

    // cloud-side edit and new file come down; nothing else moves
    write(&cloud.join("work/a.txt"), "one-edited-in-cloud");
    write(&cloud.join("work/new.txt"), "n");
    let p = sync(&mut remote, &pair);
    assert_eq!(p.pull.len(), 2, "{p:?}");
    assert_eq!(fs::read_to_string(local.join("a.txt")).unwrap(), "one-edited-in-cloud");
    assert!(sync(&mut remote, &pair).is_empty(), "second run must be a no-op");

    // local delete goes to the cloud trash, not into the void
    fs::remove_file(local.join("new.txt")).unwrap();
    let p = sync(&mut remote, &pair);
    assert_eq!(p.del_remote.len(), 1, "{p:?}");
    assert!(!cloud.join("work/new.txt").exists());
    let trashed = fs::read_dir(cloud.join("work/.totality-sync-trash")).unwrap().count();
    assert_eq!(trashed, 1);
    let _ = fs::remove_dir_all(&tmp);
}
