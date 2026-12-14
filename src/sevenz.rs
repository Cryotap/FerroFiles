//! 7z: reads Copy, LZMA, LZMA2, Deflate and the x86 filter; writes solid LZMA2.
//! Encrypted 7z is not supported.
use crate::archive::{Entry, ReadSeek, Sink};
use crate::inflate::inflate;
use crate::lzma::{lzma, lzma2, lzma2_block, lzma2_dict, BcjX86};
use crate::util::*;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};

struct P<'a>(&'a [u8]);
impl<'a> P<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.0.len() {
            return bad("7z: truncated header");
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }
    fn num(&mut self) -> Result<u64> {
        let first = self.byte()?;
        let (mut mask, mut v) = (0x80u8, 0u64);
        for i in 0..8 {
            if first & mask == 0 {
                return Ok(v | ((first & mask.wrapping_sub(1)) as u64) << (8 * i));
            }
            v |= (self.byte()? as u64) << (8 * i);
            mask >>= 1;
        }
        Ok(v)
    }
    fn count(&mut self) -> Result<usize> {
        let n = self.num()?;
        if n > 1 << 22 {
            return bad("7z: too many items");
        }
        Ok(n as usize)
    }
    fn bits(&mut self, n: usize) -> Result<Vec<bool>> {
        let b = self.bytes(n.div_ceil(8))?;
        Ok((0..n).map(|i| b[i / 8] & (0x80 >> (i % 8)) != 0).collect())
    }
    fn defined(&mut self, n: usize) -> Result<Vec<bool>> {
        if self.byte()? != 0 {
            Ok(vec![true; n])
        } else {
            self.bits(n)
        }
    }
    fn digests(&mut self, n: usize) -> Result<Vec<Option<u32>>> {
        let d = self.defined(n)?;
        d.into_iter().map(|d| Ok(if d { Some(le32(self.bytes(4)?, 0)) } else { None })).collect()
    }
}

struct Coder {
    id: Vec<u8>,
    props: Vec<u8>,
    size: u64,
}
struct Folder {
    coders: Vec<Coder>,   // in decoding order
    order: Vec<usize>,    // declared index of each coder, decoding order
    offset: u64,
    packed: u64,
    crc: Option<u32>,
    streams: Vec<(u64, Option<u32>)>,
}

impl Folder {
    fn size(&self) -> u64 {
        self.coders.last().map_or(0, |c| c.size)
    }
}

fn streams_info(p: &mut P) -> Result<Vec<Folder>> {
    let mut folders: Vec<Folder> = Vec::new();
    let mut pack_pos = 0u64;
    let mut pack_sizes = Vec::new();
    let mut id = p.byte()?;
    if id == 0x06 {
        pack_pos = p.num()?;
        let n = p.count()?;
        loop {
            match p.byte()? {
                0x00 => break,
                0x09 => {
                    for _ in 0..n {
                        pack_sizes.push(p.num()?);
                    }
                }
                0x0A => {
                    p.digests(n)?;
                }
                _ => return bad("7z: bad pack info"),
            }
        }
        id = p.byte()?;
    }
    if id == 0x07 {
        if p.byte()? != 0x0B {
            return bad("7z: bad unpack info");
        }
        let n = p.count()?;
        if p.byte()? != 0 {
            return bad("7z: external folders unsupported");
        }
        let mut pack = 0;
        let mut offset = 32u64.saturating_add(pack_pos);
        for _ in 0..n {
            let nc = p.count()?;
            if nc == 0 || nc > 8 {
                return bad("7z: unsupported coder chain");
            }
            let mut coders = Vec::new();
            for _ in 0..nc {
                let flag = p.byte()?;
                let cid = p.bytes((flag & 15) as usize)?.to_vec();
                if flag & 0x10 != 0 {
                    return bad("7z: multi-stream coders (BCJ2) are not supported");
                }
                let mut props = Vec::new();
                if flag & 0x20 != 0 {
                    let l = p.count()?;
                    props = p.bytes(l)?.to_vec();
                }
                coders.push(Some(Coder { id: cid, props, size: 0 }));
            }
            let mut binds = Vec::new();
            for _ in 1..nc {
                binds.push((p.num()? as usize, p.num()? as usize)); // (input, output)
            }
            let mut cur = (0..nc).find(|i| !binds.iter().any(|b| b.0 == *i)).ok_or_else(|| err("7z: bad bindings"))?;
            let (mut order, mut chain) = (Vec::new(), Vec::new());
            loop {
                order.push(cur);
                chain.push(coders.get_mut(cur).and_then(Option::take).ok_or_else(|| err("7z: bad bindings"))?);
                match binds.iter().find(|b| b.1 == cur) {
                    Some(b) => cur = b.0,
                    None => break,
                }
            }
            if chain.len() != nc {
                return bad("7z: bad coder chain");
            }
            let packed = *pack_sizes.get(pack).ok_or_else(|| err("7z: missing pack size"))?;
            folders.push(Folder { coders: chain, order, offset, packed, crc: None, streams: Vec::new() });
            offset = offset.saturating_add(packed);
            pack += 1;
        }
        if p.byte()? != 0x0C {
            return bad("7z: missing unpack sizes");
        }
        for f in &mut folders {
            let mut sizes = Vec::new();
            for _ in 0..f.coders.len() {
                sizes.push(p.num()?);
            }
            for (c, &i) in f.coders.iter_mut().zip(&f.order) {
                c.size = sizes[i];
            }
        }
        loop {
            match p.byte()? {
                0x00 => break,
                0x0A => {
                    let d = p.digests(folders.len())?;
                    for (f, d) in folders.iter_mut().zip(d) {
                        f.crc = d;
                    }
                }
                _ => return bad("7z: bad unpack info"),
            }
        }
        id = p.byte()?;
    }
    let mut counts = vec![1usize; folders.len()];
    if id == 0x08 {
        let mut t = p.byte()?;
        if t == 0x0D {
            for c in &mut counts {
                *c = p.count()?;
            }
            t = p.byte()?;
        }
        let explicit = t == 0x09;
        for (f, &c) in folders.iter_mut().zip(&counts) {
            if c == 0 {
                continue;
            }
            let mut left = f.size();
            for _ in 0..c - 1 {
                if !explicit {
                    return bad("7z: missing substream sizes");
                }
                let s = p.num()?;
                left = left.checked_sub(s).ok_or_else(|| err("7z: bad substream sizes"))?;
                f.streams.push((s, None));
            }
            f.streams.push((left, None));
        }
        if explicit {
            t = p.byte()?;
        }
        if t == 0x0A {
            let unknown = folders.iter().zip(&counts).map(|(f, &c)| if c == 1 && f.crc.is_some() { 0 } else { c }).sum();
            let mut d = p.digests(unknown)?.into_iter();
            for (f, &c) in folders.iter_mut().zip(&counts) {
                if c == 1 && f.crc.is_some() {
                    f.streams[0].1 = f.crc;
                } else {
                    for s in &mut f.streams {
                        s.1 = d.next().flatten();
                    }
                }
            }
            t = p.byte()?;
        }
        if t != 0 {
            return bad("7z: bad substream info");
        }
        id = p.byte()?;
    } else {
        for f in &mut folders {
            f.streams.push((f.size(), f.crc));
        }
    }
    if id != 0 {
        return bad("7z: bad streams info");
    }
    Ok(folders)
}

fn decode(r: &mut dyn ReadSeek, f: &Folder, out: &mut dyn Write) -> Result<()> {
    r.seek(SeekFrom::Start(f.offset))?;
    let mut src = BufReader::new(r.take(f.packed));
    let first = &f.coders[0];
    let x86 = match f.coders.len() {
        1 => false,
        2 if f.coders[1].id == [3, 3, 1, 3] => true,
        _ => return bad("7z: unsupported filter chain"),
    };
    let run = |src: &mut dyn io::BufRead, out: &mut dyn Write| -> Result<()> {
        let mut src = src;
        match first.id.as_slice() {
            [0] => io::copy(&mut src, out).map(|_| ()),
            [0x21] if !first.props.is_empty() => lzma2(&mut src, out, lzma2_dict(first.props[0])?),
            [3, 1, 1] if first.props.len() >= 5 => lzma(&mut src, out, first.props[0], le32(&first.props, 1), first.size),
            [4, 1, 8] => inflate(&mut src, out).map(|_| ()),
            [6, 0xF1, 7, 1] => bad("7z: encrypted archives are not supported"),
            id => bad(format!("7z: unsupported codec {id:02x?}")),
        }
    };
    if x86 {
        let mut b = BcjX86::new(out);
        run(&mut src, &mut b)?;
        b.close()
    } else {
        run(&mut src, out)
    }
}

struct Archive {
    folders: Vec<Folder>,
    files: Vec<(Entry, bool)>, // entry, has a data stream
}

fn open(r: &mut dyn ReadSeek) -> Result<Archive> {
    r.seek(SeekFrom::Start(0))?;
    let h = read_vec(r, 32)?;
    if h[..6] != *b"7z\xBC\xAF\x27\x1C" || crc32(&h[12..32]) != le32(&h, 8) {
        return bad("7z: bad signature header");
    }
    let (off, size) = (le64(&h, 12), le64(&h, 20));
    if size == 0 {
        return Ok(Archive { folders: Vec::new(), files: Vec::new() });
    }
    if size > 1 << 28 {
        return bad("7z: header too large");
    }
    r.seek(SeekFrom::Start(off.saturating_add(32)))?;
    let mut header = read_vec(r, size as usize)?;
    if crc32(&header) != le32(&h, 28) {
        return bad("7z: header CRC mismatch");
    }
    if header.first() == Some(&0x17) {
        let folders = streams_info(&mut P(&header[1..]))?;
        let f = folders.first().ok_or_else(|| err("7z: empty encoded header"))?;
        if f.size() > 1 << 28 {
            return bad("7z: header too large");
        }
        let mut out = Vec::new();
        decode(r, f, &mut out)?;
        if f.crc.is_some_and(|c| c != crc32(&out)) {
            return bad("7z: header CRC mismatch");
        }
        header = out;
    }
    let mut p = P(&header);
    if p.byte()? != 0x01 {
        return bad("7z: unsupported header");
    }
    let mut id = p.byte()?;
    let mut folders = Vec::new();
    if id == 0x04 {
        folders = streams_info(&mut p)?;
        id = p.byte()?;
    }
    let mut files = Vec::new();
    if id == 0x05 {
        let n = p.count()?;
        let mut names = vec![String::new(); n];
        let mut empty = vec![false; n];
        let mut empty_file = Vec::new();
        let mut mtimes = vec![0i64; n];
        let mut attrs = vec![0u32; n];
        loop {
            let t = p.byte()?;
            if t == 0 {
                break;
            }
            let l = p.num()? as usize;
            let mut q = P(p.bytes(l)?);
            match t {
                0x0E => empty = q.bits(n)?,
                0x0F => empty_file = q.bits(empty.iter().filter(|&&e| e).count())?,
                0x11 => {
                    if q.byte()? != 0 {
                        return bad("7z: external names unsupported");
                    }
                    for name in &mut names {
                        let mut u = Vec::new();
                        loop {
                            let c = le16(q.bytes(2)?, 0);
                            if c == 0 {
                                break;
                            }
                            u.push(c);
                        }
                        *name = String::from_utf16_lossy(&u);
                    }
                }
                0x14 | 0x15 => {
                    let d = q.defined(n)?;
                    if q.byte()? != 0 {
                        return bad("7z: external attributes unsupported");
                    }
                    for i in 0..n {
                        if !d[i] {
                            continue;
                        }
                        if t == 0x14 {
                            mtimes[i] = (le64(q.bytes(8)?, 0) / 10_000_000) as i64 - 11_644_473_600;
                        } else {
                            attrs[i] = le32(q.bytes(4)?, 0);
                        }
                    }
                }
                _ => {}
            }
        }
        let mut sizes = folders.iter().flat_map(|f| f.streams.iter().map(|s| s.0));
        let mut ei = 0;
        for i in 0..n {
            let (mut is_dir, mut size) = (false, 0);
            if empty[i] {
                is_dir = !empty_file.get(ei).copied().unwrap_or(false);
                ei += 1;
            } else {
                size = sizes.next().ok_or_else(|| err("7z: more files than streams"))?;
            }
            let mode = if attrs[i] & 0x8000 != 0 { attrs[i] >> 16 } else { 0 };
            let entry = Entry {
                name: std::mem::take(&mut names[i]),
                is_dir: is_dir || attrs[i] & 0x10 != 0,
                is_link: mode & 0o170000 == 0o120000,
                size,
                packed: 0,
                mtime: mtimes[i],
                mode: mode & 0o777,
                encrypted: false,
                method: "7z",
            };
            files.push((entry, !empty[i]));
        }
    }
    Ok(Archive { folders, files })
}

pub fn list(r: &mut dyn ReadSeek) -> Result<Vec<Entry>> {
    Ok(open(r)?.files.into_iter().map(|f| f.0).collect())
}

/// Splits a solid block back into individual files.
struct Splitter<'s, 'f> {
    sink: &'s mut dyn Sink,
    files: std::vec::IntoIter<(&'f Entry, u64, Option<u32>)>,
    cur: Option<(&'f Entry, u64, Option<u32>, Option<Box<dyn Write>>, Crc32)>,
}
impl Splitter<'_, '_> {
    fn advance(&mut self) -> Result<()> {
        loop {
            if let Some(c) = &self.cur {
                if c.1 > 0 {
                    return Ok(());
                }
                let (e, _, crc, w, actual) = self.cur.take().unwrap();
                if let Some(mut w) = w {
                    w.flush()?;
                    drop(w);
                    let ok = crc.is_none_or(|c| c == actual.value());
                    self.sink.end(e, if ok { Ok(()) } else { bad("CRC mismatch") })?;
                }
            }
            match self.files.next() {
                Some((e, size, crc)) => {
                    let w = self.sink.begin(e)?;
                    self.cur = Some((e, size, crc, w, Crc32::default()));
                }
                None => return Ok(()),
            }
        }
    }
}
impl Write for Splitter<'_, '_> {
    fn write(&mut self, b: &[u8]) -> Result<usize> {
        let mut rest = b;
        while !rest.is_empty() {
            self.advance()?;
            let c = self.cur.as_mut().ok_or_else(|| err("7z: extra data in block"))?;
            let k = (c.1.min(rest.len() as u64)) as usize;
            if let Some(w) = &mut c.3 {
                w.write_all(&rest[..k])?;
                c.4.update(&rest[..k]);
            }
            c.1 -= k as u64;
            rest = &rest[k..];
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

pub fn read(r: &mut dyn ReadSeek, sink: &mut dyn Sink) -> Result<()> {
    let a = open(r)?;
    for (e, has) in &a.files {
        if !has {
            if let Some(w) = sink.begin(e)? {
                drop(w);
                sink.end(e, Ok(()))?;
            }
        }
    }
    let mut with_data = a.files.iter().filter(|f| f.1).map(|f| &f.0);
    for f in &a.folders {
        let files: Vec<_> = f.streams.iter().filter_map(|&(size, crc)| with_data.next().map(|e| (e, size, crc))).collect();
        let mut s = Splitter { sink: &mut *sink, files: files.into_iter(), cur: None };
        s.advance()?;
        decode(r, f, &mut s)?;
        s.advance()?;
        if s.cur.is_some() {
            return bad("7z: block ended early");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- creation

fn put_num(out: &mut Vec<u8>, v: u64) {
    for i in 0..8 {
        if v < 1u64 << (7 * (i + 1)) {
            out.push((0xFF00u32 >> i) as u8 | (v >> (8 * i)) as u8);
            out.extend_from_slice(&v.to_le_bytes()[..i]);
            return;
        }
    }
    out.push(0xFF);
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_bits(out: &mut Vec<u8>, bits: &[bool]) {
    for c in bits.chunks(8) {
        out.push(c.iter().enumerate().fold(0, |a, (i, &b)| a | ((b as u8) << (7 - i))));
    }
}

fn property(out: &mut Vec<u8>, id: u8, data: &[u8]) {
    out.push(id);
    put_num(out, data.len() as u64);
    out.extend_from_slice(data);
}

struct Added {
    name: String,
    dir: bool,
    size: u64,
    crc: u32,
    mtime: i64,
    mode: u32,
}

/// Writes a solid 7z archive compressed with LZMA2 on several threads.
pub struct SevenZWriter<W: Write + Seek> {
    w: W,
    level: u8,
    block: usize,
    threads: usize,
    buf: Vec<u8>,
    queue: Vec<Vec<u8>>,
    packed: u64,
    unpacked: u64,
    files: Vec<Added>,
}

impl<W: Write + Seek> SevenZWriter<W> {
    pub fn new(mut w: W, level: u8, threads: usize) -> Result<Self> {
        w.write_all(&[0; 32])?;
        let block = 1usize << match level {
            0..=1 => 20,
            2..=5 => 22,
            6..=7 => 23,
            _ => 25,
        };
        // Each thread needs several times the block size in memory.
        let threads = threads.clamp(1, if level >= 8 { 2 } else { 4 });
        Ok(SevenZWriter { w, level, block, threads, buf: Vec::new(), queue: Vec::new(), packed: 0, unpacked: 0, files: Vec::new() })
    }

    fn compress_queue(&mut self) -> Result<()> {
        let level = self.level;
        let done: Vec<Result<Vec<u8>>> = std::thread::scope(|s| {
            let workers: Vec<_> = self.queue.iter().map(|b| s.spawn(move || lzma2_block(b, level))).collect();
            workers.into_iter().map(|w| w.join().expect("compression thread panicked")).collect()
        });
        self.queue.clear();
        for d in done {
            let d = d?;
            self.w.write_all(&d)?;
            self.packed += d.len() as u64;
        }
        Ok(())
    }

    /// `data` is `None` for directories.
    pub fn add(&mut self, name: &str, data: Option<&mut dyn Read>, mtime: i64, mode: u32) -> Result<()> {
        let mut file = Added { name: name.to_string(), dir: data.is_none(), size: 0, crc: 0, mtime, mode };
        if let Some(r) = data {
            let mut crc = Crc32::default();
            loop {
                let have = self.buf.len();
                (&mut *r).take((self.block - have) as u64).read_to_end(&mut self.buf)?;
                crc.update(&self.buf[have..]);
                file.size += (self.buf.len() - have) as u64;
                if self.buf.len() < self.block {
                    break;
                }
                self.queue.push(std::mem::take(&mut self.buf));
                if self.queue.len() == self.threads {
                    self.compress_queue()?;
                }
            }
            file.crc = crc.value();
            self.unpacked += file.size;
        }
        self.files.push(file);
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        if !self.buf.is_empty() {
            self.queue.push(std::mem::take(&mut self.buf));
        }
        self.compress_queue()?;
        let mut h = vec![0x01];
        let streams: Vec<&Added> = self.files.iter().filter(|f| f.size > 0).collect();
        if !streams.is_empty() {
            self.w.write_all(&[0])?; // LZMA2 end marker
            self.packed += 1;
            h.extend_from_slice(&[0x04, 0x06]);
            put_num(&mut h, 0);
            put_num(&mut h, 1);
            h.push(0x09);
            put_num(&mut h, self.packed);
            h.extend_from_slice(&[0x00, 0x07, 0x0B, 1, 0, 1, 0x21, 0x21, 1]);
            h.push(2 * (self.block.trailing_zeros() as u8 - 12)); // dictionary size
            h.push(0x0C);
            put_num(&mut h, self.unpacked);
            h.extend_from_slice(&[0x00, 0x08, 0x0D]);
            put_num(&mut h, streams.len() as u64);
            if streams.len() > 1 {
                h.push(0x09);
                for f in &streams[..streams.len() - 1] {
                    put_num(&mut h, f.size);
                }
            }
            h.extend_from_slice(&[0x0A, 1]);
            for f in &streams {
                h.extend_from_slice(&f.crc.to_le_bytes());
            }
            h.extend_from_slice(&[0x00, 0x00]);
        }
        h.push(0x05);
        put_num(&mut h, self.files.len() as u64);
        let empty: Vec<bool> = self.files.iter().map(|f| f.size == 0).collect();
        if empty.contains(&true) {
            let mut d = Vec::new();
            put_bits(&mut d, &empty);
            property(&mut h, 0x0E, &d);
            let empty_files: Vec<bool> = self.files.iter().filter(|f| f.size == 0).map(|f| !f.dir).collect();
            let mut d = Vec::new();
            put_bits(&mut d, &empty_files);
            property(&mut h, 0x0F, &d);
        }
        let mut names = vec![0];
        let mut times = vec![1, 0];
        let mut attrs = vec![1, 0];
        for f in &self.files {
            for u in f.name.encode_utf16().chain([0]) {
                names.extend_from_slice(&u.to_le_bytes());
            }
            times.extend_from_slice(&((f.mtime.max(0) as u64 + 11_644_473_600) * 10_000_000).to_le_bytes());
            let (dos, kind) = if f.dir { (0x10, 0o40000) } else { (0x20, 0o100000) };
            attrs.extend_from_slice(&(dos | 0x8000 | ((kind | f.mode) << 16)).to_le_bytes());
        }
        property(&mut h, 0x11, &names);
        property(&mut h, 0x14, &times);
        property(&mut h, 0x15, &attrs);
        h.extend_from_slice(&[0x00, 0x00]);

        self.w.write_all(&h)?;
        let mut start = Vec::new();
        start.extend_from_slice(&self.packed.to_le_bytes());
        start.extend_from_slice(&(h.len() as u64).to_le_bytes());
        start.extend_from_slice(&crc32(&h).to_le_bytes());
        self.w.seek(SeekFrom::Start(0))?;
        self.w.write_all(b"7z\xBC\xAF\x27\x1C\x00\x04")?;
        self.w.write_all(&crc32(&start).to_le_bytes())?;
        self.w.write_all(&start)?;
        self.w.flush()
    }
}
