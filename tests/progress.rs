use ferrozip::archive::{self, CreateOptions, ExtractOptions, Existing};
use ferrozip::progress::{self, Progress};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

#[test]
fn progress_counts_and_cancel_leaves_nothing_behind() {
    let dir = std::env::temp_dir().join(format!("fz-progress-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("in")).unwrap();
    for i in 0..20 {
        std::fs::write(dir.join(format!("in/{i}")), vec![i as u8; 100_000]).unwrap();
    }
    for name in ["a.zip", "a.tar.gz"] {
        let out = dir.join(name);
        let p = Arc::new(Progress::default());
        progress::with(p.clone(), || archive::create(&out, &[dir.join("in")], &CreateOptions::default())).unwrap();
        assert_eq!(p.done.load(Relaxed), 2_000_000);
        assert_eq!(p.total.load(Relaxed), 2_000_000);

        let x = ExtractOptions { dest: dir.join(format!("{name}.out")), patterns: vec!["in/3".into()], existing: Existing::Skip, max_bytes: 1 << 30 };
        assert_eq!(archive::extract(&out, None, &x).unwrap().ok, 1);

        let stop = Arc::new(Progress::default());
        stop.cancel.store(true, Relaxed);
        let cancelled = dir.join(format!("cancelled-{name}"));
        assert!(progress::with(stop.clone(), || archive::create(&cancelled, &[dir.join("in")], &CreateOptions::default())).is_err());
        assert!(!cancelled.exists());
        assert!(progress::with(stop, || archive::test(&out, None)).is_err());
    }
    let leftovers = std::fs::read_dir(&dir).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".part")).count();
    assert_eq!(leftovers, 0);
    std::fs::remove_dir_all(&dir).unwrap();
}
