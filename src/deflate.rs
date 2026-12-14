//! Multithreaded DEFLATE compressor. Input is cut into chunks which are compressed
//! independently (using the previous 32 KiB as a dictionary) and joined with sync blocks.
use crate::inflate::{CL_ORDER, DIST_BASE, DIST_EXTRA, LEN_BASE, LEN_EXTRA};
use crate::util::{Crc32, Result};
use std::io::{Read, Write};

const WINDOW: usize = 32768;
const CHUNK: usize = 1 << 19;
const HBITS: u32 = 15;

struct BitW {
    out: Vec<u8>,
    buf: u64,
    n: u32,
}
impl BitW {
    fn put(&mut self, v: u32, len: u32) {
        self.buf |= (v as u64) << self.n;
        self.n += len;
        while self.n >= 8 {
            self.out.push(self.buf as u8);
            self.buf >>= 8;
            self.n -= 8;
        }
    }
    fn align(&mut self) {
        if self.n > 0 {
            self.put(0, 8 - self.n);
        }
    }
}

/// Huffman code lengths limited to `limit` bits.
pub(crate) fn lengths(freq: &[u32], limit: u8) -> Vec<u8> {
    let mut f: Vec<u64> = freq.iter().map(|&x| x as u64).collect();
    // A valid tree needs at least two symbols.
    let mut used = f.iter().filter(|&&x| x > 0).count();
    let mut i = 0;
    while used < 2 {
        if f[i] == 0 {
            f[i] = 1;
            used += 1;
        }
        i += 1;
    }
    loop {
        use std::cmp::Reverse;
        let mut heap = std::collections::BinaryHeap::new();
        let mut parent = vec![0usize; f.len()];
        for (s, &x) in f.iter().enumerate() {
            if x > 0 {
                heap.push(Reverse((x, s)));
            }
        }
        while heap.len() > 1 {
            let Reverse((a, i)) = heap.pop().unwrap();
            let Reverse((b, j)) = heap.pop().unwrap();
            let node = parent.len();
            parent.push(0);
            parent[i] = node;
            parent[j] = node;
            heap.push(Reverse((a + b, node)));
        }
        let mut out = vec![0u8; f.len()];
        let mut max = 0;
        for s in 0..f.len() {
            if f[s] == 0 {
                continue;
            }
            let (mut n, mut d) = (s, 0u32);
            while parent[n] != 0 {
                n = parent[n];
                d += 1;
            }
            out[s] = d.min(255) as u8;
            max = max.max(out[s]);
        }
        if max <= limit {
            return out;
        }
        for x in f.iter_mut() {
            if *x > 0 {
                *x = (*x >> 1) + 1;
            }
        }
    }
}

/// Canonical codes, already bit-reversed for LSB-first output.
pub(crate) fn codes(len: &[u8]) -> Vec<u16> {
    let mut count = [0u32; 16];
    for &l in len {
        count[l as usize] += 1;
    }
    count[0] = 0;
    let mut next = [0u32; 16];
    for i in 1..16 {
        next[i] = (next[i - 1] + count[i - 1]) << 1;
    }
    len.iter()
        .map(|&l| {
            if l == 0 {
                return 0;
            }
            let c = next[l as usize];
            next[l as usize] += 1;
            (c.reverse_bits() >> (32 - l as u32)) as u16
        })
        .collect()
}

#[derive(Clone, Copy)]
struct Tok {
    len: u16, // 0 = literal
    val: u16, // literal byte or distance
}
fn len_sym(len: u16) -> usize {
    LEN_BASE.partition_point(|&b| b <= len) - 1
}
fn dist_sym(d: u16) -> usize {
    DIST_BASE.partition_point(|&b| b <= d) - 1
}

fn stored(w: &mut BitW, raw: &[u8], last: bool) {
    let mut chunks: Vec<&[u8]> = raw.chunks(65535).collect();
    if chunks.is_empty() {
        chunks.push(&[]);
    }
    let n = chunks.len();
    for (i, c) in chunks.into_iter().enumerate() {
        w.put((last && i + 1 == n) as u32, 1);
        w.put(0, 2);
        w.align();
        w.put(c.len() as u32, 16);
        w.put(!(c.len() as u32) & 0xFFFF, 16);
        w.out.extend_from_slice(c);
    }
}

fn block(w: &mut BitW, toks: &[Tok], raw: &[u8], last: bool) {
    let mut lf = [0u32; 286];
    let mut df = [0u32; 30];
    for t in toks {
        if t.len == 0 {
            lf[t.val as usize] += 1;
        } else {
            lf[257 + len_sym(t.len)] += 1;
            df[dist_sym(t.val)] += 1;
        }
    }
    lf[256] += 1;
    let ll = lengths(&lf, 15);
    let dl = lengths(&df, 15);
    let nlit = ll.iter().rposition(|&x| x > 0).unwrap().max(256) + 1;
    let ndist = dl.iter().rposition(|&x| x > 0).unwrap() + 1;

    // Run-length encode the code lengths.
    let all: Vec<u8> = ll[..nlit].iter().chain(&dl[..ndist]).copied().collect();
    let mut rle: Vec<(u8, u8, u8)> = Vec::new(); // symbol, extra value, extra bits
    let mut i = 0;
    while i < all.len() {
        let v = all[i];
        let mut run = 1;
        while i + run < all.len() && all[i + run] == v {
            run += 1;
        }
        i += run;
        if v == 0 {
            while run >= 11 {
                let r = run.min(138);
                rle.push((18, (r - 11) as u8, 7));
                run -= r;
            }
            if run >= 3 {
                rle.push((17, (run - 3) as u8, 3));
                run = 0;
            }
        } else {
            rle.push((v, 0, 0));
            run -= 1;
            while run >= 3 {
                let r = run.min(6);
                rle.push((16, (r - 3) as u8, 2));
                run -= r;
            }
        }
        for _ in 0..run {
            rle.push((v, 0, 0));
        }
    }
    let mut cf = [0u32; 19];
    for r in &rle {
        cf[r.0 as usize] += 1;
    }
    let cl = lengths(&cf, 7);
    let ncl = CL_ORDER.iter().rposition(|&s| cl[s] > 0).unwrap().max(3) + 1;

    let mut bits = 17 + 3 * ncl as u64;
    for r in &rle {
        bits += cl[r.0 as usize] as u64 + r.2 as u64;
    }
    for s in 0..286 {
        let extra = if s > 256 { LEN_EXTRA[s - 257] } else { 0 };
        bits += lf[s] as u64 * (ll[s] + extra) as u64;
    }
    for s in 0..30 {
        bits += df[s] as u64 * (dl[s] + DIST_EXTRA[s]) as u64;
    }
    if bits / 8 >= raw.len() as u64 + 5 {
        return stored(w, raw, last);
    }

    w.put(last as u32, 1);
    w.put(2, 2);
    w.put((nlit - 257) as u32, 5);
    w.put((ndist - 1) as u32, 5);
    w.put((ncl - 4) as u32, 4);
    for &s in CL_ORDER.iter().take(ncl) {
        w.put(cl[s] as u32, 3);
    }
    let cc = codes(&cl);
    for r in &rle {
        w.put(cc[r.0 as usize] as u32, cl[r.0 as usize] as u32);
        w.put(r.1 as u32, r.2 as u32);
    }
    let (lc, dc) = (codes(&ll), codes(&dl));
    for t in toks {
        if t.len == 0 {
            w.put(lc[t.val as usize] as u32, ll[t.val as usize] as u32);
        } else {
            let s = len_sym(t.len);
            w.put(lc[257 + s] as u32, ll[257 + s] as u32);
            w.put((t.len - LEN_BASE[s]) as u32, LEN_EXTRA[s] as u32);
            let d = dist_sym(t.val);
            w.put(dc[d] as u32, dl[d] as u32);
            w.put((t.val - DIST_BASE[d]) as u32, DIST_EXTRA[d] as u32);
        }
    }
    w.put(lc[256] as u32, ll[256] as u32);
}

/// Compress `data[start..]`, using `data[..start]` as dictionary.
fn chunk(data: &[u8], start: usize, level: u8, last: bool) -> Vec<u8> {
    let mut w = BitW { out: Vec::new(), buf: 0, n: 0 };
    if level == 0 {
        stored(&mut w, &data[start..], last);
        return w.out;
    }
    let chain = [0, 4, 8, 16, 32, 64, 128, 256, 1024, 4096][level.min(9) as usize];
    let lazy = level >= 4;
    let mut head = vec![usize::MAX; 1 << HBITS];
    let mut prev = vec![usize::MAX; WINDOW];
    let hash = |p: usize| -> usize {
        let v = data[p] as u32 | (data[p + 1] as u32) << 8 | (data[p + 2] as u32) << 16;
        (v.wrapping_mul(0x9E37_79B1) >> (32 - HBITS)) as usize
    };
    let n = data.len();
    let insert = |p: usize, head: &mut [usize], prev: &mut [usize]| {
        if p + 2 < n {
            let h = hash(p);
            prev[p % WINDOW] = head[h];
            head[h] = p;
        }
    };
    let find = |p: usize, head: &[usize], prev: &[usize]| -> (usize, usize) {
        let (mut best, mut dist) = (2, 0);
        if p + 2 >= n {
            return (0, 0);
        }
        let max = (n - p).min(258);
        let mut c = head[hash(p)];
        let mut left = chain;
        while c != usize::MAX && c < p && p - c <= WINDOW && left > 0 {
            if best < max && data[c + best] == data[p + best] {
                let mut l = 0;
                while l < max && data[c + l] == data[p + l] {
                    l += 1;
                }
                if l > best {
                    best = l;
                    dist = p - c;
                    if l == max {
                        break;
                    }
                }
            }
            let next = prev[c % WINDOW];
            if next >= c {
                break;
            }
            c = next;
            left -= 1;
        }
        if dist == 0 || (best == 3 && dist > 8192) {
            (0, 0)
        } else {
            (best, dist)
        }
    };
    for p in 0..start {
        insert(p, &mut head, &mut prev);
    }
    let mut toks = Vec::with_capacity(1 << 16);
    let (mut p, mut block_start) = (start, start);
    while p < n {
        let (len, dist) = find(p, &head, &prev);
        insert(p, &mut head, &mut prev);
        let better_next = lazy && len >= 3 && len < 128 && p + 1 < n && find(p + 1, &head, &prev).0 > len;
        if len >= 3 && !better_next {
            toks.push(Tok { len: len as u16, val: dist as u16 });
            for q in p + 1..p + len {
                insert(q, &mut head, &mut prev);
            }
            p += len;
        } else {
            toks.push(Tok { len: 0, val: data[p] as u16 });
            p += 1;
        }
        if toks.len() >= 1 << 16 || p - block_start >= 1 << 18 {
            block(&mut w, &toks, &data[block_start..p], last && p == n);
            toks.clear();
            block_start = p;
        }
    }
    if block_start < n || (last && start == n) {
        block(&mut w, &toks, &data[block_start..], last);
    }
    if last {
        w.align();
    } else {
        stored(&mut w, &[], false); // sync flush: byte-aligns the stream
    }
    w.out
}

pub struct Stats {
    pub read: u64,
    pub written: u64,
    pub crc: u32,
}

/// Compress everything from `r` into `w` as a raw deflate stream.
pub fn deflate(r: &mut dyn Read, w: &mut dyn Write, level: u8, threads: usize) -> Result<Stats> {
    let threads = threads.max(1);
    let mut st = Stats { read: 0, written: 0, crc: 0 };
    let mut crc = Crc32::default();
    let mut dict: Vec<u8> = Vec::new();
    let mut read_chunk = || -> Result<Vec<u8>> {
        let mut c = Vec::new();
        (&mut *r).take(CHUNK as u64).read_to_end(&mut c)?;
        Ok(c)
    };
    let mut pending = read_chunk()?;
    loop {
        // Gather up to `threads` chunks, reading one ahead to know which is last.
        let mut jobs = Vec::new();
        let mut done = false;
        while jobs.len() < threads && !done {
            crc.update(&pending);
            st.read += pending.len() as u64;
            let next = if pending.len() == CHUNK { read_chunk()? } else { Vec::new() };
            done = next.is_empty();
            let mut data = std::mem::take(&mut dict);
            let start = data.len();
            data.extend_from_slice(&pending);
            dict = data[data.len().saturating_sub(WINDOW)..].to_vec();
            jobs.push((data, start, done));
            pending = next;
        }
        let outputs: Vec<Vec<u8>> = if jobs.len() == 1 {
            vec![chunk(&jobs[0].0, jobs[0].1, level, jobs[0].2)]
        } else {
            std::thread::scope(|s| {
                let hs: Vec<_> = jobs
                    .iter()
                    .map(|(d, st, last)| s.spawn(move || chunk(d, *st, level, *last)))
                    .collect();
                hs.into_iter().map(|h| h.join().expect("compression thread panicked")).collect()
            })
        };
        for o in outputs {
            st.written += o.len() as u64;
            w.write_all(&o)?;
        }
        if done {
            break;
        }
    }
    st.crc = crc.value();
    Ok(st)
}
