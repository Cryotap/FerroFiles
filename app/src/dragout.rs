//! Dragging files out of the window into other programs. The window toolkit can only
//! receive drops, so this talks to Windows or the X server directly.
use std::path::PathBuf;

/// `file://` address as used in `text/uri-list`.
#[cfg(unix)]
fn uri(p: &std::path::Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut out = String::from("file://");
    for &b in p.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Run a drag while the mouse button is held. Returns when the drag is over.
#[cfg(windows)]
pub fn drag(paths: &[PathBuf]) -> std::io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;

    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);
    const IID_IDATAOBJECT: Guid = Guid(0x0000010e, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);

    #[link(name = "shell32")]
    extern "system" {
        fn SHParseDisplayName(name: *const u16, context: *mut c_void, pidl: *mut *mut c_void, ask: u32, got: *mut u32) -> i32;
        fn ILClone(pidl: *const c_void) -> *mut c_void;
        fn ILRemoveLastID(pidl: *mut c_void) -> i32;
        fn ILFindLastID(pidl: *const c_void) -> *mut c_void;
        fn ILFree(pidl: *mut c_void);
        fn SHCreateDataObject(folder: *const c_void, count: u32, items: *const *const c_void, inner: *mut c_void, iid: *const Guid, out: *mut *mut c_void) -> i32;
        fn SHDoDragDrop(window: *mut c_void, data: *mut c_void, source: *mut c_void, allowed: u32, effect: *mut u32) -> i32;
    }
    #[link(name = "ole32")]
    extern "system" {
        fn OleInitialize(reserved: *mut c_void) -> i32;
    }

    // One data object holds items of one folder, which is all a file list ever selects,
    // except search results: those from other folders than the first are left out.
    let parent = paths.first().and_then(|p| p.parent()).map(|p| p.to_path_buf());
    let failed = |what: &str, code: i32| std::io::Error::other(format!("{what} failed (0x{code:08x})"));
    // SAFETY: every pointer passed is valid for the call, strings are NUL terminated,
    // and everything the shell allocates is freed or released below.
    unsafe {
        OleInitialize(null_mut());
        let mut full = Vec::new();
        for p in paths.iter().filter(|p| p.parent().map(|x| x.to_path_buf()) == parent) {
            let name: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
            let mut pidl = null_mut();
            if SHParseDisplayName(name.as_ptr(), null_mut(), &mut pidl, 0, null_mut()) >= 0 {
                full.push(pidl);
            }
        }
        let Some(&first) = full.first() else { return Ok(()) };
        let folder = ILClone(first);
        ILRemoveLastID(folder);
        let children: Vec<*const c_void> = full.iter().map(|&p| ILFindLastID(p) as *const c_void).collect();
        let mut data: *mut c_void = null_mut();
        let made = SHCreateDataObject(folder, children.len() as u32, children.as_ptr(), null_mut(), &IID_IDATAOBJECT, &mut data);
        let result = if made >= 0 && !data.is_null() {
            let mut effect = 0;
            // copy, move and link; the program dropped on picks
            let code = SHDoDragDrop(null_mut(), data, null_mut(), 1 | 2 | 4, &mut effect);
            // IUnknown::Release is the third method of every COM object.
            let methods = *(data as *const *const *const c_void);
            let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*methods.add(2));
            release(data);
            if code >= 0 { Ok(()) } else { Err(failed("the drag", code)) }
        } else {
            Err(failed("preparing the drag", made))
        };
        ILFree(folder);
        full.into_iter().for_each(|p| ILFree(p));
        result
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn drag(paths: &[PathBuf]) -> std::io::Result<()> {
    let list: String = paths.iter().map(|p| format!("{}\r\n", uri(p))).collect();
    x11::drag(&std::env::var("DISPLAY").unwrap_or_default(), list.as_bytes())
}

#[cfg(target_os = "macos")]
pub fn drag(_paths: &[PathBuf]) -> std::io::Result<()> {
    Ok(())
}

/// The X drag and drop protocol (XDND, version 5) from the source side. A second
/// connection to the X server watches the pointer while the button is held.
#[cfg(all(unix, not(target_os = "macos")))]
mod x11 {
    use std::collections::VecDeque;
    use std::io::{Error, Read, Result, Write};
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    fn fail(what: &str) -> Error {
        Error::other(what.to_string())
    }

    fn padded(mut v: Vec<u8>) -> Vec<u8> {
        v.resize(v.len().div_ceil(4) * 4, 0);
        v
    }

    fn u16_at(b: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([b[at], b[at + 1]])
    }
    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
    }

    /// The MIT-MAGIC-COOKIE-1 for this display, from the authority file.
    fn cookie(display: &str) -> Vec<u8> {
        let file = std::env::var_os("XAUTHORITY")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".Xauthority"));
        let data = std::fs::read(file).unwrap_or_default();
        let mut at = 0;
        let field = |at: &mut usize| -> Option<Vec<u8>> {
            let n = u16::from_be_bytes([*data.get(*at)?, *data.get(*at + 1)?]) as usize;
            let v = data.get(*at + 2..*at + 2 + n)?.to_vec();
            *at += 2 + n;
            Some(v)
        };
        loop {
            at += 2; // family
            let (Some(_), Some(number), Some(name), Some(value)) = (field(&mut at), field(&mut at), field(&mut at), field(&mut at)) else {
                return Vec::new();
            };
            if name == b"MIT-MAGIC-COOKIE-1" && (number.is_empty() || number == display.as_bytes()) {
                return value;
            }
        }
    }

    trait Stream: Read + Write {}
    impl<T: Read + Write> Stream for T {}

    struct Server {
        stream: Box<dyn Stream>,
        sequence: u16,
        events: VecDeque<[u8; 32]>,
        next_id: u32,
        root: u32,
    }

    impl Server {
        fn connect(display: &str) -> Result<Server> {
            let (host, rest) = display.rsplit_once(':').ok_or_else(|| fail("no X display"))?;
            let number = rest.split('.').next().unwrap_or("0");
            let n: u16 = number.parse().map_err(|_| fail("bad X display"))?;
            let wait = Some(Duration::from_secs(5));
            let mut stream: Box<dyn Stream> = if host.is_empty() || host == "unix" {
                let s = UnixStream::connect(format!("/tmp/.X11-unix/X{n}"))?;
                s.set_read_timeout(wait)?;
                Box::new(s)
            } else {
                let s = std::net::TcpStream::connect((host, 6000 + n))?;
                s.set_read_timeout(wait)?;
                Box::new(s)
            };
            let cookie = cookie(number);
            let name: &[u8] = if cookie.is_empty() { b"" } else { b"MIT-MAGIC-COOKIE-1" };
            let mut hello = vec![b'l', 0, 11, 0, 0, 0];
            hello.extend((name.len() as u16).to_le_bytes());
            hello.extend((cookie.len() as u16).to_le_bytes());
            hello.extend([0, 0]);
            hello.extend(padded(name.to_vec()));
            hello.extend(padded(cookie));
            stream.write_all(&hello)?;
            let mut head = [0; 8];
            stream.read_exact(&mut head)?;
            let mut body = vec![0; u16_at(&head, 6) as usize * 4];
            stream.read_exact(&mut body)?;
            if head[0] != 1 || body.len() < 32 {
                return Err(fail("the X server refused the connection"));
            }
            let vendor = (u16_at(&body, 16) as usize).div_ceil(4) * 4;
            let screen = 32 + vendor + body[21] as usize * 8;
            let root = body.get(screen..screen + 4).map(|b| u32_at(b, 0)).ok_or_else(|| fail("no screen"))?;
            Ok(Server { stream, sequence: 0, events: VecDeque::new(), next_id: u32_at(&body, 4), root })
        }

        /// Send one request: opcode, the byte beside it, and the rest.
        fn send(&mut self, opcode: u8, detail: u8, body: &[u8]) -> Result<()> {
            let body = padded(body.to_vec());
            let mut out = vec![opcode, detail];
            out.extend((1 + body.len() as u16 / 4).to_le_bytes());
            out.extend(body);
            self.sequence = self.sequence.wrapping_add(1);
            self.stream.write_all(&out)
        }

        fn words(&mut self, opcode: u8, detail: u8, words: &[u32]) -> Result<()> {
            let body: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            self.send(opcode, detail, &body)
        }

        /// The reply to the last request. Events arriving first are kept for later.
        fn reply(&mut self) -> Result<Vec<u8>> {
            loop {
                let mut packet = [0; 32];
                self.stream.read_exact(&mut packet)?;
                match packet[0] {
                    1 => {
                        let mut all = packet.to_vec();
                        let mut more = vec![0; u32_at(&packet, 4) as usize * 4];
                        self.stream.read_exact(&mut more)?;
                        all.extend(more);
                        if u16_at(&packet, 2) == self.sequence {
                            return Ok(all);
                        }
                    }
                    // Errors for other requests (a window that just closed) do not matter.
                    0 if u16_at(&packet, 2) == self.sequence => return Err(fail("X request failed")),
                    0 => {}
                    _ => self.events.push_back(packet),
                }
            }
        }

        fn atom(&mut self, name: &str) -> Result<u32> {
            let mut body = (name.len() as u16).to_le_bytes().to_vec();
            body.extend([0, 0]);
            body.extend(name.as_bytes());
            self.send(16, 0, &body)?;
            Ok(u32_at(&self.reply()?, 8))
        }

        /// (window under the pointer inside `window`, x, y, button mask)
        fn pointer(&mut self, window: u32) -> Result<(u32, u16, u16, u16)> {
            self.words(38, 0, &[window])?;
            let r = self.reply()?;
            Ok((u32_at(&r, 12), u16_at(&r, 16), u16_at(&r, 18), u16_at(&r, 24)))
        }

        /// The first 32-bit value of a property, if the window has it.
        fn property(&mut self, window: u32, property: u32) -> Option<u32> {
            self.words(20, 0, &[window, property, 0, 0, 1]).ok()?;
            let r = self.reply().ok()?;
            (r[1] == 32 && u32_at(&r, 16) > 0 && r.len() >= 36).then(|| u32_at(&r, 32))
        }

        fn set_property(&mut self, window: u32, property: u32, kind: u32, format: u8, data: &[u8]) -> Result<()> {
            let mut body = Vec::new();
            for w in [window, property, kind] {
                body.extend(w.to_le_bytes());
            }
            body.extend([format, 0, 0, 0]);
            body.extend((data.len() as u32 / (format as u32 / 8)).to_le_bytes());
            body.extend(data);
            self.send(18, 0, &body)
        }

        fn send_event(&mut self, to: u32, event: [u8; 32]) -> Result<()> {
            let mut body = to.to_le_bytes().to_vec();
            body.extend(0u32.to_le_bytes());
            body.extend(event);
            self.send(25, 0, &body)
        }

        fn message(&mut self, window: u32, kind: u32, data: [u32; 5]) -> Result<()> {
            let mut e = [0; 32];
            e[0] = 33;
            e[1] = 32;
            e[4..8].copy_from_slice(&window.to_le_bytes());
            e[8..12].copy_from_slice(&kind.to_le_bytes());
            for (i, w) in data.iter().enumerate() {
                e[12 + i * 4..16 + i * 4].copy_from_slice(&w.to_le_bytes());
            }
            self.send_event(window, e)
        }
    }

    struct Atoms {
        aware: u32,
        selection: u32,
        enter: u32,
        position: u32,
        status: u32,
        leave: u32,
        drop: u32,
        finished: u32,
        copy: u32,
        targets: u32,
        uris: u32,
        atom: u32,
    }

    pub fn drag(display: &str, list: &[u8]) -> Result<()> {
        let mut x = Server::connect(display)?;
        let a = Atoms {
            aware: x.atom("XdndAware")?,
            selection: x.atom("XdndSelection")?,
            enter: x.atom("XdndEnter")?,
            position: x.atom("XdndPosition")?,
            status: x.atom("XdndStatus")?,
            leave: x.atom("XdndLeave")?,
            drop: x.atom("XdndDrop")?,
            finished: x.atom("XdndFinished")?,
            copy: x.atom("XdndActionCopy")?,
            targets: x.atom("TARGETS")?,
            uris: x.atom("text/uri-list")?,
            atom: 4,
        };
        // An invisible window to own the drag.
        let me = x.next_id;
        let root = x.root;
        let mut body = Vec::new();
        for w in [me, root] {
            body.extend(w.to_le_bytes());
        }
        for h in [0u16, 0, 1, 1, 0, 2] {
            body.extend(h.to_le_bytes()); // position, size, border, class "input only"
        }
        body.extend(0u32.to_le_bytes()); // visual
        body.extend(0u32.to_le_bytes()); // no values
        x.send(1, 0, &body)?;
        x.words(22, 0, &[me, a.selection, 0])?;

        // target window, its protocol version
        let mut target: Option<(u32, u32)> = None;
        let (mut accepted, mut waiting) = (false, false);
        let mut sent_at = (u16::MAX, u16::MAX);
        let mut dropped: Option<Instant> = None;
        let started = Instant::now();
        loop {
            let (_, px, py, mask) = x.pointer(root)?;
            while let Some(e) = x.events.pop_front() {
                match e[0] & 0x7f {
                    // another program asks for the files
                    30 => {
                        let (time, requestor, selection, wanted) = (u32_at(&e, 4), u32_at(&e, 12), u32_at(&e, 16), u32_at(&e, 20));
                        let property = if u32_at(&e, 24) == 0 { wanted } else { u32_at(&e, 24) };
                        let given = if wanted == a.uris {
                            x.set_property(requestor, property, a.uris, 8, list)?;
                            property
                        } else if wanted == a.targets {
                            let offered: Vec<u8> = [a.targets, a.uris].iter().flat_map(|w| w.to_le_bytes()).collect();
                            x.set_property(requestor, property, a.atom, 32, &offered)?;
                            property
                        } else {
                            0
                        };
                        let mut n = [0; 32];
                        n[0] = 31;
                        for (i, w) in [time, requestor, selection, wanted, given].iter().enumerate() {
                            n[4 + i * 4..8 + i * 4].copy_from_slice(&w.to_le_bytes());
                        }
                        x.send_event(requestor, n)?;
                    }
                    33 => {
                        let (kind, from) = (u32_at(&e, 8), u32_at(&e, 12));
                        if kind == a.status && target.is_some_and(|t| t.0 == from) {
                            accepted = u32_at(&e, 16) & 1 != 0;
                            waiting = false;
                        } else if kind == a.finished && dropped.is_some() {
                            return Ok(());
                        }
                    }
                    _ => {}
                }
            }
            if let Some(at) = dropped {
                // Keep answering requests for a while; not every program says when it is done.
                if at.elapsed() > Duration::from_secs(5) {
                    return Ok(());
                }
            } else if mask & 0x100 != 0 {
                // Find the drag-aware window under the pointer.
                let mut window = x.pointer(root)?.0;
                let mut found = None;
                for _ in 0..32 {
                    if window == 0 {
                        break;
                    }
                    if let Some(version) = x.property(window, a.aware) {
                        found = Some((window, version.min(5)));
                        break;
                    }
                    window = x.pointer(window)?.0;
                }
                if found != target {
                    if let Some((old, _)) = target {
                        x.message(old, a.leave, [me, 0, 0, 0, 0])?;
                    }
                    if let Some((new, version)) = found {
                        x.message(new, a.enter, [me, version << 24, a.uris, 0, 0])?;
                    }
                    target = found;
                    (accepted, waiting, sent_at) = (false, false, (u16::MAX, u16::MAX));
                }
                if let Some((t, _)) = target {
                    if !waiting && sent_at != (px, py) {
                        x.message(t, a.position, [me, 0, (px as u32) << 16 | py as u32, 0, a.copy])?;
                        waiting = true;
                        sent_at = (px, py);
                    }
                }
                if started.elapsed() > Duration::from_secs(120) {
                    break;
                }
            } else {
                // The button was released. Give a late answer a moment to arrive.
                let until = Instant::now() + Duration::from_millis(500);
                while waiting && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(10));
                    x.pointer(root)?;
                    while let Some(e) = x.events.pop_front() {
                        if e[0] & 0x7f == 33 && u32_at(&e, 8) == a.status {
                            accepted = u32_at(&e, 16) & 1 != 0;
                            waiting = false;
                        }
                    }
                }
                match target {
                    Some((t, _)) if accepted => {
                        x.message(t, a.drop, [me, 0, 0, 0, 0])?;
                        dropped = Some(Instant::now());
                    }
                    Some((t, _)) => {
                        x.message(t, a.leave, [me, 0, 0, 0, 0])?;
                        break;
                    }
                    None => break,
                }
            }
            std::thread::sleep(Duration::from_millis(12));
        }
        Ok(())
    }
}
