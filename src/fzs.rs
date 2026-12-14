//! FZS, FerroFiles's speed format: LZ77 over 4 MB blocks with a short search and
//! Huffman codes of at most 12 bits, so decoding is a single table lookup.
use crate::deflate::{codes, lengths};
use crate::frame::{self, Codec};
use crate::util::*;
use std::io::{Read, Write};

const BLOCK: usize = 4 << 20;
const HASH_BITS: u32 = 17;
const DEPTH: u32 = 16;
const MIN: usize = 4;
const MAX: usize = MIN + 0xFFFF;
const LIMIT: u8 = 12;
const END: usize = 256 + 32; // literals, then 32 length codes, then end of segment
const DISTS: usize = 48; // code 0 repeats the previous distance
const SEGMENT: usize = 1 << 15;

/// Split a value into a code and the number of extra bits that follow it.
fn slot(v: u32) -> (usize, u32) {
    if v < 4 {
        return (v as usize, 0);
    }
    let n = 31 - v.leading_zeros();
    (((n << 1) | ((v >> (n - 1)) & 1)) as usize, n - 1)
}
fn base(code: usize) -> (u32, u32) {
    if code < 4 {
        return (code as u32, 0);
    }
    let extra = (code as u32 >> 1) - 1;
    ((2 | (code as u32 & 1)) << extra, extra)
}

#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    buf: u64,
    n: u32,
}
impl Bits {
    #[inline]
    fn put(&mut self, v: u32, len: u32) {
        self.buf |= (v as u64) << self.n;
        self.n += len;
        if self.n >= 32 {
            self.out.extend_from_slice(&(self.buf as u32).to_le_bytes());
            self.buf >>= 32;
            self.n -= 32;
        }
    }
}

#[derive(Clone, Copy)]
struct Token {
    len: u32, // 0 = literal
    val: u32, // literal byte, or distance (0 = same as last)
}

fn segment(b: &mut Bits, toks: &[Token]) {
    let mut lf = [0u32; END + 1];
    let mut df = [0u32; DISTS];
    for t in toks {
        if t.len == 0 {
            lf[t.val as usize] += 1;
        } else {
            lf[256 + slot(t.len - MIN as u32).0] += 1;
            df[if t.val == 0 { 0 } else { 1 + slot(t.val - 1).0 }] += 1;
        }
    }
    lf[END] += 1;
    let (ll, dl) = (lengths(&lf, LIMIT), lengths(&df, LIMIT));
    for &l in ll.iter().chain(&dl) {
        b.put(l as u32, 4);
    }
    let (lc, dc) = (codes(&ll), codes(&dl));
    for t in toks {
        if t.len == 0 {
            b.put(lc[t.val as usize] as u32, ll[t.val as usize] as u32);
            continue;
        }
        let v = t.len - MIN as u32;
        let (s, extra) = slot(v);
        b.put(lc[256 + s] as u32, ll[256 + s] as u32);
        b.put(v - base(s).0, extra);
        if t.val == 0 {
            b.put(dc[0] as u32, dl[0] as u32);
        } else {
            let (s, extra) = slot(t.val - 1);
            b.put(dc[s + 1] as u32, dl[s + 1] as u32);
            b.put(t.val - 1 - base(s).0, extra);
        }
    }
    b.put(lc[END] as u32, ll[END] as u32);
}

#[inline]
fn load(d: &[u8], p: usize) -> u64 {
    u64::from_le_bytes(d[p..p + 8].try_into().unwrap())
}

#[inline]
fn common(d: &[u8], a: usize, b: usize) -> usize {
    let max = (d.len() - b).min(MAX);
    let mut l = 0;
    while l + 8 <= max {
        let x = load(d, a + l) ^ load(d, b + l);
        if x != 0 {
            return l + (x.trailing_zeros() / 8) as usize;
        }
        l += 8;
    }
    while l < max && d[a + l] == d[b + l] {
        l += 1;
    }
    l
}

fn encode(d: &[u8]) -> Vec<u8> {
    let mut head = vec![0u32; 1 << HASH_BITS]; // positions stored +1
    let mut chain = vec![0u32; d.len()];
    let hash = |p: usize| ((load(d, p) << 24).wrapping_mul(0x9E37_79B1_85EB_CA87) >> (64 - HASH_BITS)) as usize;
    let mut b = Bits::default();
    b.out.reserve(d.len() / 2);
    let mut toks = Vec::with_capacity(SEGMENT);
    let (mut p, mut last, mut misses) = (0usize, 1usize, 0usize);
    let end = d.len().saturating_sub(8);
    while p < d.len() {
        let (mut len, mut dist) = (0, 0);
        if p < end {
            if last <= p {
                let l = common(d, p - last, p);
                if l >= MIN {
                    (len, dist) = (l, last);
                }
            }
            let h = hash(p);
            let mut c = head[h];
            chain[p] = c;
            head[h] = p as u32 + 1;
            let mut left = DEPTH;
            while c != 0 && left > 0 && len < 128 {
                let from = c as usize - 1;
                if p + len < d.len() && d[from + len] == d[p + len] {
                    let l = common(d, from, p);
                    // A new distance costs more bits, so it has to be clearly longer.
                    if l > len + (dist == last && len > 0) as usize * 2 && l >= 5 {
                        (len, dist) = (l, p - from);
                    }
                }
                c = chain[from];
                left -= 1;
            }
        }
        if len >= MIN {
            toks.push(Token { len: len as u32, val: if dist == last { 0 } else { dist as u32 } });
            last = dist;
            // Index some of the skipped positions so later matches can find them.
            let step = if len > 64 { 8 } else { 2 };
            let mut q = p + 1;
            while q < p + len && q < end {
                let h = hash(q);
                chain[q] = head[h];
                head[h] = q as u32 + 1;
                q += step;
            }
            p += len;
            misses = 0;
        } else {
            // Speed through data that is not matching.
            let run = (1 + (misses >> 6)).min(d.len() - p);
            for _ in 0..run {
                toks.push(Token { len: 0, val: d[p] as u32 });
                p += 1;
            }
            misses += 1;
        }
        if toks.len() >= SEGMENT {
            segment(&mut b, &toks);
            toks.clear();
        }
    }
    if !toks.is_empty() {
        segment(&mut b, &toks);
    }
    let rest = b.buf.to_le_bytes();
    b.out.extend_from_slice(&rest[..(b.n as usize).div_ceil(8)]);
    b.out
}

struct Reader<'a> {
    d: &'a [u8],
    at: usize,
    buf: u64,
    n: u32,
}
impl Reader<'_> {
    #[inline]
    fn fill(&mut self) {
        while self.n <= 56 {
            self.buf |= (self.d.get(self.at).copied().unwrap_or(0) as u64) << self.n;
            self.at += 1;
            self.n += 8;
        }
    }
    #[inline]
    fn get(&mut self, len: u32) -> u32 {
        let v = (self.buf & ((1u64 << len) - 1)) as u32;
        self.buf >>= len;
        self.n -= len;
        v
    }
}

/// Lookup table indexed by the next 12 bits: (symbol << 4) | length, 0 = invalid.
fn table(r: &mut Reader, symbols: usize) -> Result<Vec<u16>> {
    let mut lens = vec![0u8; symbols];
    let mut space = 0u32;
    for l in &mut lens {
        r.fill();
        *l = r.get(4) as u8;
        if *l > LIMIT {
            return bad("fzs: bad code length");
        }
        if *l > 0 {
            space += 1 << (LIMIT - *l);
        }
    }
    if space > 1 << LIMIT {
        return bad("fzs: bad code table");
    }
    let mut t = vec![0u16; 1 << LIMIT];
    for (s, (&len, code)) in lens.iter().zip(codes(&lens)).enumerate() {
        if len == 0 {
            continue;
        }
        let mut i = code as usize;
        while i < t.len() {
            t[i] = ((s as u16) << 4) | len as u16;
            i += 1 << len;
        }
    }
    Ok(t)
}

#[inline]
fn symbol(r: &mut Reader, t: &[u16]) -> Result<usize> {
    let e = t[(r.buf & ((1 << LIMIT) - 1)) as usize];
    if e == 0 {
        return bad("fzs: invalid code");
    }
    r.get((e & 15) as u32);
    Ok((e >> 4) as usize)
}

fn decode(data: &[u8], size: usize) -> Result<Vec<u8>> {
    let mut r = Reader { d: data, at: 0, buf: 0, n: 0 };
    let mut out = Vec::with_capacity(size);
    let mut last = 1usize;
    while out.len() < size {
        let lit = table(&mut r, END + 1)?;
        let dist = table(&mut r, DISTS)?;
        let before = out.len();
        loop {
            r.fill();
            let s = symbol(&mut r, &lit)?;
            if s < 256 {
                if out.len() == size {
                    return bad("fzs: too much data");
                }
                out.push(s as u8);
                continue;
            }
            if s == END {
                break;
            }
            let (low, extra) = base(s - 256);
            let len = MIN + (low + r.get(extra)) as usize;
            r.fill();
            let code = symbol(&mut r, &dist)?;
            if code > 0 {
                let (low, extra) = base(code - 1);
                if extra > 21 {
                    return bad("fzs: bad distance");
                }
                last = 1 + (low + r.get(extra)) as usize;
            }
            if last > out.len() || len > size - out.len() {
                return bad("fzs: corrupt data");
            }
            let from = out.len() - last;
            if last >= len {
                out.extend_from_within(from..from + len);
            } else {
                for i in 0..len {
                    out.push(out[from + i]);
                }
            }
        }
        if out.len() == before {
            return bad("fzs: empty segment");
        }
    }
    Ok(out)
}

fn codec(threads: usize) -> Codec {
    Codec { magic: b"FZS1", block: BLOCK, threads: threads.clamp(1, 16), encode: |b| Some(encode(b)), decode }
}

pub fn compress(r: &mut dyn Read, w: &mut dyn Write, threads: usize) -> Result<()> {
    frame::compress(&codec(threads), r, w)
}

pub fn decompress(r: &mut dyn Read, w: &mut dyn Write) -> Result<()> {
    frame::decompress(&codec(std::thread::available_parallelism().map_or(1, |n| n.get())), r, w)
}
