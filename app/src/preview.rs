//! The preview pane. Files are read on a second thread so the window never stalls.
use crate::{file_name, human, is_archive};
use eframe::egui;
use ferrozip::{archive, files};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

/// Which file, and enough to notice that it changed.
pub type Key = (PathBuf, i64, u64);

enum Content {
    Text(String),
    Picture { size: [usize; 2], rgba: Vec<u8>, full: (u32, u32) },
    List(String, Vec<String>),
    Note(String),
}

pub struct Previewer {
    ask: mpsc::Sender<Key>,
    answer: mpsc::Receiver<(Key, Content)>,
    asked: Option<Key>,
    loaded: Option<(Key, Content, Option<egui::TextureHandle>)>,
}

fn picture(path: &Path) -> Result<Content, String> {
    let reader = image::ImageReader::open(path).and_then(|r| r.with_guessed_format()).map_err(|e| e.to_string())?;
    let mut rgba = reader.decode().map_err(|e| e.to_string())?.to_rgba8();
    let full = rgba.dimensions();
    let longest = full.0.max(full.1);
    if longest > 1024 {
        let fit = |v: u32| ((v as u64 * 1024 / longest as u64) as u32).max(1);
        rgba = image::imageops::thumbnail(&rgba, fit(full.0), fit(full.1));
    }
    let size = [rgba.width() as usize, rgba.height() as usize];
    Ok(Content::Picture { size, rgba: rgba.into_raw(), full })
}

fn load(path: &Path) -> Content {
    let Ok(meta) = std::fs::metadata(path) else { return Content::Note("Cannot be read".into()) };
    if meta.is_dir() {
        return match files::list(path, false) {
            Ok(mut items) => {
                files::sort(&mut items, files::Sort::Name, false);
                let title = format!("Folder with {} item(s)", items.len());
                Content::List(title, items.iter().take(500).map(|i| if i.dir { format!("📁 {}", i.name) } else { i.name.clone() }).collect())
            }
            Err(e) => Content::Note(e.to_string()),
        };
    }
    // Reading a pipe or device could block for ever.
    if !meta.is_file() {
        return Content::Note("Special file".into());
    }
    let name = file_name(path).to_lowercase();
    if [".png", ".jpg", ".jpeg", ".gif", ".bmp", ".webp"].iter().any(|e| name.ends_with(e)) {
        return picture(path).unwrap_or_else(Content::Note);
    }
    if is_archive(&name) {
        return match archive::list(path) {
            Ok(entries) => {
                let title = format!("Archive with {} item(s)", entries.len());
                Content::List(title, entries.iter().take(1000).map(|e| format!("{}   {}", e.name, human(e.size))).collect())
            }
            Err(e) => Content::Note(e.to_string()),
        };
    }
    let mut start = Vec::new();
    if let Err(e) = std::fs::File::open(path).and_then(|f| f.take(64 * 1024).read_to_end(&mut start)) {
        return Content::Note(e.to_string());
    }
    if start.contains(&0) {
        Content::Note("No preview for this kind of file. Double-click to open it.".into())
    } else {
        Content::Text(String::from_utf8_lossy(&start).into_owned())
    }
}

impl Previewer {
    pub fn new(ctx: &egui::Context) -> Previewer {
        let (ask, requests) = mpsc::channel::<Key>();
        let (results, answer) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            while let Ok(mut key) = requests.recv() {
                // Only the most recent selection matters.
                while let Ok(newer) = requests.try_recv() {
                    key = newer;
                }
                let content = load(&key.0);
                if results.send((key, content)).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        });
        Previewer { ask, answer, asked: None, loaded: None }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, wanted: Option<Key>) {
        while let Ok((key, content)) = self.answer.try_recv() {
            let texture = match &content {
                Content::Picture { size, rgba, .. } => Some(ui.load_texture("preview", egui::ColorImage::from_rgba_unmultiplied(*size, rgba), egui::TextureOptions::LINEAR)),
                _ => None,
            };
            self.loaded = Some((key, content, texture));
        }
        let Some(wanted) = wanted else {
            ui.weak("Select one file to preview it.");
            return;
        };
        if self.asked.as_ref() != Some(&wanted) {
            let _ = self.ask.send(wanted.clone());
            self.asked = Some(wanted.clone());
        }
        ui.strong(file_name(&wanted.0));
        let Some((_, content, texture)) = self.loaded.as_ref().filter(|l| l.0 == wanted) else {
            ui.spinner();
            return;
        };
        match content {
            Content::Text(text) => {
                egui::ScrollArea::both().id_salt("preview text").auto_shrink(false).show(ui, |ui| {
                    ui.monospace(text.as_str());
                });
            }
            Content::Picture { full, .. } => {
                ui.weak(format!("{} × {} pixels", full.0, full.1));
                if let Some(t) = texture {
                    ui.add(egui::Image::new(t).max_size(ui.available_size()));
                }
            }
            Content::List(title, lines) => {
                ui.weak(title.as_str());
                let height = ui.spacing().interact_size.y;
                egui::ScrollArea::both().id_salt("preview list").auto_shrink(false).show_rows(ui, height, lines.len(), |ui, range| {
                    for line in &lines[range] {
                        ui.label(line.as_str());
                    }
                });
            }
            Content::Note(note) => {
                ui.weak(note.as_str());
            }
        }
    }
}
