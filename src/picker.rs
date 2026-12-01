//! In-app file and folder picker (no GTK or desktop-portal dependency, identical on every OS).
//!
//! A [`Picker`] is a small state machine that draws itself into any [`egui::Ui`] – the program
//! shows it inside a separate dialog window – and reports the user's decision as a
//! [`PickResult`] from [`Picker::show`]. It offers an editable address bar, parent / home
//! buttons, hidden-file toggle, "new folder", single or multiple selection and (Windows) a drive
//! list.
//!
//! The module also exports the painted folder / file icons that the archive browser reuses, since
//! the bundled fonts contain no emoji glyphs.
use crate::i18n::I18n;
use eframe::egui;
use std::path::{Path, PathBuf};

/// What the user may choose.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum PickMode {
    /// Exactly one file.
    File,
    /// Exactly one folder.
    Dir,
    /// Any number of files and folders.
    Multi,
    /// A folder and a new file name typed in the picker (save as); the result is the full path.
    Save,
}
/// Which part of the program asked for the picker, so the answer can be routed back to it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum PickTarget {
    /// "Open archive" in the main window.
    OpenArchive,
    /// Destination folder of the extract dialog.
    ExtractDest,
    /// Files and folders to add in the create dialog.
    CreateItems,
    /// Output folder of the create dialog.
    CreateOutDir,
    /// Files for the checksum window.
    HashDisk,
    /// Where to save the raw text of the benchmark.
    BenchSave,
    /// Files to add to the archive open in the main window.
    ArchiveAdd,
}
/// Outcome reported by [`Picker::show`] once the user has decided.
pub enum PickResult {
    /// The dialog was cancelled.
    Cancel,
    /// A single file or folder was chosen.
    Path(PathBuf),
    /// Several entries chosen, each as `(path, is_dir)`.
    Multi(Vec<(PathBuf, bool)>),
}

/// One row of the folder listing.
struct PEntry {
    name: String,
    full: PathBuf,
    dir: bool,
    size: Option<u64>,
}

/// State of one picker dialog; create with [`Picker::new`], draw with [`Picker::show`] every frame.
pub struct Picker {
    /// Heading shown at the top.
    pub title: String,
    /// Selection mode.
    pub mode: PickMode,
    /// Who asked for the picker; returned to the caller unchanged.
    pub target: PickTarget,
    /// File name being typed in [`PickMode::Save`].
    name: String,
    /// Folder currently listed.
    cur: String,
    /// Text of the editable address bar.
    addr: String,
    /// Sorted listing of `cur` (folders first).
    entries: Vec<PEntry>,
    /// Folder the "up" button leads to; `None` at the root.
    parent: Option<String>,
    /// Show dot-files.
    hidden: bool,
    /// Selection in [`PickMode::Multi`].
    selected: Vec<(PathBuf, bool)>,
    /// Selected file in [`PickMode::File`].
    sel_file: Option<PathBuf>,
    /// Message of the last failed navigation or folder creation.
    error: Option<String>,
    /// Name being typed for a new folder, `None` when that box is closed.
    newname: Option<String>,
    /// Folder to list on the next frame (navigation is deferred so the listing never changes mid-draw).
    to_load: Option<String>,
}

/// Lists the existing drive letters (`C:\`, `D:\` …) on Windows.
#[cfg(windows)]
fn drives() -> Vec<PathBuf> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLogicalDrives() -> u32;
    }
    let mask = unsafe { GetLogicalDrives() };
    (0..26).filter(|i| mask & (1 << i) != 0).map(|i| PathBuf::from(format!("{}:\\", (b'A' + i as u8) as char))).collect()
}

/// Painted folder icon that fits `r` (the bundled fonts have no emoji glyphs).
pub fn paint_folder(p: &egui::Painter, r: egui::Rect) {
    let col = egui::Color32::from_rgb(232, 184, 74);
    let dark = egui::Color32::from_rgb(205, 156, 52);
    let (w, h) = (r.width(), r.height());
    p.rect_filled(egui::Rect::from_min_size(r.min + egui::vec2(0.0, h * 0.06), egui::vec2(w * 0.45, h * 0.3)), h * 0.08, dark);
    p.rect_filled(egui::Rect::from_min_max(r.min + egui::vec2(0.0, h * 0.2), r.max), h * 0.1, col);
}

/// Painted document icon (paper with a folded corner) that fits `r`.
pub fn paint_file(p: &egui::Painter, r: egui::Rect) {
    let paper = egui::Color32::from_rgb(228, 232, 240);
    let edge = egui::Color32::from_rgb(120, 128, 142);
    let fold = egui::Color32::from_rgb(168, 176, 192);
    let (w, h) = (r.width(), r.height());
    let l = r.min.x + w * 0.14;
    let rr = r.max.x - w * 0.14;
    let (t, b) = (r.min.y, r.max.y);
    let c = (rr - l) * 0.36;
    let pts = vec![egui::pos2(l, t), egui::pos2(rr - c, t), egui::pos2(rr, t + c), egui::pos2(rr, b), egui::pos2(l, b)];
    p.add(egui::Shape::convex_polygon(pts, paper, egui::Stroke::new(1.0, edge)));
    p.add(egui::Shape::convex_polygon(vec![egui::pos2(rr - c, t), egui::pos2(rr - c, t + c), egui::pos2(rr, t + c)], fold, egui::Stroke::new(1.0, edge)));
    if h >= 28.0 {
        for k in 0..3 {
            let y = t + h * (0.5 + 0.14 * k as f32);
            p.line_segment([egui::pos2(l + (rr - l) * 0.2, y), egui::pos2(rr - (rr - l) * 0.2, y)], egui::Stroke::new(1.5, fold));
        }
    }
}

/// Small painted icon (folder or file) sized for one row of a list.
pub fn paint_icon(ui: &mut egui::Ui, dir: bool) {
    let (ir, _) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
    if dir {
        paint_folder(ui.painter(), ir.shrink2(egui::vec2(0.0, 1.0)));
    } else {
        paint_file(ui.painter(), ir);
    }
}

/// The user's home folder (`HOME` / `USERPROFILE`), or `/` if unknown.
pub fn home_dir() -> PathBuf {
    let k = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(k).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

impl Picker {
    /// Creates a picker that opens in `start`, or in the home folder if `start` is empty or missing.
    pub fn new(title: String, mode: PickMode, target: PickTarget, start: &str) -> Picker {
        let mut s = start.to_string();
        if s.is_empty() || !Path::new(&s).exists() {
            s = "~".into();
        }
        Picker {
            title,
            mode,
            target,
            name: String::new(),
            cur: String::new(),
            addr: String::new(),
            entries: vec![],
            parent: None,
            hidden: false,
            selected: vec![],
            sel_file: None,
            error: None,
            newname: None,
            to_load: Some(s),
        }
    }

    /// A "save as" picker: opens in `start` with `name` in the file name box.
    pub fn new_save(title: String, target: PickTarget, start: &str, name: &str) -> Picker {
        let mut p = Picker::new(title, PickMode::Save, target, start);
        p.name = name.to_string();
        p
    }

    /// The folder being listed, so the caller can remember it as the next starting point.
    pub fn current_dir(&self) -> &str {
        &self.cur
    }

    /// Lists `raw` (a path, `~` or the Windows pseudo path `@drives`) into `entries`; on failure keeps the old listing and sets `error`.
    fn load(&mut self, raw: &str) {
        self.error = None;
        self.sel_file = None;
        #[cfg(windows)]
        if raw == "@drives" {
            self.cur = String::new();
            self.addr = String::new();
            self.parent = None;
            self.entries = drives().into_iter().map(|d| PEntry { name: d.to_string_lossy().to_string(), full: d, dir: true, size: None }).collect();
            return;
        }
        let mut path = if raw == "~" || raw.is_empty() { home_dir() } else { PathBuf::from(raw) };
        if path.is_file() {
            path = path.parent().map(|p| p.to_path_buf()).unwrap_or(path);
        }
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        #[cfg(windows)]
        let path = PathBuf::from(path.to_string_lossy().trim_start_matches(r"\\?\").to_string());
        let rd = match std::fs::read_dir(&path) {
            Ok(r) => r,
            Err(e) => {
                self.error = Some(e.to_string());
                return;
            }
        };
        let mut v = Vec::new();
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            #[allow(unused_mut)]
            let mut hid = name.starts_with('.');
            let md = e.metadata();
            #[cfg(windows)]
            if let Ok(m) = &md {
                use std::os::windows::fs::MetadataExt;
                if m.file_attributes() & 2 != 0 {
                    hid = true;
                }
            }
            if hid && !self.hidden {
                continue;
            }
            let (dir, size) = match &md {
                Ok(m) => {
                    let d = if m.file_type().is_symlink() { e.path().is_dir() } else { m.is_dir() };
                    (d, if d { None } else { Some(m.len()) })
                }
                Err(_) => (false, None),
            };
            v.push(PEntry { name, full: e.path(), dir, size });
        }
        v.sort_by(|a, b| (!a.dir, a.name.to_lowercase()).cmp(&(!b.dir, b.name.to_lowercase())));
        self.entries = v;
        self.parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => Some(p.to_string_lossy().to_string()),
            _ => {
                if cfg!(windows) { Some("@drives".to_string()) } else { None }
            }
        };
        self.cur = path.to_string_lossy().to_string();
        self.addr = self.cur.clone();
    }

    /// Draws the picker into `ui` and returns `Some` once the user confirmed or cancelled.
    pub fn show(&mut self, ui: &mut egui::Ui, tr: &I18n) -> Option<PickResult> {
        if let Some(p) = self.to_load.take() {
            self.load(&p);
        }
        let mut result: Option<PickResult> = None;
        let mut goto: Option<String> = None;
        {
            ui.heading(&self.title);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(self.parent.is_some(), egui::Button::new("..")).on_hover_text(tr.t("pickUp")).clicked() {
                    goto = self.parent.clone();
                }
                if ui.button("~").on_hover_text(tr.t("pickHome")).clicked() {
                    goto = Some("~".into());
                }
                if cfg!(windows) && ui.button(tr.t("drives")).on_hover_text(tr.t("drives")).clicked() {
                    goto = Some("@drives".into());
                }
                let r = ui.add(egui::TextEdit::singleline(&mut self.addr).desired_width(f32::INFINITY));
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    goto = Some(self.addr.clone());
                }
            });
            let mut hid = self.hidden;
            if ui.checkbox(&mut hid, tr.t("showHidden")).changed() {
                self.hidden = hid;
                goto = Some(self.cur.clone());
            }
            if let Some(e) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            let mut rows: Vec<usize> = Vec::new();
            let _ = &mut rows;
            let n = self.entries.len() + usize::from(self.parent.is_some());
            let has_parent = self.parent.is_some();
            let mut toggle: Option<usize> = None;
            let mut pick_file: Option<usize> = None;
            let mut dbl_file: Option<usize> = None;
            egui::ScrollArea::vertical().max_height(320.0).min_scrolled_height(320.0).auto_shrink([false, false]).show_rows(ui, 22.0, n.max(1), |ui, range| {
                if n == 0 {
                    ui.weak(tr.t("emptyFolder"));
                    return;
                }
                for i in range {
                    if has_parent && i == 0 {
                        let mut clicked = false;
                        ui.horizontal(|ui| {
                            paint_icon(ui, true);
                            clicked = ui.selectable_label(false, "..").clicked();
                        });
                        if clicked {
                            goto = self.parent.clone();
                        }
                        continue;
                    }
                    let idx = i - usize::from(has_parent);
                    let e = &self.entries[idx];
                    ui.horizontal(|ui| {
                        if self.mode == PickMode::Multi {
                            let mut on = self.selected.iter().any(|(p, _)| *p == e.full);
                            if ui.checkbox(&mut on, "").changed() {
                                toggle = Some(idx);
                            }
                        }
                        let on = self.sel_file.as_ref() == Some(&e.full);
                        paint_icon(ui, e.dir);
                        let r = ui.selectable_label(on, &e.name);
                        if r.clicked() {
                            if e.dir {
                                goto = Some(e.full.to_string_lossy().to_string());
                            } else if self.mode == PickMode::Multi {
                                toggle = Some(idx);
                            } else if self.mode == PickMode::File {
                                pick_file = Some(idx);
                            } else if self.mode == PickMode::Save {
                                self.name = e.name.clone();
                            }
                        }
                        if r.double_clicked() && !e.dir && self.mode == PickMode::File {
                            dbl_file = Some(idx);
                        }
                        if let Some(s) = e.size {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.weak(crate::core::fmt_size(s));
                            });
                        }
                    });
                }
            });
            if let Some(i) = toggle {
                let e = &self.entries[i];
                if let Some(pos) = self.selected.iter().position(|(p, _)| *p == e.full) {
                    self.selected.remove(pos);
                } else {
                    self.selected.push((e.full.clone(), e.dir));
                }
            }
            if let Some(i) = pick_file {
                self.sel_file = Some(self.entries[i].full.clone());
            }
            if let Some(i) = dbl_file {
                result = Some(PickResult::Path(self.entries[i].full.clone()));
            }
            ui.add_space(6.0);
            if self.newname.is_some() {
                let mut name = self.newname.clone().unwrap_or_default();
                let mut create = false;
                ui.horizontal(|ui| {
                    ui.label(tr.t("newFolderTitle"));
                    ui.add(egui::TextEdit::singleline(&mut name).desired_width(200.0));
                    if ui.button(tr.t("create")).clicked() && crate::core::valid_file_name(&name) {
                        create = true;
                    }
                });
                if create {
                    let p = Path::new(&self.cur).join(name.trim());
                    match std::fs::create_dir(&p) {
                        Ok(_) => goto = Some(p.to_string_lossy().to_string()),
                        Err(e) => self.error = Some(e.to_string()),
                    }
                    self.newname = None;
                } else {
                    self.newname = Some(name);
                }
            }
            if self.mode == PickMode::Save {
                ui.horizontal(|ui| {
                    ui.label(tr.t("fileName"));
                    let r = ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(f32::INFINITY));
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && crate::core::valid_file_name(&self.name) && !self.cur.is_empty() {
                        result = Some(PickResult::Path(Path::new(&self.cur).join(self.name.trim())));
                    }
                });
            }
            ui.horizontal(|ui| {
                if matches!(self.mode, PickMode::Dir | PickMode::Save) && ui.button(tr.t("newFolder")).clicked() {
                    self.newname = Some(String::new());
                }
                if self.mode == PickMode::Multi && !self.selected.is_empty() {
                    ui.weak(tr.tf("selCount", &[&self.selected.len().to_string()]));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    match self.mode {
                        PickMode::Dir => {
                            if ui.add_enabled(!self.cur.is_empty(), egui::Button::new(tr.t("selectFolder"))).clicked() {
                                result = Some(PickResult::Path(PathBuf::from(&self.cur)));
                            }
                        }
                        PickMode::Save => {
                            if ui.add_enabled(!self.cur.is_empty() && crate::core::valid_file_name(&self.name), egui::Button::new(tr.t("btnSave"))).clicked() {
                                result = Some(PickResult::Path(Path::new(&self.cur).join(self.name.trim())));
                            }
                        }
                        PickMode::File => {
                            if ui.add_enabled(self.sel_file.is_some(), egui::Button::new(tr.t("btnOpen"))).clicked() {
                                result = self.sel_file.clone().map(PickResult::Path);
                            }
                        }
                        PickMode::Multi => {
                            if ui.add_enabled(!self.selected.is_empty(), egui::Button::new(tr.t("btnAdd"))).clicked() {
                                result = Some(PickResult::Multi(self.selected.clone()));
                            }
                        }
                    }
                    if ui.button(tr.t("cancel")).clicked() {
                        result = Some(PickResult::Cancel);
                    }
                });
            });
        }
        if let Some(g) = goto {
            self.load(&g);
        }
        result
    }
}
