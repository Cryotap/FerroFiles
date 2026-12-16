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

- Optional dual pane (F4) and preview pane (F3) for text, pictures, folders and archives.
- Drag files out into other programs, or between the two panes (moves; hold Ctrl to copy).
- Tabs, sidebar with places, drives, bin and your bookmarks, editable path bar.
- Type to filter; **Search all** looks through every subfolder.
- Copy and move with progress and Cancel while you keep browsing. Nothing is silently replaced.
- Bin with restore, and undo for moves, deletes and newly made items. On Windows this is the
  Recycle Bin, listed inside the app. Other drives get their own bin.
- Space view showing which folders use the most room.
- Archives open like folders. Compress, extract, test, search inside, verify and convert.

| Keys | Action |
|---|---|
| Arrows, Page Up/Down, Enter, Backspace | Move around, open, go up |
| Ctrl+C / X / V, Ctrl+A, Ctrl+Z | Copy, cut, paste, select all, undo |
| Delete, Shift+Delete | Bin, delete for good |
| F2, F5, Ctrl+Shift+N | Rename, refresh, new folder |
| Ctrl+T / W, Ctrl+L, Ctrl+F, Ctrl+H | New / close tab, path bar, filter, hidden files |
| F3, F4, F6, F7, F8 | Preview, dual pane, switch pane, copy across, move across |

## Android

Install the APK and grant "All files access".

- One tap to Downloads, Camera, Documents and the other usual folders, and to an SD card.
- Tap a file's icon (or long-press) to select; Copy, Move, Delete, Zip and More appear at the bottom.
- The search button filters as you type; press the keyboard's search key to include subfolders.
- Deleted files go to a bin (`.FerroBin` in storage and on each SD card) with Undo and Restore.
- Optional dual pane from the menu: side by side in landscape, stacked in portrait.
- "What is using space?" lists folders by size.
- Archives open like folders; extraction goes into the archive's own folder.
- Music plays inside the app, one song after another, and carries on in the background with
  notification, lock screen and headset controls.
- Videos play full screen with seek, previous/next and rotate. Which formats work depends on
  the phone's own decoders.
- FerroFiles is offered when another app asks you to choose a file, and when you open music,
  video or an archive. Apps that only use Android's built-in document picker will still show that.
- Light and dark themes follow the phone.
- The app is translated into Spanish, French, German, Portuguese, Italian, Russian, Turkish, Arabic,
  Hindi, Japanese, Korean and Chinese, and picks the phone's language. Anything else stays English.
  Messages written by the engine (for example the details of an error) are not translated yet.
  To add a language, add a line to the table in `android/i18n.txt` and run `python3 android/gen_strings.py`. The build does this itself, so the generated
  `strings.xml` files are not kept in the repository.

## Signed releases

`ferrofiles-android` is a debug build for testing. `ferrofiles-android-release` holds the APK for
installing and the AAB for Google Play. They are unsigned until you add these under
**Settings > Secrets and variables > Actions**:

| Secret | Value |
|---|---|
| `ANDROID_KEYSTORE_BASE64` | your keystore file as base64 text |
| `ANDROID_KEYSTORE_PASSWORD` | the keystore password |
| `ANDROID_KEY_ALIAS` | the key's alias |
| `ANDROID_KEY_PASSWORD` | only if it differs from the keystore password |

To make a keystore (in Termux: `pkg install openjdk-17`):

    keytool -genkeypair -v -keystore release.jks -alias ferrofiles -keyalg RSA -keysize 4096 -validity 10000
    base64 -w0 release.jks > release.txt

Never upload `release.jks` or `release.txt` to the repository, and keep a backup: without the
key you cannot publish updates.

`ferrofiles-release-all` holds every release file plus `SHA256SUMS`. Add `GPG_PRIVATE_KEY`
(an armoured private key) and `GPG_PASSPHRASE` to have that list signed. This is not Windows
code signing, so Windows SmartScreen may still warn about the `.exe` files.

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

- No PDF or video previews, bulk rename, network drives or cloud storage.
- Linux: on Wayland desktops the app runs through XWayland so that drag and drop works. Set
  `FERROFILES_WAYLAND=1` to use Wayland directly; drag and drop then stops working.
- Windows: from search results, a drag only carries the items in the first item's folder.
- Android: no tabs, no drag and drop, and tasks stop if the system closes the app.
- 7z: no encrypted archives, no BCJ2, no ARM filters. Archives cannot be edited in place.
- ZIP encryption hides file contents, not names. The AES code is not hardened against timing attacks.

## Develop

    cargo build --release
    cargo test --release
    cargo build --release --manifest-path app/Cargo.toml
    python3 -I tests/interop.py target/release/fz
    sh tests/sevenzip.sh target/release/fz   # needs 7-Zip installed
