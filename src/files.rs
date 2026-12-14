//! File manager operations: listing, copy, move, rename, bin, search and folder sizes.
//! Long operations report to `progress::current()` and can be cancelled.
use crate::progress::{self, Progress};
use crate::util::*;
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub struct Item {
    pub name: String,
    pub path: PathBuf,
    pub dir: bool,
    pub link: bool,
    pub size: u64,
    pub mtime: i64,
}

fn seconds(t: io::Result<SystemTime>) -> i64 {
    t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64)
}

fn item(e: &fs::DirEntry) -> Item {
    let link = e.file_type().is_ok_and(|t| t.is_symlink());
    let meta = if link { fs::metadata(e.path()) } else { e.metadata() };
    let (dir, size, mtime) = meta.map_or((false, 0, 0), |m| (m.is_dir(), if m.is_dir() { 0 } else { m.len() }, seconds(m.modified())));
    Item { name: e.file_name().to_string_lossy().into_owned(), path: e.path(), dir, link, size, mtime }
}

pub fn list(dir: &Path, hidden: bool) -> Result<Vec<Item>> {
    Ok(fs::read_dir(dir)?.filter_map(|e| e.ok()).map(|e| item(&e)).filter(|i| hidden || !i.name.starts_with('.')).collect())
}

#[derive(Clone, Copy, PartialEq)]
pub enum Sort {
    Name,
    Size,
    Date,
    Type,
}

/// Compare names so that "file2" comes before "file10".
pub fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut s = String::new();
                    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
                        s.push(c);
                        it.next();
                    }
                    s.trim_start_matches('0').to_string()
                };
                let (n, m) = (take(&mut x), take(&mut y));
                let order = n.len().cmp(&m.len()).then_with(|| n.cmp(&m));
                if order.is_ne() {
                    return order;
                }
            }
            (Some(c), Some(d)) => {
                let order = c.to_lowercase().cmp(d.to_lowercase());
                if order.is_ne() {
                    return order;
                }
                x.next();
                y.next();
            }
            (c, d) => return c.is_some().cmp(&d.is_some()).then_with(|| a.cmp(b)),
        }
    }
}

/// Folders first, then by the chosen column.
pub fn sort(items: &mut [Item], by: Sort, descending: bool) {
    let ext = |n: &str| n.rsplit_once('.').map_or(String::new(), |x| x.1.to_lowercase());
    items.sort_by(|a, b| {
        let order = match by {
            Sort::Name => natural(&a.name, &b.name),
            Sort::Size => a.size.cmp(&b.size).then_with(|| natural(&a.name, &b.name)),
            Sort::Date => a.mtime.cmp(&b.mtime).then_with(|| natural(&a.name, &b.name)),
            Sort::Type => ext(&a.name).cmp(&ext(&b.name)).then_with(|| natural(&a.name, &b.name)),
        };
        b.dir.cmp(&a.dir).then(if descending { order.reverse() } else { order })
    });
}

fn exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

/// A path in `dir` that is not taken: "name (1).ext" and so on.
pub fn unique(dir: &Path, name: &str) -> PathBuf {
    let mut p = dir.join(name);
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && !dir.join(name).is_dir() => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    let mut n = 1;
    while exists(&p) {
        p = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    p
}

fn name_of(p: &Path) -> Result<String> {
    Ok(p.file_name().ok_or_else(|| err("that location cannot be moved or copied"))?.to_string_lossy().into_owned())
}

fn tree_size(p: &Path, progress: &Progress) -> Result<u64> {
    progress.check()?;
    let m = fs::symlink_metadata(p)?;
    if !m.is_dir() {
        return Ok(if m.is_file() { m.len() } else { 0 });
    }
    let mut total = 0;
    for e in fs::read_dir(p)? {
        total += tree_size(&e?.path(), progress)?;
    }
    Ok(total)
}

fn refuse_into_itself(src: &Path, dest: &Path) -> Result<()> {
    if fs::symlink_metadata(src)?.is_dir() && fs::canonicalize(dest)?.starts_with(fs::canonicalize(src)?) {
        return bad("a folder cannot be put inside itself");
    }
    Ok(())
}

fn copy_file(src: &Path, target: &Path, progress: &Progress) -> Result<()> {
    let mut input = File::open(src)?;
    let meta = input.metadata()?;
    let part = target.with_file_name(format!(".{}.ffpart", name_of(target)?));
    let mut output = fs::OpenOptions::new().write(true).create_new(true).open(&part)?;
    let done = (|| {
        loop {
            progress.check()?;
            // Lets the operating system copy the data itself where it can.
            let n = io::copy(&mut (&mut input).take(8 << 20), &mut output)?;
            progress.add(n)?;
            if n == 0 {
                break;
            }
        }
        output.flush()?;
        // Not every file system accepts these; the copy is still good.
        if let Ok(t) = meta.modified() {
            let _ = output.set_modified(t);
        }
        let _ = fs::set_permissions(&part, meta.permissions());
        if exists(target) {
            return bad("the destination appeared while copying");
        }
        fs::rename(&part, target)
    })();
    if done.is_err() {
        let _ = fs::remove_file(&part);
    }
    done
}

fn copy_tree(src: &Path, target: &Path, progress: &Progress) -> Result<()> {
    let m = fs::symlink_metadata(src)?;
    if m.is_dir() {
        fs::create_dir(target)?;
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_tree(&e.path(), &target.join(e.file_name()), progress)?;
        }
        Ok(())
    } else if m.is_file() {
        copy_file(src, target, progress)
    } else {
        #[cfg(unix)]
        if m.file_type().is_symlink() {
            return std::os::unix::fs::symlink(fs::read_link(src)?, target);
        }
        bad(format!("{}: links and special files are not copied", src.display()))
    }
}

/// Copy into `dest`, never replacing anything. Returns (source, new copy) pairs.
pub fn copy(sources: &[PathBuf], dest: &Path) -> Result<Vec<(PathBuf, PathBuf)>> {
    let p = progress::current();
    let mut total = 0;
    for s in sources {
        refuse_into_itself(s, dest)?;
        total += tree_size(s, &p)?;
    }
    p.start(total);
    let mut done = Vec::new();
    for s in sources {
        let target = unique(dest, &name_of(s)?);
        if let Err(e) = copy_tree(s, &target, &p) {
            // Remove the half-made copy; earlier items stay.
            let _ = remove_one(&target);
            return Err(e);
        }
        done.push((s.clone(), target));
    }
    Ok(done)
}

fn move_one(src: &Path, target: &Path, p: &Progress) -> Result<()> {
    match fs::rename(src, target) {
        Ok(()) => Ok(()),
        // Another drive: copy completely, then delete the original.
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            if let Err(e) = copy_tree(src, target, p) {
                let _ = remove_one(target);
                return Err(e);
            }
            remove_one(src)
        }
        Err(e) => Err(e),
    }
}

/// Move into `dest`, never replacing anything. Returns (from, to) pairs.
pub fn move_to(sources: &[PathBuf], dest: &Path) -> Result<Vec<(PathBuf, PathBuf)>> {
    let p = progress::current();
    let mut done = Vec::new();
    for s in sources {
        p.check()?;
        refuse_into_itself(s, dest)?;
        if s.parent().is_some_and(|parent| fs::canonicalize(parent).ok() == fs::canonicalize(dest).ok()) {
            continue;
        }
        let target = unique(dest, &name_of(s)?);
        move_one(s, &target, &p)?;
        done.push((s.clone(), target));
    }
    Ok(done)
}

fn valid_name(name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') || (cfg!(windows) && name.chars().any(|c| "\\<>:\"|?*".contains(c))) {
        return bad("that name is not allowed");
    }
    Ok(())
}

pub fn rename(path: &Path, name: &str) -> Result<PathBuf> {
    valid_name(name)?;
    let target = path.with_file_name(name);
    // A change of letter case only is allowed on case-insensitive drives.
    let case_only = name_of(path)?.to_lowercase() == name.to_lowercase();
    if exists(&target) && !case_only {
        return bad("something with that name already exists");
    }
    fs::rename(path, &target)?;
    Ok(target)
}

pub fn new_folder(dir: &Path, name: &str) -> Result<PathBuf> {
    valid_name(name)?;
    let p = dir.join(name);
    fs::create_dir(&p)?;
    Ok(p)
}

fn remove_one(p: &Path) -> Result<()> {
    if fs::symlink_metadata(p)?.is_dir() {
        fs::remove_dir_all(p)
    } else {
        fs::remove_file(p)
    }
}

/// Refuse to delete a drive root or the home folder.
fn protect(p: &Path) -> Result<()> {
    let full = fs::canonicalize(p.parent().filter(|x| !x.as_os_str().is_empty()).unwrap_or(Path::new(".")))?.join(name_of(p)?);
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    if full.parent().is_none() || home.is_some_and(|h| fs::canonicalize(h).is_ok_and(|h| h.starts_with(&full))) {
        return bad(format!("{} is protected", p.display()));
    }
    Ok(())
}

/// Delete permanently. Links are removed without touching what they point to.
pub fn remove(paths: &[PathBuf]) -> Result<()> {
    let p = progress::current();
    p.start(paths.len() as u64);
    for path in paths {
        protect(path)?;
        remove_one(path)?;
        p.add(1)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- bin

/// The bin folder in the freedesktop.org layout (used on Linux and Android).
pub fn default_bin() -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"));
    data.join("Trash")
}

fn encode_path(p: &Path) -> String {
    p.to_string_lossy().bytes().map(|b| if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn decode_path(s: &str) -> PathBuf {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        let hex = if b[i] == b'%' { s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) } else { None };
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    PathBuf::from(String::from_utf8_lossy(&out).into_owned())
}

/// Move items to the bin. Returns their names inside the bin, for undo.
pub fn trash(paths: &[PathBuf], bin: &Path) -> Result<Vec<String>> {
    let (files, info) = (bin.join("files"), bin.join("info"));
    fs::create_dir_all(&files)?;
    fs::create_dir_all(&info)?;
    let bin_full = fs::canonicalize(bin)?;
    let p = progress::current();
    let mut names = Vec::new();
    for path in paths {
        p.check()?;
        protect(path)?;
        let full = fs::canonicalize(path.parent().filter(|x| !x.as_os_str().is_empty()).unwrap_or(Path::new(".")))?.join(name_of(path)?);
        if bin_full.starts_with(&full) || full.starts_with(&bin_full) {
            return bad("that is the bin itself; use permanent delete");
        }
        let base = name_of(path)?;
        let mut name = base.clone();
        let mut n = 1;
        while exists(&files.join(&name)) || info.join(format!("{name}.trashinfo")).exists() {
            name = format!("{n} {base}");
            n += 1;
        }
        let (y, mo, d, h, mi, s) = civil(seconds(Ok(SystemTime::now())));
        let note = info.join(format!("{name}.trashinfo"));
        fs::write(&note, format!("[Trash Info]\nPath={}\nDeletionDate={y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}\n", encode_path(&full)))?;
        if let Err(e) = fs::rename(path, files.join(&name)) {
            let _ = fs::remove_file(note);
            return if e.kind() == io::ErrorKind::CrossesDevices { bad("this drive has no bin; use permanent delete") } else { Err(e) };
        }
        names.push(name);
    }
    Ok(names)
}

/// (name in bin, original location)
pub fn bin_list(bin: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(bin.join("info")) else { return Ok(out) };
    for e in entries.filter_map(|e| e.ok()) {
        let file = e.file_name().to_string_lossy().into_owned();
        let Some(name) = file.strip_suffix(".trashinfo") else { continue };
        let text = fs::read_to_string(e.path()).unwrap_or_default();
        if let Some(path) = text.lines().find_map(|l| l.strip_prefix("Path=")) {
            out.push((name.to_string(), decode_path(path)));
        }
    }
    out.sort_by(|a, b| natural(&a.0, &b.0));
    Ok(out)
}

/// Put items back where they came from (renamed if that spot is now taken).
pub fn restore(bin: &Path, names: &[String]) -> Result<Vec<PathBuf>> {
    let all = bin_list(bin)?;
    let mut back = Vec::new();
    for n in names {
        let (_, original) = all.iter().find(|x| &x.0 == n).ok_or_else(|| err(format!("{n} is not in the bin")))?;
        let parent = original.parent().filter(|p| p.is_absolute()).ok_or_else(|| err("the original location is unknown"))?;
        fs::create_dir_all(parent)?;
        let target = unique(parent, &name_of(original)?);
        move_one(&bin.join("files").join(n), &target, &progress::current())?;
        fs::remove_file(bin.join("info").join(format!("{n}.trashinfo")))?;
        back.push(target);
    }
    Ok(back)
}

pub fn empty_bin(bin: &Path) -> Result<()> {
    for sub in ["files", "info"] {
        if let Ok(entries) = fs::read_dir(bin.join(sub)) {
            for e in entries {
                remove_one(&e?.path())?;
            }
        }
    }
    Ok(())
}

/// Windows has its own Recycle Bin.
#[cfg(windows)]
pub fn recycle(paths: &[PathBuf]) -> Result<()> {
    #[repr(C)]
    struct FileOp {
        window: *mut std::ffi::c_void,
        func: u32,
        from: *const u16,
        to: *const u16,
        flags: u16,
        aborted: i32,
        mappings: *mut std::ffi::c_void,
        title: *const u16,
    }
    #[link(name = "shell32")]
    extern "system" {
        fn SHFileOperationW(op: *mut FileOp) -> i32;
    }
    use std::os::windows::ffi::OsStrExt;
    let mut from: Vec<u16> = Vec::new();
    for p in paths {
        protect(p)?;
        from.extend(std::path::absolute(p)?.as_os_str().encode_wide());
        from.push(0);
    }
    from.push(0);
    // delete, allowing undo; ask only if something would be destroyed for good
    let mut op = FileOp { window: std::ptr::null_mut(), func: 3, from: from.as_ptr(), to: std::ptr::null(), flags: 0x40 | 0x10 | 0x4 | 0x400 | 0x4000, aborted: 0, mappings: std::ptr::null_mut(), title: std::ptr::null() };
    // SAFETY: `op` matches SHFILEOPSTRUCTW on 64-bit Windows and `from` is doubly NUL terminated.
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 || op.aborted != 0 {
        return bad(format!("could not move to the Recycle Bin (code {code})"));
    }
    Ok(())
}

// ---------------------------------------------------------------- search and sizes

/// Find names containing `query` (or matching it as a `*`/`?` pattern) below `root`,
/// searching several folders at once.
pub fn search(root: &Path, query: &str, hidden: bool, limit: usize) -> Result<Vec<Item>> {
    let needle = query.to_lowercase();
    let pattern = needle.contains(['*', '?']);
    let p = progress::current();
    // (folders waiting, workers busy)
    let queue = Mutex::new((VecDeque::from([root.to_path_buf()]), 0usize));
    let wake = Condvar::new();
    let found = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
    std::thread::scope(|s| {
        for _ in 0..threads {
            let p: Arc<Progress> = p.clone();
            let (queue, wake, found, needle) = (&queue, &wake, &found, &needle);
            s.spawn(move || loop {
                let mut q = queue.lock().unwrap();
                while q.0.is_empty() && q.1 > 0 {
                    q = wake.wait(q).unwrap();
                }
                let Some(dir) = q.0.pop_front() else { break };
                q.1 += 1;
                drop(q);
                let mut deeper = Vec::new();
                let full = found.lock().unwrap().len() >= limit;
                if !full && p.check().is_ok() {
                    for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
                        let name = e.file_name().to_string_lossy().into_owned();
                        if !hidden && name.starts_with('.') {
                            continue;
                        }
                        let lower = name.to_lowercase();
                        if if pattern { wildcard(needle, &lower) } else { lower.contains(needle.as_str()) } {
                            found.lock().unwrap().push(item(&e));
                        }
                        // Links are not followed, so loops cannot occur.
                        if e.file_type().is_ok_and(|t| t.is_dir()) {
                            deeper.push(e.path());
                        }
                    }
                }
                let _ = p.add(1);
                let mut q = queue.lock().unwrap();
                q.0.extend(deeper);
                q.1 -= 1;
                wake.notify_all();
            });
        }
    });
    p.check()?;
    let mut out = found.into_inner().unwrap();
    out.truncate(limit);
    out.sort_by(|a, b| natural(&a.name, &b.name));
    Ok(out)
}

/// Everything directly in `dir` with folder sizes added up, largest first.
pub fn sizes(dir: &Path) -> Result<Vec<Item>> {
    fn total(p: &Path, progress: &Progress) -> u64 {
        if progress.check().is_err() {
            return 0;
        }
        fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| match e.metadata() {
                Ok(m) if m.is_dir() => total(&e.path(), progress),
                Ok(m) if m.is_file() => m.len(),
                _ => 0,
            })
            .sum()
    }
    let p = progress::current();
    let mut items = list(dir, true)?;
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
    let share = items.len().div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for chunk in items.chunks_mut(share) {
            let p = p.clone();
            s.spawn(move || {
                for i in chunk {
                    if i.dir && !i.link {
                        i.size = total(&i.path, &p);
                    }
                }
            });
        }
    });
    p.check()?;
    items.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| natural(&a.name, &b.name)));
    Ok(items)
}
