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

// On Windows this would touch your real Recycle Bin; CI checks that part separately.
#[cfg(not(windows))]
#[test]
fn bin_round_trip() {
    let d = scratch("bin");
    // A unique hidden name, so that bins belonging to you on other drives are never touched.
    let bin = d.join(format!(".TestTrash{}", std::process::id()));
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

/// A `$I` file as Windows 10 writes it.
fn info(path: &str) -> Vec<u8> {
    let mut d = Vec::new();
    for n in [2u64, 5, 0] {
        d.extend(n.to_le_bytes());
    }
    let name: Vec<u16> = path.encode_utf16().chain([0]).collect();
    d.extend((name.len() as u32).to_le_bytes());
    d.extend(name.iter().flat_map(|c| c.to_le_bytes()));
    d
}

#[test]
fn recycle_bin_records() {
    use ferrozip::recyclebin;
    let dir = std::env::temp_dir().join(format!("ff-recycle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("$IABC.txt"), info("C:\\Users\\me\\héllo.txt")).unwrap();
    std::fs::write(dir.join("$RABC.txt"), "data").unwrap();
    // A record whose data is gone, and a damaged one, are both ignored.
    std::fs::write(dir.join("$IDEF.txt"), info("C:\\gone")).unwrap();
    std::fs::write(dir.join("$IGHI.txt"), [2, 0, 0]).unwrap();
    std::fs::write(dir.join("$RGHI.txt"), "x").unwrap();
    let found = recyclebin::list(&[dir.clone()]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].1.to_string_lossy(), "C:\\Users\\me\\héllo.txt");
    assert_eq!(recyclebin::data_of(std::path::Path::new(&found[0].0)).unwrap(), dir.join("$RABC.txt"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Items on another drive get a bin on that drive, and undo still works.
#[cfg(target_os = "linux")]
#[test]
fn bin_on_another_drive() {
    use std::os::unix::fs::MetadataExt;
    let home = std::env::temp_dir().join(format!("ff-volume-{}", std::process::id()));
    let other = std::path::PathBuf::from(format!("/dev/shm/ff-other-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    // Only meaningful where /dev/shm really is a separate file system.
    let usable = std::fs::create_dir_all(&other).is_ok() && std::fs::metadata(&other).unwrap().dev() != std::fs::metadata(&home).unwrap().dev();
    if usable {
        let file = other.join("a.txt");
        std::fs::write(&file, "hello").unwrap();
        let bin = home.join(format!(".TestBin{}", std::process::id()));
        let ids = files::trash(&[file.clone()], &bin).unwrap();
        assert!(!file.exists() && ids[0].starts_with("/dev/shm/.TestBin"), "{ids:?}");
        assert!(files::bin_list(&bin).unwrap().iter().any(|x| x.0 == ids[0] && x.1 == file));
        files::restore(&bin, &ids).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello");
        files::trash(&[file.clone()], &bin).unwrap();
        files::empty_bin(&bin).unwrap();
        assert!(files::bin_list(&bin).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(format!("/dev/shm/.TestBin{}", std::process::id()));
    }
    let _ = std::fs::remove_dir_all(&other);
    let _ = std::fs::remove_dir_all(&home);
}
