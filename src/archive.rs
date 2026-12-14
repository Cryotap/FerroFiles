//! One interface over every format, plus the operations built on it.
use crate::crypto::{random, Sha};
use crate::deflate::deflate;
use crate::inflate::inflate;
use crate::progress::{self, Tracked};
use crate::split::{split, SplitReader};
use crate::util::*;
use crate::{fzs, fzx, lzma, sevenz, tar, zip};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub is_link: bool,
    pub size: u64,
    pub packed: u64,
    pub mtime: i64,
    pub mode: u32,
    pub encrypted: bool,
    pub method: &'static str,
}

/// Receives entries while an archive is read.
pub trait Sink {
    /// Return a writer to receive the entry's data, or `None` to skip it.
    fn begin(&mut self, e: &Entry) -> Result<Option<Box<dyn Write>>>;
    /// Called after the writer has been dropped.
    fn end(&mut self, e: &Entry, result: Result<()>) -> Result<()>;
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Zip,
    SevenZ,
    Tar,
    TarGz,
    TarXz,
    Gz,
    Xz,
    Fzx,
    Fzs,
}

struct ChanWriter(mpsc::SyncSender<Vec<u8>>, Vec<u8>);
impl Write for ChanWriter {
    fn write(&mut self, b: &[u8]) -> Result<usize> {
        self.1.extend_from_slice(b);
        if self.1.len() >= 1 << 16 {
            self.flush()?;
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> Result<()> {
        if !self.1.is_empty() {
            self.0.send(std::mem::take(&mut self.1)).map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        }
        Ok(())
    }
}
struct ChanReader(mpsc::Receiver<Vec<u8>>, Vec<u8>, usize);
impl Read for ChanReader {
    fn read(&mut self, b: &mut [u8]) -> Result<usize> {
        if self.2 == self.1.len() {
            match self.0.recv() {
                Ok(v) => {
                    self.1 = v;
                    self.2 = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let n = b.len().min(self.1.len() - self.2);
        b[..n].copy_from_slice(&self.1[self.2..self.2 + n]);
        self.2 += n;
        Ok(n)
    }
}

/// Run `producer` on another thread and feed its output to `consumer`.
fn pipe<T>(producer: impl FnOnce(&mut dyn Write) -> Result<()> + Send, consumer: impl FnOnce(&mut dyn Read) -> Result<T>) -> Result<T> {
    let (tx, rx) = mpsc::sync_channel(8);
    std::thread::scope(|s| {
        let h = s.spawn(move || {
            let mut w = ChanWriter(tx, Vec::new());
            producer(&mut w).and_then(|_| w.flush())
        });
        let mut r = ChanReader(rx, Vec::new(), 0);
        let out = consumer(&mut r).and_then(|v| {
            io::copy(&mut r, &mut io::sink())?;
            Ok(v)
        });
        drop(r);
        match h.join().expect("worker thread panicked") {
            Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(e),
            _ => out,
        }
    })
}

fn gzip_header(r: &mut dyn BufRead) -> Result<Option<String>> {
    let h = read_vec(r, 10)?;
    if h[0] != 0x1f || h[1] != 0x8b || h[2] != 8 {
        return bad("not a gzip file");
    }
    let flags = h[3];
    if flags & 4 != 0 {
        let n = le16(&read_vec(r, 2)?, 0);
        read_vec(r, n as usize)?;
    }
    let mut name = None;
    for bit in [8, 16] {
        if flags & bit != 0 {
            let mut s = Vec::new();
            (&mut *r).take(65536).read_until(0, &mut s)?;
            s.pop();
            if bit == 8 {
                name = Some(String::from_utf8_lossy(&s).into_owned());
            }
        }
    }
    if flags & 2 != 0 {
        read_vec(r, 2)?;
    }
    Ok(name)
}

pub fn gunzip(r: &mut dyn BufRead, out: &mut dyn Write) -> Result<()> {
    let mut r = r;
    loop {
        gzip_header(&mut r)?;
        let mut w = CrcWriter::new(&mut *out);
        let mut trailer = inflate(&mut r, &mut w)?;
        let more = 8usize.saturating_sub(trailer.len());
        trailer.extend(read_vec(&mut r, more)?);
        if le32(&trailer, 0) != w.crc.value() || le32(&trailer, 4) != w.len as u32 {
            return bad("gzip: CRC mismatch");
        }
        if r.fill_buf()?.first() != Some(&0x1f) {
            return Ok(());
        }
    }
}

pub fn gzip(r: &mut dyn Read, w: &mut dyn Write, level: u8, threads: usize) -> Result<()> {
    w.write_all(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255])?;
    let st = deflate(r, w, level, threads)?;
    w.write_all(&st.crc.to_le_bytes())?;
    w.write_all(&(st.read as u32).to_le_bytes())
}

fn base_name(path: &Path) -> String {
    let n = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    n.strip_suffix(".001").map(str::to_string).unwrap_or(n)
}

fn source(path: &Path) -> Result<Box<dyn ReadSeek>> {
    Ok(if path.to_string_lossy().ends_with(".001") {
        Box::new(SplitReader::open(path)?)
    } else {
        Box::new(File::open(path)?)
    })
}

pub fn detect(path: &Path) -> Result<Kind> {
    let mut r = source(path)?;
    let mut h = [0u8; 512];
    let n = read_full(&mut r, &mut h)?;
    let h = &h[..n];
    let name = base_name(path).to_lowercase();
    Ok(if h.starts_with(b"PK\x03\x04") || h.starts_with(b"PK\x05\x06") {
        Kind::Zip
    } else if h.starts_with(b"7z\xBC\xAF\x27\x1C") {
        Kind::SevenZ
    } else if h.starts_with(b"FZX1") {
        Kind::Fzx
    } else if h.starts_with(b"FZS1") {
        Kind::Fzs
    } else if h.starts_with(&[0x1f, 0x8b]) {
        if name.ends_with(".tar.gz") || name.ends_with(".tgz") { Kind::TarGz } else { Kind::Gz }
    } else if h.starts_with(b"\xFD7zXZ\0") {
        if name.ends_with(".tar.xz") || name.ends_with(".txz") { Kind::TarXz } else { Kind::Xz }
    } else if h.starts_with(b"Rar!") {
        return bad("RAR archives are not supported in this version");
    } else if h.len() > 262 && h[257..262] == *b"ustar" || name.ends_with(".tar") {
        Kind::Tar
    } else if name.ends_with(".zip") {
        Kind::Zip
    } else {
        return bad("unknown archive format");
    })
}

struct TrackedSink<'a>(&'a mut dyn Sink, std::sync::Arc<progress::Progress>);
impl Sink for TrackedSink<'_> {
    fn begin(&mut self, e: &Entry) -> Result<Option<Box<dyn Write>>> {
        self.1.check()?;
        Ok(self.0.begin(e)?.map(|w| Box::new(Tracked(w, self.1.clone())) as Box<dyn Write>))
    }
    fn end(&mut self, e: &Entry, result: Result<()>) -> Result<()> {
        self.0.end(e, result)
    }
}

/// Stream every entry of an archive into `sink`.
pub fn read(path: &Path, password: Option<&str>, sink: &mut dyn Sink) -> Result<()> {
    let p = progress::current();
    read_all(path, password, &mut TrackedSink(sink, p.clone()))?;
    p.check()
}

fn read_all(path: &Path, password: Option<&str>, sink: &mut dyn Sink) -> Result<()> {
    let kind = detect(path)?;
    let mut src = source(path)?;
    match kind {
        Kind::Zip => zip::read(&mut src, password, sink),
        Kind::SevenZ => sevenz::read(&mut src, sink),
        Kind::Tar => tar::read(&mut BufReader::new(src), sink),
        Kind::TarGz => pipe(move |w| gunzip(&mut BufReader::new(src), w), |r| tar::read(r, sink)),
        Kind::TarXz => pipe(move |w| lzma::xz(&mut BufReader::new(src), w), |r| tar::read(r, sink)),
        Kind::Fzx => pipe(move |w| fzx::decompress(&mut BufReader::new(src), w), |r| tar::read(r, sink)),
        Kind::Fzs => pipe(move |w| fzs::decompress(&mut BufReader::new(src), w), |r| tar::read(r, sink)),
        Kind::Gz | Kind::Xz => {
            let e = single_entry(path, kind, &mut src)?;
            if let Some(mut w) = sink.begin(&e)? {
                src.seek(SeekFrom::Start(0))?;
                let mut r = BufReader::new(src);
                let res = if kind == Kind::Gz { gunzip(&mut r, &mut w) } else { lzma::xz(&mut r, &mut w) };
                let res = res.and_then(|_| w.flush());
                drop(w);
                sink.end(&e, res)?;
            }
            Ok(())
        }
    }
}

fn single_entry(path: &Path, kind: Kind, src: &mut dyn ReadSeek) -> Result<Entry> {
    let packed = src.seek(SeekFrom::End(0))?;
    let stem = base_name(path);
    let mut name = stem.strip_suffix(".gz").or_else(|| stem.strip_suffix(".xz")).map(str::to_string).unwrap_or(format!("{stem}.out"));
    let mut size = 0;
    if kind == Kind::Gz && packed >= 18 {
        src.seek(SeekFrom::Start(0))?;
        if let Some(n) = gzip_header(&mut BufReader::new(&mut *src))? {
            if !n.is_empty() {
                name = n.rsplit(['/', '\\']).next().unwrap_or("data").to_string();
            }
        }
        src.seek(SeekFrom::End(-4))?;
        size = le32(&read_vec(src, 4)?, 0) as u64;
    }
    Ok(Entry { name, is_dir: false, is_link: false, size, packed, mtime: 0, mode: 0, encrypted: false, method: if kind == Kind::Gz { "gzip" } else { "xz" } })
}

struct Collect(Vec<Entry>);
impl Sink for Collect {
    fn begin(&mut self, e: &Entry) -> Result<Option<Box<dyn Write>>> {
        self.0.push(e.clone());
        Ok(None)
    }
    fn end(&mut self, _: &Entry, r: Result<()>) -> Result<()> {
        r
    }
}

pub fn list(path: &Path) -> Result<Vec<Entry>> {
    let kind = detect(path)?;
    let mut src = source(path)?;
    match kind {
        Kind::Zip => zip::list(&mut src),
        Kind::SevenZ => sevenz::list(&mut src),
        Kind::Gz | Kind::Xz => Ok(vec![single_entry(path, kind, &mut src)?]),
        _ => {
            let mut c = Collect(Vec::new());
            read(path, None, &mut c)?;
            Ok(c.0)
        }
    }
}

/// Turn an archive entry name into a safe relative path, or reject it.
pub fn safe_path(name: &str) -> Option<PathBuf> {
    let name = name.replace('\\', "/");
    if name.starts_with('/') || name.contains('\0') {
        return None;
    }
    let mut out = PathBuf::new();
    for part in name.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return None;
        }
        if cfg!(windows) {
            let stem = part.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
            let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
            if device || part.ends_with(['.', ' ']) || part.chars().any(|c| "<>:\"|?*".contains(c) || c < ' ') {
                return None;
            }
        }
        out.push(part);
    }
    (out.components().all(|c| matches!(c, Component::Normal(_))) && !out.as_os_str().is_empty()).then_some(out)
}

#[derive(Default, Debug)]
pub struct Report {
    pub ok: usize,
    pub skipped: Vec<String>,
    pub failed: Vec<(String, String)>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Existing {
    Skip,
    Overwrite,
    Rename,
}

pub struct ExtractOptions {
    pub dest: PathBuf,
    pub patterns: Vec<String>,
    pub existing: Existing,
    pub max_bytes: u64,
}

/// Entry name with `/` separators and without a leading `./` or trailing `/`.
pub fn normalize(name: &str) -> String {
    let name = name.replace('\\', "/");
    let mut s = name.as_str();
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    s.trim_end_matches('/').to_string()
}

fn selected(patterns: &[String], name: &str) -> bool {
    let name = &normalize(name);
    patterns.is_empty()
        || patterns.iter().any(|p| {
            let p = p.trim_end_matches('/');
            wildcard(p, name) || name.starts_with(&format!("{p}/"))
        })
}

struct Limited {
    file: BufWriter<File>,
    used: Rc<Cell<u64>>,
    max: u64,
}
impl Write for Limited {
    fn write(&mut self, b: &[u8]) -> Result<usize> {
        self.used.set(self.used.get() + b.len() as u64);
        if self.used.get() > self.max {
            return bad("size limit exceeded (possible zip bomb); raise it with --max-size");
        }
        self.file.write_all(b)?;
        Ok(b.len())
    }
    fn flush(&mut self) -> Result<()> {
        self.file.flush()
    }
}

struct Extractor<'a> {
    o: &'a ExtractOptions,
    used: Rc<Cell<u64>>,
    pending: Option<(PathBuf, PathBuf)>,
    report: Report,
}
impl Drop for Extractor<'_> {
    fn drop(&mut self) {
        if let Some((tmp, _)) = self.pending.take() {
            let _ = fs::remove_file(tmp);
        }
    }
}

/// Create `rel` under `root` without ever following a symlink that is already there.
fn make_dirs(root: &Path, rel: &Path) -> Result<PathBuf> {
    let mut p = root.to_path_buf();
    for c in rel.components() {
        p.push(c);
        match fs::symlink_metadata(&p) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return bad(format!("{} exists and is not a folder", p.display())),
            Err(_) => fs::create_dir(&p)?,
        }
    }
    Ok(p)
}

fn temp_name(dir: &Path) -> Result<PathBuf> {
    let mut r = [0u8; 8];
    random(&mut r)?;
    Ok(dir.join(format!(".fz-{:016x}.part", u64::from_le_bytes(r))))
}

impl Sink for Extractor<'_> {
    fn begin(&mut self, e: &Entry) -> Result<Option<Box<dyn Write>>> {
        if !selected(&self.o.patterns, &e.name) {
            return Ok(None);
        }
        let Some(rel) = safe_path(&e.name) else {
            self.report.skipped.push(format!("{} (unsafe path)", e.name));
            return Ok(None);
        };
        if e.is_link {
            self.report.skipped.push(format!("{} (link)", e.name));
            return Ok(None);
        }
        let made = make_dirs(&self.o.dest, if e.is_dir { &rel } else { rel.parent().unwrap_or(Path::new("")) });
        let dir = match made {
            Ok(d) => d,
            Err(err) => {
                self.report.failed.push((e.name.clone(), err.to_string()));
                return Ok(None);
            }
        };
        if e.is_dir {
            return Ok(None);
        }
        let mut target = dir.join(rel.file_name().unwrap_or_default());
        if fs::symlink_metadata(&target).is_ok() {
            match self.o.existing {
                Existing::Skip => {
                    self.report.skipped.push(format!("{} (already exists)", e.name));
                    return Ok(None);
                }
                Existing::Overwrite => {}
                Existing::Rename => {
                    let stem = target.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                    let ext = target.extension().map(|x| format!(".{}", x.to_string_lossy())).unwrap_or_default();
                    let mut n = 1;
                    while fs::symlink_metadata(&target).is_ok() {
                        target = dir.join(format!("{stem} ({n}){ext}"));
                        n += 1;
                    }
                }
            }
        }
        let tmp = temp_name(&dir)?;
        let file = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        self.pending = Some((tmp, target));
        Ok(Some(Box::new(Limited { file: BufWriter::new(file), used: self.used.clone(), max: self.o.max_bytes })))
    }

    fn end(&mut self, e: &Entry, result: Result<()>) -> Result<()> {
        let Some((tmp, target)) = self.pending.take() else { return result };
        let finish = result.and_then(|_| {
            // Some Android storage refuses timestamp changes; keep the file anyway.
            if e.mtime > 0 {
                if let Ok(f) = fs::OpenOptions::new().write(true).open(&tmp) {
                    let _ = f.set_modified(UNIX_EPOCH + Duration::from_secs(e.mtime as u64));
                }
            }
            #[cfg(unix)]
            if e.mode != 0 {
                use std::os::unix::fs::PermissionsExt;
                // Shared storage on Android rejects chmod, so failure is not an error.
                let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(e.mode & 0o777 | 0o600));
            }
            fs::rename(&tmp, &target)
        });
        match finish {
            Ok(()) => self.report.ok += 1,
            Err(err) => {
                let _ = fs::remove_file(&tmp);
                self.report.failed.push((e.name.clone(), err.to_string()));
            }
        }
        Ok(())
    }
}

pub fn extract(path: &Path, password: Option<&str>, o: &ExtractOptions) -> Result<Report> {
    fs::create_dir_all(&o.dest)?;
    let mut x = Extractor { o, used: Rc::new(Cell::new(0)), pending: None, report: Report::default() };
    read(path, password, &mut x)?;
    Ok(std::mem::take(&mut x.report))
}

#[derive(Default)]
struct Digest {
    crc: Crc32,
    sha: Option<Sha>,
    len: u64,
}
struct DigestWriter(Rc<Cell<Option<Digest>>>);
impl Write for DigestWriter {
    fn write(&mut self, b: &[u8]) -> Result<usize> {
        let mut d = self.0.take().unwrap_or_default();
        d.crc.update(b);
        d.sha.get_or_insert_with(Sha::sha256).update(b);
        d.len += b.len() as u64;
        self.0.set(Some(d));
        Ok(b.len())
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct Hasher {
    cur: Rc<Cell<Option<Digest>>>,
    done: Vec<(Entry, u32, String, u64)>,
    report: Report,
}
impl Sink for Hasher {
    fn begin(&mut self, e: &Entry) -> Result<Option<Box<dyn Write>>> {
        if e.is_dir || e.is_link {
            return Ok(None);
        }
        self.cur.set(None);
        Ok(Some(Box::new(DigestWriter(self.cur.clone()))))
    }
    fn end(&mut self, e: &Entry, r: Result<()>) -> Result<()> {
        match r {
            Err(err) => self.report.failed.push((e.name.clone(), err.to_string())),
            Ok(()) => {
                self.report.ok += 1;
                let d = self.cur.take().unwrap_or_default();
                let sha = hex(&d.sha.unwrap_or_else(Sha::sha256).finish());
                self.done.push((e.clone(), d.crc.value(), sha, d.len));
            }
        }
        Ok(())
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn hash_file(path: &Path) -> Result<String> {
    let mut f = File::open(path)?;
    let mut s = Sha::sha256();
    let mut buf = vec![0; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(hex(&s.finish()));
        }
        s.update(&buf[..n]);
    }
}

/// Decompress and check everything without writing to disk.
pub fn test(path: &Path, password: Option<&str>) -> Result<Report> {
    let mut h = Hasher::default();
    read(path, password, &mut h)?;
    Ok(h.report)
}

/// Compare an archive with a folder it was made from or extracted to.
pub fn verify(path: &Path, password: Option<&str>, dir: &Path) -> Result<Report> {
    let mut h = Hasher::default();
    read(path, password, &mut h)?;
    for (e, _, sha, _) in &h.done {
        let problem = match safe_path(&e.name) {
            None => Some("unsafe path".to_string()),
            Some(p) => match hash_file(&dir.join(p)) {
                Err(_) => Some("missing on disk".to_string()),
                Ok(s) if s != *sha => Some("contents differ".to_string()),
                Ok(_) => None,
            },
        };
        if let Some(p) = problem {
            h.report.ok -= 1;
            h.report.failed.push((e.name.clone(), p));
        }
    }
    Ok(h.report)
}

/// Groups of files with identical contents inside an archive.
pub fn duplicates(path: &Path, password: Option<&str>) -> Result<Vec<(u64, Vec<String>)>> {
    let mut h = Hasher::default();
    read(path, password, &mut h)?;
    if let Some((n, e)) = h.report.failed.first() {
        return bad(format!("{n}: {e}"));
    }
    let mut map: BTreeMap<(u64, String), Vec<String>> = BTreeMap::new();
    for (e, _, sha, len) in h.done {
        map.entry((len, sha)).or_default().push(e.name);
    }
    Ok(map.into_iter().rev().filter(|(k, v)| k.0 > 0 && v.len() > 1).map(|(k, v)| (k.0, v)).collect())
}

struct Finder {
    needle: Rc<Vec<u8>>,
    found: Rc<Cell<bool>>,
    hits: Vec<String>,
    report: Report,
}
struct FindWriter {
    needle: Rc<Vec<u8>>,
    found: Rc<Cell<bool>>,
    tail: Vec<u8>,
}
impl Write for FindWriter {
    fn write(&mut self, b: &[u8]) -> Result<usize> {
        if !self.found.get() {
            self.tail.extend(b.iter().map(u8::to_ascii_lowercase));
            let n = &self.needle[..];
            if self.tail.windows(n.len()).any(|w| w == n) {
                self.found.set(true);
            }
            let cut = self.tail.len().saturating_sub(n.len() - 1);
            self.tail.drain(..cut);
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}
impl Sink for Finder {
    fn begin(&mut self, e: &Entry) -> Result<Option<Box<dyn Write>>> {
        if e.is_dir || e.is_link {
            return Ok(None);
        }
        self.found.set(false);
        Ok(Some(Box::new(FindWriter { needle: self.needle.clone(), found: self.found.clone(), tail: Vec::new() })))
    }
    fn end(&mut self, e: &Entry, r: Result<()>) -> Result<()> {
        match r {
            Err(err) => self.report.failed.push((e.name.clone(), err.to_string())),
            Ok(()) if self.found.get() => self.hits.push(e.name.clone()),
            Ok(()) => {}
        }
        Ok(())
    }
}

/// Names of files whose contents contain `text` (ASCII case-insensitive).
pub fn search(path: &Path, password: Option<&str>, text: &str) -> Result<(Vec<String>, Report)> {
    if text.is_empty() {
        return bad("nothing to search for");
    }
    let mut f = Finder { needle: Rc::new(text.to_ascii_lowercase().into_bytes()), found: Rc::new(Cell::new(false)), hits: Vec::new(), report: Report::default() };
    read(path, password, &mut f)?;
    Ok((f.hits, f.report))
}

pub struct CreateOptions {
    pub level: u8,
    pub threads: usize,
    pub password: Option<String>,
    pub volume: Option<u64>,
    pub exclude: Vec<String>,
    pub force: bool,
}
impl Default for CreateOptions {
    fn default() -> Self {
        CreateOptions { level: 6, threads: std::thread::available_parallelism().map_or(1, |n| n.get()), password: None, volume: None, exclude: Vec::new(), force: false }
    }
}

struct Item {
    path: PathBuf,
    name: String,
    dir: bool,
    size: u64,
    mtime: i64,
    mode: u32,
}

fn gather(path: &Path, name: String, o: &CreateOptions, skip: &[PathBuf], out: &mut Vec<Item>, report: &mut Report) -> Result<()> {
    let short = name.rsplit('/').next().unwrap_or("");
    if o.exclude.iter().any(|p| wildcard(p, &name) || wildcard(p, short)) {
        return Ok(());
    }
    if fs::canonicalize(path).is_ok_and(|c| skip.contains(&c)) {
        return Ok(());
    }
    let m = fs::symlink_metadata(path)?;
    if !m.is_dir() && !m.is_file() {
        report.skipped.push(format!("{name} (link or special file)"));
        return Ok(());
    }
    let mtime = m.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
    #[cfg(unix)]
    let mode = std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777;
    #[cfg(not(unix))]
    let mode = if m.is_dir() { 0o755 } else { 0o644 };
    out.push(Item { path: path.to_path_buf(), name: name.clone(), dir: m.is_dir(), size: m.len(), mtime, mode });
    if m.is_dir() {
        let mut kids: Vec<_> = fs::read_dir(path)?.collect::<std::result::Result<_, _>>()?;
        kids.sort_by_key(|k| k.file_name());
        for k in kids {
            gather(&k.path(), format!("{name}/{}", k.file_name().to_string_lossy()), o, skip, out, report)?;
        }
    }
    Ok(())
}

/// Data that will not shrink any further is stored as-is.
fn precompressed(name: &str) -> bool {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    ["zip", "7z", "rar", "gz", "xz", "bz2", "zst", "jpg", "jpeg", "png", "webp", "gif", "mp3", "aac", "ogg", "flac", "mp4", "mkv", "webm", "mov", "apk", "jar", "docx", "xlsx", "pptx"].contains(&ext.as_str())
}

fn write_tar(items: &[Item], w: &mut dyn Write, p: &std::sync::Arc<progress::Progress>) -> Result<()> {
    for i in items {
        p.check()?;
        if i.dir {
            tar::add(w, &i.name, None, 0, i.mtime, i.mode)?;
        } else {
            tar::add(w, &i.name, Some(&mut Tracked(File::open(&i.path)?, p.clone())), i.size, i.mtime, i.mode)?;
        }
    }
    tar::finish(w)
}

fn add_item<W: Write + io::Seek>(z: &mut zip::ZipWriter<W>, i: &Item, o: &CreateOptions, threads: usize, p: &std::sync::Arc<progress::Progress>) -> Result<()> {
    p.check()?;
    let level = if precompressed(&i.name) { 0 } else { o.level };
    let opt = zip::Options { level, threads, password: o.password.as_deref() };
    if i.dir {
        z.add(&i.name, None, 0, i.mtime, i.mode, &opt)
    } else {
        z.add(&i.name, Some(&mut Tracked(File::open(&i.path)?, p.clone())), i.size, i.mtime, i.mode, &opt)
    }
}

const SMALL: u64 = 1 << 20;

/// Large files are compressed on all cores one at a time; runs of small files
/// are shared out between threads, keeping their order in the archive.
fn write_zip(file: File, items: &[Item], o: &CreateOptions, p: &std::sync::Arc<progress::Progress>) -> Result<()> {
    let mut z = zip::ZipWriter::new(BufWriter::new(file));
    let small = |i: &Item| i.dir || i.size < SMALL;
    let mut at = 0;
    while at < items.len() {
        let (mut end, mut bytes) = (at, 0);
        while end < items.len() && small(&items[end]) && end - at < 512 && bytes < 32 << 20 {
            bytes += items[end].size;
            end += 1;
        }
        if o.threads < 2 || end - at < 2 {
            add_item(&mut z, &items[at], o, o.threads, p)?;
            at += 1;
            continue;
        }
        let share = (end - at).div_ceil(o.threads);
        let parts: Vec<Result<zip::ZipWriter<io::Cursor<Vec<u8>>>>> = std::thread::scope(|s| {
            let workers: Vec<_> = items[at..end]
                .chunks(share)
                .map(|chunk| {
                    s.spawn(move || {
                        let mut part = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
                        for i in chunk {
                            add_item(&mut part, i, o, 1, p)?;
                        }
                        Ok(part)
                    })
                })
                .collect();
            workers.into_iter().map(|w| w.join().expect("compression thread panicked")).collect()
        });
        for part in parts {
            z.append(part?)?;
        }
        at = end;
    }
    z.finish()?;
    Ok(())
}

fn write_archive(tmp: &Path, name: &str, items: &[Item], o: &CreateOptions) -> Result<()> {
    let file = fs::OpenOptions::new().write(true).create_new(true).open(tmp)?;
    let password = o.password.as_deref();
    let p = progress::current();
    p.start(items.iter().filter(|i| !i.dir).map(|i| i.size).sum());
    if name.ends_with(".zip") {
        return write_zip(file, items, o, &p);
    }
    if password.is_some() {
        return bad("passwords are only supported for .zip output");
    }
    if name.ends_with(".7z") {
        let mut z = sevenz::SevenZWriter::new(BufWriter::new(file), o.level, o.threads)?;
        // Similar files next to each other compress better in a solid archive.
        let mut order: Vec<&Item> = items.iter().collect();
        order.sort_by_cached_key(|i| (!i.dir, i.name.rsplit('/').next().and_then(|n| n.rsplit_once('.')).map(|x| x.1.to_lowercase())));
        for i in order {
            p.check()?;
            if i.dir {
                z.add(&i.name, None, i.mtime, i.mode)?;
            } else {
                z.add(&i.name, Some(&mut Tracked(File::open(&i.path)?, p.clone())), i.mtime, i.mode)?;
            }
        }
        return z.finish();
    }
    let mut w = BufWriter::new(file);
    if name.ends_with(".fzx") {
        pipe(|out| write_tar(items, out, &p), |r| fzx::compress(r, &mut w, o.threads))?;
    } else if name.ends_with(".fzs") {
        pipe(|out| write_tar(items, out, &p), |r| fzs::compress(r, &mut w, o.threads))?;
    } else if name.ends_with(".tar") {
        write_tar(items, &mut w, &p)?;
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        pipe(|out| write_tar(items, out, &p), |r| gzip(r, &mut w, o.level, o.threads))?;
    } else if name.ends_with(".gz") {
        match items {
            [i] if !i.dir => gzip(&mut Tracked(File::open(&i.path)?, p.clone()), &mut w, o.level, o.threads)?,
            _ => return bad(".gz holds exactly one file; use .tar.gz or .zip"),
        }
    } else {
        return bad("can create .fzs, .fzx, .7z, .zip, .tar, .tar.gz, .tgz or .gz");
    }
    w.flush()
}

pub fn create(out: &Path, inputs: &[PathBuf], o: &CreateOptions) -> Result<Report> {
    let mut report = Report::default();
    let name = base_name(out).to_lowercase();
    let exists = if o.volume.is_some() { PathBuf::from(format!("{}.001", out.display())).exists() } else { out.exists() };
    if exists && !o.force {
        return bad("output already exists (use --force to replace it)");
    }
    let parent = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let tmp = temp_name(parent)?;
    let mut skip = Vec::new();
    if let Ok(c) = fs::canonicalize(out) {
        skip.push(c);
    }
    let mut items = Vec::new();
    for input in inputs {
        let full = fs::canonicalize(input).map_err(|e| err(format!("{}: {e}", input.display())))?;
        let top = full.file_name().map(|n| n.to_string_lossy().into_owned());
        match top {
            Some(n) => gather(input, n, o, &skip, &mut items, &mut report)?,
            None => return bad("cannot add a filesystem root; choose a folder inside it"),
        }
    }
    if items.is_empty() {
        return bad("nothing to add");
    }
    report.ok = items.iter().filter(|i| !i.dir).count();
    let result = write_archive(&tmp, &name, &items, o).and_then(|_| {
        fs::rename(&tmp, out)?;
        if let Some(v) = o.volume {
            split(out, v, o.force)?;
            fs::remove_file(out)?;
        }
        Ok(())
    });
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map(|_| report)
}

/// Re-pack one archive as another format.
pub fn convert(src: &Path, password: Option<&str>, dst: &Path, o: &CreateOptions) -> Result<Report> {
    let parent = dst.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let dir = temp_name(parent)?;
    fs::create_dir(&dir)?;
    #[cfg(unix)]
    let _ = fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let run = || -> Result<Report> {
        let x = ExtractOptions { dest: dir.clone(), patterns: Vec::new(), existing: Existing::Rename, max_bytes: 64 << 30 };
        let r = extract(src, password, &x)?;
        if let Some((n, e)) = r.failed.first() {
            return bad(format!("{n}: {e}"));
        }
        let inputs: Vec<PathBuf> = fs::read_dir(&dir)?.map(|e| e.map(|e| e.path())).collect::<std::result::Result<_, _>>()?;
        let mut c = create(dst, &inputs, o)?;
        c.skipped.extend(r.skipped);
        Ok(c)
    };
    let result = run();
    fs::remove_dir_all(&dir)?;
    result
}
