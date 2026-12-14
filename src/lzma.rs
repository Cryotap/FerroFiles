//! LZMA, LZMA2 and XZ decompression, plus the x86 branch filter.
use crate::crypto::Sha;
use crate::util::*;
use std::io::{BufRead, Read, Write};

fn byte(r: &mut dyn Read) -> Result<u8> {
    let mut b = [0];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

struct Range<'a> {
    r: &'a mut dyn Read,
    range: u32,
    code: u32,
}
impl<'a> Range<'a> {
    fn new(r: &'a mut dyn Read) -> Result<Self> {
        if byte(r)? != 0 {
            return bad("lzma: bad stream start");
        }
        let mut c = [0; 4];
        r.read_exact(&mut c)?;
        Ok(Range { r, range: !0, code: u32::from_be_bytes(c) })
    }
    fn normalize(&mut self) -> Result<()> {
        if self.range < 1 << 24 {
            self.range <<= 8;
            self.code = (self.code << 8) | byte(self.r)? as u32;
        }
        Ok(())
    }
    fn bit(&mut self, p: &mut u16) -> Result<u32> {
        let bound = (self.range >> 11) * *p as u32;
        let bit = if self.code < bound {
            self.range = bound;
            *p += (2048 - *p) >> 5;
            0
        } else {
            self.range -= bound;
            self.code -= bound;
            *p -= *p >> 5;
            1
        };
        self.normalize()?;
        Ok(bit)
    }
    fn direct(&mut self, n: u32) -> Result<u32> {
        let mut v = 0;
        for _ in 0..n {
            self.range >>= 1;
            let b = (self.code >= self.range) as u32;
            if b == 1 {
                self.code -= self.range;
            }
            v = (v << 1) | b;
            self.normalize()?;
        }
        Ok(v)
    }
    fn tree(&mut self, p: &mut [u16], bits: u32) -> Result<u32> {
        let mut m = 1;
        for _ in 0..bits {
            m = (m << 1) | self.bit(&mut p[m as usize])?;
        }
        Ok(m - (1 << bits))
    }
    fn reverse(&mut self, p: &mut [u16], base: usize, bits: u32) -> Result<u32> {
        let (mut m, mut v) = (1usize, 0);
        for i in 0..bits {
            let b = self.bit(&mut p[base + m])?;
            m = (m << 1) | b as usize;
            v |= b << i;
        }
        Ok(v)
    }
}

struct Len {
    choice: [u16; 2],
    low: [[u16; 8]; 16],
    mid: [[u16; 8]; 16],
    high: [u16; 256],
}
impl Len {
    fn new() -> Len {
        Len { choice: [1024; 2], low: [[1024; 8]; 16], mid: [[1024; 8]; 16], high: [1024; 256] }
    }
    fn decode(&mut self, rc: &mut Range, ps: usize) -> Result<u32> {
        if rc.bit(&mut self.choice[0])? == 0 {
            rc.tree(&mut self.low[ps], 3)
        } else if rc.bit(&mut self.choice[1])? == 0 {
            Ok(8 + rc.tree(&mut self.mid[ps], 3)?)
        } else {
            Ok(16 + rc.tree(&mut self.high, 8)?)
        }
    }
}

/// Sliding dictionary that forwards decoded bytes to a writer.
struct Window<'w> {
    buf: Vec<u8>,
    cap: usize,
    pos: usize,
    flushed: usize,
    total: u64,
    out: &'w mut dyn Write,
}
impl Window<'_> {
    fn put(&mut self, b: u8) -> Result<()> {
        if self.pos == self.buf.len() {
            self.buf.push(b);
        } else {
            self.buf[self.pos] = b;
        }
        self.pos += 1;
        self.total += 1;
        if self.pos == self.cap {
            self.flush()?;
            self.pos = 0;
            self.flushed = 0;
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        self.out.write_all(&self.buf[self.flushed..self.pos])?;
        self.flushed = self.pos;
        Ok(())
    }
    /// `dist` 0 is the previous byte.
    fn get(&self, dist: usize) -> u8 {
        let i = if dist < self.pos { self.pos - dist - 1 } else { self.cap + self.pos - dist - 1 };
        self.buf[i]
    }
    fn valid(&self, dist: usize) -> bool {
        (dist as u64) < self.total && dist < self.cap
    }
}

struct State {
    lc: u32,
    lp: u32,
    pb: u32,
    lit: Vec<u16>,
    is_match: [u16; 192],
    is_rep: [u16; 12],
    g0: [u16; 12],
    g1: [u16; 12],
    g2: [u16; 12],
    long0: [u16; 192],
    len: Len,
    rep_len: Len,
    slot: [[u16; 64]; 4],
    spec: [u16; 115],
    align: [u16; 16],
    state: usize,
    reps: [u32; 4],
}

impl State {
    fn new(props: u8) -> Result<Box<State>> {
        if props >= 225 {
            return bad("lzma: bad properties");
        }
        let (lc, lp, pb) = (props as u32 % 9, props as u32 / 9 % 5, props as u32 / 45);
        Ok(Box::new(State {
            lc,
            lp,
            pb,
            lit: vec![1024; 0x300 << (lc + lp)],
            is_match: [1024; 192],
            is_rep: [1024; 12],
            g0: [1024; 12],
            g1: [1024; 12],
            g2: [1024; 12],
            long0: [1024; 192],
            len: Len::new(),
            rep_len: Len::new(),
            slot: [[1024; 64]; 4],
            spec: [1024; 115],
            align: [1024; 16],
            state: 0,
            reps: [0; 4],
        }))
    }

    /// Decode until `limit` total bytes (or the end marker when `limit` is u64::MAX).
    fn run(&mut self, rc: &mut Range, w: &mut Window, limit: u64) -> Result<()> {
        while w.total < limit {
            let ps = (w.total as usize) & ((1 << self.pb) - 1);
            let s = self.state;
            if rc.bit(&mut self.is_match[(s << 4) + ps])? == 0 {
                let prev = if w.total > 0 { w.get(0) as usize } else { 0 };
                let ctx = (((w.total as usize) & ((1 << self.lp) - 1)) << self.lc) + (prev >> (8 - self.lc));
                let p = &mut self.lit[0x300 * ctx..0x300 * (ctx + 1)];
                let mut sym = 1usize;
                if s >= 7 {
                    let mut m = w.get(self.reps[0] as usize) as usize;
                    while sym < 0x100 {
                        let mb = (m >> 7) & 1;
                        m <<= 1;
                        let b = rc.bit(&mut p[((1 + mb) << 8) + sym])? as usize;
                        sym = (sym << 1) | b;
                        if mb != b {
                            break;
                        }
                    }
                }
                while sym < 0x100 {
                    sym = (sym << 1) | rc.bit(&mut p[sym])? as usize;
                }
                w.put(sym as u8)?;
                self.state = if s < 4 { 0 } else if s < 10 { s - 3 } else { s - 6 };
                continue;
            }
            let len;
            if rc.bit(&mut self.is_rep[s])? != 0 {
                if w.total == 0 {
                    return bad("lzma: repeat before any data");
                }
                if rc.bit(&mut self.g0[s])? == 0 {
                    if rc.bit(&mut self.long0[(s << 4) + ps])? == 0 {
                        self.state = if s < 7 { 9 } else { 11 };
                        if !w.valid(self.reps[0] as usize) {
                            return bad("lzma: bad distance");
                        }
                        let b = w.get(self.reps[0] as usize);
                        w.put(b)?;
                        continue;
                    }
                } else {
                    let r = &mut self.reps;
                    let d;
                    if rc.bit(&mut self.g1[s])? == 0 {
                        d = r[1];
                    } else {
                        if rc.bit(&mut self.g2[s])? == 0 {
                            d = r[2];
                        } else {
                            d = r[3];
                            r[3] = r[2];
                        }
                        r[2] = r[1];
                    }
                    r[1] = r[0];
                    r[0] = d;
                }
                len = self.rep_len.decode(rc, ps)?;
                self.state = if s < 7 { 8 } else { 11 };
            } else {
                len = self.len.decode(rc, ps)?;
                self.state = if s < 7 { 7 } else { 10 };
                let slot = rc.tree(&mut self.slot[len.min(3) as usize], 6)?;
                let dist = if slot < 4 {
                    slot
                } else {
                    let n = (slot >> 1) - 1;
                    let mut d = (2 | (slot & 1)) << n;
                    if slot < 14 {
                        d += rc.reverse(&mut self.spec, (d - slot) as usize, n)?;
                    } else {
                        d = d.wrapping_add(rc.direct(n - 4)? << 4);
                        d = d.wrapping_add(rc.reverse(&mut self.align, 0, 4)?);
                    }
                    d
                };
                if dist == u32::MAX {
                    if limit == u64::MAX {
                        return Ok(());
                    }
                    return bad("lzma: unexpected end marker");
                }
                self.reps = [dist, self.reps[0], self.reps[1], self.reps[2]];
            }
            let dist = self.reps[0] as usize;
            if !w.valid(dist) || w.total.saturating_add(len as u64 + 2) > limit {
                return bad("lzma: corrupt data");
            }
            for _ in 0..len + 2 {
                let b = w.get(dist);
                w.put(b)?;
            }
        }
        Ok(())
    }
}

fn window(dict: u32, out: &mut dyn Write) -> Result<Window<'_>> {
    if dict > 1536 << 20 {
        return bad("lzma: dictionary larger than 1.5 GiB");
    }
    Ok(Window { buf: Vec::new(), cap: (dict as usize).max(4096), pos: 0, flushed: 0, total: 0, out })
}

/// Raw LZMA stream as used inside 7z.
pub fn lzma(r: &mut dyn Read, out: &mut dyn Write, props: u8, dict: u32, size: u64) -> Result<()> {
    let mut st = State::new(props)?;
    let mut w = window(dict, out)?;
    let mut rc = Range::new(r)?;
    st.run(&mut rc, &mut w, size)?;
    w.flush()
}

pub fn lzma2_dict(prop: u8) -> Result<u32> {
    match prop {
        40 => Ok(u32::MAX),
        0..=39 => Ok((2 | (prop as u32 & 1)) << (prop / 2 + 11)),
        _ => bad("lzma2: bad dictionary size"),
    }
}

pub fn lzma2(r: &mut dyn Read, out: &mut dyn Write, dict: u32) -> Result<()> {
    let mut w = window(dict, out)?;
    let mut st: Option<Box<State>> = None;
    let mut props = None;
    let be16 = |r: &mut dyn Read| -> Result<usize> { Ok(((byte(r)? as usize) << 8) | byte(r)? as usize) };
    loop {
        let c = byte(r)?;
        match c {
            0 => break,
            1 | 2 => {
                if c == 1 {
                    w.flush()?;
                    w.buf.clear();
                    w.pos = 0;
                    w.flushed = 0;
                    w.total = 0;
                }
                let n = be16(r)? + 1;
                for b in read_vec(r, n)? {
                    w.put(b)?;
                }
            }
            3..=0x7F => return bad("lzma2: bad control byte"),
            _ => {
                let unpacked = (((c & 0x1F) as usize) << 16) + be16(r)? + 1;
                let packed = be16(r)? + 1;
                let reset = (c >> 5) & 3;
                if reset >= 2 {
                    props = Some(byte(r)?);
                }
                if reset == 3 {
                    w.flush()?;
                    w.buf.clear();
                    w.pos = 0;
                    w.flushed = 0;
                    w.total = 0;
                }
                if reset >= 1 {
                    st = Some(State::new(props.ok_or_else(|| err("lzma2: missing properties"))?)?);
                }
                let data = read_vec(r, packed)?;
                let mut slice = &data[..];
                let mut rc = Range::new(&mut slice)?;
                let limit = w.total + unpacked as u64;
                st.as_mut().ok_or_else(|| err("lzma2: missing state"))?.run(&mut rc, &mut w, limit)?;
            }
        }
    }
    w.flush()
}

/// Reverses the x86 BCJ filter, which 7-Zip applies to executables.
pub struct BcjX86<'a> {
    out: &'a mut dyn Write,
    pending: Vec<u8>,
    pos: u32,
    prev_pos: u32,
    mask: u32,
}
impl<'a> BcjX86<'a> {
    pub fn new(out: &'a mut dyn Write) -> Self {
        BcjX86 { out, pending: Vec::new(), pos: 0, prev_pos: 5u32.wrapping_neg(), mask: 0 }
    }
    fn convert(&mut self) -> usize {
        let msb = |b: u8| b == 0 || b == 0xFF;
        let buf = &mut self.pending;
        if buf.len() < 5 {
            return 0;
        }
        if self.pos.wrapping_sub(self.prev_pos) > 5 {
            self.prev_pos = self.pos.wrapping_sub(5);
        }
        let mut i = 0;
        while i <= buf.len() - 5 {
            if buf[i] != 0xE8 && buf[i] != 0xE9 {
                i += 1;
                continue;
            }
            let here = self.pos.wrapping_add(i as u32);
            let off = here.wrapping_sub(self.prev_pos);
            self.prev_pos = here;
            if off > 5 {
                self.mask = 0;
            } else {
                for _ in 0..off {
                    self.mask = (self.mask & 0x77) << 1;
                }
            }
            let b = buf[i + 4];
            let m = self.mask >> 1;
            if msb(b) && [true, true, true, false, true, false, false, false][(m & 7) as usize] && m < 0x10 {
                let mut src = le32(buf, i + 1);
                let dest = loop {
                    let dest = src.wrapping_sub(here.wrapping_add(5));
                    if self.mask == 0 {
                        break dest;
                    }
                    let n = [0u32, 1, 2, 2, 3][(self.mask >> 1) as usize];
                    if !msb((dest >> (24 - n * 8)) as u8) {
                        break dest;
                    }
                    src = dest ^ (((1u64 << (32 - n * 8)) - 1) as u32);
                };
                buf[i + 4] = if (dest >> 24) & 1 == 1 { 0xFF } else { 0 };
                buf[i + 1..i + 4].copy_from_slice(&dest.to_le_bytes()[..3]);
                i += 5;
                self.mask = 0;
            } else {
                i += 1;
                self.mask |= 1;
                if msb(b) {
                    self.mask |= 0x10;
                }
            }
        }
        i
    }
    pub fn finish(mut self) -> Result<()> {
        self.out.write_all(&self.pending)?;
        self.pending.clear();
        Ok(())
    }
}
impl Write for BcjX86<'_> {
    fn write(&mut self, b: &[u8]) -> Result<usize> {
        self.pending.extend_from_slice(b);
        if self.pending.len() >= 1 << 16 {
            let n = self.convert();
            self.out.write_all(&self.pending[..n])?;
            self.pending.drain(..n);
            self.pos = self.pos.wrapping_add(n as u32);
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}
impl BcjX86<'_> {
    /// Convert whatever is still buffered, then write it out.
    pub fn close(mut self) -> Result<()> {
        let n = self.convert();
        self.out.write_all(&self.pending[..n])?;
        self.pending.drain(..n);
        self.finish()
    }
}

fn crc64(mut c: u64, data: &[u8]) -> u64 {
    static T: std::sync::OnceLock<[u64; 256]> = std::sync::OnceLock::new();
    let t = T.get_or_init(|| {
        let mut t = [0u64; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut c = i as u64;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xC96C_5795_D787_0F42 ^ (c >> 1) } else { c >> 1 };
            }
            *e = c;
        }
        t
    });
    for &b in data {
        c = t[((c ^ b as u64) & 255) as usize] ^ (c >> 8);
    }
    c
}

struct Check<'a> {
    out: &'a mut dyn Write,
    kind: u8,
    crc32: Crc32,
    crc64: u64,
    sha: Sha,
}
impl Write for Check<'_> {
    fn write(&mut self, b: &[u8]) -> Result<usize> {
        match self.kind {
            1 => self.crc32.update(b),
            4 => self.crc64 = crc64(self.crc64, b),
            10 => self.sha.update(b),
            _ => {}
        }
        self.out.write_all(b)?;
        Ok(b.len())
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

struct Count<'a, R: BufRead>(&'a mut R, u64);
impl<R: BufRead> Read for Count<'_, R> {
    fn read(&mut self, b: &mut [u8]) -> Result<usize> {
        let n = self.0.read(b)?;
        self.1 += n as u64;
        Ok(n)
    }
}

fn vli(r: &mut dyn Read) -> Result<u64> {
    let mut v = 0;
    for i in 0..9 {
        let b = byte(r)?;
        v |= ((b & 0x7F) as u64) << (7 * i);
        if b & 0x80 == 0 {
            return Ok(v);
        }
    }
    bad("xz: bad number")
}

/// Decompress an .xz file (LZMA2, optionally with the x86 filter).
pub fn xz<R: BufRead>(r: &mut R, out: &mut dyn Write) -> Result<()> {
    loop {
        let mut h = [0u8; 12];
        r.read_exact(&mut h)?;
        if h[..6] != *b"\xFD7zXZ\0" || crc32(&h[6..8]) != le32(&h, 8) {
            return bad("xz: bad stream header");
        }
        let kind = h[7] & 15;
        let check_len = match kind {
            0 => 0,
            1 => 4,
            4 => 8,
            10 => 32,
            _ => return bad("xz: unsupported check type"),
        };
        let mut blocks = 0u64;
        loop {
            let first = byte(r)?;
            if first == 0 {
                break;
            }
            let hlen = (first as usize + 1) * 4;
            let mut bh = vec![first];
            bh.extend(read_vec(r, hlen - 1)?);
            if crc32(&bh[..hlen - 4]) != le32(&bh, hlen - 4) {
                return bad("xz: bad block header");
            }
            let flags = bh[1];
            let mut p = &bh[2..hlen - 4];
            if flags & 0x40 != 0 {
                vli(&mut p)?;
            }
            if flags & 0x80 != 0 {
                vli(&mut p)?;
            }
            let (mut x86, mut dict) = (false, None);
            for _ in 0..(flags & 3) + 1 {
                let id = vli(&mut p)?;
                let n = vli(&mut p)? as usize;
                let props = read_vec(&mut p, n)?;
                match id {
                    0x21 if n == 1 => dict = Some(lzma2_dict(props[0])?),
                    0x04 if n == 0 => x86 = true,
                    _ => return bad(format!("xz: unsupported filter {id:#x}")),
                }
            }
            let dict = dict.ok_or_else(|| err("xz: no LZMA2 filter"))?;
            let mut check = Check { out: &mut *out, kind, crc32: Crc32::default(), crc64: !0, sha: Sha::sha256() };
            let used = {
                let mut counted = Count(r, 0);
                if x86 {
                    let mut f = BcjX86::new(&mut check);
                    lzma2(&mut counted, &mut f, dict)?;
                    f.close()?;
                } else {
                    lzma2(&mut counted, &mut check, dict)?;
                }
                counted.1
            };
            read_vec(r, (used.wrapping_neg() % 4) as usize)?;
            let stored = read_vec(r, check_len)?;
            let actual = match kind {
                1 => check.crc32.value().to_le_bytes().to_vec(),
                4 => (!check.crc64).to_le_bytes().to_vec(),
                10 => check.sha.finish(),
                _ => Vec::new(),
            };
            if stored != actual {
                return bad("xz: checksum mismatch");
            }
            blocks += 1;
        }
        // Index: count, records, padding, CRC.
        let mut c = Count(r, 1);
        if vli(&mut c)? != blocks {
            return bad("xz: index mismatch");
        }
        for _ in 0..blocks * 2 {
            vli(&mut c)?;
        }
        let pad = c.1.wrapping_neg() % 4;
        read_vec(r, pad as usize + 4 + 12)?; // padding, index CRC, footer
        loop {
            let b = r.fill_buf()?;
            if b.is_empty() {
                return Ok(());
            }
            if b[0] != 0 {
                break;
            }
            r.consume(1);
        }
    }
}

// ---------------------------------------------------------------- compression

struct RangeEnc {
    low: u64,
    range: u32,
    cache: u8,
    pending: u64,
    out: Vec<u8>,
}
impl RangeEnc {
    fn new() -> RangeEnc {
        RangeEnc { low: 0, range: !0, cache: 0, pending: 1, out: Vec::with_capacity(1 << 16) }
    }
    fn shift(&mut self) {
        if (self.low as u32) < 0xFF00_0000 || (self.low >> 32) != 0 {
            let carry = (self.low >> 32) as u8;
            let mut byte = self.cache;
            while self.pending > 0 {
                self.out.push(byte.wrapping_add(carry));
                byte = 0xFF;
                self.pending -= 1;
            }
            self.cache = (self.low >> 24) as u8;
        }
        self.pending += 1;
        self.low = (self.low & 0x00FF_FFFF) << 8;
    }
    fn normalize(&mut self) {
        while self.range < 1 << 24 {
            self.range <<= 8;
            self.shift();
        }
    }
    fn bit(&mut self, p: &mut u16, bit: u32) {
        let bound = (self.range >> 11) * *p as u32;
        if bit == 0 {
            self.range = bound;
            *p += (2048 - *p) >> 5;
        } else {
            self.low += bound as u64;
            self.range -= bound;
            *p -= *p >> 5;
        }
        self.normalize();
    }
    fn direct(&mut self, v: u32, bits: u32) {
        for i in (0..bits).rev() {
            self.range >>= 1;
            if (v >> i) & 1 != 0 {
                self.low += self.range as u64;
            }
            self.normalize();
        }
    }
    fn tree(&mut self, p: &mut [u16], bits: u32, v: u32) {
        let mut m = 1usize;
        for i in (0..bits).rev() {
            let b = (v >> i) & 1;
            self.bit(&mut p[m], b);
            m = (m << 1) | b as usize;
        }
    }
    fn reverse(&mut self, p: &mut [u16], base: usize, bits: u32, v: u32) {
        let mut m = 1usize;
        for i in 0..bits {
            let b = (v >> i) & 1;
            self.bit(&mut p[base + m], b);
            m = (m << 1) | b as usize;
        }
    }
    fn length(&mut self, l: &mut Len, ps: usize, len: usize) {
        let v = (len - 2) as u32;
        if v < 8 {
            self.bit(&mut l.choice[0], 0);
            self.tree(&mut l.low[ps], 3, v);
        } else if v < 16 {
            self.bit(&mut l.choice[0], 1);
            self.bit(&mut l.choice[1], 0);
            self.tree(&mut l.mid[ps], 3, v - 8);
        } else {
            self.bit(&mut l.choice[0], 1);
            self.bit(&mut l.choice[1], 1);
            self.tree(&mut l.high, 8, v - 16);
        }
    }
}

const PROPS: u8 = 0x5D; // lc=3, lp=0, pb=2

#[derive(Clone, Copy)]
enum Choice {
    Literal,
    ShortRep,
    Rep(usize, usize),     // which, length
    Match(usize, usize),   // length, distance - 1
}

/// Hash-chain match finder over one block.
struct Finder<'a> {
    data: &'a [u8],
    head4: Vec<u32>, // positions are stored +1, 0 means none
    head3: Vec<u32>,
    chain: Vec<u32>,
    next: usize,
    depth: u32,
    nice: usize,
}
impl Finder<'_> {
    fn len_at(&self, from: usize, p: usize) -> usize {
        let max = (self.data.len() - p).min(273);
        let mut l = 0;
        while l < max && self.data[from + l] == self.data[p + l] {
            l += 1;
        }
        l
    }
    /// Longest earlier match at `p` as (length, distance - 1). Positions are visited in order.
    fn find(&mut self, p: usize) -> (usize, usize) {
        let (mut best, mut dist) = (2usize, 0usize);
        let d = self.data;
        while self.next <= p {
            let q = self.next;
            self.next += 1;
            if q + 4 > d.len() {
                continue;
            }
            let v = u32::from_le_bytes([d[q], d[q + 1], d[q + 2], d[q + 3]]);
            let h4 = (v.wrapping_mul(0x9E37_79B1) >> 12) as usize;
            let h3 = ((v & 0xFF_FFFF).wrapping_mul(0x9E37_79B1) >> 16) as usize;
            let (mut c, c3) = (self.head4[h4], self.head3[h3]);
            self.chain[q] = c;
            self.head4[h4] = q as u32 + 1;
            self.head3[h3] = q as u32 + 1;
            if q != p {
                continue;
            }
            let max = (d.len() - p).min(273);
            if c3 != 0 {
                let from = c3 as usize - 1;
                let l = self.len_at(from, p);
                if l > best && (l > 3 || p - from <= 4096) {
                    best = l;
                    dist = p - from - 1;
                }
            }
            let mut left = self.depth;
            while c != 0 && left > 0 && best < max && best < self.nice {
                let from = c as usize - 1;
                if d[from + best] == d[p + best] {
                    let l = self.len_at(from, p);
                    if l > best && l >= 4 {
                        best = l;
                        dist = p - from - 1;
                    }
                }
                c = self.chain[from];
                left -= 1;
            }
        }
        if best < 3 { (0, 0) } else { (best, dist) }
    }
}

struct Encoder<'a> {
    st: Box<State>,
    rc: RangeEnc,
    mf: Finder<'a>,
    /// Match already searched for the next position (lazy matching).
    ahead: Option<(usize, (usize, usize))>,
}
impl Encoder<'_> {
    fn choose(&mut self, p: usize) -> Choice {
        let main = match self.ahead.take() {
            Some((at, m)) if at == p => m,
            _ => self.mf.find(p),
        };
        let data = self.mf.data;
        let (mut rep, mut rep_len) = (0, 0);
        for (i, &r) in self.st.reps.iter().enumerate() {
            let back = r as usize + 1;
            if back <= p {
                let l = self.mf.len_at(p - back, p);
                if l > rep_len {
                    rep_len = l;
                    rep = i;
                }
            }
        }
        let (len, dist) = main;
        if rep_len >= self.mf.nice {
            return Choice::Rep(rep, rep_len);
        }
        if len >= self.mf.nice {
            return Choice::Match(len, dist);
        }
        // A repeated distance is much cheaper to code than a new one.
        if rep_len >= 2 && (rep_len + 1 >= len || (rep_len + 2 >= len && dist >= 512) || (rep_len + 3 >= len && dist >= 1 << 15)) {
            return Choice::Rep(rep, rep_len);
        }
        let back = self.st.reps[0] as usize + 1;
        let other = if back <= p && data[p - back] == data[p] { Choice::ShortRep } else { Choice::Literal };
        if len < 3 {
            return other;
        }
        if p + 1 < data.len() {
            let next = self.mf.find(p + 1);
            self.ahead = Some((p + 1, next));
            let (nl, nd) = next;
            if (nl >= len && nd < dist) || (nl == len + 1 && (nd >> 7) <= dist) || nl > len + 1 || (nl + 1 >= len && len >= 3 && (dist >> 7) > nd) {
                return other;
            }
        }
        Choice::Match(len, dist)
    }

    /// Encode one symbol at `p` and return how many bytes it covers.
    fn encode(&mut self, p: usize) -> usize {
        let choice = self.choose(p);
        let data = self.mf.data;
        let (st, rc) = (&mut *self.st, &mut self.rc);
        let s = st.state;
        let ps = p & 3;
        let is_match = &mut st.is_match[(s << 4) + ps];
        match choice {
            Choice::Literal => {
                rc.bit(is_match, 0);
                let prev = if p > 0 { data[p - 1] as usize } else { 0 };
                let probs = &mut st.lit[0x300 * (prev >> 5)..][..0x300];
                let c = data[p] as usize;
                let m = if s >= 7 { data[p - st.reps[0] as usize - 1] as usize } else { 0 };
                let (mut sym, mut matched) = (1usize, s >= 7);
                for i in (0..8).rev() {
                    let b = (c >> i) & 1;
                    if matched {
                        let mb = (m >> i) & 1;
                        rc.bit(&mut probs[((1 + mb) << 8) + sym], b as u32);
                        matched = mb == b;
                    } else {
                        rc.bit(&mut probs[sym], b as u32);
                    }
                    sym = (sym << 1) | b;
                }
                st.state = if s < 4 { 0 } else if s < 10 { s - 3 } else { s - 6 };
                1
            }
            Choice::ShortRep => {
                rc.bit(is_match, 1);
                rc.bit(&mut st.is_rep[s], 1);
                rc.bit(&mut st.g0[s], 0);
                rc.bit(&mut st.long0[(s << 4) + ps], 0);
                st.state = if s < 7 { 9 } else { 11 };
                1
            }
            Choice::Rep(i, len) => {
                rc.bit(is_match, 1);
                rc.bit(&mut st.is_rep[s], 1);
                if i == 0 {
                    rc.bit(&mut st.g0[s], 0);
                    rc.bit(&mut st.long0[(s << 4) + ps], 1);
                } else {
                    rc.bit(&mut st.g0[s], 1);
                    if i == 1 {
                        rc.bit(&mut st.g1[s], 0);
                    } else {
                        rc.bit(&mut st.g1[s], 1);
                        rc.bit(&mut st.g2[s], (i - 2) as u32);
                    }
                    st.reps[..=i].rotate_right(1);
                }
                rc.length(&mut st.rep_len, ps, len);
                st.state = if s < 7 { 8 } else { 11 };
                len
            }
            Choice::Match(len, dist) => {
                rc.bit(is_match, 1);
                rc.bit(&mut st.is_rep[s], 0);
                rc.length(&mut st.len, ps, len);
                let d = dist as u32;
                let slot = if d < 4 {
                    d
                } else {
                    let n = 31 - d.leading_zeros();
                    (n << 1) | ((d >> (n - 1)) & 1)
                };
                rc.tree(&mut st.slot[(len - 2).min(3)], 6, slot);
                if slot >= 4 {
                    let n = (slot >> 1) - 1;
                    let base = (2 | (slot & 1)) << n;
                    let rest = d - base;
                    if slot < 14 {
                        rc.reverse(&mut st.spec, (base - slot) as usize, n, rest);
                    } else {
                        rc.direct(rest >> 4, n - 4);
                        rc.reverse(&mut st.align, 0, 4, rest & 15);
                    }
                }
                st.reps = [d, st.reps[0], st.reps[1], st.reps[2]];
                st.state = if s < 7 { 7 } else { 10 };
                len
            }
        }
    }
}

/// Compress one independent block (it starts with a dictionary reset) into LZMA2
/// chunks, without the end marker. `data` must be no larger than the dictionary.
pub fn lzma2_block(data: &[u8], level: u8) -> Result<Vec<u8>> {
    let depth = [0, 4, 8, 12, 24, 32, 48, 96, 160, 256][level.min(9) as usize];
    let nice = if level >= 8 { 273 } else if level >= 5 { 96 } else { 32 };
    let mf = Finder { data, head4: vec![0; 1 << 20], head3: vec![0; 1 << 16], chain: vec![0; data.len()], next: 0, depth, nice };
    let mut enc = Encoder { st: State::new(PROPS)?, rc: RangeEnc::new(), mf, ahead: None };
    let mut out = Vec::new();
    let (mut p, mut first, mut need_props) = (0, true, true);
    while p < data.len() {
        let start = p;
        enc.rc = RangeEnc::new();
        // A chunk holds at most 64 KiB compressed and 2 MiB of input.
        while p < data.len() && enc.rc.out.len() + (enc.rc.pending as usize) < 65000 && p - start < (1 << 21) - 273 {
            if level == 0 {
                p = data.len().min(start + 65536);
                break;
            }
            p += enc.encode(p);
        }
        for _ in 0..5 {
            enc.rc.shift();
        }
        let (raw, packed) = (p - start, enc.rc.out.len());
        if level == 0 || packed + 2 >= raw {
            // Incompressible: store it. The decoder's model did not see these
            // symbols, so the next compressed chunk must start afresh.
            for c in data[start..p].chunks(65536) {
                out.push(if first { 1 } else { 2 });
                out.extend_from_slice(&((c.len() - 1) as u16).to_be_bytes());
                out.extend_from_slice(c);
                first = false;
            }
            enc.st = State::new(PROPS)?;
            need_props = true;
        } else {
            let reset: u8 = if first { 3 } else if need_props { 2 } else { 0 };
            out.push(0x80 | (reset << 5) | ((raw - 1) >> 16) as u8);
            out.extend_from_slice(&((raw - 1) as u16).to_be_bytes());
            out.extend_from_slice(&((packed - 1) as u16).to_be_bytes());
            if reset >= 2 {
                out.push(PROPS);
            }
            out.extend_from_slice(&enc.rc.out);
            first = false;
            need_props = false;
        }
    }
    Ok(out)
}
