#![cfg_attr(windows, windows_subsystem = "windows")]
//! FerroFiles: a file manager with archives built in, for Windows and Linux.
mod dragout;
mod preview;
mod system;

use eframe::egui;
use ferrozip::archive::{self, CreateOptions, Entry, Existing, ExtractOptions, Report};
use ferrozip::files::{self, Item, Sort};
use ferrozip::progress::{self, Progress};
use ferrozip::util::{bad, civil, err, Result};
use ferrozip::{crypto, recovery};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{atomic::Ordering, mpsc, Arc};
use std::time::{Duration, Instant};

#[derive(Clone)]
struct Row {
    name: String,
    /// Full path on disk, entry path inside an archive, or name in the bin.
    key: String,
    dir: bool,
    size: u64,
    mtime: i64,
}

enum View {
    Folder,
    Archive { path: PathBuf, entries: Arc<Vec<Entry>>, inside: String },
    Search { query: String, items: Vec<Item> },
    Space(Vec<Item>),
    Bin(Vec<(String, PathBuf)>),
}

struct Tab {
    folder: PathBuf,
    view: View,
    rows: Vec<Row>,
    selected: HashSet<String>,
    anchor: usize,
    cursor: usize,
    filter: String,
    location: String,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
}

#[derive(Clone)]
struct Clip {
    paths: Vec<PathBuf>,
    cut: bool,
}

enum Undo {
    Moved(Vec<(PathBuf, PathBuf)>),
    Trashed(Vec<String>),
    Created(Vec<PathBuf>),
}

#[derive(Clone, Copy, PartialEq)]
enum Ask {
    Add,
    Extract,
    Test,
    Search,
    Duplicates,
    Verify,
    Convert,
}

struct Form {
    ask: Ask,
    sources: Vec<PathBuf>,
    patterns: Vec<String>,
    name: String,
    dest: String,
    password: String,
    confirm: String,
    text: String,
    format: &'static str,
    level: u8,
    volume: String,
    exclude: String,
    recovery: bool,
    existing: Existing,
}

enum Prompt {
    NewFolder(String),
    Rename(PathBuf, String),
    Delete(Vec<PathBuf>),
    EmptyBin,
}

enum Outcome {
    Message(String, String),
    Listed(PathBuf, Vec<Entry>),
    Done(String, Option<Undo>),
    Show(PathBuf, View),
}

struct Job {
    label: String,
    progress: Arc<Progress>,
    result: mpsc::Receiver<Result<Outcome>>,
    /// The pane that asked.
    side: usize,
}

#[derive(Clone)]
enum Action {
    Back,
    Forward,
    Up,
    Go(PathBuf),
    Refresh,
    Activate(usize),
    Click(usize, egui::Modifiers),
    Context(usize),
    Move(isize, bool),
    Sort(Sort),
    NewTab,
    CloseTab(usize),
    SelectTab(usize),
    ToggleHidden,
    SelectAll,
    Copy,
    Cut,
    Paste,
    Delete,
    DeleteForever,
    Rename,
    NewFolder,
    Undo,
    Dialog(Ask),
    ExtractHere,
    Protect,
    Repair,
    Hash,
    DeepSearch,
    Space,
    ShowBin,
    Restore,
    EmptyBin,
    Bookmark,
    Unbookmark(PathBuf),
    Terminal,
    CopyPath,
    Integrate(bool),
    FocusFilter,
    FocusLocation,
    ToggleDual,
    TogglePreview,
    SwitchPane,
    CopyAcross,
    MoveAcross,
    DragStart(usize),
}

struct App {
    tabs: Vec<Tab>,
    current: usize,
    clip: Option<Clip>,
    undo: Vec<Undo>,
    bookmarks: Vec<PathBuf>,
    places: Vec<(String, PathBuf)>,
    hidden: bool,
    sort: Sort,
    descending: bool,
    form: Option<Form>,
    prompt: Option<Prompt>,
    job: Option<Job>,
    message: Option<(String, String)>,
    status: String,
    temp_dirs: Vec<PathBuf>,
    scroll_to: Option<usize>,
    focus_filter: bool,
    focus_location: bool,
    /// The right-hand pane, shown when `dual` is on. `side` is the pane in use.
    second: Tab,
    dual: bool,
    side: usize,
    pane_rects: [Option<egui::Rect>; 2],
    preview_on: bool,
    previewer: Option<preview::Previewer>,
    /// Rows being dragged, while the pointer is still inside the window.
    drag: Option<(usize, Vec<PathBuf>)>,
    /// A drag into another program that has not finished.
    outgoing: Option<mpsc::Receiver<std::io::Result<()>>>,
    ignore_drops_until: Option<Instant>,
}

impl Drop for App {
    fn drop(&mut self) {
        for d in &self.temp_dirs {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

fn home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

fn settings_file() -> PathBuf {
    let base = std::env::var_os(if cfg!(windows) { "APPDATA" } else { "XDG_CONFIG_HOME" }).map(PathBuf::from).unwrap_or_else(|| home().join(".config"));
    base.join("ferrofiles").join("settings.txt")
}

fn places() -> Vec<(String, PathBuf)> {
    let home = home();
    let mut out = vec![("Home".to_string(), home.clone())];
    for name in ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Videos"] {
        let p = home.join(name);
        if p.is_dir() {
            out.push((name.to_string(), p));
        }
    }
    if cfg!(windows) {
        for d in 'A'..='Z' {
            let p = PathBuf::from(format!("{d}:\\"));
            if p.exists() {
                out.push((format!("Drive {d}:"), p));
            }
        }
    } else {
        out.push(("Computer".to_string(), PathBuf::from("/")));
        let user = std::env::var("USER").unwrap_or_default();
        for base in [format!("/media/{user}"), format!("/run/media/{user}")] {
            for e in std::fs::read_dir(base).into_iter().flatten().flatten() {
                out.push((e.file_name().to_string_lossy().into_owned(), e.path()));
            }
        }
    }
    out
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

fn is_archive(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let n = n.strip_suffix(".001").unwrap_or(&n);
    [".fzs", ".fzx", ".zip", ".7z", ".tar", ".tar.gz", ".tgz", ".tar.xz", ".txz", ".gz", ".xz", ".jar", ".apk"].iter().any(|e| n.ends_with(e))
}

fn stem(p: &Path) -> String {
    let name = file_name(p);
    let name = name.strip_suffix(".001").unwrap_or(&name);
    let cut = name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len());
    let s = &name[..cut];
    let s = s.strip_suffix(".tar").unwrap_or(s);
    if s == name { format!("{s}_files") } else { s.to_string() }
}

fn human(n: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let (mut v, mut u) = (n as f64, 0);
    while v >= 1024.0 && u < 4 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{n} B") } else { format!("{v:.1} {}", units[u]) }
}

fn summary(r: &Report) -> String {
    let mut s = format!("{} succeeded, {} skipped, {} failed", r.ok, r.skipped.len(), r.failed.len());
    for x in r.skipped.iter().take(200) {
        s.push_str(&format!("\nskipped: {x}"));
    }
    for (n, e) in r.failed.iter().take(200) {
        s.push_str(&format!("\nFAILED: {n}: {e}"));
    }
    s
}

fn password(p: &str) -> Option<&str> {
    Some(p).filter(|p| !p.is_empty())
}

fn volume_size(s: &str) -> Result<Option<u64>> {
    let s = s.trim().to_ascii_lowercase();
    if s.is_empty() {
        return Ok(None);
    }
    let s = s.strip_suffix('b').unwrap_or(&s);
    let (n, shift) = match s.chars().last() {
        Some('k') => (&s[..s.len() - 1], 10),
        Some('m') => (&s[..s.len() - 1], 20),
        Some('g') => (&s[..s.len() - 1], 30),
        _ => (s, 0),
    };
    n.trim().parse::<u64>().ok().and_then(|n| n.checked_mul(1 << shift)).map(Some).ok_or_else(|| err("split size should look like 100m or 2g"))
}

impl Tab {
    fn new(folder: PathBuf) -> Tab {
        Tab { folder, view: View::Folder, rows: Vec::new(), selected: HashSet::new(), anchor: 0, cursor: 0, filter: String::new(), location: String::new(), back: Vec::new(), forward: Vec::new() }
    }

    fn title(&self) -> String {
        match &self.view {
            View::Folder => file_name(&self.folder),
            View::Archive { path, .. } => file_name(path),
            View::Search { query, .. } => format!("Search: {query}"),
            View::Space(_) => format!("Space: {}", file_name(&self.folder)),
            View::Bin(_) => "Bin".into(),
        }
    }

    /// Rebuild the visible rows. Only runs when something changes, never every frame.
    fn refresh(&mut self, hidden: bool, sort: Sort, descending: bool) {
        let needle = self.filter.to_lowercase();
        let matches = |name: &str| needle.is_empty() || name.to_lowercase().contains(&needle);
        let row = |i: &Item, full: bool| Row {
            name: if full { i.path.display().to_string() } else { i.name.clone() },
            key: i.path.display().to_string(),
            dir: i.dir,
            size: i.size,
            mtime: i.mtime,
        };
        self.rows = match &self.view {
            View::Folder => {
                self.location = self.folder.display().to_string();
                let mut items = files::list(&self.folder, hidden).unwrap_or_default();
                items.retain(|i| matches(&i.name));
                files::sort(&mut items, sort, descending);
                items.iter().map(|i| row(i, false)).collect()
            }
            View::Search { items, .. } => items.iter().filter(|i| matches(&i.name)).map(|i| row(i, true)).collect(),
            View::Space(items) => items.iter().filter(|i| matches(&i.name)).map(|i| row(i, false)).collect(),
            View::Bin(items) => items
                .iter()
                .filter(|(_, from)| matches(&file_name(from)))
                .map(|(id, from)| Row { name: format!("{}   (from {})", file_name(from), from.parent().unwrap_or(from).display()), key: id.clone(), dir: false, size: 0, mtime: 0 })
                .collect(),
            View::Archive { path, entries, inside } => {
                self.location = format!("{}  >  /{inside}", path.display());
                let mut map: BTreeMap<String, Row> = BTreeMap::new();
                for e in entries.iter() {
                    let full = archive::normalize(&e.name);
                    if !needle.is_empty() {
                        if !e.is_dir && full.to_lowercase().contains(&needle) {
                            map.insert(full.clone(), Row { name: full.clone(), key: full, dir: false, size: e.size, mtime: e.mtime });
                        }
                        continue;
                    }
                    let Some(rest) = full.strip_prefix(inside.as_str()) else { continue };
                    if rest.is_empty() {
                        continue;
                    }
                    let (first, deeper) = match rest.split_once('/') {
                        Some((a, _)) => (a, true),
                        None => (rest, false),
                    };
                    let dir = deeper || e.is_dir;
                    let r = map.entry(first.to_string()).or_insert_with(|| Row { name: first.to_string(), key: format!("{inside}{first}"), dir, size: 0, mtime: e.mtime });
                    r.dir |= dir;
                    r.size += e.size;
                }
                let mut rows: Vec<Row> = map.into_values().collect();
                rows.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| files::natural(&a.name, &b.name)));
                rows
            }
        };
        let rows = &self.rows;
        self.selected.retain(|k| rows.iter().any(|r| &r.key == k));
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
    }
}

impl App {
    fn new(start: PathBuf) -> App {
        let mut app = App {
            second: Tab::new(start.clone()),
            dual: false,
            side: 0,
            pane_rects: [None; 2],
            preview_on: false,
            previewer: None,
            drag: None,
            outgoing: None,
            ignore_drops_until: None,
            tabs: vec![Tab::new(start)],
            current: 0,
            clip: None,
            undo: Vec::new(),
            bookmarks: Vec::new(),
            places: places(),
            hidden: false,
            sort: Sort::Name,
            descending: false,
            form: None,
            prompt: None,
            job: None,
            message: None,
            status: String::new(),
            temp_dirs: Vec::new(),
            scroll_to: None,
            focus_filter: false,
            focus_location: false,
        };
        for line in std::fs::read_to_string(settings_file()).unwrap_or_default().lines() {
            if line == "hidden" {
                app.hidden = true;
            } else if line == "dual" {
                app.dual = true;
            } else if line == "preview" {
                app.preview_on = true;
            } else if let Some(p) = line.strip_prefix("bookmark ") {
                app.bookmarks.push(p.into());
            }
        }
        app.reload();
        app
    }

    fn save(&mut self) {
        let mut text = String::new();
        if self.hidden {
            text.push_str("hidden\n");
        }
        if self.dual {
            text.push_str("dual\n");
        }
        if self.preview_on {
            text.push_str("preview\n");
        }
        for b in &self.bookmarks {
            text.push_str(&format!("bookmark {}\n", b.display()));
        }
        let file = settings_file();
        let done = std::fs::create_dir_all(file.parent().unwrap_or(Path::new("."))).and_then(|_| std::fs::write(&file, text));
        if let Err(e) = done {
            self.status = format!("could not save settings: {e}");
        }
    }

    /// Pane 0 shows the current tab; pane 1 is the second half of the dual view.
    fn pane(&self, side: usize) -> &Tab {
        if side == 1 { &self.second } else { &self.tabs[self.current] }
    }
    fn tab(&self) -> &Tab {
        self.pane(self.side)
    }
    fn tab_mut(&mut self) -> &mut Tab {
        if self.side == 1 { &mut self.second } else { &mut self.tabs[self.current] }
    }
    fn refresh(&mut self) {
        let (hidden, sort, descending) = (self.hidden, self.sort, self.descending);
        self.tab_mut().refresh(hidden, sort, descending);
    }

    fn show(&mut self, view: View) {
        let t = self.tab_mut();
        t.view = view;
        t.selected.clear();
        t.filter.clear();
        t.cursor = 0;
        self.scroll_to = Some(0);
        self.refresh();
    }

    fn go(&mut self, folder: PathBuf, remember: bool) {
        if let Err(e) = std::fs::read_dir(&folder) {
            self.status = format!("{}: {e}", folder.display());
            return;
        }
        let t = self.tab_mut();
        if remember && t.folder != folder {
            t.back.push(t.folder.clone());
            t.forward.clear();
        }
        t.folder = folder;
        self.show(View::Folder);
    }

    fn in_folder(&self) -> bool {
        matches!(self.tab().view, View::Folder)
    }

    fn selection(&self) -> Vec<Row> {
        let t = self.tab();
        t.rows.iter().filter(|r| t.selected.contains(&r.key)).cloned().collect()
    }

    /// Selected items that are real files or folders on disk.
    fn selected_paths(&self) -> Vec<PathBuf> {
        match self.tab().view {
            View::Folder | View::Search { .. } | View::Space(_) => self.selection().iter().map(|r| PathBuf::from(&r.key)).collect(),
            _ => Vec::new(),
        }
    }

    /// The archives an operation applies to: the open one, or those selected on disk.
    fn targets(&self) -> Vec<PathBuf> {
        match &self.tab().view {
            View::Archive { path, .. } => vec![path.clone()],
            _ => self.selected_paths().into_iter().filter(|p| !p.is_dir() && is_archive(&file_name(p))).collect(),
        }
    }

    fn start(&mut self, label: &str, total: u64, work: impl FnOnce() -> Result<Outcome> + Send + 'static) {
        if self.job.is_some() {
            self.status = "Wait for the current task to finish, or cancel it.".into();
            return;
        }
        let progress = Arc::new(Progress::default());
        progress.start(total);
        let (tx, rx) = mpsc::channel();
        let p = progress.clone();
        std::thread::spawn(move || {
            let _ = tx.send(progress::with(p, work));
        });
        self.job = Some(Job { label: label.to_string(), progress, result: rx, side: self.side });
    }

    fn open_archive(&mut self, path: PathBuf) {
        self.start("Opening", 0, move || {
            let entries = archive::list(&path)?;
            Ok(Outcome::Listed(path, entries))
        });
    }

    fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        let result = match job.result.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => bad("the task stopped unexpectedly"),
        };
        let label = job.label.clone();
        let asked = if self.dual { job.side } else { 0 };
        self.job = None;
        match result {
            Ok(Outcome::Listed(path, entries)) => {
                self.side = asked;
                self.show(View::Archive { path, entries: Arc::new(entries), inside: String::new() });
            }
            Ok(Outcome::Message(title, text)) => {
                self.message = Some((title, text));
                self.reload();
            }
            Ok(Outcome::Done(text, undo)) => {
                self.status = text;
                self.undo.extend(undo);
                self.reload();
            }
            // Ignore results for a folder the user has since left.
            Ok(Outcome::Show(folder, view)) => {
                if self.pane(asked).folder == folder {
                    self.side = asked;
                    self.show(view);
                }
            }
            Err(e) => {
                self.message = Some((format!("{label} failed"), e.to_string()));
                self.reload();
            }
        }
    }

    fn reload(&mut self) {
        let (hidden, sort, descending) = (self.hidden, self.sort, self.descending);
        for t in self.tabs.iter_mut().chain([&mut self.second]) {
            if matches!(t.view, View::Bin(_)) {
                t.view = View::Bin(files::bin_list(&files::default_bin()).unwrap_or_default());
            }
            if matches!(t.view, View::Folder | View::Bin(_)) {
                t.refresh(hidden, sort, descending);
            }
        }
    }

    fn paste(&mut self, clip: Clip, dest: PathBuf) {
        let label = if clip.cut { "Moving" } else { "Copying" };
        self.start(label, 0, move || {
            if clip.cut {
                let done = files::move_to(&clip.paths, &dest)?;
                Ok(Outcome::Done(format!("Moved {} item(s). Ctrl+Z undoes.", done.len()), Some(Undo::Moved(done))))
            } else {
                let done = files::copy(&clip.paths, &dest)?;
                let made = done.iter().map(|d| d.1.clone()).collect();
                Ok(Outcome::Done(format!("Copied {} item(s). Ctrl+Z undoes.", done.len()), Some(Undo::Created(made))))
            }
        });
    }

    fn delete(&mut self, paths: Vec<PathBuf>) {
        self.start("Moving to bin", 0, move || {
            let ids = files::trash(&paths, &files::default_bin())?;
            // Windows gives no entry for drives without a Recycle Bin, so there is nothing to undo.
            Ok(match ids.len() {
                0 => Outcome::Done("Deleted. That drive has no bin.".into(), None),
                n => Outcome::Done(format!("{n} item(s) moved to the bin. Ctrl+Z undoes."), Some(Undo::Trashed(ids))),
            })
        });
    }

    fn undo(&mut self) {
        if self.job.is_some() {
            return;
        }
        let Some(u) = self.undo.pop() else {
            self.status = "Nothing to undo.".into();
            return;
        };
        self.start("Undoing", 0, move || {
            match u {
                Undo::Moved(pairs) => {
                    for (from, to) in pairs.iter().rev() {
                        files::move_back(to, from)?;
                    }
                }
                Undo::Trashed(ids) => {
                    files::restore(&files::default_bin(), &ids)?;
                }
                // Copies and new folders go to the bin, never straight to deletion.
                Undo::Created(paths) => {
                    files::trash(&paths, &files::default_bin())?;
                }
            }
            Ok(Outcome::Done("Undone.".into(), None))
        });
    }

    /// The other pane's folder, when it can receive files.
    fn across(&self, from: usize) -> Option<PathBuf> {
        let other = self.pane(1 - from);
        (self.dual && matches!(other.view, View::Folder)).then(|| other.folder.clone())
    }

    /// The single selected file or folder, for the preview pane.
    fn previewed(&self) -> Option<preview::Key> {
        match self.selection().as_slice() {
            [row] if matches!(self.tab().view, View::Folder | View::Search { .. } | View::Space(_)) => Some((PathBuf::from(&row.key), row.mtime, row.size)),
            _ => None,
        }
    }

    /// Follow a drag: drop on the other pane, or hand over to the system once outside.
    fn drag_step(&mut self, ctx: &egui::Context) {
        if let Some(done) = &self.outgoing {
            match done.try_recv() {
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(100)),
                result => {
                    if let Ok(Err(e)) = result {
                        self.status = format!("could not drag out: {e}");
                    }
                    self.outgoing = None;
                    self.ignore_drops_until = Some(Instant::now() + Duration::from_millis(1500));
                    self.reload();
                }
            }
        }
        let Some((from, paths)) = self.drag.clone() else { return };
        let (position, released, copy) = ctx.input(|i| (i.pointer.latest_pos(), i.pointer.primary_released(), i.modifiers.command));
        let outside = position.is_none_or(|p| !ctx.content_rect().contains(p));
        if released {
            self.drag = None;
            let over_other = position.zip(self.pane_rects[1 - from]).is_some_and(|(p, r)| r.contains(p));
            if let (true, Some(dest)) = (over_other, self.across(from)) {
                self.paste(Clip { paths, cut: !copy }, dest);
            }
        } else if outside {
            self.drag = None;
            let (tx, rx) = mpsc::channel();
            self.outgoing = Some(rx);
            // Windows needs the drag on the window's own thread; X11 must not block it.
            #[cfg(windows)]
            let _ = tx.send(dragout::drag(&paths));
            #[cfg(not(windows))]
            std::thread::spawn(move || tx.send(dragout::drag(&paths)));
            ctx.request_repaint();
        } else {
            self.status = format!("Dragging {} item(s). Drop outside the window, or on the other pane (Ctrl copies).", paths.len());
        }
    }

    fn dialog(&mut self, ask: Ask) {
        let mut form = Form {
            ask,
            sources: Vec::new(),
            patterns: Vec::new(),
            name: String::new(),
            dest: String::new(),
            password: String::new(),
            confirm: String::new(),
            text: String::new(),
            format: "7z",
            level: 6,
            volume: String::new(),
            exclude: String::new(),
            recovery: false,
            existing: Existing::Rename,
        };
        if ask == Ask::Add {
            form.sources = self.selected_paths();
            if form.sources.is_empty() {
                self.status = "Select files or folders to compress first.".into();
                return;
            }
            self.add_dialog(form);
            return;
        }
        form.sources = self.targets();
        let Some(first) = form.sources.first().cloned() else {
            self.status = "Select or open an archive first.".into();
            return;
        };
        form.dest = first.parent().unwrap_or(Path::new(".")).display().to_string();
        form.name = stem(&first);
        if matches!(self.tab().view, View::Archive { .. }) && ask == Ask::Extract {
            form.patterns = self.selection().into_iter().map(|r| r.key).collect();
        }
        self.form = Some(form);
    }

    fn add_dialog(&mut self, mut form: Form) {
        let Some(first) = form.sources.first() else { return };
        form.dest = first.parent().unwrap_or(&self.tab().folder).display().to_string();
        form.name = if form.sources.len() == 1 { file_name(first) } else { "archive".into() };
        self.form = Some(form);
    }

    fn submit(&mut self, f: Form) {
        let first = f.sources.first().cloned().unwrap_or_default();
        match f.ask {
            Ask::Add => self.start("Compressing", 0, move || {
                if password(&f.password).is_some() && f.password != f.confirm {
                    return bad("the two passwords are different");
                }
                let out = Path::new(&f.dest).join(format!("{}.{}", f.name, f.format));
                let options = CreateOptions {
                    level: f.level,
                    password: password(&f.password).map(str::to_string),
                    volume: volume_size(&f.volume)?,
                    exclude: f.exclude.split(';').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect(),
                    ..Default::default()
                };
                let report = archive::create(&out, &f.sources, &options)?;
                let mut text = format!("{}\n{}", out.display(), summary(&report));
                if f.recovery {
                    if options.volume.is_none() {
                        recovery::protect(&out, 10)?;
                    } else {
                        for n in 1.. {
                            let part = PathBuf::from(format!("{}.{n:03}", out.display()));
                            if !part.exists() {
                                break;
                            }
                            recovery::protect(&part, 10)?;
                        }
                    }
                    text.push_str("\nRecovery record added.");
                }
                Ok(Outcome::Message("Compressed".into(), text))
            }),
            Ask::Extract => {
                // Sizes are known when the archive is already open, so show a percentage.
                let total = match &self.tab().view {
                    View::Archive { entries, .. } if f.patterns.is_empty() => entries.iter().map(|e| e.size).sum(),
                    _ => 0,
                };
                self.start("Extracting", total, move || {
                    let mut text = String::new();
                    for source in &f.sources {
                        let dest = PathBuf::from(&f.dest);
                        let options = ExtractOptions { dest: dest.clone(), patterns: f.patterns.clone(), existing: f.existing, max_bytes: 64 << 30 };
                        let report = archive::extract(source, password(&f.password), &options)?;
                        text.push_str(&format!("{} to {}\n{}\n\n", file_name(source), dest.display(), summary(&report)));
                    }
                    Ok(Outcome::Message("Extracted".into(), text))
                })
            }
            Ask::Test => self.start("Testing", 0, move || {
                let mut text = String::new();
                for source in &f.sources {
                    text.push_str(&format!("{}\n{}\n\n", source.display(), summary(&archive::test(source, password(&f.password))?)));
                }
                Ok(Outcome::Message("Test results".into(), text))
            }),
            Ask::Search => self.start("Searching", 0, move || {
                let (hits, report) = archive::search(&first, password(&f.password), &f.text)?;
                Ok(Outcome::Message(format!("{} file(s) contain \"{}\"", hits.len(), f.text), format!("{}\n\n{}", hits.join("\n"), if report.failed.is_empty() { String::new() } else { summary(&report) })))
            }),
            Ask::Duplicates => self.start("Finding duplicates", 0, move || {
                let groups = archive::duplicates(&first, password(&f.password))?;
                let text: Vec<String> = groups.iter().map(|(size, names)| format!("{}:\n  {}", human(*size), names.join("\n  "))).collect();
                Ok(Outcome::Message(format!("{} group(s) of identical files", groups.len()), text.join("\n")))
            }),
            Ask::Verify => self.start("Verifying", 0, move || {
                let report = archive::verify(&first, password(&f.password), Path::new(&f.dest))?;
                Ok(Outcome::Message("Verification".into(), summary(&report)))
            }),
            Ask::Convert => self.start("Converting", 0, move || {
                let out = Path::new(&f.dest).join(format!("{}.{}", f.name, f.format));
                let options = CreateOptions { password: password(&f.password).filter(|_| f.format == "zip").map(str::to_string), ..Default::default() };
                let report = archive::convert(&first, password(&f.password), &out, &options)?;
                Ok(Outcome::Message("Converted".into(), format!("{}\n{}", out.display(), summary(&report))))
            }),
        }
    }

    /// Open a document from inside an archive in its usual program.
    fn view_entry(&mut self, path: PathBuf, row: Row) {
        const SAFE: [&str; 19] = ["txt", "md", "log", "csv", "json", "xml", "ini", "toml", "yaml", "png", "jpg", "jpeg", "gif", "bmp", "webp", "pdf", "mp3", "wav", "mp4"];
        let ext = row.name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        if !SAFE.contains(&ext.as_str()) {
            self.status = "For safety this file type is not opened directly. Extract it first.".into();
            return;
        }
        let mut r = [0u8; 8];
        if crypto::random(&mut r).is_err() || self.job.is_some() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("ferrofiles-{:016x}", u64::from_le_bytes(r)));
        if let Err(e) = std::fs::create_dir(&dir) {
            self.status = e.to_string();
            return;
        }
        #[cfg(unix)]
        let _ = std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
        self.temp_dirs.push(dir.clone());
        self.start("Opening file", row.size, move || {
            let options = ExtractOptions { dest: dir.clone(), patterns: vec![row.key.clone()], existing: Existing::Rename, max_bytes: 4 << 30 };
            let report = archive::extract(&path, None, &options)?;
            match archive::safe_path(&row.key).map(|p| dir.join(p)).filter(|p| p.is_file()) {
                Some(file) => {
                    system::open(&file)?;
                    Ok(Outcome::Done("Opened a temporary copy; changes are not saved into the archive.".into(), None))
                }
                None => bad(format!("could not open it (encrypted files must be extracted first)\n{}", summary(&report))),
            }
        });
    }

    /// Returns true when the dialog should be submitted, false when cancelled.
    fn form_window(ctx: &egui::Context, f: &mut Form) -> Option<bool> {
        let mut answer = None;
        let title = match f.ask {
            Ask::Add => "Add to archive",
            Ask::Extract => "Extract",
            Ask::Test => "Test",
            Ask::Search => "Search inside files",
            Ask::Duplicates => "Find duplicates",
            Ask::Verify => "Verify against folder",
            Ask::Convert => "Convert",
        };
        egui::Window::new(title).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.set_min_width(440.0);
            ui.label(match f.sources.len() {
                1 => file_name(&f.sources[0]),
                n => format!("{n} items"),
            });
            if !f.patterns.is_empty() {
                ui.label(format!("Only the {} selected item(s)", f.patterns.len()));
            }
            if matches!(f.ask, Ask::Add | Ask::Convert) {
                ui.horizontal(|ui| {
                    ui.label("Name");
                    ui.text_edit_singleline(&mut f.name);
                });
                ui.horizontal(|ui| {
                    ui.label("Format");
                    for fmt in ["7z", "fzs", "fzx", "zip", "tar.gz", "tar"] {
                        ui.radio_value(&mut f.format, fmt, fmt);
                    }
                });
            }
            if matches!(f.ask, Ask::Add | Ask::Convert | Ask::Extract | Ask::Verify) {
                ui.horizontal(|ui| {
                    ui.label("Folder");
                    ui.text_edit_singleline(&mut f.dest);
                    if ui.button("Browse…").clicked() {
                        if let Some(p) = rfd::FileDialog::new().set_directory(&f.dest).pick_folder() {
                            f.dest = p.display().to_string();
                        }
                    }
                });
            }
            if f.ask == Ask::Search {
                ui.horizontal(|ui| {
                    ui.label("Text");
                    ui.text_edit_singleline(&mut f.text);
                });
            }
            if f.ask != Ask::Add || f.format == "zip" {
                ui.horizontal(|ui| {
                    ui.label("Password");
                    ui.add(egui::TextEdit::singleline(&mut f.password).password(true).hint_text("optional"));
                });
            }
            if f.ask == Ask::Add {
                ui.weak(match f.format {
                    "fzs" => "Fastest, and smaller than zip. Only FerroFiles can open it.",
                    "fzx" => "Smallest files, but very slow and only FerroFiles can open them.",
                    "zip" => "Opens everywhere and supports passwords.",
                    _ => "7z is a good balance of size and speed. Choose zip for a password.",
                });
                if f.format == "zip" && !f.password.is_empty() {
                    ui.horizontal(|ui| {
                        ui.label("Repeat password");
                        ui.add(egui::TextEdit::singleline(&mut f.confirm).password(true));
                    });
                }
                ui.horizontal(|ui| {
                    ui.label("Compression");
                    for (level, name) in [(0, "Store"), (1, "Fast"), (6, "Normal"), (9, "Best")] {
                        ui.radio_value(&mut f.level, level, name);
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Split into");
                    ui.add(egui::TextEdit::singleline(&mut f.volume).hint_text("e.g. 100m"));
                });
                ui.horizontal(|ui| {
                    ui.label("Leave out");
                    ui.add(egui::TextEdit::singleline(&mut f.exclude).hint_text("e.g. *.tmp; cache"));
                });
                ui.checkbox(&mut f.recovery, "Add recovery record (10%)");
            }
            if f.ask == Ask::Extract {
                ui.horizontal(|ui| {
                    ui.label("Existing files");
                    ui.radio_value(&mut f.existing, Existing::Rename, "Keep both");
                    ui.radio_value(&mut f.existing, Existing::Overwrite, "Replace");
                    ui.radio_value(&mut f.existing, Existing::Skip, "Skip");
                });
            }
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("OK").clicked() {
                    answer = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    answer = Some(false);
                }
            });
        });
        answer
    }

    fn activate(&mut self, i: usize) {
        let Some(row) = self.tab().rows.get(i).cloned() else { return };
        let archive_view = match &self.tab().view {
            View::Archive { path, .. } => Some(path.clone()),
            _ => None,
        };
        if let Some(path) = archive_view {
            if row.dir {
                if let View::Archive { inside, .. } = &mut self.tab_mut().view {
                    *inside = format!("{}/", row.key);
                }
                self.tab_mut().filter.clear();
                self.tab_mut().selected.clear();
                self.refresh();
            } else {
                self.view_entry(path, row);
            }
            return;
        }
        if matches!(self.tab().view, View::Bin(_)) {
            self.status = "Use Restore to bring this back.".into();
            return;
        }
        let path = PathBuf::from(&row.key);
        if row.dir {
            self.go(path, true);
        } else if is_archive(&file_name(&path)) && !path.extension().is_some_and(|e| e == "apk" || e == "jar") {
            self.open_archive(path);
        } else if let Err(e) = system::open(&path) {
            self.status = e.to_string();
        }
    }

    fn up(&mut self) {
        match &self.tab().view {
            View::Archive { inside, .. } if !inside.is_empty() => {
                if let View::Archive { inside, .. } = &mut self.tab_mut().view {
                    let trimmed = inside.trim_end_matches('/');
                    *inside = trimmed.rfind('/').map_or(String::new(), |i| trimmed[..=i].to_string());
                }
                self.refresh();
            }
            View::Folder => {
                if let Some(p) = self.tab().folder.parent() {
                    let p = p.to_path_buf();
                    self.go(p, true);
                }
            }
            // Leave an archive, search, space or bin view.
            _ => self.show(View::Folder),
        }
    }

    fn perform(&mut self, action: Action) {
        match action {
            Action::Back => {
                if !self.in_folder() {
                    self.show(View::Folder);
                } else if let Some(p) = self.tab_mut().back.pop() {
                    let from = self.tab().folder.clone();
                    self.tab_mut().forward.push(from);
                    self.go(p, false);
                }
            }
            Action::Forward => {
                if let Some(p) = self.tab_mut().forward.pop() {
                    let from = self.tab().folder.clone();
                    self.tab_mut().back.push(from);
                    self.go(p, false);
                }
            }
            Action::Up => self.up(),
            Action::Go(p) => self.go(p, true),
            Action::Refresh => self.reload(),
            Action::Activate(i) => self.activate(i),
            Action::Click(i, m) => {
                let t = self.tab_mut();
                let Some(key) = t.rows.get(i).map(|r| r.key.clone()) else { return };
                t.cursor = i;
                if m.shift {
                    let (a, b) = (t.anchor.min(i), t.anchor.max(i));
                    t.selected = t.rows.iter().skip(a).take(b - a + 1).map(|r| r.key.clone()).collect();
                    return;
                }
                if m.command {
                    if !t.selected.remove(&key) {
                        t.selected.insert(key);
                    }
                } else {
                    t.selected = HashSet::from([key]);
                }
                t.anchor = i;
            }
            Action::Context(i) => {
                // Right-clicking outside the selection selects just that row.
                let t = self.tab_mut();
                if let Some(key) = t.rows.get(i).map(|r| r.key.clone()) {
                    if !t.selected.contains(&key) {
                        t.selected = HashSet::from([key]);
                        t.cursor = i;
                        t.anchor = i;
                    }
                }
            }
            Action::Move(step, extend) => {
                let t = self.tab_mut();
                if t.rows.is_empty() {
                    return;
                }
                let at = if t.selected.is_empty() { 0 } else { (t.cursor as isize + step).clamp(0, t.rows.len() as isize - 1) as usize };
                t.cursor = at;
                if extend {
                    let (a, b) = (t.anchor.min(at), t.anchor.max(at));
                    t.selected = t.rows.iter().skip(a).take(b - a + 1).map(|r| r.key.clone()).collect();
                } else {
                    t.anchor = at;
                    t.selected = t.rows.get(at).map(|r| r.key.clone()).into_iter().collect();
                }
                self.scroll_to = Some(at);
            }
            Action::Sort(s) => {
                self.descending = self.sort == s && !self.descending;
                self.sort = s;
                self.reload();
            }
            Action::NewTab => {
                self.side = 0;
                let folder = self.tab().folder.clone();
                self.tabs.push(Tab::new(folder));
                self.current = self.tabs.len() - 1;
                self.refresh();
            }
            Action::CloseTab(i) => {
                self.side = 0;
                if self.tabs.len() > 1 && i < self.tabs.len() {
                    self.tabs.remove(i);
                    self.current = self.current.min(self.tabs.len() - 1);
                }
            }
            Action::SelectTab(i) => {
                self.side = 0;
                self.current = i;
                if self.in_folder() {
                    self.refresh();
                }
            }
            Action::ToggleHidden => {
                self.hidden = !self.hidden;
                self.save();
                self.reload();
            }
            Action::SelectAll => {
                let t = self.tab_mut();
                t.selected = t.rows.iter().map(|r| r.key.clone()).collect();
            }
            Action::Copy | Action::Cut => {
                let paths = self.selected_paths();
                if !paths.is_empty() {
                    let cut = matches!(action, Action::Cut);
                    self.status = format!("{} item(s) ready to {}. Ctrl+V pastes.", paths.len(), if cut { "move" } else { "copy" });
                    self.clip = Some(Clip { paths, cut });
                }
            }
            Action::Paste => {
                if let (Some(clip), true) = (self.clip.clone(), self.in_folder()) {
                    let dest = self.tab().folder.clone();
                    if clip.cut && self.job.is_none() {
                        self.clip = None;
                    }
                    self.paste(clip, dest);
                }
            }
            Action::Delete => {
                let paths = self.selected_paths();
                if !paths.is_empty() {
                    self.delete(paths);
                }
            }
            Action::DeleteForever => {
                let paths = self.selected_paths();
                if !paths.is_empty() {
                    self.prompt = Some(Prompt::Delete(paths));
                }
            }
            Action::Rename => {
                if let [p] = self.selected_paths().as_slice() {
                    self.prompt = Some(Prompt::Rename(p.clone(), file_name(p)));
                } else {
                    self.status = "Select one item to rename.".into();
                }
            }
            Action::NewFolder => {
                if self.in_folder() {
                    self.prompt = Some(Prompt::NewFolder("New folder".into()));
                }
            }
            Action::Undo => self.undo(),
            Action::Dialog(ask) => self.dialog(ask),
            Action::ExtractHere => {
                let targets = self.targets();
                if targets.is_empty() {
                    self.status = "Select an archive first.".into();
                    return;
                }
                self.start("Extracting", 0, move || {
                    let mut text = String::new();
                    for source in &targets {
                        let dest = source.parent().unwrap_or(Path::new(".")).to_path_buf();
                        let options = ExtractOptions { dest, patterns: Vec::new(), existing: Existing::Rename, max_bytes: 64 << 30 };
                        text.push_str(&format!("{}: {}\n", file_name(source), summary(&archive::extract(source, None, &options)?)));
                    }
                    Ok(Outcome::Message("Extracted".into(), text))
                });
            }
            Action::Protect | Action::Repair | Action::Hash => {
                let chosen: Vec<PathBuf> = match &self.tab().view {
                    View::Archive { path, .. } => vec![path.clone()],
                    _ => self.selected_paths().into_iter().filter(|p| p.is_file()).collect(),
                };
                if chosen.is_empty() {
                    self.status = "Select a file first.".into();
                    return;
                }
                match action {
                    Action::Protect => self.start("Adding recovery records", 0, move || {
                        let mut text = String::new();
                        for f in &chosen {
                            text.push_str(&format!("wrote {}\n", recovery::protect(f, 10)?.display()));
                        }
                        Ok(Outcome::Message("Recovery".into(), text))
                    }),
                    Action::Repair => self.start("Repairing", 0, move || {
                        let mut text = String::new();
                        for f in &chosen {
                            let f = if f.extension().is_some_and(|e| e == "fzr") { f.with_extension("") } else { f.clone() };
                            let fixed = PathBuf::from(format!("{}.repaired", f.display()));
                            match recovery::repair(&f, &fixed)? {
                                0 => text.push_str(&format!("{}: no damage\n", f.display())),
                                n => text.push_str(&format!("repaired {n} block(s): {}\n", fixed.display())),
                            }
                        }
                        Ok(Outcome::Message("Repair".into(), text))
                    }),
                    _ => self.start("Hashing", 0, move || {
                        let mut text = String::new();
                        for f in &chosen {
                            text.push_str(&format!("{}  {}\n", archive::hash_file(f)?, file_name(f)));
                        }
                        Ok(Outcome::Message("SHA-256".into(), text))
                    }),
                }
            }
            Action::DeepSearch => {
                let (folder, query, hidden) = (self.tab().folder.clone(), self.tab().filter.clone(), self.hidden);
                if query.is_empty() {
                    self.status = "Type a name in the filter box, then search.".into();
                    self.focus_filter = true;
                    return;
                }
                self.start("Searching", 0, move || {
                    let items = files::search(&folder, &query, hidden, 5000)?;
                    Ok(Outcome::Show(folder, View::Search { query, items }))
                });
            }
            Action::Space => {
                let folder = self.tab().folder.clone();
                self.start("Measuring folders", 0, move || {
                    let items = files::sizes(&folder)?;
                    Ok(Outcome::Show(folder, View::Space(items)))
                });
            }
            Action::ShowBin => {
                let items = files::bin_list(&files::default_bin()).unwrap_or_default();
                self.show(View::Bin(items));
            }
            Action::Restore => {
                let names: Vec<String> = self.selection().into_iter().map(|r| r.key).collect();
                if !names.is_empty() {
                    self.start("Restoring", 0, move || {
                        let back = files::restore(&files::default_bin(), &names)?;
                        Ok(Outcome::Done(format!("Restored {} item(s).", back.len()), None))
                    });
                }
            }
            Action::EmptyBin => self.prompt = Some(Prompt::EmptyBin),
            Action::Bookmark => {
                let folder = self.tab().folder.clone();
                if !self.bookmarks.contains(&folder) {
                    self.bookmarks.push(folder);
                    self.save();
                }
            }
            Action::Unbookmark(p) => {
                self.bookmarks.retain(|b| b != &p);
                self.save();
            }
            Action::Terminal => {
                let folder = self.tab().folder.clone();
                let program = if cfg!(windows) { "cmd" } else { "x-terminal-emulator" };
                let mut c = std::process::Command::new(program);
                c.current_dir(folder);
                #[cfg(windows)]
                std::os::windows::process::CommandExt::creation_flags(&mut c, 0x10); // its own console
                if let Err(e) = c.spawn() {
                    self.status = format!("could not start a terminal: {e}");
                }
            }
            Action::CopyPath => {}
            Action::Integrate(install) => {
                self.message = Some(match system::integrate(install) {
                    Ok(t) => ("System integration".into(), t),
                    Err(e) => ("System integration failed".into(), e.to_string()),
                });
            }
            Action::FocusFilter => self.focus_filter = true,
            Action::FocusLocation => self.focus_location = true,
            Action::ToggleDual => {
                self.dual = !self.dual;
                self.side = 0;
                self.pane_rects = [None; 2];
                self.save();
                self.reload();
            }
            Action::TogglePreview => {
                self.preview_on = !self.preview_on;
                self.save();
            }
            Action::SwitchPane => {
                if self.dual {
                    self.side = 1 - self.side;
                }
            }
            Action::CopyAcross | Action::MoveAcross => {
                let paths = self.selected_paths();
                match self.across(self.side) {
                    Some(dest) if !paths.is_empty() => self.paste(Clip { paths, cut: matches!(action, Action::MoveAcross) }, dest),
                    _ => self.status = "Select items, and open a folder in the other pane.".into(),
                }
            }
            Action::DragStart(i) => {
                let t = self.tab_mut();
                let Some(key) = t.rows.get(i).map(|r| r.key.clone()) else { return };
                if !t.selected.contains(&key) {
                    t.selected = HashSet::from([key]);
                    t.cursor = i;
                    t.anchor = i;
                }
                let paths = self.selected_paths();
                if !paths.is_empty() && self.outgoing.is_none() {
                    self.drag = Some((self.side, paths));
                }
            }
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        ui.horizontal_wrapped(|ui| {
            for (i, t) in self.tabs.iter().enumerate() {
                let tab = ui.selectable_label(i == self.current, t.title());
                if tab.clicked() {
                    *action = Some(Action::SelectTab(i));
                }
                if self.tabs.len() > 1 && ui.button("x").clicked() {
                    *action = Some(Action::CloseTab(i));
                }
            }
            if ui.button("+").clicked() {
                *action = Some(Action::NewTab);
            }
        });
        ui.horizontal(|ui| {
            for (label, a) in [("⬅", Action::Back), ("➡", Action::Forward), ("⬆", Action::Up), ("⟳", Action::Refresh)] {
                if ui.button(label).clicked() {
                    *action = Some(a);
                }
            }
            let editable = self.in_folder();
            let width = (ui.available_width() - 340.0).max(200.0);
            let location = egui::TextEdit::singleline(&mut self.tab_mut().location).desired_width(width);
            let response = ui.add_enabled(editable, location);
            if self.focus_location {
                response.request_focus();
                self.focus_location = false;
            }
            if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                *action = Some(Action::Go(PathBuf::from(&self.tab().location)));
            }
            let filter = egui::TextEdit::singleline(&mut self.tab_mut().filter).hint_text("Filter or search").desired_width(180.0);
            let response = ui.add(filter);
            if self.focus_filter {
                response.request_focus();
                self.focus_filter = false;
            }
            if response.changed() {
                self.refresh();
            }
            let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button("Search all").clicked() || enter {
                *action = Some(Action::DeepSearch);
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui.selectable_label(self.dual, "Dual pane (F4)").clicked() {
                *action = Some(Action::ToggleDual);
            }
            if ui.selectable_label(self.preview_on, "Preview (F3)").clicked() {
                *action = Some(Action::TogglePreview);
            }
            if self.dual {
                for (label, a) in [("Copy to other (F7)", Action::CopyAcross), ("Move to other (F8)", Action::MoveAcross)] {
                    if ui.button(label).clicked() {
                        *action = Some(a);
                    }
                }
            }
            ui.separator();
            if matches!(self.tab().view, View::Bin(_)) {
                if ui.button("Restore").clicked() {
                    *action = Some(Action::Restore);
                }
                if ui.button("Empty bin").clicked() {
                    *action = Some(Action::EmptyBin);
                }
                return;
            }
            for (label, a) in [("New folder", Action::NewFolder), ("Copy", Action::Copy), ("Cut", Action::Cut), ("Paste", Action::Paste), ("Rename", Action::Rename), ("Delete", Action::Delete)] {
                if ui.button(label).clicked() {
                    *action = Some(a);
                }
            }
            ui.separator();
            for (label, a) in [("📦 Compress", Action::Dialog(Ask::Add)), ("📤 Extract here", Action::ExtractHere), ("Extract to…", Action::Dialog(Ask::Extract))] {
                if ui.button(label).clicked() {
                    *action = Some(a);
                }
            }
            ui.menu_button("More", |ui| {
                let items = [
                    ("Test archive…", Action::Dialog(Ask::Test)),
                    ("Search inside archive…", Action::Dialog(Ask::Search)),
                    ("Duplicates in archive…", Action::Dialog(Ask::Duplicates)),
                    ("Verify archive…", Action::Dialog(Ask::Verify)),
                    ("Convert archive…", Action::Dialog(Ask::Convert)),
                    ("Add recovery record", Action::Protect),
                    ("Repair", Action::Repair),
                    ("SHA-256", Action::Hash),
                    ("What is using space?", Action::Space),
                    ("Bookmark this folder", Action::Bookmark),
                    ("Open terminal here", Action::Terminal),
                    ("Show or hide hidden files (Ctrl+H)", Action::ToggleHidden),
                    ("Undo (Ctrl+Z)", Action::Undo),
                    ("Add to system menu", Action::Integrate(true)),
                    ("Remove from system menu", Action::Integrate(false)),
                ];
                for (label, a) in items {
                    if ui.button(label).clicked() {
                        *action = Some(a);
                        ui.close();
                    }
                }
            });
        });
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for (name, path) in &self.places {
                if ui.selectable_label(self.tab().folder == *path, name.as_str()).clicked() {
                    *action = Some(Action::Go(path.clone()));
                }
            }
            if ui.selectable_label(matches!(self.tab().view, View::Bin(_)), "Bin").clicked() {
                *action = Some(Action::ShowBin);
            }
            ui.separator();
            ui.weak("Bookmarks");
            for b in &self.bookmarks {
                let response = ui.selectable_label(self.tab().folder == *b, file_name(b));
                if response.clicked() {
                    *action = Some(Action::Go(b.clone()));
                }
                response.context_menu(|ui| {
                    if ui.button("Remove bookmark").clicked() {
                        *action = Some(Action::Unbookmark(b.clone()));
                        ui.close();
                    }
                });
            }
        });
    }

    fn file_list(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>, side: usize) {
        if self.dual {
            let t = self.pane(side);
            let title = match t.view {
                View::Folder => t.folder.display().to_string(),
                _ => t.title(),
            };
            let _ = ui.selectable_label(side == self.side, title);
        }
        ui.horizontal(|ui| {
            for (label, s) in [("Name", Sort::Name), ("Size", Sort::Size), ("Modified", Sort::Date), ("Type", Sort::Type)] {
                if ui.selectable_label(self.sort == s, label).clicked() {
                    *action = Some(Action::Sort(s));
                }
            }
        });
        ui.separator();
        let height = ui.spacing().interact_size.y;
        let step = height + ui.spacing().item_spacing.y;
        let mut area = egui::ScrollArea::vertical().id_salt(side).auto_shrink(false);
        if let Some(i) = self.scroll_to.take_if(|_| side == self.side) {
            area = area.vertical_scroll_offset(i.saturating_sub(8) as f32 * step);
        }
        let t = self.pane(side);
        area.show_rows(ui, height, t.rows.len(), |ui, range| {
            for i in range {
                let row = &t.rows[i];
                ui.horizontal(|ui| {
                    let icon = if row.dir { "📁" } else if is_archive(&row.name) { "📦" } else { "📄" };
                    let response = ui.selectable_label(t.selected.contains(&row.key), format!("{icon} {}", row.name)).interact(egui::Sense::click_and_drag());
                    if response.drag_started() {
                        *action = Some(Action::DragStart(i));
                    } else if response.double_clicked() {
                        *action = Some(Action::Activate(i));
                    } else if response.clicked() {
                        *action = Some(Action::Click(i, ui.input(|x| x.modifiers)));
                    } else if response.secondary_clicked() {
                        *action = Some(Action::Context(i));
                    }
                    response.context_menu(|ui| {
                        let items = [
                            ("Open", Action::Activate(i)),
                            ("Copy", Action::Copy),
                            ("Cut", Action::Cut),
                            ("Paste", Action::Paste),
                            ("Copy path", Action::CopyPath),
                            ("Rename (F2)", Action::Rename),
                            ("Move to bin (Del)", Action::Delete),
                            ("Delete permanently…", Action::DeleteForever),
                            ("Compress…", Action::Dialog(Ask::Add)),
                            ("Extract here", Action::ExtractHere),
                        ];
                        for (label, a) in items {
                            if ui.button(label).clicked() {
                                if matches!(a, Action::CopyPath) {
                                    ui.copy_text(row.key.clone());
                                }
                                *action = Some(a);
                                ui.close();
                            }
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if row.mtime > 0 {
                            let (y, m, d, h, min, _) = civil(row.mtime);
                            ui.weak(format!("{y}-{m:02}-{d:02} {h:02}:{min:02}"));
                        }
                        if !row.dir || row.size > 0 {
                            ui.label(human(row.size));
                        }
                    });
                });
            }
        });
    }

    fn shortcuts(&mut self, ui: &egui::Ui, action: &mut Option<Action>) {
        let found = ui.input(|i| {
            use egui::{Event, Key};
            // The toolkit turns Ctrl+C, X and V into clipboard events.
            for e in &i.events {
                match e {
                    Event::Copy => return Some(Action::Copy),
                    Event::Cut => return Some(Action::Cut),
                    Event::Paste(_) => return Some(Action::Paste),
                    _ => {}
                }
            }
            let (ctrl, shift) = (i.modifiers.command, i.modifiers.shift);
            let pressed = |k| i.key_pressed(k);
            Some(match () {
                _ if pressed(Key::ArrowDown) => Action::Move(1, shift),
                _ if pressed(Key::ArrowUp) => Action::Move(-1, shift),
                _ if pressed(Key::PageDown) => Action::Move(20, shift),
                _ if pressed(Key::PageUp) => Action::Move(-20, shift),
                _ if pressed(Key::Enter) => Action::Activate(self.tab().cursor),
                _ if pressed(Key::Backspace) => Action::Up,
                _ if pressed(Key::Delete) && shift => Action::DeleteForever,
                _ if pressed(Key::Delete) => Action::Delete,
                _ if pressed(Key::F2) => Action::Rename,
                _ if pressed(Key::F5) => Action::Refresh,
                _ if ctrl && shift && pressed(Key::N) => Action::NewFolder,
                _ if ctrl && pressed(Key::A) => Action::SelectAll,
                _ if ctrl && pressed(Key::Z) => Action::Undo,
                _ if ctrl && pressed(Key::T) => Action::NewTab,
                _ if ctrl && pressed(Key::W) => Action::CloseTab(self.current),
                _ if ctrl && pressed(Key::F) => Action::FocusFilter,
                _ if ctrl && pressed(Key::L) => Action::FocusLocation,
                _ if ctrl && pressed(Key::H) => Action::ToggleHidden,
                _ if pressed(Key::F3) => Action::TogglePreview,
                _ if pressed(Key::F4) => Action::ToggleDual,
                _ if pressed(Key::F6) => Action::SwitchPane,
                _ if pressed(Key::F7) => Action::CopyAcross,
                _ if pressed(Key::F8) => Action::MoveAcross,
                _ => return None,
            })
        });
        if found.is_some() {
            *action = found;
        }
    }

    fn prompt_window(&mut self, ctx: &egui::Context) {
        let Some(mut prompt) = self.prompt.take() else { return };
        let title = match &prompt {
            Prompt::NewFolder(_) => "New folder",
            Prompt::Rename(..) => "Rename",
            Prompt::Delete(_) => "Delete permanently?",
            Prompt::EmptyBin => "Empty the bin?",
        };
        let mut answer = None;
        egui::Window::new(title).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.set_min_width(360.0);
            match &mut prompt {
                Prompt::NewFolder(name) | Prompt::Rename(_, name) => {
                    let response = ui.text_edit_singleline(name);
                    if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        answer = Some(true);
                    } else if !response.has_focus() {
                        response.request_focus();
                    }
                }
                Prompt::Delete(paths) => {
                    ui.label(format!("{} item(s) will be gone for good.", paths.len()));
                }
                Prompt::EmptyBin => {
                    ui.label("Everything in the bin will be gone for good.");
                }
            }
            ui.horizontal(|ui| {
                if ui.button("OK").clicked() {
                    answer = Some(true);
                }
                if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    answer = Some(false);
                }
            });
        });
        match answer {
            None => self.prompt = Some(prompt),
            Some(false) => {}
            Some(true) => match prompt {
                Prompt::NewFolder(name) => match files::new_folder(&self.tab().folder, &name) {
                    Ok(p) => {
                        self.undo.push(Undo::Created(vec![p]));
                        self.reload();
                    }
                    Err(e) => self.status = e.to_string(),
                },
                Prompt::Rename(path, name) => match files::rename(&path, &name) {
                    Ok(new) => {
                        self.undo.push(Undo::Moved(vec![(path, new)]));
                        self.reload();
                    }
                    Err(e) => self.status = e.to_string(),
                },
                Prompt::Delete(paths) => self.start("Deleting", 0, move || {
                    files::remove(&paths)?;
                    Ok(Outcome::Done("Deleted.".into(), None))
                }),
                Prompt::EmptyBin => self.start("Emptying bin", 0, || {
                    files::empty_bin(&files::default_bin())?;
                    Ok(Outcome::Done("Bin emptied.".into(), None))
                }),
            },
        }
    }

    fn dropped(&mut self, ui: &egui::Ui) {
        let paths: Vec<PathBuf> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        // Files dragged out of this window and back onto it are not new files.
        let own = self.outgoing.is_some() || self.ignore_drops_until.is_some_and(|t| Instant::now() < t);
        if !paths.is_empty() && !own && self.in_folder() {
            let dest = self.tab().folder.clone();
            self.paste(Clip { paths, cut: false }, dest);
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx: egui::Context = egui::Context::clone(ui);
        self.poll();
        let idle = self.form.is_none() && self.prompt.is_none() && self.message.is_none();
        if idle {
            self.dropped(ui);
        }
        let mut action = None;

        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.add_enabled_ui(idle, |ui| self.toolbar(ui, &mut action));
        });
        egui::Panel::bottom("status").show(ui, |ui| {
            // Browsing stays usable while a task runs here.
            if let Some(job) = &self.job {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(job.label.as_str());
                    if ui.button("Cancel").clicked() {
                        job.progress.cancel.store(true, Ordering::Relaxed);
                    }
                    match job.progress.fraction() {
                        Some(f) => {
                            ui.add(egui::ProgressBar::new(f).show_percentage());
                        }
                        None => {
                            ui.label(job.progress.done.load(Ordering::Relaxed).to_string());
                        }
                    }
                });
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            let size: u64 = self.selection().iter().map(|r| r.size).sum();
            let t = self.tab();
            ui.label(if t.selected.is_empty() {
                format!("{} item(s)   {}", t.rows.len(), self.status)
            } else {
                format!("{} selected, {}   {}", t.selected.len(), human(size), self.status)
            });
        });
        egui::Panel::left("places").default_size(160.0).show(ui, |ui| {
            ui.add_enabled_ui(idle, |ui| self.sidebar(ui, &mut action));
        });
        if self.preview_on {
            egui::Panel::right("preview").default_size(320.0).show(ui, |ui| {
                let wanted = self.previewed();
                self.previewer.get_or_insert_with(|| preview::Previewer::new(&ctx)).show(ui, wanted);
            });
        }
        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_enabled_ui(idle, |ui| {
                if !self.dual {
                    self.file_list(ui, &mut action, 0);
                    return;
                }
                ui.columns(2, |columns| {
                    for (side, column) in columns.iter_mut().enumerate() {
                        let rect = column.max_rect();
                        self.pane_rects[side] = Some(rect);
                        // Pressing anywhere in a pane makes it the one in use.
                        if column.input(|i| i.pointer.any_pressed()) && column.rect_contains_pointer(rect) {
                            self.side = side;
                        }
                        self.file_list(column, &mut action, side);
                    }
                });
            });
        });
        if idle {
            self.drag_step(&ctx);
        }

        if idle && action.is_none() && ctx.memory(|m| m.focused().is_none()) {
            self.shortcuts(ui, &mut action);
        }
        if let Some(a) = action {
            // Also put paths on the system clipboard, so that Ctrl+V reaches us.
            if matches!(a, Action::Copy | Action::Cut) {
                let text: Vec<String> = self.selected_paths().iter().map(|p| p.display().to_string()).collect();
                if !text.is_empty() {
                    ctx.copy_text(text.join("\n"));
                }
            }
            self.status.clear();
            self.perform(a);
            ctx.request_repaint();
        }

        self.prompt_window(&ctx);
        if let Some(mut form) = self.form.take() {
            match Self::form_window(&ctx, &mut form) {
                Some(true) => self.submit(form),
                Some(false) => {}
                None => self.form = Some(form),
            }
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        let mut close = false;
        if let Some((title, text)) = &self.message {
            egui::Window::new(title.as_str()).collapsible(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(&ctx, |ui| {
                ui.set_min_width(420.0);
                egui::ScrollArea::both().max_height(320.0).show(ui, |ui| {
                    ui.label(text.as_str());
                });
                if ui.button("Close").clicked() {
                    close = true;
                }
            });
        }
        if close {
            self.message = None;
            ctx.request_repaint();
        }
    }
}

fn main() -> eframe::Result {
    // ferrofiles [PATH] | --extract ARCHIVE | --compress PATH...
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let flag = args.first().and_then(|a| a.to_str()).unwrap_or("").to_string();
    let paths: Vec<PathBuf> = args
        .iter()
        .filter(|a| !a.to_string_lossy().starts_with("--"))
        .map(|a| std::fs::canonicalize(a).map(plain).unwrap_or_else(|_| a.into()))
        .collect();
    let start = paths.first().and_then(|p| if p.is_dir() { Some(p.clone()) } else { p.parent().map(Path::to_path_buf) });
    let mut app = App::new(start.unwrap_or_else(home));
    if let Some(first) = paths.first().cloned() {
        if flag == "--compress" {
            app.tab_mut().selected = paths.iter().map(|p| p.display().to_string()).collect();
            app.dialog(Ask::Add);
        } else if first.is_file() {
            if flag == "--extract" {
                app.tab_mut().selected = HashSet::from([first.display().to_string()]);
                app.dialog(Ask::Extract);
            } else {
                app.open_archive(first);
            }
        }
    }

    // Dragging files in and out works through X11, which Wayland desktops also provide.
    // Set FERROFILES_WAYLAND=1 to use Wayland directly instead.
    let mut wayland = None;
    if cfg!(all(unix, not(target_os = "macos"))) && std::env::var_os("DISPLAY").is_some() && std::env::var_os("FERROFILES_WAYLAND").is_none() {
        wayland = std::env::var_os("WAYLAND_DISPLAY");
        std::env::remove_var("WAYLAND_DISPLAY");
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1100.0, 700.0]).with_min_inner_size([640.0, 420.0]).with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "FerroFiles",
        options,
        Box::new(move |_| {
            // Programs opened from here should still see Wayland.
            if let Some(w) = wayland {
                std::env::set_var("WAYLAND_DISPLAY", w);
            }
            Ok(Box::new(app))
        }),
    )
}

/// Windows canonical paths start with `\\?\`, which other programs dislike.
fn plain(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(s) if !s.starts_with("UNC") => PathBuf::from(s),
        _ => p,
    }
}
