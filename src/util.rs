use std::io::{self, Read, Write};

pub type Result<T> = io::Result<T>;

pub fn bad<T>(msg: impl Into<String>) -> Result<T> {
    Err(err(msg))
}
pub fn err(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

const fn crc_table() -> [[u32; 256]; 8] {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut n = 1;
    while n < 8 {
        let mut i = 0;
        while i < 256 {
            t[n][i] = (t[n - 1][i] >> 8) ^ t[0][(t[n - 1][i] & 255) as usize];
            i += 1;
        }
        n += 1;
    }
    t
}
static CRC: [[u32; 256]; 8] = crc_table();

/// CRC-32 (IEEE), slicing-by-8.
#[derive(Clone, Copy)]
pub struct Crc32(u32);
impl Default for Crc32 {
    fn default() -> Self {
        Crc32(!0)
    }
}
impl Crc32 {
    pub fn update(&mut self, data: &[u8]) {
        let mut c = self.0;
        let mut it = data.chunks_exact(8);
        for b in &mut it {
            let lo = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) ^ c;
            c = CRC[7][(lo & 255) as usize]
                ^ CRC[6][((lo >> 8) & 255) as usize]
                ^ CRC[5][((lo >> 16) & 255) as usize]
                ^ CRC[4][(lo >> 24) as usize]
                ^ CRC[3][b[4] as usize]
                ^ CRC[2][b[5] as usize]
                ^ CRC[1][b[6] as usize]
                ^ CRC[0][b[7] as usize];
        }
        for &b in it.remainder() {
            c = CRC[0][((c ^ b as u32) & 255) as usize] ^ (c >> 8);
        }
        self.0 = c;
    }
    pub fn value(&self) -> u32 {
        !self.0
    }
}
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = Crc32::default();
    c.update(data);
    c.value()
}

/// Writer that tracks CRC-32 and length of everything passing through.
pub struct CrcWriter<W: Write> {
    pub inner: W,
    pub crc: Crc32,
    pub len: u64,
}
impl<W: Write> CrcWriter<W> {
    pub fn new(inner: W) -> Self {
        CrcWriter { inner, crc: Crc32::default(), len: 0 }
    }
}
impl<W: Write> Write for CrcWriter<W> {
    fn write(&mut self, b: &[u8]) -> Result<usize> {
        self.inner.write_all(b)?;
        self.crc.update(b);
        self.len += b.len() as u64;
        Ok(b.len())
    }
    fn flush(&mut self) -> Result<()> {
        self.inner.flush()
    }
}

/// Read until the buffer is full or EOF.
pub fn read_full(r: &mut (impl Read + ?Sized), buf: &mut [u8]) -> Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}
pub fn read_vec(r: &mut (impl Read + ?Sized), n: usize) -> Result<Vec<u8>> {
    let mut v = Vec::new();
    r.take(n as u64).read_to_end(&mut v)?;
    if v.len() != n {
        return bad("unexpected end of file");
    }
    Ok(v)
}
pub fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
pub fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
pub fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// Case-insensitive `*` / `?` wildcard match.
pub fn wildcard(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut i, mut j, mut star, mut mark) = (0, 0, None, 0);
    while j < t.len() {
        if i < p.len() && (p[i] == '?' || (p[i] == t[j] && p[i] != '*')) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some(i);
            mark = j;
            i += 1;
        } else if let Some(s) = star {
            i = s + 1;
            mark += 1;
            j = mark;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == '*')
}

// Howard Hinnant's civil calendar algorithms.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}
pub fn civil(t: i64) -> (i64, i64, i64, i64, i64, i64) {
    let z = t.div_euclid(86400) + 719468;
    let s = t.rem_euclid(86400);
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (m <= 2) as i64, m, d, s / 3600, s / 60 % 60, s % 60)
}
pub fn unix_to_dos(t: i64) -> (u16, u16) {
    let (y, m, d, h, mi, s) = civil(t);
    if y < 1980 {
        return (0, 0x21);
    }
    let date = (((y - 1980).min(127) << 9) | (m << 5) | d) as u16;
    (((h << 11) | (mi << 5) | (s / 2)) as u16, date)
}
pub fn dos_to_unix(time: u16, date: u16) -> i64 {
    let (t, d) = (time as i64, date as i64);
    days_from_civil(1980 + (d >> 9), ((d >> 5) & 15).max(1), (d & 31).max(1)) * 86400
        + (t >> 11) * 3600
        + ((t >> 5) & 63) * 60
        + (t & 31) * 2
}
