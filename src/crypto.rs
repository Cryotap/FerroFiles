//! SHA-1, SHA-256, HMAC-SHA1, PBKDF2, AES-256 (encrypt direction, for CTR mode),
//! and the two ZIP encryption schemes.
use crate::util::Result;
use std::io::Read;

#[derive(Clone)]
pub struct Sha {
    h: [u32; 8],
    buf: [u8; 64],
    n: usize,
    len: u64,
    two: bool,
}
impl Sha {
    pub fn sha1() -> Sha {
        Sha { h: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0, 0, 0, 0], buf: [0; 64], n: 0, len: 0, two: false }
    }
    pub fn sha256() -> Sha {
        Sha { h: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19], buf: [0; 64], n: 0, len: 0, two: true }
    }
    pub fn update(&mut self, mut d: &[u8]) {
        self.len += d.len() as u64;
        while !d.is_empty() {
            let k = (64 - self.n).min(d.len());
            self.buf[self.n..self.n + k].copy_from_slice(&d[..k]);
            self.n += k;
            d = &d[k..];
            if self.n == 64 {
                self.compress();
                self.n = 0;
            }
        }
    }
    fn compress(&mut self) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(self.buf[i * 4..i * 4 + 4].try_into().unwrap());
        }
        if self.two {
            const K: [u32; 64] = [
                0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
                0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
                0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
                0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
                0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
                0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
                0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
                0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
            ];
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
            }
            let mut v = self.h;
            for i in 0..64 {
                let [a, b, c, d, e, f, g, h] = v;
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ (!e & g);
                let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                v = [t1.wrapping_add(s0).wrapping_add(maj), a, b, c, d.wrapping_add(t1), e, f, g];
            }
            for i in 0..8 {
                self.h[i] = self.h[i].wrapping_add(v[i]);
            }
        } else {
            for i in 16..80 {
                w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
            }
            let [mut a, mut b, mut c, mut d, mut e] = [self.h[0], self.h[1], self.h[2], self.h[3], self.h[4]];
            for (i, &wi) in w.iter().enumerate() {
                let (f, k) = match i / 20 {
                    0 => ((b & c) | (!b & d), 0x5A827999),
                    1 => (b ^ c ^ d, 0x6ED9EBA1),
                    2 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                    _ => (b ^ c ^ d, 0xCA62C1D6u32),
                };
                let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wi);
                e = d;
                d = c;
                c = b.rotate_left(30);
                b = a;
                a = t;
            }
            for (h, v) in self.h.iter_mut().zip([a, b, c, d, e]) {
                *h = h.wrapping_add(v);
            }
        }
    }
    pub fn finish(mut self) -> Vec<u8> {
        let bits = self.len * 8;
        self.update(&[0x80]);
        while self.n != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_be_bytes());
        let words = if self.two { 8 } else { 5 };
        self.h[..words].iter().flat_map(|w| w.to_be_bytes()).collect()
    }
}

#[derive(Clone)]
pub struct Hmac {
    inner: Sha,
    outer: Sha,
}
impl Hmac {
    pub fn new(key: &[u8]) -> Hmac {
        let mut k = if key.len() > 64 {
            let mut s = Sha::sha1();
            s.update(key);
            s.finish()
        } else {
            key.to_vec()
        };
        k.resize(64, 0);
        let (mut inner, mut outer) = (Sha::sha1(), Sha::sha1());
        inner.update(&k.iter().map(|b| b ^ 0x36).collect::<Vec<_>>());
        outer.update(&k.iter().map(|b| b ^ 0x5c).collect::<Vec<_>>());
        Hmac { inner, outer }
    }
    pub fn update(&mut self, d: &[u8]) {
        self.inner.update(d);
    }
    pub fn finish(mut self) -> Vec<u8> {
        self.outer.update(&self.inner.finish());
        self.outer.finish()
    }
}

pub fn pbkdf2(password: &[u8], salt: &[u8], iterations: u32, len: usize) -> Vec<u8> {
    let base = Hmac::new(password);
    let mut out = Vec::new();
    let mut block = 1u32;
    while out.len() < len {
        let mut h = base.clone();
        h.update(salt);
        h.update(&block.to_be_bytes());
        let mut u = h.finish();
        let mut t = u.clone();
        for _ in 1..iterations {
            let mut h = base.clone();
            h.update(&u);
            u = h.finish();
            for (a, b) in t.iter_mut().zip(&u) {
                *a ^= b;
            }
        }
        out.extend_from_slice(&t);
        block += 1;
    }
    out.truncate(len);
    out
}

fn xtime(a: u8) -> u8 {
    (a << 1) ^ if a & 0x80 != 0 { 0x1b } else { 0 }
}
fn sbox() -> [u8; 256] {
    let mut s = [0u8; 256];
    let (mut p, mut q) = (1u8, 1u8);
    loop {
        p ^= xtime(p); // multiply by 3
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        s[p as usize] = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4) ^ 0x63;
        if p == 1 {
            break;
        }
    }
    s[0] = 0x63;
    s
}

/// AES-256 block encryption. Table based, so not hardened against cache-timing attacks.
pub struct Aes256 {
    s: [u8; 256],
    rk: [u8; 240],
}
impl Aes256 {
    pub fn new(key: &[u8]) -> Aes256 {
        let s = sbox();
        let mut rk = [0u8; 240];
        rk[..32].copy_from_slice(&key[..32]);
        let mut rcon = 1u8;
        for i in 8..60 {
            let mut t: [u8; 4] = rk[(i - 1) * 4..i * 4].try_into().unwrap();
            if i % 8 == 0 {
                t = [s[t[1] as usize] ^ rcon, s[t[2] as usize], s[t[3] as usize], s[t[0] as usize]];
                rcon = xtime(rcon);
            } else if i % 8 == 4 {
                t = t.map(|b| s[b as usize]);
            }
            for j in 0..4 {
                rk[i * 4 + j] = rk[(i - 8) * 4 + j] ^ t[j];
            }
        }
        Aes256 { s, rk }
    }
    pub fn encrypt(&self, block: &mut [u8; 16]) {
        for i in 0..16 {
            block[i] ^= self.rk[i];
        }
        for round in 1..=14 {
            let mut t = [0u8; 16];
            for c in 0..4 {
                for r in 0..4 {
                    t[c * 4 + r] = self.s[block[((c + r) % 4) * 4 + r] as usize];
                }
            }
            if round < 14 {
                for c in t.chunks_exact_mut(4) {
                    let [a, b, cc, d] = [c[0], c[1], c[2], c[3]];
                    let all = a ^ b ^ cc ^ d;
                    c[0] ^= all ^ xtime(a ^ b);
                    c[1] ^= all ^ xtime(b ^ cc);
                    c[2] ^= all ^ xtime(cc ^ d);
                    c[3] ^= all ^ xtime(d ^ a);
                }
            }
            for i in 0..16 {
                block[i] = t[i] ^ self.rk[round * 16 + i];
            }
        }
    }
}

/// WinZip AE-2: AES-256-CTR with HMAC-SHA1 authentication.
pub struct WinZip {
    aes: Aes256,
    mac: Hmac,
    counter: u128,
    ks: [u8; 16],
    used: usize,
}
impl WinZip {
    /// Returns the cipher and the 2-byte password verifier.
    pub fn new(password: &str, salt: &[u8]) -> (WinZip, [u8; 2]) {
        let key_len = salt.len() * 2;
        let km = pbkdf2(password.as_bytes(), salt, 1000, key_len * 2 + 2);
        // Only 256-bit keys (16-byte salt) are supported.
        let w = WinZip { aes: Aes256::new(&km[..32]), mac: Hmac::new(&km[key_len..key_len * 2]), counter: 0, ks: [0; 16], used: 16 };
        (w, [km[key_len * 2], km[key_len * 2 + 1]])
    }
    fn xor(&mut self, d: &mut [u8]) {
        for b in d {
            if self.used == 16 {
                self.counter += 1;
                self.ks = self.counter.to_le_bytes();
                self.aes.encrypt(&mut self.ks);
                self.used = 0;
            }
            *b ^= self.ks[self.used];
            self.used += 1;
        }
    }
    pub fn encrypt(&mut self, d: &mut [u8]) {
        self.xor(d);
        self.mac.update(d);
    }
    pub fn decrypt(&mut self, d: &mut [u8]) {
        self.mac.update(d);
        self.xor(d);
    }
    pub fn tag(&self) -> Vec<u8> {
        let mut t = self.mac.clone().finish();
        t.truncate(10);
        t
    }
}

/// Legacy PKWARE cipher, read support only (it is weak).
pub struct ZipCrypto([u32; 3]);
impl ZipCrypto {
    pub fn new(password: &str) -> ZipCrypto {
        let mut z = ZipCrypto([0x12345678, 0x23456789, 0x34567890]);
        for &b in password.as_bytes() {
            z.update(b);
        }
        z
    }
    fn update(&mut self, p: u8) {
        fn step(c: u32, b: u8) -> u32 {
            // one unconditioned CRC-32 byte step
            let mut x = (c ^ b as u32) & 255;
            for _ in 0..8 {
                x = if x & 1 != 0 { 0xEDB8_8320 ^ (x >> 1) } else { x >> 1 };
            }
            x ^ (c >> 8)
        }
        self.0[0] = step(self.0[0], p);
        self.0[1] = self.0[1].wrapping_add(self.0[0] & 255).wrapping_mul(134775813).wrapping_add(1);
        self.0[2] = step(self.0[2], (self.0[1] >> 24) as u8);
    }
    pub fn decrypt(&mut self, d: &mut [u8]) {
        for b in d {
            let t = (self.0[2] | 2) as u16;
            *b ^= (t.wrapping_mul(t ^ 1) >> 8) as u8;
            self.update(*b);
        }
    }
}

pub struct CryptoReader<R: Read> {
    pub inner: R,
    pub cipher: ZipCrypto,
}
impl<R: Read> Read for CryptoReader<R> {
    fn read(&mut self, b: &mut [u8]) -> Result<usize> {
        let n = self.inner.read(b)?;
        self.cipher.decrypt(&mut b[..n]);
        Ok(n)
    }
}

/// Random bytes from the operating system.
pub fn random(out: &mut [u8]) -> Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open("/dev/urandom")?.read_exact(out)
    }
    #[cfg(windows)]
    {
        #[link(name = "advapi32")]
        extern "system" {
            #[link_name = "SystemFunction036"]
            fn RtlGenRandom(buf: *mut u8, len: u32) -> u8;
        }
        // SAFETY: the pointer and length describe `out`.
        if unsafe { RtlGenRandom(out.as_mut_ptr(), out.len() as u32) } == 0 {
            return crate::util::bad("system random generator failed");
        }
        Ok(())
    }
}
