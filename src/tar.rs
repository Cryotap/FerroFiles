//! TAR (ustar, pax and GNU long names).
use crate::archive::{Entry, Sink};
use crate::util::*;
use std::io::{self, Read, Write};

fn number(f: &[u8]) -> u64 {
    if f[0] & 0x80 != 0 {
        return f.iter().skip(1).fold((f[0] & 0x7F) as u64, |a, &b| (a << 8) | b as u64);
    }
    f.iter().filter(|b| (b'0'..=b'7').contains(b)).fold(0, |a, &b| (a << 3) | (b - b'0') as u64)
}
fn text(f: &[u8]) -> String {
    String::from_utf8_lossy(f.split(|&b| b == 0).next().unwrap_or(&[])).into_owned()
}
fn skip(r: &mut dyn Read, n: u64) -> Result<()> {
    if io::copy(&mut r.take(n), &mut io::sink())? != n {
        return bad("tar: truncated");
    }
    Ok(())
}

/// Visit every entry. Entries the sink declines are skipped.
pub fn read(r: &mut dyn Read, sink: &mut dyn Sink) -> Result<()> {
    let mut long: Option<String> = None;
    let mut pax: Vec<(String, String)> = Vec::new();
    loop {
        let mut h = [0u8; 512];
        let n = read_full(r, &mut h)?;
        if n == 0 || h.iter().all(|&b| b == 0) {
            break;
        }
        if n != 512 {
            return bad("tar: truncated header");
        }
        let sum: u64 = h.iter().enumerate().map(|(i, &b)| if (148..156).contains(&i) { 32 } else { b as u64 }).sum();
        if sum != number(&h[148..156]) {
            return bad("tar: header checksum mismatch");
        }
        let mut size = number(&h[124..136]);
        let kind = h[156];
        if matches!(kind, b'x' | b'g' | b'L' | b'K') {
            if size > 1 << 20 {
                return bad("tar: extended header too large");
            }
            let data = read_vec(r, size as usize)?;
            skip(r, size.wrapping_neg() % 512)?;
            if kind == b'L' {
                long = Some(text(&data));
            } else if kind == b'x' {
                let mut rest = &data[..];
                while !rest.is_empty() {
                    let sp = rest.iter().position(|&b| b == b' ').ok_or_else(|| err("tar: bad pax record"))?;
                    let len: usize = std::str::from_utf8(&rest[..sp]).ok().and_then(|s| s.parse().ok()).ok_or_else(|| err("tar: bad pax record"))?;
                    if len <= sp + 1 || len > rest.len() {
                        return bad("tar: bad pax record");
                    }
                    let kv = String::from_utf8_lossy(&rest[sp + 1..len - 1]);
                    if let Some((k, v)) = kv.split_once('=') {
                        pax.push((k.to_string(), v.to_string()));
                    }
                    rest = &rest[len..];
                }
            }
            continue;
        }
        let mut name = text(&h[..100]);
        if h[257..262] == *b"ustar" && h[345] != 0 && h[263] != b' ' {
            name = format!("{}/{}", text(&h[345..500]), name);
        }
        if let Some(l) = long.take() {
            name = l;
        }
        let mut mtime = number(&h[136..148]) as i64;
        for (k, v) in pax.drain(..) {
            match k.as_str() {
                "path" => name = v,
                "size" => size = v.parse().map_err(|_| err("tar: bad size"))?,
                "mtime" => mtime = v.parse::<f64>().unwrap_or(0.0) as i64,
                _ => {}
            }
        }
        let is_dir = kind == b'5' || name.ends_with('/');
        let is_link = !matches!(kind, 0 | b'0' | b'5' | b'7');
        let body = if matches!(kind, b'1'..=b'6') { 0 } else { size };
        let e = Entry { name, is_dir, is_link, size: body, packed: body, mtime, mode: number(&h[100..108]) as u32 & 0o777, encrypted: false, method: "tar" };
        let mut used = 0;
        if let Some(mut w) = sink.begin(&e)? {
            used = io::copy(&mut r.take(body), &mut w)?;
            drop(w);
            let res = if used == body { Ok(()) } else { bad("truncated data") };
            sink.end(&e, res)?;
        }
        skip(r, body - used + body.wrapping_neg() % 512)?;
    }
    Ok(())
}

fn octal(f: &mut [u8], v: u64) {
    let w = f.len() - 1;
    f[..w].copy_from_slice(format!("{v:0w$o}").as_bytes());
}

fn header(name: &[u8], size: u64, mtime: i64, mode: u32, kind: u8) -> [u8; 512] {
    let mut h = [0u8; 512];
    let n = name.len().min(100);
    h[..n].copy_from_slice(&name[..n]);
    octal(&mut h[100..108], mode as u64);
    octal(&mut h[108..116], 0);
    octal(&mut h[116..124], 0);
    octal(&mut h[124..136], if size < 1 << 33 { size } else { 0 });
    octal(&mut h[136..148], mtime.clamp(0, (1 << 33) - 1) as u64);
    h[156] = kind;
    h[257..265].copy_from_slice(b"ustar\x0000");
    h[148..156].fill(32);
    let sum: u64 = h.iter().map(|&b| b as u64).sum();
    octal(&mut h[148..155], sum);
    h
}

/// Append one entry. `data` is `None` for directories.
pub fn add(w: &mut dyn Write, name: &str, data: Option<&mut dyn Read>, size: u64, mtime: i64, mode: u32) -> Result<()> {
    let is_dir = data.is_none();
    let name = if is_dir { format!("{name}/") } else { name.to_string() };
    let size = if is_dir { 0 } else { size };
    if name.len() > 100 || size >= 1 << 33 {
        let mut body = Vec::new();
        for (k, v) in [("path", name.clone()), ("size", size.to_string())] {
            let base = k.len() + v.len() + 3;
            let mut len = base + base.to_string().len();
            len = base + len.to_string().len();
            body.extend_from_slice(format!("{len} {k}={v}\n").as_bytes());
        }
        w.write_all(&header(b"pax", body.len() as u64, mtime, 0o644, b'x'))?;
        w.write_all(&body)?;
        w.write_all(&vec![0; (body.len() as u64).wrapping_neg() as usize % 512])?;
    }
    w.write_all(&header(name.as_bytes(), size, mtime, mode, if is_dir { b'5' } else { b'0' }))?;
    if let Some(r) = data {
        if io::copy(&mut r.take(size), w)? != size {
            return bad(format!("{name} shrank while being added"));
        }
        w.write_all(&[0u8; 512][..(size.wrapping_neg() % 512) as usize])?;
    }
    Ok(())
}

pub fn finish(w: &mut dyn Write) -> Result<()> {
    w.write_all(&[0u8; 1024])
}
