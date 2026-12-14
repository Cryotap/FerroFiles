//! ZIP and ZIP64: deflate, store, WinZip AES-256, legacy ZipCrypto (read only).
use crate::archive::{Entry, ReadSeek, Sink};
use crate::crypto::{random, CryptoReader, WinZip, ZipCrypto};
use crate::deflate::deflate;
use crate::inflate::inflate;
use crate::util::*;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};

const MAX32: u64 = 0xFFFF_FFFF;

struct Rec {
    entry: Entry,
    flags: u16,
    method: u16,
    crc: u32,
    dos_time: u16,
    offset: u64,
    aes: Option<(u16, u8, u16)>, // version, strength, real method
}

fn directory(r: &mut dyn ReadSeek) -> Result<Vec<Rec>> {
    let end = r.seek(SeekFrom::End(0))?;
    let tail_len = end.min(65557);
    r.seek(SeekFrom::Start(end - tail_len))?;
    let tail = read_vec(r, tail_len as usize)?;
    let p = (0..tail.len().saturating_sub(21))
        .rev()
        .find(|&i| tail[i..i + 4] == *b"PK\x05\x06")
        .ok_or_else(|| err("not a zip file (no end record)"))?;
    let mut count = le16(&tail, p + 10) as u64;
    let mut size = le32(&tail, p + 12) as u64;
    let mut off = le32(&tail, p + 16) as u64;
    let mut cd_end = end - tail_len + p as u64;
    if p >= 20 && tail[p - 20..p - 16] == *b"PK\x06\x07" {
        let at = le64(&tail, p - 12);
        r.seek(SeekFrom::Start(at))?;
        let z = read_vec(r, 56)?;
        if z[..4] != *b"PK\x06\x06" {
            return bad("zip64 end record not found");
        }
        count = le64(&z, 32);
        size = le64(&z, 40);
        off = le64(&z, 48);
        cd_end = at;
    }
    // Data may be prepended (self-extracting archives).
    let delta = cd_end.checked_sub(off.saturating_add(size)).ok_or_else(|| err("zip: bad central directory"))?;
    if size > 1 << 30 {
        return bad("zip: central directory too large");
    }
    r.seek(SeekFrom::Start(off + delta))?;
    let cd = read_vec(r, size as usize)?;
    let mut o = 0;
    let mut out = Vec::new();
    for _ in 0..count {
        if o + 46 > cd.len() || cd[o..o + 4] != *b"PK\x01\x02" {
            return bad("zip: corrupt central directory");
        }
        let h = &cd[o..];
        let (nl, xl, cl) = (le16(h, 28) as usize, le16(h, 30) as usize, le16(h, 32) as usize);
        if 46 + nl + xl + cl > h.len() {
            return bad("zip: corrupt central directory");
        }
        let name = String::from_utf8_lossy(&h[46..46 + nl]).into_owned();
        let flags = le16(h, 8);
        let method = le16(h, 10);
        let (dos_time, dos_date) = (le16(h, 12), le16(h, 14));
        let mut packed = le32(h, 20) as u64;
        let mut usize_ = le32(h, 24) as u64;
        let mut offset = le32(h, 42) as u64;
        let mut mtime = dos_to_unix(dos_time, dos_date);
        let mut aes = None;
        let mut x = &h[46 + nl..46 + nl + xl];
        while x.len() >= 4 {
            let (id, len) = (le16(x, 0), le16(x, 2) as usize);
            if 4 + len > x.len() {
                break;
            }
            let d = &x[4..4 + len];
            match id {
                1 => {
                    let mut q = 0;
                    for v in [&mut usize_, &mut packed, &mut offset] {
                        if *v == MAX32 && q + 8 <= d.len() {
                            *v = le64(d, q);
                            q += 8;
                        }
                    }
                }
                0x5455 if len >= 5 && d[0] & 1 != 0 => mtime = le32(d, 1) as i32 as i64,
                0x9901 if len >= 7 => aes = Some((le16(d, 0), d[4], le16(d, 5))),
                _ => {}
            }
            x = &x[4 + len..];
        }
        let unix_mode = if h[5] == 3 { le32(h, 38) >> 16 } else { 0 };
        let real = aes.map_or(method, |a| a.2);
        let entry = Entry {
            is_dir: name.ends_with('/') || name.ends_with('\\'),
            is_link: unix_mode & 0o170000 == 0o120000,
            name,
            size: usize_,
            packed,
            mtime,
            mode: unix_mode & 0o777,
            encrypted: flags & 1 != 0,
            method: match (aes.is_some(), real) {
                (true, 0) => "aes256+store",
                (true, _) => "aes256+deflate",
                (_, 0) => "store",
                (_, 8) => "deflate",
                _ => "unsupported",
            },
        };
        out.push(Rec { entry, flags, method, crc: le32(h, 16), dos_time, offset: offset + delta, aes });
        o += 46 + nl + xl + cl;
    }
    Ok(out)
}

pub fn list(r: &mut dyn ReadSeek) -> Result<Vec<Entry>> {
    Ok(directory(r)?.into_iter().map(|r| r.entry).collect())
}

struct AesReader<R: Read> {
    inner: R,
    cipher: WinZip,
}
impl<R: Read> Read for AesReader<R> {
    fn read(&mut self, b: &mut [u8]) -> Result<usize> {
        let n = self.inner.read(b)?;
        self.cipher.decrypt(&mut b[..n]);
        Ok(n)
    }
}

fn decompress(method: u16, src: &mut dyn Read, out: &mut dyn Write) -> Result<()> {
    match method {
        0 => io::copy(src, out).map(|_| ()),
        8 => inflate(&mut BufReader::new(src), out).map(|_| ()),
        m => bad(format!("unsupported zip compression method {m}")),
    }
}

fn extract_one(r: &mut dyn ReadSeek, rec: &Rec, password: Option<&str>, out: &mut dyn Write) -> Result<()> {
    r.seek(SeekFrom::Start(rec.offset))?;
    let h = read_vec(r, 30)?;
    if h[..4] != *b"PK\x03\x04" {
        return bad("zip: bad local header");
    }
    r.seek(SeekFrom::Current(le16(&h, 26) as i64 + le16(&h, 28) as i64))?;
    let mut data = r.take(rec.entry.packed);
    let mut cw = CrcWriter::new(out);
    let mut check_crc = true;
    if rec.entry.encrypted {
        let pw = password.ok_or_else(|| err("password required"))?;
        if let Some((version, strength, method)) = rec.aes {
            if rec.method != 99 || strength != 3 {
                return bad("only AES-256 zip encryption is supported");
            }
            check_crc = version == 1;
            let head = read_vec(&mut data, 18)?;
            let (cipher, verifier) = WinZip::new(pw, &head[..16]);
            if verifier != head[16..18] {
                return bad("wrong password");
            }
            let body_len = rec.entry.packed.checked_sub(28).ok_or_else(|| err("zip: truncated AES data"))?;
            let mut body = AesReader { inner: (&mut data).take(body_len), cipher };
            let res = decompress(method, &mut body, &mut cw);
            io::copy(&mut body, &mut io::sink())?; // authenticate every byte
            let tag = body.cipher.tag();
            let stored = read_vec(&mut data, 10)?;
            if tag != stored {
                return bad("authentication failed: data is damaged or was tampered with");
            }
            res?;
        } else {
            let mut head = read_vec(&mut data, 12)?;
            let mut cipher = ZipCrypto::new(pw);
            cipher.decrypt(&mut head);
            let expect = if rec.flags & 8 != 0 { (rec.dos_time >> 8) as u8 } else { (rec.crc >> 24) as u8 };
            if head[11] != expect {
                return bad("wrong password");
            }
            decompress(rec.method, &mut CryptoReader { inner: data, cipher }, &mut cw)?;
        }
    } else {
        decompress(rec.method, &mut data, &mut cw)?;
    }
    if cw.len != rec.entry.size {
        return bad("size mismatch (damaged data)");
    }
    if check_crc && cw.crc.value() != rec.crc {
        return bad("CRC mismatch (damaged data or wrong password)");
    }
    Ok(())
}

pub fn read(r: &mut dyn ReadSeek, password: Option<&str>, sink: &mut dyn Sink) -> Result<()> {
    for rec in directory(r)? {
        if let Some(mut w) = sink.begin(&rec.entry)? {
            let res = extract_one(r, &rec, password, &mut *w);
            drop(w);
            sink.end(&rec.entry, res)?;
        }
    }
    Ok(())
}

pub struct Options<'a> {
    pub level: u8,
    pub threads: usize,
    pub password: Option<&'a str>,
}

struct Central {
    name: Vec<u8>,
    method: u16,
    flags: u16,
    time: u16,
    date: u16,
    crc: u32,
    packed: u64,
    size: u64,
    offset: u64,
    mode: u32,
    extra: Vec<u8>,
}

struct Counting<'a, W: Write> {
    w: &'a mut W,
    cipher: Option<WinZip>,
    n: u64,
}
impl<W: Write> Write for Counting<'_, W> {
    fn write(&mut self, b: &[u8]) -> Result<usize> {
        match &mut self.cipher {
            Some(c) => {
                let mut tmp = b.to_vec();
                c.encrypt(&mut tmp);
                self.w.write_all(&tmp)?;
            }
            None => self.w.write_all(b)?,
        }
        self.n += b.len() as u64;
        Ok(b.len())
    }
    fn flush(&mut self) -> Result<()> {
        self.w.flush()
    }
}

pub struct ZipWriter<W: Write + Seek> {
    w: W,
    entries: Vec<Central>,
}

fn le(v: &mut Vec<u8>, x: u64, n: usize) {
    v.extend_from_slice(&x.to_le_bytes()[..n]);
}

impl<W: Write + Seek> ZipWriter<W> {
    pub fn new(w: W) -> Self {
        ZipWriter { w, entries: Vec::new() }
    }

    /// Add all entries of an archive built in memory.
    pub fn append(&mut self, other: ZipWriter<io::Cursor<Vec<u8>>>) -> Result<()> {
        let base = self.w.stream_position()?;
        self.w.write_all(other.w.get_ref())?;
        for mut e in other.entries {
            e.offset += base;
            self.entries.push(e);
        }
        Ok(())
    }

    /// `data` is `None` for directories.
    pub fn add(&mut self, name: &str, data: Option<&mut dyn Read>, size_hint: u64, mtime: i64, mode: u32, o: &Options) -> Result<()> {
        let is_dir = data.is_none();
        let name = if is_dir { format!("{}/", name.trim_end_matches('/')) } else { name.to_string() };
        if name.len() > 0xFFFF {
            return bad("file name too long");
        }
        let (time, date) = unix_to_dos(mtime);
        let password = if is_dir { None } else { o.password };
        let real = if is_dir || o.level == 0 { 0u16 } else { 8 };
        let method = if password.is_some() { 99 } else { real };
        let flags = 0x0800 | password.is_some() as u16; // UTF-8 names
        let big = size_hint >= 0xF000_0000;
        let mut extra = Vec::new();
        le(&mut extra, 0x5455, 2);
        le(&mut extra, 5, 2);
        extra.push(1);
        le(&mut extra, mtime as u32 as u64, 4);
        if password.is_some() {
            le(&mut extra, 0x9901, 2);
            le(&mut extra, 7, 2);
            le(&mut extra, 2, 2);
            extra.extend_from_slice(b"AE");
            extra.push(3);
            le(&mut extra, real as u64, 2);
        }
        let offset = self.w.stream_position()?;
        let header = |crc: u32, packed: u64, size: u64| {
            let mut h = b"PK\x03\x04".to_vec();
            le(&mut h, if big { 45 } else if password.is_some() { 51 } else { 20 }, 2);
            le(&mut h, flags as u64, 2);
            le(&mut h, method as u64, 2);
            le(&mut h, time as u64, 2);
            le(&mut h, date as u64, 2);
            le(&mut h, crc as u64, 4);
            le(&mut h, if big { MAX32 } else { packed }, 4);
            le(&mut h, if big { MAX32 } else { size }, 4);
            le(&mut h, name.len() as u64, 2);
            le(&mut h, extra.len() as u64 + if big { 20 } else { 0 }, 2);
            h.extend_from_slice(name.as_bytes());
            h.extend_from_slice(&extra);
            if big {
                le(&mut h, 1, 2);
                le(&mut h, 16, 2);
                le(&mut h, size, 8);
                le(&mut h, packed, 8);
            }
            h
        };
        self.w.write_all(&header(0, 0, 0))?;
        let (mut crc, mut size, mut packed) = (0, 0, 0);
        if let Some(r) = data {
            let mut out = Counting { w: &mut self.w, cipher: None, n: 0 };
            if let Some(pw) = password {
                let mut salt = [0u8; 16];
                random(&mut salt)?;
                let (cipher, verifier) = WinZip::new(pw, &salt);
                out.w.write_all(&salt)?;
                out.w.write_all(&verifier)?;
                out.cipher = Some(cipher);
            }
            if real == 0 {
                let mut cw = CrcWriter::new(&mut out);
                io::copy(r, &mut cw)?;
                crc = cw.crc.value();
                size = cw.len;
            } else {
                let st = deflate(r, &mut out, o.level, o.threads)?;
                crc = st.crc;
                size = st.read;
            }
            packed = out.n;
            if let Some(c) = out.cipher.take() {
                out.w.write_all(&c.tag())?;
                packed += 28;
                crc = 0; // AE-2 relies on the HMAC instead
            }
        }
        if !big && (size >= MAX32 || packed >= MAX32) {
            return bad(format!("{name} grew past 4 GiB while being added"));
        }
        let end = self.w.stream_position()?;
        self.w.seek(SeekFrom::Start(offset))?;
        self.w.write_all(&header(crc, packed, size))?;
        self.w.seek(SeekFrom::Start(end))?;
        self.entries.push(Central { name: name.into_bytes(), method, flags, time, date, crc, packed, size, offset, mode: if is_dir { 0o40000 | mode } else { 0o100000 | mode }, extra });
        Ok(())
    }

    pub fn finish(mut self) -> Result<W> {
        let start = self.w.stream_position()?;
        for e in &self.entries {
            let mut z = Vec::new();
            for v in [e.size, e.packed, e.offset] {
                if v >= MAX32 {
                    le(&mut z, v, 8);
                }
            }
            let mut extra = e.extra.clone();
            if !z.is_empty() {
                le(&mut extra, 1, 2);
                le(&mut extra, z.len() as u64, 2);
                extra.extend_from_slice(&z);
            }
            let mut h = b"PK\x01\x02".to_vec();
            le(&mut h, 0x0300 | 51, 2); // made on Unix
            le(&mut h, if z.is_empty() && e.method != 99 { 20 } else { 51 }, 2);
            for v in [e.flags, e.method, e.time, e.date] {
                le(&mut h, v as u64, 2);
            }
            le(&mut h, e.crc as u64, 4);
            le(&mut h, e.packed.min(MAX32), 4);
            le(&mut h, e.size.min(MAX32), 4);
            le(&mut h, e.name.len() as u64, 2);
            le(&mut h, extra.len() as u64, 2);
            le(&mut h, 0, 6); // comment length, disk, internal attributes
            le(&mut h, (e.mode as u64) << 16, 4);
            le(&mut h, e.offset.min(MAX32), 4);
            h.extend_from_slice(&e.name);
            h.extend_from_slice(&extra);
            self.w.write_all(&h)?;
        }
        let end = self.w.stream_position()?;
        let (n, size) = (self.entries.len() as u64, end - start);
        if n >= 0xFFFF || size >= MAX32 || start >= MAX32 {
            let mut z = b"PK\x06\x06".to_vec();
            le(&mut z, 44, 8);
            le(&mut z, 45, 2);
            le(&mut z, 45, 2);
            le(&mut z, 0, 8);
            for v in [n, n, size, start] {
                le(&mut z, v, 8);
            }
            z.extend_from_slice(b"PK\x06\x07");
            le(&mut z, 0, 4);
            le(&mut z, end, 8);
            le(&mut z, 1, 4);
            self.w.write_all(&z)?;
        }
        let mut h = b"PK\x05\x06".to_vec();
        le(&mut h, 0, 4);
        le(&mut h, n.min(0xFFFF), 2);
        le(&mut h, n.min(0xFFFF), 2);
        le(&mut h, size.min(MAX32), 4);
        le(&mut h, start.min(MAX32), 4);
        le(&mut h, 0, 2);
        self.w.write_all(&h)?;
        self.w.flush()?;
        Ok(self.w)
    }
}
