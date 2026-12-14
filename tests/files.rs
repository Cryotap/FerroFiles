use ferrozip::files::{self, Sort};
use ferrozip::progress::{self, Progress};
use std::fs;
use std::path::PathBuf;
use std::sync::{atomic::Ordering::Relaxed, Arc};

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ff-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn copy_move_rename_never_replace() {
    let d = scratch("ops");
    fs::create_dir_all(d.join("a/sub")).unwrap();
    fs::create_dir(d.join("b")).unwrap();
    fs::write(d.join("a/sub/big"), vec![7; 20_000_000]).unwrap();
    fs::write(d.join("a/x.txt"), "one").unwrap();

    let p = Arc::new(Progress::default());
    progress::with(p.clone(), || files::copy(&[d.join("a")], &d.join("b"))).unwrap();
    assert_eq!(p.done.load(Relaxed), 20_000_003);
    assert_eq!(fs::read(d.join("b/a/sub/big")).unwrap().len(), 20_000_000);
    files::copy(&[d.join("a")], &d.join("b")).unwrap();
    assert!(d.join("b/a (1)/x.txt").exists());

    assert!(files::copy(&[d.join("a")], &d.join("a/sub")).is_err());
    assert!(files::move_to(&[d.join("a")], &d.join("a")).is_err());

    fs::write(d.join("x.txt"), "two").unwrap();
    files::move_to(&[d.join("x.txt")], &d.join("a")).unwrap();
    assert_eq!(fs::read_to_string(d.join("a/x.txt")).unwrap(), "one");
    assert_eq!(fs::read_to_string(d.join("a/x (1).txt")).unwrap(), "two");

    assert!(files::rename(&d.join("a/x.txt"), "x (1).txt").is_err());
    assert!(files::rename(&d.join("a/x.txt"), "../escape").is_err());

    let stop = Arc::new(Progress::default());
    stop.cancel.store(true, Relaxed);
    assert!(progress::with(stop, || files::copy(&[d.join("a")], &d)).is_err());
    assert!(!d.join("a (1)").exists());
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn bin_round_trip() {
    let d = scratch("bin");
    let bin = d.join("Trash");
    fs::write(d.join("päper 100%.txt"), "keep me").unwrap();
    let names = files::trash(&[d.join("päper 100%.txt")], &bin).unwrap();
    assert!(!d.join("päper 100%.txt").exists());
    assert_eq!(files::bin_list(&bin).unwrap().len(), 1);
    fs::write(d.join("päper 100%.txt"), "newer").unwrap();
    let back = files::restore(&bin, &names).unwrap();
    assert_eq!(fs::read_to_string(&back[0]).unwrap(), "keep me");
    assert_eq!(fs::read_to_string(d.join("päper 100%.txt")).unwrap(), "newer");
    assert!(files::trash(&[d.clone()], &bin).is_err()); // would swallow the bin
    assert!(files::remove(&[PathBuf::from("/")]).is_err());
    files::trash(&[d.join("päper 100%.txt")], &bin).unwrap();
    files::empty_bin(&bin).unwrap();
    assert!(files::bin_list(&bin).unwrap().is_empty());
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn listing_search_and_sizes() {
    let d = scratch("find");
    for i in [1, 2, 10] {
        fs::write(d.join(format!("file{i}")), vec![0; i]).unwrap();
    }
    fs::create_dir_all(d.join("deep/deeper/.secret")).unwrap();
    fs::write(d.join("deep/deeper/Report.PDF"), vec![0; 500]).unwrap();
    fs::write(d.join("deep/deeper/.secret/report.pdf"), "x").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&d, d.join("deep/loop")).unwrap();
    let mut l = files::list(&d, false).unwrap();
    files::sort(&mut l, Sort::Name, false);
    assert_eq!(l.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["deep", "file1", "file2", "file10"]);
    assert_eq!(files::search(&d, "report", false, 100).unwrap().len(), 1);
    assert_eq!(files::search(&d, "*.pdf", true, 100).unwrap().len(), 2);
    let s = files::sizes(&d).unwrap();
    assert_eq!((s[0].name.as_str(), s[0].size), ("deep", 501));
    fs::remove_dir_all(&d).unwrap();
}
