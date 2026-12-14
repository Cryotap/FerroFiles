//! Streaming DEFLATE decompressor (RFC 1951).
use crate::util::{bad, err, Result};
use std::io::{BufRead, Write};

const FAST: u32 = 10;

struct Huff {
    fast: Vec<u16>, // (symbol << 4) | length, 0 = use slow path
    count: [u16; 16],
    symbol: Vec<u16>,
}

impl Huff {
    fn new(lengths: &[u8]) -> Result<Huff> {
        let mut count = [0u16; 16];
        for &l in lengths {
            count[l as usize] += 1;
        }
        count[0] = 0;
        let mut left = 1i32;
        for len in 1..16 {
            left = (left << 1) - count[len] as i32;
            if left < 0 {
                return bad("deflate: over-subscribed Huffman code");
            }
        }
        let mut offs = [0u16; 16];
        for len in 1..15 {
            offs[len + 1] = offs[len] + count[len];
        }
        let mut symbol = vec![0u16; lengths.len()];
        for (s, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbol[offs[l as usize] as usize] = s as u16;
                offs[l as usize] += 1;
            }
        }
        let mut fast = vec![0u16; 1 << FAST];
        let (mut code, mut idx) = (0u32, 0usize);
        for len in 1..=FAST {
            for _ in 0..count[len as usize] {
                let rev = code.reverse_bits() >> (32 - len);
                let mut i = rev;
                while i < (1 << FAST) {
                    fast[i as usize] = (symbol[idx] << 4) | len as u16;
                    i += 1 << len;
                }
                code += 1;
                idx += 1;
            }
            code <<= 1;
        }
        Ok(Huff { fast, count, symbol })
    }
}

struct Bits<'a, R: BufRead> {
    r: &'a mut R,
    buf: u64,
    n: u32,
}

impl<R: BufRead> Bits<'_, R> {
    fn fill(&mut self, want: u32) -> Result<()> {
        while self.n < want {
            let avail = self.r.fill_buf()?;
            if avail.is_empty() {
                break;
            }
            let take = avail.len().min(((64 - self.n) / 8) as usize);
            for &b in &avail[..take] {
                self.buf |= (b as u64) << self.n;
                self.n += 8;
            }
            self.r.consume(take);
        }
        Ok(())
    }
    fn drop_bits(&mut self, k: u32) -> Result<()> {
        if k > self.n {
            return bad("deflate: truncated stream");
        }
        self.buf >>= k;
        self.n -= k;
        Ok(())
    }
    fn get(&mut self, k: u32) -> Result<u32> {
        self.fill(k)?;
        let v = (self.buf & ((1u64 << k) - 1)) as u32;
        self.drop_bits(k)?;
        Ok(v)
    }
    fn decode(&mut self, h: &Huff) -> Result<u16> {
        self.fill(15)?;
        let e = h.fast[(self.buf & ((1 << FAST) - 1)) as usize];
        if e != 0 {
            self.drop_bits((e & 15) as u32)?;
            return Ok(e >> 4);
        }
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= ((self.buf >> (len - 1)) & 1) as i32;
            let count = h.count[len] as i32;
            if code - first < count {
                self.drop_bits(len as u32)?;
                return Ok(h.symbol[(index + code - first) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        bad("deflate: invalid Huffman code")
    }
}

pub const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
pub const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
pub const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
pub const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
pub const CL_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

fn dynamic_tables<R: BufRead>(b: &mut Bits<R>) -> Result<(Huff, Huff)> {
    let nlit = b.get(5)? as usize + 257;
    let ndist = b.get(5)? as usize + 1;
    let ncl = b.get(4)? as usize + 4;
    let mut cl = [0u8; 19];
    for &i in CL_ORDER.iter().take(ncl) {
        cl[i] = b.get(3)? as u8;
    }
    let cl = Huff::new(&cl)?;
    let mut lens = vec![0u8; nlit + ndist];
    let mut i = 0;
    while i < lens.len() {
        let s = b.decode(&cl)?;
        let (val, rep) = match s {
            0..=15 => (s as u8, 1),
            16 => {
                if i == 0 {
                    return bad("deflate: repeat with no previous length");
                }
                (lens[i - 1], 3 + b.get(2)?)
            }
            17 => (0, 3 + b.get(3)?),
            _ => (0, 11 + b.get(7)?),
        };
        if i + rep as usize > lens.len() {
            return bad("deflate: length repeat overflow");
        }
        for _ in 0..rep {
            lens[i] = val;
            i += 1;
        }
    }
    Ok((Huff::new(&lens[..nlit])?, Huff::new(&lens[nlit..])?))
}

/// Decompress one raw deflate stream. Returns bytes read from `r` beyond the end
/// of the stream (needed by containers such as gzip).
pub fn inflate<R: BufRead, W: Write + ?Sized>(r: &mut R, w: &mut W) -> Result<Vec<u8>> {
    const HIST: usize = 32768;
    const FLUSH: usize = 1 << 17;
    let mut b = Bits { r, buf: 0, n: 0 };
    let mut out: Vec<u8> = Vec::with_capacity(FLUSH + 70000);
    let mut written = 0; // bytes of `out` already sent to `w`
    macro_rules! drain {
        () => {
            if out.len() >= FLUSH {
                w.write_all(&out[written..])?;
                let cut = out.len() - HIST;
                out.drain(..cut);
                written = HIST;
            }
        };
    }
    loop {
        let last = b.get(1)? == 1;
        match b.get(2)? {
            0 => {
                let skip = b.n % 8;
                b.drop_bits(skip)?;
                let len = b.get(16)?;
                if len ^ 0xFFFF != b.get(16)? {
                    return bad("deflate: bad stored block");
                }
                for _ in 0..len {
                    out.push(b.get(8)? as u8);
                }
                drain!();
            }
            t @ (1 | 2) => {
                let (lit, dist) = if t == 1 {
                    let mut l = [8u8; 288];
                    l[144..256].fill(9);
                    l[256..280].fill(7);
                    (Huff::new(&l)?, Huff::new(&[5u8; 30])?)
                } else {
                    dynamic_tables(&mut b)?
                };
                loop {
                    let s = b.decode(&lit)? as usize;
                    if s < 256 {
                        out.push(s as u8);
                    } else if s == 256 {
                        break;
                    } else {
                        let i = s - 257;
                        if i >= 29 {
                            return bad("deflate: bad length symbol");
                        }
                        let len = LEN_BASE[i] as usize + b.get(LEN_EXTRA[i] as u32)? as usize;
                        let d = b.decode(&dist)? as usize;
                        if d >= 30 {
                            return bad("deflate: bad distance symbol");
                        }
                        let back = DIST_BASE[d] as usize + b.get(DIST_EXTRA[d] as u32)? as usize;
                        let start = out.len().checked_sub(back).ok_or_else(|| err("deflate: distance too far"))?;
                        for k in 0..len {
                            out.push(out[start + k]);
                        }
                    }
                    drain!();
                }
            }
            _ => return bad("deflate: invalid block type"),
        }
        if last {
            break;
        }
    }
    w.write_all(&out[written..])?;
    let skip = b.n % 8;
    b.drop_bits(skip)?;
    let mut rest = Vec::new();
    while b.n >= 8 {
        rest.push(b.get(8)? as u8);
    }
    Ok(rest)
}
