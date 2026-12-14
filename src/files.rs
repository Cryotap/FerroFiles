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

/// Where `p` is, with the folder part resolved but a final link left alone.
fn located(p: &Path) -> Result<PathBuf> {
    Ok(fs::canonicalize(p.parent().filter(|x| !x.as_os_str().is_empty()).unwrap_or(Path::new(".")))?.join(name_of(p)?))
}

/// Undo a move: put `from` back at exactly `to`, without replacing anything.
pub fn move_back(from: &Path, to: &Path) -> Result<()> {
    // A change of letter case only is the same file on case-insensitive drives.
    let case_only = from.parent() == to.parent() && name_of(from)?.to_lowercase() == name_of(to)?.to_lowercase();
    if exists(to) && !case_only {
        return bad(format!("{} exists again, so it was not replaced", to.display()));
    }
    move_one(from, to, &progress::current())
}

/// The top folder of the drive that holds `p`.
#[cfg(unix)]
fn volume_top(p: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let device = fs::symlink_metadata(p)?.dev();
    let mut top = p;
    while let Some(up) = top.parent() {
        if fs::symlink_metadata(up)?.dev() != device {
            break;
        }
        top = up;
    }
    Ok(top.to_path_buf())
}

/// What the bin is called on drives other than the one holding the main bin.
#[cfg(unix)]
fn volume_bin_name(bin: &Path) -> String {
    use std::os::unix::fs::MetadataExt;
    match bin.file_name().map(|n| n.to_string_lossy().into_owned()) {
        // A hidden bin such as ".FerroBin" keeps its name everywhere.
        Some(n) if n.starts_with('.') => n,
        _ => format!(".Trash-{}", fs::metadata("/proc/self").map_or(0, |m| m.uid())),
    }
}

/// Bins on other drives, found from the list of mounted file systems.
#[cfg(unix)]
fn volume_bins(bin: &Path) -> Vec<PathBuf> {
    let name = volume_bin_name(bin);
    let mut tops: Vec<PathBuf> = fs::read_to_string("/proc/self/mounts")
        .unwrap_or_default()
        .lines()
        .filter(|l| !matches!(l.split(' ').nth(2), Some("proc" | "sysfs" | "cgroup" | "cgroup2" | "devpts" | "autofs")))
        .filter_map(|l| l.split(' ').nth(1))
        .map(|m| PathBuf::from(m.replace("\\040", " ").replace("\\011", "\t").replace("\\134", "\\")))
        .collect();
    // Android memory cards.
    tops.extend(fs::read_dir("/storage").into_iter().flatten().flatten().map(|e| e.path()));
    let main = fs::canonicalize(bin).unwrap_or_else(|_| bin.to_path_buf());
    let mut out: Vec<PathBuf> = tops.iter().map(|t| t.join(&name)).filter(|b| *b != main && fs::symlink_metadata(b).is_ok_and(|m| m.is_dir()) && b.join("info").is_dir()).collect();
    out.sort();
    out.dedup();
    out
}

/// Put one item into one bin. `top` is set for a bin on another drive.
#[cfg(not(windows))]
fn trash_into(full: &Path, bin: &Path, top: Option<&Path>) -> Result<String> {
    let (files, info) = (bin.join("files"), bin.join("info"));
    // A bin that is a link could send files anywhere.
    if fs::symlink_metadata(bin).is_ok_and(|m| m.file_type().is_symlink()) {
        return bad(format!("{} is a link, so it is not used as a bin", bin.display()));
    }
    fs::create_dir_all(&files)?;
    fs::create_dir_all(&info)?;
    let bin_full = fs::canonicalize(bin)?;
    if bin_full.starts_with(full) || full.starts_with(&bin_full) {
        return bad("that is the bin itself; use permanent delete");
    }
    let base = name_of(full)?;
    let mut name = base.clone();
    let mut n = 1;
    while exists(&files.join(&name)) || info.join(format!("{name}.trashinfo")).exists() {
        name = format!("{n} {base}");
        n += 1;
    }
    let (y, mo, d, h, mi, s) = civil(seconds(Ok(SystemTime::now())));
    let note = info.join(format!("{name}.trashinfo"));
    // Other drives may be mounted elsewhere next time, so their paths are relative.
    let recorded = top.and_then(|t| full.strip_prefix(t).ok()).unwrap_or(full);
    fs::write(&note, format!("[Trash Info]\nPath={}\nDeletionDate={y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}\n", encode_path(recorded)))?;
    let moved = match top {
        // Last resort: the main bin on another drive, which means copying.
        None => move_one(full, &files.join(&name), &progress::current()),
        Some(_) => fs::rename(full, files.join(&name)),
    };
    if let Err(e) = moved {
        let _ = fs::remove_file(&note);
        return Err(e);
    }
    Ok(if top.is_some() { note.to_string_lossy().into_owned() } else { name })
}

/// Move items to the bin. Returns an id for each, for `restore` and undo.
/// Items on another drive go to a bin on that drive.
#[cfg(not(windows))]
pub fn trash(paths: &[PathBuf], bin: &Path) -> Result<Vec<String>> {
    let p = progress::current();
    let mut ids = Vec::new();
    for path in paths {
        p.check()?;
        protect(path)?;
        let full = located(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            fs::create_dir_all(bin)?;
            if fs::symlink_metadata(&full)?.dev() != fs::metadata(bin)?.dev() {
                let top = volume_top(&full)?;
                let other = top.join(volume_bin_name(bin));
                if let Ok(id) = trash_into(&full, &other, Some(&top)) {
                    ids.push(id);
                    continue;
                }
            }
        }
        ids.push(trash_into(&full, bin, None)?);
    }
    Ok(ids)
}

/// (id, original location, where the data is now, the note about it)
#[cfg(not(windows))]
fn bin_entries(bin: &Path) -> Vec<(String, PathBuf, PathBuf, PathBuf)> {
    #[allow(unused_mut)]
    let mut bins = vec![(bin.to_path_buf(), false)];
    #[cfg(unix)]
    bins.extend(volume_bins(bin).into_iter().map(|b| (b, true)));
    let mut out = Vec::new();
    for (folder, other) in bins {
        for e in fs::read_dir(folder.join("info")).into_iter().flatten().flatten() {
            let file = e.file_name().to_string_lossy().into_owned();
            let Some(name) = file.strip_suffix(".trashinfo") else { continue };
            let text = fs::read_to_string(e.path()).unwrap_or_default();
            let Some(recorded) = text.lines().find_map(|l| l.strip_prefix("Path=")) else { continue };
            let mut original = decode_path(recorded);
            if other && original.is_relative() {
                // Never let a bin on a removable drive point outside that drive.
                if original.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
                    continue;
                }
                original = folder.parent().unwrap_or(Path::new("/")).join(original);
            }
            let id = if other { e.path().to_string_lossy().into_owned() } else { name.to_string() };
            out.push((id, original, folder.join("files").join(name), e.path()));
        }
    }
    out.sort_by(|a, b| natural(&name_of(&a.1).unwrap_or_default(), &name_of(&b.1).unwrap_or_default()));
    out
}

/// (id, original location)
#[cfg(not(windows))]
pub fn bin_list(bin: &Path) -> Result<Vec<(String, PathBuf)>> {
    Ok(bin_entries(bin).into_iter().map(|e| (e.0, e.1)).collect())
}

/// Put items back where they came from (renamed if that spot is now taken).
#[cfg(not(windows))]
pub fn restore(bin: &Path, ids: &[String]) -> Result<Vec<PathBuf>> {
    let all = bin_entries(bin);
    let mut back = Vec::new();
    for id in ids {
        let (_, original, data, note) = all.iter().find(|x| &x.0 == id).ok_or_else(|| err(format!("{id} is not in the bin")))?;
        back.push(put_back(data, original)?);
        fs::remove_file(note)?;
    }
    Ok(back)
}

fn put_back(data: &Path, original: &Path) -> Result<PathBuf> {
    let parent = original.parent().filter(|p| p.is_absolute()).ok_or_else(|| err("the original location is unknown"))?;
    fs::create_dir_all(parent)?;
    let target = unique(parent, &name_of(original)?);
    move_one(data, &target, &progress::current())?;
    Ok(target)
}

#[cfg(not(windows))]
pub fn empty_bin(bin: &Path) -> Result<()> {
    for (_, _, data, note) in bin_entries(bin) {
        if exists(&data) {
            remove_one(&data)?;
        }
        fs::remove_file(note)?;
    }
    // Anything left in the main bin without a note.
    for sub in ["files", "info"] {
        if let Ok(entries) = fs::read_dir(bin.join(sub)) {
            for e in entries {
                remove_one(&e?.path())?;
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn recycle_folders() -> Vec<PathBuf> {
    ('A'..='Z')
        .flat_map(|d| fs::read_dir(format!("{d}:\\$Recycle.Bin")).into_iter().flatten().flatten())
        .map(|e| e.path())
        .collect()
}

/// (id, original location). The `bin` folder is not used on Windows.
#[cfg(windows)]
pub fn bin_list(_bin: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut out = crate::recyclebin::list(&recycle_folders());
    out.sort_by(|a, b| natural(&name_of(&a.1).unwrap_or_default(), &name_of(&b.1).unwrap_or_default()));
    Ok(out)
}

/// Move to the Recycle Bin and return the ids of the new entries, for undo.
/// Drives without a Recycle Bin make Windows ask first, and give no id.
#[cfg(windows)]
pub fn trash(paths: &[PathBuf], bin: &Path) -> Result<Vec<String>> {
    let before: std::collections::HashSet<String> = bin_list(bin)?.into_iter().map(|x| x.0).collect();
    let wanted: Vec<String> = paths.iter().filter_map(|p| std::path::absolute(p).ok()).map(|p| p.to_string_lossy().to_lowercase()).collect();
    recycle(paths)?;
    Ok(bin_list(bin)?.into_iter().filter(|(id, from)| !before.contains(id) && wanted.contains(&from.to_string_lossy().to_lowercase())).map(|x| x.0).collect())
}

#[cfg(windows)]
pub fn restore(bin: &Path, ids: &[String]) -> Result<Vec<PathBuf>> {
    let all = bin_list(bin)?;
    let mut back = Vec::new();
    for id in ids {
        let (_, original) = all.iter().find(|x| &x.0 == id).ok_or_else(|| err(format!("{id} is not in the bin")))?;
        let data = crate::recyclebin::data_of(Path::new(id)).ok_or_else(|| err("not a Recycle Bin entry"))?;
        back.push(put_back(&data, original)?);
        fs::remove_file(id)?;
    }
    Ok(back)
}

#[cfg(windows)]
pub fn empty_bin(bin: &Path) -> Result<()> {
    for (id, _) in bin_list(bin)? {
        if let Some(data) = crate::recyclebin::data_of(Path::new(&id)) {
            remove_one(&data)?;
        }
        fs::remove_file(id)?;
    }
    Ok(())
}

/// Windows has its own Recycle Bin.
#[cfg(windows)]
fn recycle(paths: &[PathBuf]) -> Result<()> {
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
