//! FZX, FerroFiles's own strongest format: a tar stream compressed by context mixing.
//! Several models each estimate the next bit and a small neural mixer combines them.
//! Much smaller output than deflate or LZMA on most data, but far slower both ways.
use crate::frame::{self, Codec};
use crate::util::Result;
use std::io::{Read, Write};

const BLOCK: usize = 16 << 20;
const BITS: u32 = 22;
const ORDERS: usize = 7; // orders 1, 2, 3, 4, 6, 8 and the current word
const INPUTS: usize = ORDERS + 3; // + order 0, match model, bias

struct Tables {
    stretch: Vec<i16>,
}
impl Tables {
    fn new() -> Tables {
        // Inverse of squash, so both directions agree exactly.
        let mut stretch = vec![2047i16; 4096];
        let mut next = 0;
        for x in -2047..=2047 {
            let v = squash(x);
            while next <= v {
                stretch[next as usize] = x as i16;
                next += 1;
            }
        }
        Tables { stretch }
    }
}
/// Logistic function on integers: domain -2047..2047, result 0..4095.
fn squash(d: i32) -> i32 {
    const T: [i32; 33] = [1, 2, 3, 6, 10, 16, 27, 45, 73, 120, 194, 310, 488, 747, 1101, 1546, 2047, 2549, 2994, 3348, 3607, 3785, 3901, 3975, 4022, 4050, 4068, 4079, 4085, 4089, 4092, 4093, 4094];
    let d = d.clamp(-2047, 2047);
    let w = d & 127;
    let i = ((d >> 7) + 16) as usize;
    (T[i] * (128 - w) + T[i + 1] * w + 64) >> 7
}

/// Probability in the top 22 bits, hit count below, so new contexts learn fast.
fn learn(c: &mut u32, bit: u32) {
    let n = *c & 1023;
    let p = (*c >> 10) as i64;
    let target = (bit as i64) << 22;
    let delta = ((target - p) * 2) / (2 * n as i64 + 3);
    *c = (((p + delta) as u32) << 10) | if n < 127 { n + 1 } else { n };
}

struct Model {
    t: Tables,
    counters: Vec<Vec<u32>>,
    order0: [u32; 256],
    slots: [usize; ORDERS],
    hashes: [u32; ORDERS],
    history: Vec<u8>,
    c0: u32,
    c4: u32,
    c8: u32,
    word: u32,
    match_table: Vec<u32>,
    match_at: usize,
    match_len: u32,
    match_counts: [u32; 128],
    match_slot: usize,
    weights: Vec<[i32; INPUTS]>,
    selected: usize,
    inputs: [i32; INPUTS],
    mixed: i32,
    apm: Vec<u32>,
    apm_slot: usize,
}

impl Model {
    fn new(size: usize) -> Model {
        let mut apm = vec![0u32; 65536 * 33];
        for (i, c) in apm.iter_mut().enumerate() {
            *c = (squash(((i % 33) as i32 - 16) * 128) as u32) << 20 | 6;
        }
        let mut m = Model {
            t: Tables::new(),
            counters: vec![vec![1 << 31; 1 << BITS]; ORDERS],
            order0: [1 << 31; 256],
            slots: [0; ORDERS],
            hashes: [0; ORDERS],
            history: Vec::with_capacity(size),
            c0: 1,
            c4: 0,
            c8: 0,
            word: 0,
            match_table: vec![0; 1 << 20],
            match_at: 0,
            match_len: 0,
            match_counts: [1 << 31; 128],
            match_slot: 0,
            weights: vec![[1 << 14; INPUTS]; 1024],
            selected: 0,
            inputs: [0; INPUTS],
            mixed: 2048,
            apm,
            apm_slot: 0,
        };
        m.new_byte();
        m
    }

    fn new_byte(&mut self) {
        let h = |v: u32, salt: u32| (v ^ salt.wrapping_mul(0x2F0B_3A49)).wrapping_mul(0x9E37_79B1);
        let c4 = self.c4;
        self.hashes = [
            h(c4 & 0xFF, 1),
            h(c4 & 0xFFFF, 2),
            h(c4 & 0xFF_FFFF, 3),
            h(c4, 4),
            h(h(c4, 5) ^ (self.c8 & 0xFFFF), 6),
            h(h(c4, 7) ^ self.c8, 8),
            h(self.word ^ ((c4 & 0xFF) << 24), 9),
        ];
        // Follow the previous occurrence of the last few bytes.
        let n = self.history.len();
        if self.match_len > 0 && self.match_at < n && self.history[self.match_at] == self.history[n - 1] {
            self.match_len = (self.match_len + 1).min(63);
            self.match_at += 1;
        } else {
            self.match_len = 0;
        }
        if n >= 5 {
            let key = (h(h(c4, 11) ^ (self.c8 & 0xFF), 12) >> 12) as usize;
            if self.match_len == 0 {
                let at = self.match_table[key] as usize;
                if at > 0 {
                    self.match_at = at;
                    self.match_len = 1;
                }
            }
            self.match_table[key] = n as u32;
        }
    }

    /// Probability that the next bit is 1, as 1..65535.
    fn predict(&mut self) -> u32 {
        let c0 = self.c0;
        for i in 0..ORDERS {
            self.slots[i] = (self.hashes[i].wrapping_add(c0.wrapping_mul(0x2C9E_5D4B)) >> (32 - BITS)) as usize;
            let p = self.counters[i][self.slots[i]] >> 20;
            self.inputs[i] = self.t.stretch[p as usize] as i32;
        }
        self.inputs[ORDERS] = self.t.stretch[(self.order0[c0 as usize] >> 20) as usize] as i32;
        let mut strength = 0;
        self.inputs[ORDERS + 1] = 0;
        if self.match_len > 0 && self.match_at < self.history.len() {
            let expected = self.history[self.match_at] as u32 | 256;
            let done = 31 - c0.leading_zeros();
            if expected >> (8 - done) == c0 {
                let bit = (expected >> (7 - done)) & 1;
                strength = self.match_len.min(15);
                self.match_slot = ((self.match_len << 1) | bit) as usize;
                let p = self.match_counts[self.match_slot] >> 20;
                self.inputs[ORDERS + 1] = self.t.stretch[p as usize] as i32;
            }
        }
        self.inputs[ORDERS + 2] = 256;
        self.selected = (strength as usize) * 64 + (self.history.len() > 0) as usize * ((self.c4 >> 2) & 63) as usize;
        let w = &self.weights[self.selected];
        let dot: i64 = w.iter().zip(&self.inputs).map(|(&w, &x)| w as i64 * x as i64).sum();
        let stretched = ((dot >> 16) as i32).clamp(-2047, 2047);
        self.mixed = squash(stretched);
        // A final correction learnt from what followed in this context before.
        let pos = (stretched + 2048) as usize;
        let (i, frac) = (pos >> 7, pos & 127);
        let ctx = (c0 | ((self.c4 & 0xFF) << 8)) as usize;
        self.apm_slot = ctx * 33 + i + (frac >> 6);
        let a = (self.apm[ctx * 33 + i] >> 20) as usize;
        let b = (self.apm[ctx * 33 + (i + 1).min(32)] >> 20) as usize;
        let corrected = (a * (128 - frac) + b * frac) >> 7;
        (((self.mixed as usize + 3 * corrected) / 4) as u32 * 16).clamp(32, 65503)
    }

    fn update(&mut self, bit: u32) {
        for i in 0..ORDERS {
            learn(&mut self.counters[i][self.slots[i]], bit);
        }
        learn(&mut self.order0[self.c0 as usize], bit);
        if self.inputs[ORDERS + 1] != 0 {
            learn(&mut self.match_counts[self.match_slot], bit);
        }
        learn(&mut self.apm[self.apm_slot], bit);
        let error = (bit as i32) * 4095 - self.mixed;
        for (w, &x) in self.weights[self.selected].iter_mut().zip(&self.inputs) {
            *w = (*w + ((x * error) >> 10)).clamp(-(1 << 19), 1 << 19);
        }
        self.c0 = (self.c0 << 1) | bit;
        if self.c0 >= 256 {
            let byte = (self.c0 & 255) as u8;
            self.history.push(byte);
            self.c8 = (self.c8 << 8) | (self.c4 >> 24);
            self.c4 = (self.c4 << 8) | byte as u32;
            self.word = if byte.is_ascii_alphabetic() { (self.word ^ (byte.to_ascii_lowercase() as u32 + 1)).wrapping_mul(0x0100_0193) } else { 0 };
            self.c0 = 1;
            self.new_byte();
        }
    }
}

fn encode(data: &[u8]) -> Vec<u8> {
    let mut m = Model::new(data.len());
    let (mut lo, mut hi) = (0u32, !0u32);
    let mut out = Vec::new();
    for &byte in data {
        for i in (0..8).rev() {
            let bit = (byte >> i) as u32 & 1;
            let mid = lo + (((hi - lo) as u64 * m.predict() as u64) >> 16) as u32;
            if bit == 1 {
                hi = mid;
            } else {
                lo = mid + 1;
            }
            m.update(bit);
            while (lo ^ hi) & 0xFF00_0000 == 0 {
                out.push((hi >> 24) as u8);
                lo <<= 8;
                hi = (hi << 8) | 255;
            }
        }
    }
    out.extend_from_slice(&lo.to_be_bytes());
    out
}

fn decode(data: &[u8], size: usize) -> Vec<u8> {
    let mut m = Model::new(size);
    let (mut lo, mut hi) = (0u32, !0u32);
    let mut bytes = data.iter().copied();
    let mut x = 0u32;
    for _ in 0..4 {
        x = (x << 8) | bytes.next().unwrap_or(0) as u32;
    }
    while m.history.len() < size {
        let mid = lo + (((hi - lo) as u64 * m.predict() as u64) >> 16) as u32;
        let bit = (x <= mid) as u32;
        if bit == 1 {
            hi = mid;
        } else {
            lo = mid + 1;
        }
        m.update(bit);
        while (lo ^ hi) & 0xFF00_0000 == 0 {
            lo <<= 8;
            hi = (hi << 8) | 255;
            x = (x << 8) | bytes.next().unwrap_or(0) as u32;
        }
    }
    m.history
}

/// Random-looking data (already compressed or encrypted) is not worth the time.
fn incompressible(data: &[u8]) -> bool {
    let mut count = [0u32; 256];
    data.iter().for_each(|&b| count[b as usize] += 1);
    let n = data.len() as f64;
    let entropy: f64 = count.iter().filter(|&&c| c > 0).map(|&c| -(c as f64 / n) * (c as f64 / n).log2()).sum();
    data.len() > 4096 && entropy > 7.98
}

fn codec(threads: usize) -> Codec {
    // Each block's model needs about 180 MB, which phones can spare less of.
    let threads = threads.clamp(1, if cfg!(target_os = "android") { 2 } else { 4 });
    Codec {
        magic: b"FZX1",
        block: BLOCK,
        threads,
        encode: |b| (!incompressible(b)).then(|| encode(b)),
        decode: |d, size| Ok(decode(d, size)),
    }
}

pub fn compress(r: &mut dyn Read, w: &mut dyn Write, threads: usize) -> Result<()> {
    frame::compress(&codec(threads), r, w)
}

pub fn decompress(r: &mut dyn Read, w: &mut dyn Write) -> Result<()> {
    frame::decompress(&codec(std::thread::available_parallelism().map_or(1, |n| n.get())), r, w)
}
