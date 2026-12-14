//! Split volumes: name.001, name.002, ...
use crate::util::*;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

fn part(base: &str, n: usize) -> PathBuf {
    PathBuf::from(format!("{base}.{n:03}"))
}

/// Split `path` into volumes of `size` bytes. The original is left in place.
pub fn split(path: &Path, size: u64, force: bool) -> Result<usize> {
    if size < 1024 {
        return bad("volume size must be at least 1k");
    }
    let base = path.to_str().ok_or_else(|| err("path is not valid Unicode"))?;
    let mut src = File::open(path)?;
    let total = src.metadata()?.len();
    let count = total.div_ceil(size).max(1) as usize;
    for n in 1..=count.max(999) {
        if part(base, n).exists() {
            if !force {
                return bad(format!("{} already exists", part(base, n).display()));
            }
            std::fs::remove_file(part(base, n))?;
        }
    }
    for n in 1..=count {
        let mut out = File::create(part(base, n))?;
        io::copy(&mut (&mut src).take(size), &mut out)?;
    }
    Ok(count)
}

/// Reads a set of volumes as one seekable file.
pub struct SplitReader {
    parts: Vec<(File, u64)>,
    pos: u64,
    len: u64,
}
impl SplitReader {
    pub fn open(first: &Path) -> Result<SplitReader> {
        let base = first.to_str().and_then(|s| s.strip_suffix(".001")).ok_or_else(|| err("first volume must end in .001"))?;
        let mut parts = Vec::new();
        let mut len = 0;
        for n in 1.. {
            let p = part(base, n);
            if !p.exists() {
                break;
            }
            let f = File::open(p)?;
            let l = f.metadata()?.len();
            parts.push((f, l));
            len += l;
        }
        if parts.is_empty() {
            return bad("volume not found");
        }
        Ok(SplitReader { parts, pos: 0, len })
    }
}
impl Read for SplitReader {
    fn read(&mut self, b: &mut [u8]) -> Result<usize> {
        let mut off = self.pos;
        for (f, l) in &mut self.parts {
            if off < *l {
                f.seek(SeekFrom::Start(off))?;
                let n = (b.len() as u64).min(*l - off) as usize;
                let got = f.read(&mut b[..n])?;
                self.pos += got as u64;
                return Ok(got);
            }
            off -= *l;
        }
        Ok(0)
    }
}
impl Seek for SplitReader {
    fn seek(&mut self, s: SeekFrom) -> Result<u64> {
        let p = match s {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = p.ok_or_else(|| err("invalid seek"))?;
        Ok(self.pos)
    }
}

/// Join name.001.. back into `name`.
pub fn join(first: &Path, out: &Path) -> Result<u64> {
    let mut r = SplitReader::open(first)?;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(out)?;
    let n = io::copy(&mut r, &mut f)?;
    f.flush()?;
    Ok(n)
}
