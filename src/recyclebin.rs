//! The Windows Recycle Bin on disk. Each deleted item is a pair of files in
//! `X:\$Recycle.Bin\<user>\`: `$R…` holds the data and `$I…` says where it came from.
//! Kept free of Windows calls so that it can be tested anywhere.
use std::fs;
use std::path::{Path, PathBuf};

/// The original path recorded in a `$I` file.
pub fn parse_info(data: &[u8]) -> Option<String> {
    let number = |at: usize, n: usize| data.get(at..at + n).map(|b| b.iter().rev().fold(0u64, |v, &x| v << 8 | x as u64));
    // header: version, size, deletion time (8 bytes each)
    let (start, length) = match number(0, 8)? {
        1 => (24, 260),
        2 => (28, number(24, 4)? as usize),
        _ => return None,
    };
    if length > 32_768 {
        return None;
    }
    let bytes = data.get(start..)?;
    let name: Vec<u16> = bytes.chunks_exact(2).take(length).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
    if name.is_empty() {
        return None;
    }
    String::from_utf16(&name).ok()
}

/// The data file that belongs to a `$I` file.
pub fn data_of(info: &Path) -> Option<PathBuf> {
    let name = info.file_name()?.to_str()?;
    Some(info.with_file_name(format!("$R{}", name.strip_prefix("$I")?)))
}

/// (path of the `$I` file, original location) for everything in the given folders.
pub fn list(folders: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for folder in folders {
        // Other users' folders refuse to be read, which is what we want.
        for e in fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = e.path();
            if !data_of(&path).is_some_and(|d| fs::symlink_metadata(d).is_ok()) {
                continue;
            }
            if let Some(original) = fs::read(&path).ok().and_then(|d| parse_info(&d)) {
                out.push((path.to_string_lossy().into_owned(), PathBuf::from(original)));
            }
        }
    }
    out
}
