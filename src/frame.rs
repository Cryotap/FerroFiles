//! Container shared by FZX and FZS: a 4-byte magic, then independent blocks of
//! (size, packed size, CRC-32, data), ended by a size of 0. Blocks are processed
//! on several threads. A block whose packed size equals its size is stored as-is.
use crate::util::*;
use std::io::{Read, Write};

pub struct Codec {
    pub magic: &'static [u8; 4],
    pub block: usize,
    pub threads: usize,
    /// `None` means "store this block".
    pub encode: fn(&[u8]) -> Option<Vec<u8>>,
    pub decode: fn(&[u8], usize) -> Result<Vec<u8>>,
}

pub fn compress(c: &Codec, r: &mut dyn Read, w: &mut dyn Write) -> Result<()> {
    w.write_all(c.magic)?;
    loop {
        let mut blocks = Vec::new();
        while blocks.len() < c.threads {
            let mut b = Vec::with_capacity(c.block);
            (&mut *r).take(c.block as u64).read_to_end(&mut b)?;
            if b.is_empty() {
                break;
            }
            blocks.push(b);
        }
        if blocks.is_empty() {
            break;
        }
        let encode = c.encode;
        let packed: Vec<Option<Vec<u8>>> = std::thread::scope(|s| {
            let workers: Vec<_> = blocks.iter().map(|b| s.spawn(move || encode(b).filter(|p| p.len() < b.len()))).collect();
            workers.into_iter().map(|w| w.join().expect("compression thread panicked")).collect()
        });
        for (raw, packed) in blocks.iter().zip(packed) {
            let body = packed.as_deref().unwrap_or(raw);
            for v in [raw.len() as u32, body.len() as u32, crc32(raw)] {
                w.write_all(&v.to_le_bytes())?;
            }
            w.write_all(body)?;
        }
    }
    w.write_all(&0u32.to_le_bytes())
}

pub fn decompress(c: &Codec, r: &mut dyn Read, w: &mut dyn Write) -> Result<()> {
    if read_vec(r, 4)? != c.magic {
        return bad("bad header");
    }
    let mut done = false;
    while !done {
        let mut blocks = Vec::new();
        while blocks.len() < c.threads {
            let size = le32(&read_vec(r, 4)?, 0) as usize;
            if size == 0 {
                done = true;
                break;
            }
            let head = read_vec(r, 8)?;
            let (packed, crc) = (le32(&head, 0) as usize, le32(&head, 4));
            if size > c.block || packed > size {
                return bad("damaged block header");
            }
            blocks.push((size, crc, read_vec(r, packed)?));
        }
        let decode = c.decode;
        let plain: Vec<Result<Vec<u8>>> = std::thread::scope(|s| {
            let workers: Vec<_> = blocks.iter().map(|(size, _, data)| s.spawn(move || if data.len() == *size { Ok(data.clone()) } else { decode(data, *size) })).collect();
            workers.into_iter().map(|w| w.join().expect("decompression thread panicked")).collect()
        });
        for ((_, crc, _), data) in blocks.iter().zip(plain) {
            let data = data?;
            if crc32(&data) != *crc {
                return bad("CRC mismatch (damaged data)");
            }
            w.write_all(&data)?;
        }
    }
    Ok(())
}
