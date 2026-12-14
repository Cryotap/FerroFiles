//! Opening files and hooking into the desktop.
use ferrozip::util::{bad, Result};
use std::path::Path;
use std::process::Command;

const EXTENSIONS: [&str; 7] = ["fzs", "fzx", "zip", "7z", "tar", "gz", "xz"];

pub fn open(path: &Path) -> Result<()> {
    Command::new(if cfg!(windows) { "explorer" } else { "xdg-open" }).arg(path).spawn()?;
    Ok(())
}

fn reg(args: &[&str]) -> Result<bool> {
    let mut c = Command::new("reg");
    c.args(args);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000); // no console window
    Ok(c.output()?.status.success())
}

fn windows_keys() -> Vec<(String, &'static str, &'static str)> {
    let base = r"HKCU\Software\Classes";
    let mut keys = vec![
        (format!(r"{base}\*\shell\FerroFiles.Add"), "Add to archive (FerroFiles)", "--compress"),
        (format!(r"{base}\Directory\shell\FerroFiles.Add"), "Add to archive (FerroFiles)", "--compress"),
    ];
    for e in EXTENSIONS {
        keys.push((format!(r"{base}\SystemFileAssociations\.{e}\shell\FerroFiles.Extract"), "Extract with FerroFiles", "--extract"));
    }
    keys
}

fn linux_entry() -> Result<std::path::PathBuf> {
    let home = std::env::var_os("HOME").ok_or_else(|| ferrozip::util::err("HOME is not set"))?;
    Ok(Path::new(&home).join(".local/share/applications/ferrofiles.desktop"))
}

/// Add (or remove) right-click menu entries on Windows, or a launcher entry on Linux.
/// Only the current user is changed.
pub fn integrate(install: bool) -> Result<String> {
    let exe = std::env::current_exe()?;
    let exe = exe.to_string_lossy();
    if cfg!(windows) {
        for (key, label, flag) in windows_keys() {
            if install {
                let command = format!("\"{exe}\" {flag} \"%1\"");
                let ok = reg(&["add", &key, "/ve", "/d", label, "/f"])?
                    && reg(&["add", &format!(r"{key}\command"), "/ve", "/d", &command, "/f"])?;
                if !ok {
                    return bad("could not write to the registry");
                }
            } else {
                reg(&["delete", &key, "/f"])?;
            }
        }
        Ok(if install {
            "Right-click menu entries added. On Windows 11 they are under \"Show more options\".\nKeep ferrofiles.exe where it is, or add them again after moving it.".into()
        } else {
            "Right-click menu entries removed.".into()
        })
    } else {
        let entry = linux_entry()?;
        if install {
            let quoted: String = exe.chars().flat_map(|c| if "\"\\$`".contains(c) { vec!['\\', c] } else { vec![c] }).collect();
            std::fs::create_dir_all(entry.parent().unwrap_or(Path::new(".")))?;
            std::fs::write(
                &entry,
                format!("[Desktop Entry]\nType=Application\nName=FerroFiles\nExec=\"{quoted}\" %f\nTerminal=false\nCategories=System;FileTools;FileManager;\nMimeType=inode/directory;application/zip;application/x-7z-compressed;application/x-tar;application/gzip;application/x-compressed-tar;application/x-xz;application/x-xz-compressed-tar;\n"),
            )?;
            Ok("Added to your applications menu and \"Open with\".".into())
        } else {
            std::fs::remove_file(entry)?;
            Ok("Removed from your applications menu.".into())
        }
    }
}
