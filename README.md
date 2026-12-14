# FerroFiles

A file manager with a built-in archive tool, written in Rust, for Windows, Linux and Android.

| Part | Folder | What it is |
|---|---|---|
| Engine and `fz` command line | `src/` | File operations and archives. No third-party libraries |
| Desktop app | `app/` | Native window using `egui` and `rfd` (all Rust) |
| Android app | `android/` | A Kotlin screen that runs the Rust engine. No Android Studio, no PWA |

## Get the builds from GitHub

1. Create a repository and upload the contents of this folder, including `.github`.
2. Open the **Actions** tab and wait for the `build` run.
3. Download `ferrofiles-windows-x86_64`, `ferrofiles-linux-x86_64` or `ferrofiles-android`
   from the run page. The `fz-...` downloads are the command line on its own.

On Linux run `chmod +x ferrofiles` after downloading.

## Desktop

- Tabs, sidebar with places, drives, bin and your bookmarks, editable path bar.
- Type to filter; **Search all** looks through every subfolder.
- Copy and move with progress and Cancel while you keep browsing. Nothing is silently replaced.
- Bin with restore, and undo for moves, deletes and newly made items.
- Space view showing which folders use the most room.
- Archives open like folders. Compress, extract, test, search inside, verify and convert.

| Keys | Action |
|---|---|
| Arrows, Page Up/Down, Enter, Backspace | Move around, open, go up |
| Ctrl+C / X / V, Ctrl+A, Ctrl+Z | Copy, cut, paste, select all, undo |
| Delete, Shift+Delete | Bin, delete for good |
| F2, F5, Ctrl+Shift+N | Rename, refresh, new folder |
| Ctrl+T / W, Ctrl+L, Ctrl+F, Ctrl+H | New / close tab, path bar, filter, hidden files |

## Android

Install the APK and grant "All files access".

- One tap to Downloads, Camera, Documents and the other usual folders, and to an SD card.
- Tap a file's icon (or long-press) to select; Copy, Move, Delete, Zip and More appear at the bottom.
- The search button filters as you type; press the keyboard's search key to include subfolders.
- Deleted files go to a bin (`.FerroBin` in storage) with Undo and Restore.
- "What is using space?" lists folders by size.
- Archives open like folders; extraction goes into the archive's own folder.

The APK is signed with a temporary debug key that changes between builds, so uninstall the old
one before installing a newer one. Set up your own signing key before publishing it.

## Archive formats

| Format | Open | Create |
|---|---|---|
| ZIP / ZIP64 (AES-256, store, deflate) | yes | yes |
| ZIP with legacy ZipCrypto password | yes | no (weak) |
| TAR, TAR.GZ, GZ | yes | yes |
| TAR.XZ, XZ | yes | no |
| 7z (LZMA, LZMA2, Deflate, Copy, x86 filter) | yes | yes (solid LZMA2, no password) |
| FZS (our own, speed) | yes | yes |
| FZX (our own, smallest, very slow) | yes | yes |
| RAR | no | no |

7z is the normal choice. Use zip for a password or for other people, fzs when time matters and
fzx for long-term storage. Only this program opens fzs and fzx. Photos, video, music and APKs are
already compressed and barely shrink.

## Command line

    fz ls Downloads --sort size --desc
    fz cp report.pdf photos Backup
    fz trash old.log           # fz bin, fz restore old.log
    fz du .
    fz a photos.7z Pictures
    fz x photos.7z -o restored
    fz help

## Limits

- No dual-pane view, bulk rename, file previews on desktop, network drives or cloud storage.
- Android: no tabs, and tasks stop if the system closes the app. SD cards have no bin.
- Windows: deleting uses the Recycle Bin, which this app cannot list, restore from or undo.
- You cannot drag files out of the desktop app. Drag and drop may not work under Wayland.
- 7z: no encrypted archives, no BCJ2, no ARM filters. Archives cannot be edited in place.
- ZIP encryption hides file contents, not names. The AES code is not hardened against timing attacks.

## Develop

    cargo build --release
    cargo test --release
    cargo build --release --manifest-path app/Cargo.toml
    python3 -I tests/interop.py target/release/fz
    sh tests/sevenzip.sh target/release/fz   # needs 7-Zip installed
