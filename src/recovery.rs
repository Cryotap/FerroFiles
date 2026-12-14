//! Recovery records: Reed-Solomon parity kept in a `.fzr` file beside any file,
//! so that damaged or truncated data can be rebuilt.
use crate::util::*;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const K: usize = 128;

struct Gf {
    exp: [u8; 512],
    log: [u8; 256],
}
impl Gf {
    fn new() -> Gf {
        let (mut exp, mut log) = ([0u8; 512], [0u8; 256]);
        let mut x = 1u16;
        for i in 0..255 {
            exp[i] = x as u8;
            exp[i + 255] = x as u8;
            log[x as usize] = i as u8;
            x <<= 1;
            if x & 0x100 != 0 {
                x ^= 0x11d;
            }
        }
        Gf { exp, log }
    }
    fn mul(&self, a: u8, b: u8) -> u8 {
        if a == 0 || b == 0 {
            0
        } else {
            self.exp[self.log[a as usize] as usize + self.log[b as usize] as usize]
        }
    }
    fn inv(&self, a: u8) -> u8 {
        self.exp[255 - self.log[a as usize] as usize]
    }
    fn add_scaled(&self, dst: &mut [u8], src: &[u8], c: u8) {
        let mut table = [0u8; 256];
        for (i, t) in table.iter_mut().enumerate() {
            *t = self.mul(c, i as u8);
        }
        for (d, &s) in dst.iter_mut().zip(src) {
            *d ^= table[s as usize];
        }
    }
    /// Cauchy matrix coefficient: every square submatrix is invertible.
    fn coef(&self, row: usize, col: usize) -> u8 {
        self.inv((128 + row) as u8 ^ col as u8)
    }
}

pub fn record_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".fzr");
    PathBuf::from(s)
}

struct Layout {
    len: u64,
    block: usize,
    blocks: usize,
    groups: usize,
    parity: usize,
}
impl Layout {
    fn table_len(&self) -> u64 {
        4 * (self.blocks + self.groups * self.parity) as u64
    }
    fn members(&self, g: usize) -> Vec<usize> {
        (g..self.blocks).step_by(self.groups).collect()
    }
    fn block_at(&self, f: &mut File, i: usize, buf: &mut [u8]) -> Result<()> {
        buf.fill(0);
        f.seek(SeekFrom::Start(i as u64 * self.block as u64))?;
        read_full(f, buf)?;
        Ok(())
    }
}

/// Write `<path>.fzr` able to repair roughly `percent` of damaged blocks.
pub fn protect(path: &Path, percent: u32) -> Result<PathBuf> {
    if !(1..=90).contains(&percent) {
        return bad("recovery percentage must be 1-90");
    }
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let block = (len.div_ceil(32768).div_ceil(4096).max(1) * 4096) as usize;
    let blocks = len.div_ceil(block as u64) as usize;
    let groups = blocks.div_ceil(K).max(1);
    let k = blocks.div_ceil(groups).max(1);
    let parity = (k * percent as usize).div_ceil(100).clamp(1, 127);
    let l = Layout { len, block, blocks, groups, parity };

    let out_path = record_path(path);
    let mut out = File::create(&out_path)?;
    let mut head = b"FZR1".to_vec();
    head.extend_from_slice(&len.to_le_bytes());
    for v in [block, groups, parity] {
        head.extend_from_slice(&(v as u32).to_le_bytes());
    }
    head.extend_from_slice(&crc32(&head).to_le_bytes());
    out.write_all(&head)?;
    out.write_all(&vec![0; l.table_len() as usize + 4])?;

    let gf = Gf::new();
    let mut crcs = vec![0u32; blocks + groups * parity];
    let mut buf = vec![0; block];
    for g in 0..groups {
        let mut p = vec![vec![0u8; block]; parity];
        for (col, &i) in l.members(g).iter().enumerate() {
            l.block_at(&mut f, i, &mut buf)?;
            crcs[i] = crc32(&buf);
            for (row, p) in p.iter_mut().enumerate() {
                gf.add_scaled(p, &buf, gf.coef(row, col));
            }
        }
        for (row, p) in p.iter().enumerate() {
            crcs[blocks + g * parity + row] = crc32(p);
            out.write_all(p)?;
        }
    }
    let mut table: Vec<u8> = crcs.iter().flat_map(|c| c.to_le_bytes()).collect();
    table.extend_from_slice(&crc32(&table).to_le_bytes());
    out.seek(SeekFrom::Start(head.len() as u64))?;
    out.write_all(&table)?;
    Ok(out_path)
}

/// Returns the number of damaged blocks. When there is damage, a fixed copy is
/// written to `fixed`; the original is never modified.
pub fn repair(path: &Path, fixed: &Path) -> Result<usize> {
    let mut rec = File::open(record_path(path))?;
    let head = read_vec(&mut rec, 28)?;
    if head[..4] != *b"FZR1" || crc32(&head[..24]) != le32(&head, 24) {
        return bad("recovery file header is damaged");
    }
    let len = le64(&head, 4);
    let (block, groups, parity) = (le32(&head, 12) as usize, le32(&head, 16) as usize, le32(&head, 20) as usize);
    if block == 0 || block > 1 << 26 || parity == 0 || parity > 127 {
        return bad("recovery file is invalid");
    }
    let blocks = len.div_ceil(block as u64) as usize;
    if groups != blocks.div_ceil(K).max(1) || blocks > 1 << 22 {
        return bad("recovery file is invalid");
    }
    let l = Layout { len, block, blocks, groups, parity };
    let table = read_vec(&mut rec, l.table_len() as usize)?;
    if crc32(&table) != le32(&read_vec(&mut rec, 4)?, 0) {
        return bad("recovery file checksum table is damaged");
    }
    let crc = |i: usize| le32(&table, i * 4);
    let data_start = 28 + l.table_len() + 4;

    let mut src = File::open(path)?;
    let mut buf = vec![0; block];
    let mut damaged = Vec::new();
    for i in 0..blocks {
        l.block_at(&mut src, i, &mut buf)?;
        if crc32(&buf) != crc(i) {
            damaged.push(i);
        }
    }
    if damaged.is_empty() && src.metadata()?.len() == len {
        return Ok(0);
    }
    let mut out = OpenOptions::new().write(true).read(true).create_new(true).open(fixed)?;
    src.seek(SeekFrom::Start(0))?;
    std::io::copy(&mut (&mut src).take(len), &mut out)?;
    out.set_len(len)?;

    let gf = Gf::new();
    for g in 0..groups {
        let members = l.members(g);
        let lost: Vec<usize> = (0..members.len()).filter(|&c| damaged.binary_search(&members[c]).is_ok()).collect();
        if lost.is_empty() {
            continue;
        }
        let (mut rows, mut rhs) = (Vec::new(), Vec::new());
        for row in 0..parity {
            if rows.len() == lost.len() {
                break;
            }
            rec.seek(SeekFrom::Start(data_start + (g * parity + row) as u64 * block as u64))?;
            let mut p = vec![0; block];
            read_full(&mut rec, &mut p)?;
            if crc32(&p) == crc(blocks + g * parity + row) {
                rows.push(row);
                rhs.push(p);
            }
        }
        if rows.len() < lost.len() {
            drop(out);
            std::fs::remove_file(fixed)?;
            return bad("too much damage to repair");
        }
        for (col, &i) in members.iter().enumerate() {
            if lost.contains(&col) {
                continue;
            }
            l.block_at(&mut src, i, &mut buf)?;
            for (p, &row) in rhs.iter_mut().zip(&rows) {
                gf.add_scaled(p, &buf, gf.coef(row, col));
            }
        }
        // Gaussian elimination over GF(256).
        let n = lost.len();
        let mut a: Vec<Vec<u8>> = rows.iter().map(|&r| lost.iter().map(|&c| gf.coef(r, c)).collect()).collect();
        for c in 0..n {
            let pivot = (c..n).find(|&r| a[r][c] != 0).ok_or_else(|| err("recovery matrix is singular"))?;
            a.swap(c, pivot);
            rhs.swap(c, pivot);
            let inv = gf.inv(a[c][c]);
            a[c].iter_mut().for_each(|v| *v = gf.mul(*v, inv));
            rhs[c].iter_mut().for_each(|v| *v = gf.mul(*v, inv));
            for r in 0..n {
                let f = a[r][c];
                if r != c && f != 0 {
                    let (pa, pb) = (a[c].clone(), rhs[c].clone());
                    gf.add_scaled(&mut a[r], &pa, f);
                    gf.add_scaled(&mut rhs[r], &pb, f);
                }
            }
        }
        for (x, &col) in rhs.iter().zip(&lost) {
            let i = members[col];
            if crc32(x) != crc(i) {
                return bad("repair failed verification");
            }
            let at = i as u64 * block as u64;
            out.seek(SeekFrom::Start(at))?;
            out.write_all(&x[..(l.len - at).min(block as u64) as usize])?;
        }
    }
    Ok(damaged.len().max(1))
}
