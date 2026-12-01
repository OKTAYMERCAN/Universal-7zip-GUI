//! The application object `App`: main window, archive tree, start-up, drag and drop, test hooks.
//!
//! This file holds everything that belongs to the **main window** and to the program as a whole.
//! The dialogs themselves (what a `Modal` looks like on screen and what OK does) live in
//! `dialogs.rs`; all talking to 7-Zip lives in `core.rs`.
//!
//! # Overview
//!
//! ```text
//!   main.rs: command line -> Startup ----> App::new
//!                                            |
//!        every frame: App::ui  (eframe::App) |
//!   +----------------------------------------v--------------------------------------+
//!   | poll_open   finished archive listing?  -> arch = Some(Opened)  (or a dialog)   |
//!   | poll_drag   items for a drag-out ready? -> wldnd::start_drag                    |
//!   | handle_drop files dropped on us?        -> pending.push(Modal::Drop ..)         |
//!   | run_script  next test-hook step?                                                |
//!   | toolbar / archive bar / status bar / list view or icon view   (not in batch)    |
//!   | run_modals  draw the dialog stack `modals` (dialogs.rs), absorbing `pending`    |
//!   | drop overlay, batch advance, window title, screenshot hook                      |
//!   +---------------------------------------------------------------------------------+
//! ```
//!
//! # The archive model
//!
//! 7-Zip reports an archive as a flat list of [`Entry`] values with
//! slash-separated paths. `Tree::build` turns it into a [`Tree`]: a vector of [`Node`]s that
//! refer to each other by index. Index 0 is an invisible root folder; folders that 7-Zip did not
//! list explicitly are created on demand, children are sorted (folders first, then by name
//! ignoring case) and every folder gets the total size and file count of everything below it.
//!
//! The open archive is an [`Opened`]: the tree plus the view state. Selection and expansion are
//! sets of node indices, so they survive re-sorting and re-flattening. The list view does not walk
//! the tree while drawing; it draws `Opened::flat`, a flat vector of `(node, depth)` pairs for
//! the currently visible rows. The vector is rebuilt (`Opened::rebuild_flat`) only when
//! `Opened::dirty` is set, which every change of the expanded set does.
//!
//! * **Selection** is the set `Opened::selected`. Plain click selects one row, Ctrl or Cmd click
//!   toggles one, Shift click selects the range between `Opened::anchor` and the clicked row.
//!   The anchor is an index into the visible rows of the current view (the flat list, or the
//!   children of the current folder in the icon view), not a node index. A right click selects
//!   the item under the pointer unless it is already part of the selection.
//!   `Opened::top_selected` reduces the selection to its topmost items (a selected folder already
//!   contains its selected children) and `Opened::sizing` converts it to the item list, byte
//!   total and file count that the Extract, checksum and drag code need.
//! * **Two views** show the same model, chosen by the setting `cfg.view`: the table with an
//!   expandable tree (`table_ui`, `"list"`) and a file-manager style grid of the folder
//!   `Opened::cwd` (`grid_ui`, `"icons"`). Both offer the same right-click menu (extract, test,
//!   properties), start fetches on double click and start drags.
//!
//! # Opening an archive is asynchronous
//!
//! `App::open_archive` never blocks the interface. It starts a thread that runs
//! `list_archive` and keeps the receiving end of a channel in `App::open_task` (together with
//! the password and the [`Purpose`] of the request). `App::poll_open`, called at the start of
//! every frame, does a `try_recv`: while nothing has arrived it asks egui to repaint in 50 ms,
//! the status bar says "reading". The result is then one of
//!
//! * success: sums up sizes and counts, builds the tree and stores the new `App::arch` (what
//!   else happens depends on the `Purpose`, see there);
//! * "password needed" or "wrong password": a `Modal::Password` dialog that calls `open_archive`
//!   again with the typed password and the same `Purpose`;
//! * any other failure: a message box.
//!
//! Starting a new open replaces `open_task`; the old result is simply never read.
//!
//! # The dialog stack
//!
//! Every dialog is a [`Modal`]. Code that wants a dialog pushes it onto `App::pending` (so it can
//! do that from anywhere, also while another dialog is being drawn); `run_modals`
//! (see `dialogs.rs`) moves pending dialogs to `App::modals`, a stack of `(uid, Modal)` pairs
//! with a never reused uid that keeps window ids unique, and draws the stack bottom to top.
//!
//! While one dialog is drawn its state is moved out of the stack and `Modal::Taken` is left in
//! its place. The drawing method needs `&mut App` (to push new dialogs, start jobs, change the
//! other dialogs through `route_pick`) while it also holds `&mut` to its own state; both cannot
//! point into the same vector at once, so the state is taken out and put back afterwards (or
//! dropped, if the dialog closed itself). The uid is used to find the slot again.
//! `App::has_modal` looks at the stack and at `pending`.
//!
//! # Batch mode and solo mode
//!
//! The program is also started by the right-click entries of the file manager (see `main.rs`
//! for the command line). Then there is no main window; the flag `App::batch_mode` is set and the
//! dialog **is** the window. There are two flavours:
//!
//! * **batch** (`Startup::batch` is not empty: `extract-here`, `extract-to`, `test`,
//!   `quick-add`): a queue of [`Task`]s that is worked off one by one. Each task opens the
//!   archive (or builds the options) and starts a 7-Zip job; the only thing on screen is a
//!   progress window. When a task has left no dialog behind, `batch_done` grows and
//!   `App::next_batch` starts the next one; when the queue is empty the window closes, so the
//!   process ends by itself. A failure leaves a message box (or password dialog) that has to be
//!   confirmed first.
//! * **solo** (`Startup::solo`: `add`, `extract` or `hash` started from a file manager): no queue,
//!   but the one dialog that was asked for (Add to archive, Extract, checksum) is the whole
//!   window, and the program exits when it is closed (that is the same check as in batch mode,
//!   with an empty queue). The flag is also stored in egui's temporary data as `u7z_solo` so the
//!   dialog code can fit the window to the content.
//!
//! In both flavours the toolbar, list and status bar are not drawn, drops are ignored and only the
//! top dialog is shown.
//!
//! # Drag and drop
//!
//! * **In** (`App::handle_drop`, `App::drop_overlay`): files dropped on the main window arrive
//!   through egui (X11, Windows, macOS) or through `crate::wldnd` (Wayland, where winit cannot
//!   receive drops). An open Add to archive dialog takes them as items, an open Extract dialog as
//!   its destination, otherwise a `Modal::Drop` dialog asks what to do (open, extract, add, quick
//!   7z/zip). While a drag hovers over the window a dark overlay with a hint is drawn.
//! * **Out** (`App::begin_drag`, `App::poll_drag`): pressing and moving on a row or tile starts
//!   extracting the selection (`aoa`, with paths) into a fresh temp folder as `DragPrep`. When
//!   that job has finished and the mouse button is still down, `crate::wldnd::start_drag` hands the
//!   extracted files to the drop target as a `text/uri-list`. Only available on Wayland.
//!   All temp folders are collected in `App::tmp_dirs` and removed when the `App` is dropped.
//!
//! # Start-up
//!
//! `main.rs` converts the arguments into a [`Startup`]. `App::new` loads settings, language and
//! fonts, finds 7-Zip, and then does the first of: show "7-Zip not found"; queue the batch; open
//! the archive; show the Add to archive dialog; open an archive for the Extract dialog; start a
//! checksum job.
//!
//! # Test hooks
//!
//! Used to produce the screenshots of the documentation and for automated checks. They are
//! environment variables, read by `main.rs` (`SHOT`, `SHOT_FRAME`, `U7Z_SCRIPT`, `U7Z_SIZE`)
//! and by `App::new` (`U7Z_EMBED`); `U7Z_BENCH_DICT` belongs to the benchmark dialog.
//!
//! | Variable | Meaning |
//! |---|---|
//! | `SHOT` | Path of a PNG file. When set, the program saves a screenshot of the main window there and exits with status 0. |
//! | `SHOT_FRAME` | Frame number from which the screenshot may be taken (default 40). It is only taken after the script has run empty and no archive is being opened. |
//! | `U7Z_SCRIPT` | A `;`-separated list of steps that act as if a user had clicked, see `App::run_script`. |
//! | `U7Z_EMBED` | When set (any value), dialogs are drawn inside the main window instead of as separate windows, so one screenshot shows everything. |
//! | `U7Z_SIZE` | When set, the main window starts at 1000 x 720 instead of 980 x 640 (batch and solo windows have their own sizes). |
//! | `U7Z_BENCH_DICT` | Dictionary size exponent of the benchmark dialog. |
//! | `U7Z_NO_SYSFONTS` | When set, system fonts are ignored and only the embedded CJK subset is used (to test computers without CJK fonts). |
//!
//! # Window title
//!
//! Recomputed every frame and sent to the window only when it changed: in batch mode the title of
//! the progress dialog (which includes the percentage, see `App::prog_title`) followed by the
//! product name; otherwise the file name of the open archive followed by the product name; and
//! the plain product name when no archive is open.
use crate::core::*;
use crate::dialogs::*;
use crate::i18n::{self, I18n};
use crate::picker::{PickMode, PickResult, PickTarget, Picker};
use crate::settings::Settings;
use eframe::egui;
use egui_extras::{Column, TableBuilder};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

// ---------------------------------------------------------------------------------------------
// archive tree
// ---------------------------------------------------------------------------------------------
/// One entry of the archive tree: a file or a folder.
///
/// Nodes live in `Tree::nodes` and refer to each other by index into that vector, so a node index
/// is the identity of an item everywhere else (selection, expansion, flat list).
pub struct Node {
    /// Normalised path inside the archive: `/` separators, no leading `./` or `/`, no trailing `/`.
    /// The root has the empty key.
    pub key: String,
    /// Last component of `key`: the text shown in the list. Empty for the root.
    pub name: String,
    /// `true` for a folder. Folders that the archive does not list itself but that are implied by
    /// the path of a file are created as well.
    pub dir: bool,
    /// The path exactly as 7-Zip reported it (not normalised). This is
    /// what is passed back to 7-Zip when an item is extracted or fetched. For an implied folder it
    /// is the normalised key.
    pub orig: String,
    /// Uncompressed size in bytes. For a folder it is the sum of all files below it (the root keeps 0,
    /// use `total`); 0 if 7-Zip gave no size.
    pub size: u64,
    /// Compressed size in bytes if 7-Zip reported one. Always `None` for folders. Solid archives
    /// report it only for some files, so it may be missing.
    pub packed: Option<u64>,
    /// Modification time as text, as printed by 7-Zip (the list shows its first 19 characters).
    pub modified: String,
    /// Attribute string as printed by 7-Zip (the Attributes column).
    pub attr: String,
    /// The item is encrypted.
    pub enc: bool,
    /// CRC of the contents (hex); empty for folders and formats without one.
    pub crc: String,
    /// Compression method of the item; empty for folders.
    pub method: String,
    /// Creation time as text (empty if the archive does not store it).
    pub created: String,
    /// Last access time as text (empty if the archive does not store it).
    pub accessed: String,
    /// Comment of the item.
    pub comment: String,
    /// Operating system that created the item.
    pub host_os: String,
    /// Index of the parent folder. The root is its own parent (0).
    pub parent: usize,
    /// Indices of the children, sorted: folders first, then by name ignoring case. Empty for files.
    pub children: Vec<usize>,
    /// Folders: total uncompressed bytes of all files below, at any depth. Files: 0.
    pub total: u64,
    /// Folders: number of files (not folders) below, at any depth. Files: 0.
    pub nfiles: u64,
}

/// The archive as a tree of [`Node`]s, built once by `Tree::build` when an archive is opened.
pub struct Tree {
    /// All nodes. Index 0 is the root folder, which has the empty key and is never shown itself.
    pub nodes: Vec<Node>,
}

/// Creates a folder node with no size information and no children.
fn new_dir(key: &str, name: &str, parent: usize) -> Node {
    Node { key: key.into(), name: name.into(), dir: true, orig: key.into(), size: 0, packed: None, modified: String::new(), attr: String::new(), enc: false, crc: String::new(), method: String::new(), created: String::new(), accessed: String::new(), comment: String::new(), host_os: String::new(), parent, children: vec![], total: 0, nfiles: 0 }
}

/// Returns the index of the folder `key`, creating it and all missing ancestors first. `idx`
/// maps keys to node indices and is updated.
fn ensure_dir(nodes: &mut Vec<Node>, idx: &mut HashMap<String, usize>, key: &str) -> usize {
    if let Some(i) = idx.get(key) {
        return *i;
    }
    let (pk, name) = match key.rfind('/') {
        Some(p) => (&key[..p], &key[p + 1..]),
        None => ("", key),
    };
    let parent = ensure_dir(nodes, idx, pk);
    nodes.push(new_dir(key, name, parent));
    let i = nodes.len() - 1;
    nodes[parent].children.push(i);
    idx.insert(key.to_string(), i);
    i
}

impl Tree {
    /// Builds the tree from the flat entry list of 7-Zip.
    ///
    /// Paths are normalised (leading `./` and `/` and trailing `/` removed); entries that end up with an
    /// empty path are skipped. Parent folders are created on demand, so a list with only files still
    /// gives a proper tree. An explicit folder entry supplies the original path, time and attributes of
    /// the folder. Finally every folder gets its sorted children and its totals (`finish`).
    pub fn build(entries: &[Entry]) -> Tree {
        let mut nodes = vec![new_dir("", "", 0)];
        let mut idx: HashMap<String, usize> = HashMap::new();
        idx.insert(String::new(), 0);
        for e in entries {
            let key = e.key.trim_start_matches("./").trim_start_matches('/').trim_end_matches('/').to_string();
            if key.is_empty() {
                continue;
            }
            if e.dir {
                let i = ensure_dir(&mut nodes, &mut idx, &key);
                nodes[i].orig = e.path.trim_end_matches(['/', '\\']).to_string();
                nodes[i].modified = e.modified.clone();
                nodes[i].attr = e.attr.clone();
                nodes[i].created = e.created.clone();
                nodes[i].accessed = e.accessed.clone();
                nodes[i].comment = e.comment.clone();
                nodes[i].host_os = e.host_os.clone();
                continue;
            }
            let (pk, name) = match key.rfind('/') {
                Some(p) => (key[..p].to_string(), key[p + 1..].to_string()),
                None => (String::new(), key.clone()),
            };
            let parent = ensure_dir(&mut nodes, &mut idx, &pk);
            nodes.push(Node {
                key: key.clone(),
                name,
                dir: false,
                orig: e.path.clone(),
                size: e.size.unwrap_or(0),
                packed: e.packed,
                modified: e.modified.clone(),
                attr: e.attr.clone(),
                enc: e.enc,
                crc: e.crc.clone(),
                method: e.method.clone(),
                created: e.created.clone(),
                accessed: e.accessed.clone(),
                comment: e.comment.clone(),
                host_os: e.host_os.clone(),
                parent,
                children: vec![],
                total: 0,
                nfiles: 0,
            });
            let i = nodes.len() - 1;
            nodes[parent].children.push(i);
            idx.insert(key, i);
        }
        let mut t = Tree { nodes };
        t.finish(0);
        t
    }
    /// Recursive post-processing of node `i`: sorts its children (folders first, then by name ignoring
    /// case), computes `total` and `nfiles` from the children and, for folders other than the root,
    /// sets `size` to the total.
    fn finish(&mut self, i: usize) {
        let mut kids = self.nodes[i].children.clone();
        kids.sort_by(|&a, &b| {
            let (x, y) = (&self.nodes[a], &self.nodes[b]);
            (!x.dir, x.name.to_lowercase()).cmp(&(!y.dir, y.name.to_lowercase()))
        });
        let (mut sum, mut cnt) = (0u64, 0u64);
        for &c in &kids {
            if self.nodes[c].dir {
                self.finish(c);
                sum += self.nodes[c].total;
                cnt += self.nodes[c].nfiles;
            } else {
                sum += self.nodes[c].size;
                cnt += 1;
            }
        }
        let n = &mut self.nodes[i];
        n.children = kids;
        n.total = sum;
        n.nfiles = cnt;
        if n.dir && i != 0 {
            n.size = sum;
        }
    }
}

/// The archive that is currently open in the main window, together with its view state.
///
/// It is created by `App::poll_open` when listing succeeded and lives in `App::arch`. Opening
/// another archive replaces it, and with it selection and expansion.
pub struct Opened {
    /// Path of the archive file.
    pub path: PathBuf,
    /// Password the archive was opened with, empty if none. It is passed on to extract, test, fetch
    /// and drag jobs.
    pub password: String,
    /// The raw result of the listing: entries, size of the file on disk and the property list shown
    /// in the properties dialog.
    pub data: ArchiveData,
    /// The tree built from `data`.
    pub tree: Tree,
    /// Folders that are expanded in the list view (node indices).
    pub expanded: HashSet<usize>,
    /// Selected nodes (node indices); in the list view any visible row, in the icon view children of
    /// `cwd`.
    pub selected: HashSet<usize>,
    /// Where a Shift click range starts: the position (not the node index) of the last plainly
    /// clicked item in the current view, that is its index in `flat` in the list view or in the children
    /// of `cwd` in the icon view. `None` after navigating.
    pub anchor: Option<usize>,
    /// The visible rows of the list view in display order: `(node index, depth)`. Rebuilt from
    /// `tree` and `expanded` by `rebuild_flat` whenever `dirty` is set (only the list view does that).
    pub flat: Vec<(usize, u32)>,
    /// `flat` is out of date and must be rebuilt before the next draw.
    pub dirty: bool,
    /// Sum of the uncompressed sizes of all files in the archive, in bytes.
    pub size: u64,
    /// Compressed size of the archive: the larger of the sum of the entries' packed sizes and the size
    /// of the file on disk (solid archives report few packed sizes).
    pub packed: u64,
    /// Number of files in the archive.
    pub files: u64,
    /// Number of folders listed by 7-Zip (implied folders are not counted).
    pub folders: u64,
    /// The folder whose contents the icon view shows (node index, 0 is the top level). The list
    /// view ignores it.
    pub cwd: usize,
    /// Set when the archive is a `.tar.gz` / `.tar.bz2` / `.tar.xz`: `path` is then the temporary
    /// unpacked `.tar` that is listed, extracted from and edited, and this says where the real file is.
    pub nest: Option<Nest>,
}

/// The outer file of a compressed tar that is being shown through its temporary inner tar.
pub struct Nest {
    /// The real archive (`x.tar.gz`) that is shown to the user and replaced after an edit.
    pub outer: PathBuf,
    /// 7-Zip type of the outer compression: `gzip`, `bzip2` or `xz`.
    pub kind: &'static str,
    /// The temporary folder holding the inner tar; deleted with the archive.
    pub dir: TempDirGuard,
}

impl Opened {
    /// The archive as the user knows it: the real file, not the temporary inner tar.
    pub fn shown_path(&self) -> &Path {
        self.nest.as_ref().map(|n| n.outer.as_path()).unwrap_or(&self.path)
    }
    /// Whether 7-Zip can change this archive (delete, rename, add): only the formats 7z, zip, tar
    /// and wim can, judged by the `Type` property of the listing.
    pub fn editable(&self) -> bool {
        if self.nest.is_some() {
            return true;
        }
        let ty = self.data.props.iter().find(|(k, _)| k == "Type").map(|(_, v)| v.to_lowercase()).unwrap_or_default();
        ["7z", "zip", "tar", "wim"].contains(&ty.as_str())
    }
    /// Rebuilds `flat` by a depth-first walk that descends only into folders in `expanded`, and clears
    /// `dirty`.
    pub fn rebuild_flat(&mut self) {
        let mut out = Vec::new();
        fn walk(t: &Tree, exp: &HashSet<usize>, i: usize, depth: u32, out: &mut Vec<(usize, u32)>) {
            for &c in &t.nodes[i].children {
                out.push((c, depth));
                if t.nodes[c].dir && exp.contains(&c) {
                    walk(t, exp, c, depth + 1, out);
                }
            }
        }
        walk(&self.tree, &self.expanded, 0, 0, &mut out);
        self.flat = out;
        self.dirty = false;
    }
    /// The selected nodes that have no selected ancestor, sorted by node index. Extracting a folder
    /// already includes its selected children, so only these nodes are passed to 7-Zip.
    pub fn top_selected(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self
            .selected
            .iter()
            .copied()
            .filter(|&n| {
                let mut p = self.tree.nodes[n].parent;
                while p != 0 {
                    if self.selected.contains(&p) {
                        return false;
                    }
                    p = self.tree.nodes[p].parent;
                }
                true
            })
            .collect();
        v.sort();
        v
    }
    /// Returns `(items, total bytes, packed estimate, file count)` for either the whole archive or
    /// the selection.
    ///
    /// With `only_selected == false`, or when nothing is selected, the item list is empty (which
    /// means "everything" to the callers) and the numbers are those of the archive. Otherwise the
    /// items are the `orig` path and folder flag of each node of `top_selected`, the byte total and
    /// file count are summed over them, and the packed size is estimated proportionally to the share
    /// of the uncompressed size.
    pub fn sizing(&self, only_selected: bool) -> (Vec<(String, bool)>, u64, u64, u64) {
        if !only_selected || self.selected.is_empty() {
            return (vec![], self.size, self.packed, self.files);
        }
        let top = self.top_selected();
        let items: Vec<(String, bool)> = top.iter().map(|&i| (self.tree.nodes[i].orig.clone(), self.tree.nodes[i].dir)).collect();
        let total: u64 = top.iter().map(|&i| if self.tree.nodes[i].dir { self.tree.nodes[i].total } else { self.tree.nodes[i].size }).sum();
        let files: u64 = top.iter().map(|&i| if self.tree.nodes[i].dir { self.tree.nodes[i].nfiles } else { 1 }).sum();
        let packed = if self.size > 0 { (self.packed as f64 * total as f64 / self.size as f64).round() as u64 } else { 0 };
        (items, total, packed, files)
    }
}

// ---------------------------------------------------------------------------------------------
// modal stack
// ---------------------------------------------------------------------------------------------
/// One open dialog. The dialogs form a stack, `App::modals`, and new ones are queued in
/// `App::pending` first. The drawing code is in `dialogs.rs`; the dialog types named here are
/// defined there.
pub enum Modal {
    /// Message box with an OK button; used for errors and notices.
    Msg { text: String },
    /// Asks for an archive password. `text` says whether it is needed or was wrong, `input` is the
    /// field, `path` and `purpose` are handed to `App::open_archive` again together with the new
    /// password.
    Password { text: String, input: String, path: PathBuf, purpose: Purpose },
    /// The built-in file or folder chooser. Its result is delivered by `App::route_pick`.
    Picker(Box<Picker>),
    /// The Extract dialog (destination, scope, overwrite mode).
    Extract(Box<ExtractDlg>),
    /// The Add to archive dialog, also used to add to the open archive.
    Create(Box<CreateDlg>),
    /// The output archive already exists: asks whether to overwrite it or add to it. `opts` are the
    /// options to run again with, `noadd` hides the add choice (format cannot be updated), `out`
    /// is the existing file.
    Exists { opts: Box<CreateOpts>, noadd: bool, out: PathBuf },
    /// Confirms the "delete files after compression" option before the job is started with `opts`.
    ConfirmDelete { opts: Box<CreateOpts> },
    /// Live progress of a running 7-Zip job. In batch mode this is the only window.
    Progress(Box<ProgressDlg>),
    /// Properties of the open archive (it reads them from `App::arch`).
    Props,
    /// Asks what to compute checksums of: selection, whole archive or files on disk.
    HashChoose,
    /// Result table of a checksum run.
    HashView(Box<HashView>),
    /// The 7-Zip benchmark.
    Bench(Box<BenchDlg>),
    /// Settings: theme, view, language, file manager integration, About.
    Settings(Box<SettingsDlg>),
    /// Asks what to do with files dropped onto the window.
    Drop(Box<DropDlg>),
    /// Confirms deleting `items` (archive paths) from the open archive; `what` is the text naming
    /// them (the file name or "n items").
    ConfirmDel {
        items: Vec<String>,
        what: String,
        /// A solid 7z: deleting makes 7-Zip compress the affected blocks again (slow, and with
        /// default settings), which the confirmation warns about.
        solid: bool,
    },
    /// Asks for the new name of one item of the open archive (`key` is its normalised path).
    Rename { key: String, input: String },
    /// Placeholder that is left in the stack while the real dialog state is taken out to be
    /// drawn (the drawing code needs `&mut App` and `&mut` to the state at the same time). It is
    /// never visible outside `run_modals`; drawing it does nothing and keeps it open.
    Taken,
}

#[derive(Clone)]
/// Why an archive is being opened; decides what happens when the listing arrives (and is carried
/// through a password dialog so that a retry does the same thing).
pub enum Purpose {
    /// Show it in the main window.
    Normal,
    /// Show it in the main window and then open the Extract dialog (the Extract entry of a file
    /// manager in solo mode, and the drop choice "extract with a dialog").
    ExtractDialog,
    /// Batch task: do not show the archive, extract it all into `dest` with a progress window
    /// (existing files are renamed, `aou`).
    BatchExtract {
        /// Folder to extract into.
        dest: PathBuf,
        /// "Extract here": if the archive has exactly one top-level folder, extract into the
        /// parent of `dest` instead so that no folder is nested in an identical one.
        smart: bool,
    },
    /// Batch task: do not show the archive, just test it with a progress window.
    BatchTest,
}

/// One unit of work of a batch run (a right-click entry applied to several files). The tasks are
/// worked off one after the other by `App::next_batch`.
pub enum Task {
    /// "Extract here": extract the archive next to itself into a new folder named after it
    /// (`folder_name_for`), so that many files never end up loose in the folder. If the archive
    /// already consists of one single top-level folder, that folder is extracted directly.
    ExtractHere(PathBuf),
    /// Extract the archive into a new folder next to it, named after the archive without its
    /// extension (`folder_name_for`).
    ExtractTo(PathBuf),
    /// Test the integrity of the archive.
    Test(PathBuf),
    /// Create an archive of `sources` at once: format key `fmt` (for example `"7z"` or `"zip"`), the
    /// first method of that format, default name next to the first source (`default_archive_name`).
    QuickAdd { fmt: String, sources: Vec<PathBuf> },
}

/// What the command line asked for; built by `main.rs` and consumed by `App::new`.
///
/// At most one of `batch`, `open`, `add`, `extract_dialog` and `hash` is acted on, in the order
/// batch, open, add, extract dialog, hash.
#[derive(Default)]
pub struct Startup {
    /// Archive to open in the main window.
    pub open: Option<PathBuf>,
    /// Files and folders for which the Add to archive dialog opens at start.
    pub add: Vec<PathBuf>,
    /// Archive for which the Extract dialog opens at start.
    pub extract_dialog: Option<PathBuf>,
    /// Files for which a checksum job starts at start.
    pub hash: Vec<PathBuf>,
    /// Solo mode: a dialog from a right-click entry (`add`, `extract`, `hash`). No main window is
    /// drawn, the dialog fills the window and the program ends when it is closed. Implies
    /// `App::batch_mode`.
    pub solo: bool,
    /// Batch mode: the tasks to run one after another with only a progress window. Not empty means
    /// batch mode (`App::batch_mode`).
    pub batch: Vec<Task>,
    /// Test hook from `SHOT` and `SHOT_FRAME`: PNG file and the frame number from which on the
    /// screenshot may be taken.
    pub shot: Option<(PathBuf, u64)>,
    /// Test hook from `U7Z_SCRIPT`: the raw `;`-separated steps, see `App::run_script`.
    pub script: String,
}

/// Items being extracted to a temp folder so they can be dragged out of the window.
struct DragPrep {
    /// The running extraction (`aoa`, with paths) of the dragged items.
    job: Job,
    /// The temp folder it extracts into; also listed in `App::tmp_dirs`, so it is deleted on exit.
    dir: PathBuf,
    /// Archive paths (`Node::orig`) of the dragged top-level items; joined to `dir` they are the
    /// extracted files that are handed to the drop target.
    rel: Vec<PathBuf>,
}

/// An archive listing that runs on a thread; polled by `App::poll_open`.
struct OpenTask {
    /// Receives the single result of `list_archive`.
    rx: mpsc::Receiver<Result<(ArchiveData, Option<Unwrapped>), OpenError>>,
    /// The archive being opened.
    path: PathBuf,
    /// The password that was tried (empty for the first attempt).
    password: String,
    /// What to do with the archive when the listing is there.
    purpose: Purpose,
}

/// The application: owns all state of the program and is the `eframe::App`.
///
/// `App::ui` runs once per frame and does, in this order: poll the archive listing, poll a drag
/// preparation, take dropped files, run one step of the test script, draw the main window (unless in
/// batch mode), draw the dialog stack, draw the drop overlay, start the next batch task if the
/// current one is finished, update the window title and handle the screenshot hook. See the module
/// documentation for the big picture.
pub struct App {
    /// The egui context; used for repaint requests, viewport commands (title, close), theme, fonts and
    /// the `u7z_solo` flag.
    pub ctx: egui::Context,
    /// User settings (theme, language, view, last folder); saved to disk whenever one changes.
    pub cfg: Settings,
    /// Translations of the current language.
    pub tr: I18n,
    /// The 7-Zip installation, found once at start. `None` means it was not found: a message says so
    /// and every command that needs it refuses to run.
    pub sz: Option<SevenZip>,
    /// Information about the machine (CPU, memory, OS), read once at start for the benchmark.
    pub sys: SysInfo,
    /// The archive shown in the main window, if any.
    pub arch: Option<Opened>,
    /// The archive listing in progress, if any; see `poll_open`.
    open_task: Option<OpenTask>,
    /// The dialog stack, bottom first, each entry with its unique uid. The state of a dialog that is
    /// just being drawn is replaced by `Modal::Taken`.
    pub modals: Vec<(u64, Modal)>,
    /// Counter for the uids; the last one handed out.
    pub next_uid: u64,
    /// Items that are being extracted so that they can be dragged out of the window, if any.
    drag: Option<DragPrep>,
    /// Dialogs waiting to be pushed onto `modals`. Everything opens dialogs by pushing here.
    pub pending: Vec<Modal>,
    /// Text of the status bar at the bottom of the main window.
    pub status: String,
    /// Remaining batch tasks, stored in reverse order so that `pop` gives the next one.
    batch: Vec<Task>,
    /// No main window: the program is a batch run or a solo dialog (see the module documentation).
    /// The top dialog fills the window, drops are ignored and the program exits when nothing is left.
    pub batch_mode: bool,
    /// Number of tasks the batch run started with (for the "n of m" title).
    pub batch_total: usize,
    /// Number of tasks that have finished.
    pub batch_done: usize,
    /// Test hook: file and frame for the screenshot; cleared once it has been requested.
    shot: Option<(PathBuf, u64)>,
    /// Test hook: the remaining steps of `U7Z_SCRIPT`.
    script: Vec<String>,
    /// Test hook: first frame at which the next script step may run (starts at 6, every step
    /// postpones the next by 8 frames).
    script_next: u64,
    /// The window title last sent to the window, so that it is only sent when it changes.
    last_title: String,
    /// Title (with percentage) published by the progress dialog during the current frame, used as the
    /// window title in batch mode. Reset at the start of every frame.
    pub prog_title: Option<String>,
    /// Raw benchmark text waiting for the "save as" picker (`PickTarget::BenchSave`).
    pub bench_save: String,
    /// Temporary folders (fetched files, drag-out extractions) that are deleted when the program ends.
    pub tmp_dirs: Vec<PathBuf>,
    /// Counter that makes the names of the temp folders unique.
    /// The language the fonts were installed for, to reinstall them (CJK fallback) only when needed.
    font_lang: String,
    /// The columns of the list view that are shown, in display order (numbers as in `NCOLS`; the
    /// name column is always there). Changed by dragging a column title and by the menu of the
    /// title row (right-click), saved in the settings.
    pub col_order: Vec<usize>,
    /// Screen rectangles of the rows (list view) or tiles (icon view) drawn in the last frame, as
    /// `(node, rect)`; used to find the folder under the pointer when files are dropped.
    row_rects: Vec<(usize, egui::Rect)>,
    /// The folder (path with `/`) that files hovering over the window would be added to, set
    /// every frame by `drop_overlay`; the drop uses it when the pointer position is unknown.
    hover_dir: std::cell::RefCell<Option<String>>,
}

// ---------------------------------------------------------------------------------------------
// fonts and themes
// ---------------------------------------------------------------------------------------------
/// A compact Noto Sans CJK SC subset (kana, Hangul, about 10 000 Han characters, CJK symbols;
/// SIL Open Font License, see `assets/fonts`). It guarantees readable Chinese, Japanese and
/// Korean on computers that have no such font at all.
static CJK_EMBEDDED: &[u8] = include_bytes!("../assets/fonts/NotoSansCJKsc-subset.otf");

/// One font found on the computer: the script it was asked for, its bytes and the face number.
struct SysFont {
    script: &'static str,
    data: std::sync::Arc<Vec<u8>>,
    index: u32,
}

/// The scripts looked up on the computer: language tag for `fc-match` and well known files of
/// Windows and macOS. Chinese, Japanese and Korean come first; the others are fonts for Arabic,
/// Hebrew, Thai and Devanagari that egui's own fonts lack.
const SCRIPTS: &[(&str, &str, &[&str])] = &[
    ("zh", "zh-cn", &["C:\\Windows\\Fonts\\msyh.ttc", "C:\\Windows\\Fonts\\simsun.ttc", "/System/Library/Fonts/PingFang.ttc", "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc", "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc", "/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc", "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf"]),
    ("ja", "ja", &["C:\\Windows\\Fonts\\YuGothM.ttc", "C:\\Windows\\Fonts\\meiryo.ttc", "C:\\Windows\\Fonts\\msgothic.ttc", "/System/Library/Fonts/\u{30d2}\u{30e9}\u{30ae}\u{30ce}\u{89d2}\u{30b4}\u{30b7}\u{30c3}\u{30af} W3.ttc", "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"]),
    ("ko", "ko", &["C:\\Windows\\Fonts\\malgun.ttf", "/System/Library/Fonts/AppleSDGothicNeo.ttc", "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"]),
    ("ar", "ar", &["C:\\Windows\\Fonts\\arial.ttf", "/System/Library/Fonts/GeezaPro.ttc"]),
    ("he", "he", &["C:\\Windows\\Fonts\\arial.ttf", "/System/Library/Fonts/ArialHB.ttc"]),
    ("th", "th", &["C:\\Windows\\Fonts\\leelawui.ttf", "/System/Library/Fonts/Thonburi.ttc"]),
    ("hi", "hi", &["C:\\Windows\\Fonts\\Nirmala.ttf", "C:\\Windows\\Fonts\\mangal.ttf", "/System/Library/Fonts/Kohinoor.ttc"]),
];

/// Finds, once, a font for each of [`SCRIPTS`]: on Linux the answer of `fc-match` (all the
/// questions are asked at the same time) and the known file names; on Windows and macOS the
/// known files. A file used by several scripts is read only once. Scripts without a font are left out.
fn system_fonts() -> &'static [SysFont] {
    static FONTS: std::sync::OnceLock<Vec<SysFont>> = std::sync::OnceLock::new();
    FONTS.get_or_init(|| {
        // test hook: behave as on a computer without any suitable font (only the embedded one is left)
        if std::env::var_os("U7Z_NO_SYSFONTS").is_some() {
            return Vec::new();
        }
        let mut asks: Vec<Option<std::process::Child>> = Vec::new();
        if cfg!(all(unix, not(target_os = "macos"))) {
            for (_, tag, _) in SCRIPTS {
                asks.push(
                    std::process::Command::new("fc-match")
                        .args(["-f", "%{file}\n%{index}", &format!(":lang={tag}")])
                        .stdout(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                        .ok(),
                );
            }
        }
        let mut cache: std::collections::HashMap<String, Option<std::sync::Arc<Vec<u8>>>> = Default::default();
        let mut out: Vec<SysFont> = Vec::new();
        for (i, (script, _, files)) in SCRIPTS.iter().enumerate() {
            let mut cands: Vec<(String, u32)> = Vec::new();
            if let Some(Some(ch)) = asks.get_mut(i).map(|c| c.take()) {
                if let Ok(o) = ch.wait_with_output() {
                    let t = String::from_utf8_lossy(&o.stdout).to_string();
                    let mut it = t.lines();
                    if let (Some(f), Some(n)) = (it.next(), it.next()) {
                        cands.push((f.to_string(), n.trim().parse().unwrap_or(0)));
                    }
                }
            }
            cands.extend(files.iter().map(|f| (f.to_string(), 0)));
            for (path, index) in cands {
                let data = cache.entry(path.clone()).or_insert_with(|| std::fs::read(&path).ok().map(std::sync::Arc::new)).clone();
                if let Some(data) = data {
                    if !out.iter().any(|f: &SysFont| std::sync::Arc::ptr_eq(&f.data, &data) && f.index == index) {
                        out.push(SysFont { script, data, index });
                    }
                    break;
                }
            }
        }
        out
    })
}

/// Sets the fonts of the context: egui's own (Latin, Greek, Cyrillic, emoji) and then, for every
/// other character, the system fonts for Chinese, Japanese, Korean, Arabic, Hebrew, Thai and
/// Devanagari (the font of the interface language first) and last the embedded CJK subset, so
/// that file names and the language list are readable on any computer. The fallbacks serve both
/// the proportional and the monospace family.
fn install_fonts(ctx: &egui::Context, lang: &str) {
    let mut fonts = egui::FontDefinitions::default();
    let mut names: Vec<String> = Vec::new();
    let mut sys: Vec<&SysFont> = system_fonts().iter().collect();
    sys.sort_by_key(|f| if f.script == lang { 0 } else { 1 });
    for (n, f) in sys.iter().enumerate() {
        let name = format!("sys-{n}-{}", f.script);
        fonts.font_data.insert(name.clone(), std::sync::Arc::new(egui::FontData::from_blob(f.data.clone(), f.index)));
        names.push(name);
    }
    fonts.font_data.insert("cjk-embedded".into(), std::sync::Arc::new(egui::FontData::from_blob(std::sync::Arc::new(CJK_EMBEDDED), 0)));
    names.push("cjk-embedded".into());
    for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts.families.entry(fam).or_default().extend(names.iter().cloned());
    }
    ctx.set_fonts(fonts);
}

/// Applies the colour scheme: `"light"`, `"dark"`, `"oled"` (dark with a pure black background and
/// no shadows, for OLED screens) or anything else (`"auto"`) to follow the system.
pub fn apply_theme(ctx: &egui::Context, theme: &str) {
    let black = egui::Color32::BLACK;
    let mut oled = egui::Visuals::dark();
    oled.panel_fill = black;
    oled.window_fill = black;
    oled.extreme_bg_color = black;
    oled.faint_bg_color = egui::Color32::from_gray(12);
    oled.window_stroke = egui::Stroke::new(1.0, egui::Color32::from_gray(52));
    oled.widgets.noninteractive.bg_fill = black;
    oled.widgets.noninteractive.weak_bg_fill = black;
    oled.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, egui::Color32::from_gray(38));
    oled.widgets.inactive.bg_fill = egui::Color32::from_gray(22);
    oled.widgets.inactive.weak_bg_fill = egui::Color32::from_gray(22);
    oled.widgets.hovered.bg_fill = egui::Color32::from_gray(38);
    oled.widgets.hovered.weak_bg_fill = egui::Color32::from_gray(38);
    oled.widgets.active.bg_fill = egui::Color32::from_gray(52);
    oled.widgets.active.weak_bg_fill = egui::Color32::from_gray(52);
    oled.selection.bg_fill = egui::Color32::from_rgb(0, 70, 130);
    oled.popup_shadow = egui::epaint::Shadow::NONE;
    oled.window_shadow = egui::epaint::Shadow::NONE;
    match theme {
        "light" => ctx.set_theme(egui::ThemePreference::Light),
        "dark" => {
            ctx.set_visuals_of(egui::Theme::Dark, egui::Visuals::dark());
            ctx.set_theme(egui::ThemePreference::Dark);
        }
        "oled" => {
            ctx.set_visuals_of(egui::Theme::Dark, oled);
            ctx.set_theme(egui::ThemePreference::Dark);
        }
        _ => {
            ctx.set_visuals_of(egui::Theme::Dark, egui::Visuals::dark());
            ctx.set_theme(egui::ThemePreference::System);
        }
    }
}

/// Sets the common look: slightly larger spacing and button padding, minimum control height 24 and
/// all text sizes enlarged by 5 percent.
fn base_style(ctx: &egui::Context) {
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 4.0);
        s.spacing.interact_size.y = 24.0;
        for (_, f) in s.text_styles.iter_mut() {
            f.size = (f.size * 1.05).round();
        }
    });
}

// ---------------------------------------------------------------------------------------------
// right-click menu and column order
// ---------------------------------------------------------------------------------------------
/// An entry of the right-click menu of the archive list.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum MenuAct {
    /// Open the item (a file with the default program, a folder by entering or expanding it).
    Open,
    /// Extract dialog for the selection.
    Extract,
    /// Pick files and add them to the open archive.
    AddFiles,
    /// Rename the selected item.
    Rename,
    /// Delete the selection from the archive.
    Delete,
    /// Test the archive.
    Test,
    /// Copy the paths of the selected items to the clipboard.
    CopyPath,
    /// Select every item.
    SelectAll,
    /// Properties of the archive.
    Info,
}

/// Translated texts of the right-click menu, looked up once per frame.
struct MenuLabels {
    open: String,
    extract: String,
    add: String,
    rename: String,
    delete: String,
    test: String,
    copy: String,
    all: String,
    info: String,
}

impl MenuLabels {
    fn new(tr: &I18n) -> MenuLabels {
        MenuLabels { open: tr.t("mOpen"), extract: tr.t("mExtractFiles"), add: tr.t("mAddFiles"), rename: tr.t("mRename"), delete: tr.t("mDelete"), test: tr.t("bTest"), copy: tr.t("mCopyPath"), all: tr.t("mSelectAll"), info: tr.t("bInfo") }
    }
}

/// Draws the right-click menu and returns the chosen entry. The editing entries are greyed out
/// when the archive cannot be changed (`editable`), Open, Rename and Copy path need exactly one
/// selected item (`single`).
fn row_menu(ui: &mut egui::Ui, l: &MenuLabels, editable: bool, single: bool) -> Option<MenuAct> {
    let mut act: Option<MenuAct> = None;
    fn item(ui: &mut egui::Ui, act: &mut Option<MenuAct>, text: &str, enabled: bool, a: MenuAct) {
        if ui.add_enabled(enabled, egui::Button::new(text)).clicked() {
            *act = Some(a);
            ui.close();
        }
    }
    item(ui, &mut act, &l.open, single, MenuAct::Open);
    item(ui, &mut act, &l.extract, true, MenuAct::Extract);
    ui.separator();
    item(ui, &mut act, &l.add, editable, MenuAct::AddFiles);
    item(ui, &mut act, &l.rename, editable && single, MenuAct::Rename);
    item(ui, &mut act, &l.delete, editable, MenuAct::Delete);
    ui.separator();
    item(ui, &mut act, &l.test, true, MenuAct::Test);
    item(ui, &mut act, &l.copy, single, MenuAct::CopyPath);
    item(ui, &mut act, &l.all, true, MenuAct::SelectAll);
    item(ui, &mut act, &l.info, true, MenuAct::Info);
    act
}

/// Number of columns the list view can show: 0 name, 1 size, 2 packed size, 3 modified,
/// 4 attributes, 5 encrypted, 6 CRC, 7 method, 8 created, 9 accessed, 10 comment, 11 host OS.
const NCOLS: usize = 12;

/// The columns shown when nothing else was chosen: name, size, packed size, modified, attributes,
/// encrypted.
fn default_cols() -> Vec<usize> {
    (0..6).collect()
}

/// Parses the saved columns (`"0,1,2,3,4,5"`): the columns that are shown, in display order.
/// Unknown and repeated numbers are dropped, the name column (0) is always there, an empty or
/// unreadable value gives the default columns.
pub fn parse_cols(s: &str) -> Vec<usize> {
    let mut v: Vec<usize> = vec![];
    for x in s.split(',').filter_map(|x| x.trim().parse::<usize>().ok()) {
        if x < NCOLS && !v.contains(&x) {
            v.push(x);
        }
    }
    if v.is_empty() {
        return default_cols();
    }
    if !v.contains(&0) {
        v.insert(0, 0);
    }
    v
}

/// Initial width of a column of the list view in points (the name column takes the rest).
fn col_width(ci: usize) -> f32 {
    match ci {
        0 => 200.0,
        1 | 2 => 80.0,
        3 | 8 | 9 => 140.0,
        4 | 5 | 11 => 70.0,
        6 => 90.0,
        7 => 110.0,
        _ => 160.0,
    }
}

/// The text a node shows in the generic text columns (6 and up).
fn node_text(n: &Node, ci: usize) -> &str {
    match ci {
        6 => &n.crc,
        7 => &n.method,
        8 => &n.created,
        9 => &n.accessed,
        10 => &n.comment,
        _ => &n.host_os,
    }
}

// ---------------------------------------------------------------------------------------------
// small helpers
// ---------------------------------------------------------------------------------------------
/// Name of the folder an archive is extracted into: the file name without its known archive
/// extension (`a.tar.gz` gives `a`), else without the last extension, else the whole name.
pub fn folder_name_for(archive: &Path) -> String {
    let name = archive.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let s = strip_known_ext(&name);
    if s != name && !s.is_empty() {
        return s;
    }
    archive.file_stem().map(|s| s.to_string_lossy().to_string()).filter(|s| !s.is_empty()).unwrap_or(name)
}

/// `dir/base+ext` if that does not exist yet, otherwise the first of `base (2)ext`, `base (3)ext`
/// and so on that does not exist.
pub fn unique_path(dir: &Path, base: &str, ext: &str) -> PathBuf {
    let mut p = dir.join(format!("{base}{ext}"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{base} ({n}){ext}"));
        n += 1;
    }
    p
}

/// Returns `(bytes, files)` below the given files and folders (symbolic links are not followed
/// and count as files), used for the progress bar of a new archive. Gives up and returns `None`
/// after 150000 entries so the interface never stalls on huge trees.
pub fn walk_size(paths: &[PathBuf]) -> Option<(u64, u64)> {
    let (mut bytes, mut files, mut seen) = (0u64, 0u64, 0u64);
    let mut stack: Vec<PathBuf> = paths.to_vec();
    while let Some(p) = stack.pop() {
        seen += 1;
        if seen > 150_000 {
            return None;
        }
        let Ok(md) = std::fs::symlink_metadata(&p) else { continue };
        if md.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        } else {
            bytes += md.len();
            files += 1;
        }
    }
    Some((bytes, files))
}

/// Proposed output path (as text) for an archive of the sources, which are `(path, is folder)`
/// pairs: in the folder of the first source and made unique with `unique_path`. One source gives
/// its name (without extension for a file, unless the format compresses single files only, like
/// gzip, where the whole file name is kept); several sources give the name of their parent folder,
/// or `archive`. The extension is that of the format `fmt`, `.7z` if unknown. Empty if there are no
/// sources.
pub fn default_archive_name(sources: &[(PathBuf, bool)], fmt: &str) -> String {
    let Some((first, _)) = sources.first() else { return String::new() };
    let dir = first.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let single = fmt_spec(fmt).map(|f| f.single).unwrap_or(false);
    let base = if sources.len() == 1 {
        let n = first.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        if single || first.is_dir() { n } else { first.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or(n) }
    } else {
        dir.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "archive".into())
    };
    let ext = fmt_spec(fmt).map(|f| f.ext).unwrap_or(".7z");
    unique_path(&dir, &base, ext).to_string_lossy().to_string()
}

/// Opens a web address in the default browser.
pub fn open_url(u: &str) {
    open_with_default(u);
}

/// Hands a file or address to the system to open it with the default program (`xdg-open`, `open`
/// or `start`). Fire and forget: errors are ignored.
pub fn open_with_default<S: AsRef<std::ffi::OsStr>>(p: S) {
    let p = p.as_ref();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(p).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(p).spawn();
    #[cfg(windows)]
    {
        // explorer takes the argument as it is; going through `cmd /C start` would let a file name
        // with `&` or `%` run another command
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("explorer.exe").arg(p).creation_flags(0x0800_0000).spawn();
    }
}

/// Whether the file name ends in an extension of an archive type (case ignored), judged by the
/// name alone: the extensions in `ALL_EXTS` (the formats this program creates, `.exe` and `.sfx`)
/// plus many that 7-Zip can read (rar, iso, cab, deb, rpm, jar, msi and others). Used to decide how a command line argument or a drop is treated.
pub fn looks_like_archive(p: &Path) -> bool {
    let n = p.file_name().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    ALL_EXTS.iter().any(|e| n.ends_with(e))
        || [".rar", ".iso", ".cab", ".vhd", ".vhdx", ".dmg", ".img", ".xar", ".lzh", ".lha", ".arj", ".cpio", ".rpm", ".deb", ".z", ".lzma", ".zst", ".apk", ".jar", ".msi", ".chm", ".squashfs", ".001", ".udf"].iter().any(|e| n.ends_with(e))
}

// ---------------------------------------------------------------------------------------------
// App
// ---------------------------------------------------------------------------------------------
impl App {
    /// Creates the application from the start-up request.
    ///
    /// Loads the settings, picks the language (saved one or the system's), reads `U7Z_EMBED` (dialogs
    /// inside the main window), initialises Wayland drag and drop (`crate::wldnd`), installs fonts, style
    /// and theme and looks for 7-Zip. The test script is split at `;`. Then exactly one start action is
    /// taken, the first that applies:
    ///
    /// 1. 7-Zip not found: a message box (nothing else works).
    /// 2. a batch: the queue is reversed and the first task started (`next_batch`);
    /// 3. `Startup::open`: open that archive for viewing;
    /// 4. `Startup::add`: the Add to archive dialog;
    /// 5. `Startup::extract_dialog`: open the archive, then show the Extract dialog;
    /// 6. `Startup::hash`: start a checksum job.
    ///
    /// `batch_mode` is set for a batch and for solo mode, and the solo flag is also stored in egui's
    /// temporary data (`u7z_solo`) for the dialog code.
    pub fn new(cc: &eframe::CreationContext<'_>, start: Startup) -> App {
        let cfg = Settings::load();
        let lang = if cfg.lang.is_empty() { i18n::system_lang() } else { cfg.lang.clone() };
        let tr = I18n::load(&lang);
        let ctx = cc.egui_ctx.clone();
        if std::env::var_os("U7Z_EMBED").is_some() {
            ctx.set_embed_viewports(true); // test hook: dialogs inside the main window
        }
        crate::wldnd::init(cc);
        install_fonts(&ctx, &tr.lang);
        base_style(&ctx);
        apply_theme(&ctx, &cfg.theme);
        let sz = find_7z();
        let mut app = App {
            ctx,
            font_lang: tr.lang.clone(),
            cfg,
            tr,
            sz,
            sys: sysinfo(),
            arch: None,
            open_task: None,
            modals: vec![],
            next_uid: 0,
            drag: None,
            pending: vec![],
            status: String::new(),
            batch_total: start.batch.len(),
            batch_done: 0,
            batch: start.batch,
            batch_mode: false,
            shot: start.shot,
            script: start.script.split(';').filter(|s| !s.is_empty()).map(|s| s.to_string()).collect(),
            script_next: 6,
            last_title: String::new(),
            prog_title: None,
            bench_save: String::new(),
            tmp_dirs: vec![],
            col_order: default_cols(),
            row_rects: vec![],
            hover_dir: std::cell::RefCell::new(None),
        };
        app.col_order = parse_cols(&app.cfg.cols);
        app.set_ready_status();
        app.batch_mode = !app.batch.is_empty() || start.solo;
        app.ctx.data_mut(|d| d.insert_temp(egui::Id::new("u7z_solo"), start.solo));
        if app.sz.is_none() {
            let m = app.tr.tf("no7z", &[&app_dir().to_string_lossy()]);
            app.msg(m);
        } else if !app.batch.is_empty() {
            app.batch.reverse();
            app.next_batch();
        } else if let Some(p) = start.open {
            app.open_archive(p, String::new(), Purpose::Normal);
        } else if !start.add.is_empty() {
            let items: Vec<(PathBuf, bool)> = start.add.into_iter().map(|p| { let d = p.is_dir(); (p, d) }).collect();
            app.push_create(items);
        } else if let Some(p) = start.extract_dialog {
            app.open_archive(p, String::new(), Purpose::ExtractDialog);
        } else if !start.hash.is_empty() {
            app.start_hash_disk(start.hash);
        }
        app
    }

    /// Sets the status bar to the "ready" text with the 7-Zip version banner, or to the short "7-Zip
    /// not found" text.
    pub fn set_ready_status(&mut self) {
        self.status = match &self.sz {
            Some(s) => self.tr.tf("readyWith", &[&s.short_banner()]),
            None => self.tr.t("no7zShort"),
        };
    }
    /// Translation of key `k`.
    pub fn t(&self, k: &str) -> String {
        self.tr.t(k)
    }
    /// Translation of key `k` with the arguments `a` filled in.
    pub fn tf(&self, k: &str, a: &[&str]) -> String {
        self.tr.tf(k, a)
    }
    /// Queues a message box with the given text.
    pub fn msg(&mut self, text: String) {
        self.pending.push(Modal::Msg { text });
    }
    /// Queues a message box with the translated text of a 7-Zip wrapper error.
    pub fn msg_err(&mut self, e: &Err) {
        let t = self.tr.err(e);
        self.msg(t);
    }
    /// Switches the language at run time: stores it in the settings, reinstalls the fonts if the new
    /// language needs other ones (Chinese), saves the settings and refreshes the status text.
    pub fn set_lang(&mut self, l: &str) {
        self.cfg.lang = l.to_string();
        self.tr.set_lang(l);
        if self.font_lang != self.tr.lang {
            install_fonts(&self.ctx, &self.tr.lang);
            self.font_lang = self.tr.lang.clone();
        }
        self.cfg.save();
        self.set_ready_status();
    }
    /// Applies a theme (`"auto"`, `"light"`, `"dark"`, `"oled"`) and saves it in the settings.
    pub fn set_theme(&mut self, th: &str) {
        self.cfg.theme = th.to_string();
        apply_theme(&self.ctx, th);
        self.cfg.save();
    }

    // ---- opening archives
    /// Starts opening (listing) an archive in the background; never blocks.
    ///
    /// A thread runs `list_archive` and sends the result through a channel that is kept in
    /// `open_task` and read by `poll_open` every frame. A request that is still running is
    /// replaced (its result is dropped). `pw` is the password to try (empty on the first attempt)
    /// and `purpose` decides what happens with the result. The status bar shows "reading". Without
    /// 7-Zip a message box is queued instead.
    pub fn open_archive(&mut self, path: PathBuf, pw: String, purpose: Purpose) {
        let Some(sz) = self.sz.clone() else {
            let m = self.tr.tf("no7z", &[&app_dir().to_string_lossy()]);
            self.msg(m);
            return;
        };
        let (tx, rx) = mpsc::channel();
        let (p2, pw2) = (path.clone(), pw.clone());
        // a compressed tar is unpacked once so that its files are listed (and extracted from there
        // by "extract here"); the batch test checks the real file
        let unwrap = !self.cfg.show_tar && matches!(purpose, Purpose::Normal | Purpose::ExtractDialog | Purpose::BatchExtract { .. });
        std::thread::spawn(move || {
            let r = list_archive(&sz, &p2, &pw2).map(|d| {
                let nested = if unwrap { unwrap_tar(&sz, &p2, &pw2, &d) } else { None };
                (d, nested)
            });
            let _ = tx.send(r);
        });
        self.open_task = Some(OpenTask { rx, path, password: pw, purpose });
        self.status = self.tr.t("reading");
    }

    /// Title of a batch progress window such as "2 / 5: file.zip": the number of the current task (done
    /// plus one), the total and the file name.
    pub fn batch_title_for(&self, p: &Path) -> String {
        self.tf("batchItem", &[&(self.batch_done + 1).to_string(), &self.batch_total.to_string(), &p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()])
    }

    /// Called at the start of every frame: looks for the result of the running archive listing.
    ///
    /// While it has not arrived a repaint is scheduled for 50 ms later and nothing else happens.
    /// Afterwards:
    ///
    /// * password needed or wrong: queues `Modal::Password` (same purpose), status "cancelled";
    /// * failure: queues a message with the 7-Zip error, status "open failed";
    /// * success: sums the sizes, packed sizes and counts of the entries. For the batch purposes no
    ///   archive is shown; the extraction or test job is started at once with these numbers as the
    ///   expectations of the progress bar. Otherwise `Tree::build` creates the tree, a lone top-level
    ///   folder is expanded, the status shows count and sizes, and the new `Opened` replaces `arch`
    ///   (selection and view state are reset, `dirty` makes the list view build its rows). For
    ///   `Purpose::ExtractDialog` the Extract dialog is queued as well.
    fn poll_open(&mut self) {
        let Some(t) = &self.open_task else { return };
        let Ok(r) = t.rx.try_recv() else {
            self.ctx.request_repaint_after(std::time::Duration::from_millis(50));
            return;
        };
        let t = self.open_task.take().unwrap();
        match r {
            Err(OpenError::NeedPassword { wrong }) => {
                let text = self.t(if wrong { "pwWrong" } else { "pwNeeded" });
                self.pending.push(Modal::Password { text, input: String::new(), path: t.path, purpose: t.purpose });
                self.status = self.tr.t("cancelled");
            }
            Err(OpenError::Failed(m)) => {
                let text = self.tf("arcOpenFail", &[&m]);
                self.msg(text);
                self.status = self.tr.t("openFailed");
            }
            Ok((data, nested)) => {
                // a compressed tar is shown by the listing of the tar inside it
                let (data, nested) = match nested {
                    Some((inner_data, inner, dir, kind)) => (inner_data, Some((inner, dir, kind))),
                    None => (data, None),
                };
                let (mut size, mut packed, mut files, mut folders) = (0u64, 0u64, 0u64, 0u64);
                for e in &data.entries {
                    if e.dir {
                        folders += 1;
                    } else {
                        files += 1;
                        size += e.size.unwrap_or(0);
                    }
                    packed += e.packed.unwrap_or(0);
                }
                let mut fsz = data.file_size.unwrap_or(0);
                if nested.is_some() {
                    fsz = std::fs::metadata(&t.path).map(|m| m.len()).unwrap_or(fsz);
                }
                if let Purpose::BatchExtract { dest, smart } = &t.purpose {
                    let mut dest = dest.clone();
                    if *smart {
                        // one top-level folder, or one single file (`x.txt.gz`), needs no folder of its
                        // own; the tree has the paths normalised (a tar made with `tar czf x .` has
                        // `./a` and `./b`, which are two items, not one folder `.`)
                        if Tree::build(&data.entries).nodes[0].children.len() == 1 {
                            if let Some(par) = dest.parent() {
                                dest = par.to_path_buf();
                            }
                        }
                    }
                    // a compressed tar is extracted from the tar inside it, which is already unpacked
                    // in a temporary folder that must live as long as the job
                    let (archive, password, keep) = match nested {
                        Some((inner, dir, _)) => (inner, String::new(), Some(dir)),
                        None => (t.path.clone(), t.password.clone(), None),
                    };
                    let opts = ExtractOpts { archive, dest: dest.clone(), password, keep_paths: true, mode: "aou".into(), items: vec![] };
                    let title = self.batch_title_for(&t.path);
                    self.start_progress(title, "vExtract", extract_args(&opts), JobOpts { total: Some(size), packed: Some(packed.max(fsz)), files_total: Some(files), cwd: opts.cwd(), ..Default::default() }, OnDone::Extract { dest, keep });
                    return;
                }
                if matches!(t.purpose, Purpose::BatchTest) {
                    let title = self.batch_title_for(&t.path);
                    self.start_progress(title, "vTest", test_args(&t.path, &t.password, &[]), JobOpts { total: Some(size), packed: Some(packed.max(fsz)), files_total: Some(files), ..Default::default() }, OnDone::Test);
                    return;
                }
                let tree = Tree::build(&data.entries);
                let mut expanded = HashSet::new();
                let tops = &tree.nodes[0].children;
                if tops.len() == 1 && tree.nodes[tops[0]].dir {
                    expanded.insert(tops[0]);
                }
                self.status = self.tf("statusArc", &[&files.to_string(), &fmt_size(tree.nodes[0].total), &fmt_size(fsz)]);
                let (path, nest) = match nested {
                    Some((inner, dir, kind)) => (inner, Some(Nest { outer: t.path.clone(), kind, dir })),
                    None => (t.path, None),
                };
                self.arch = Some(Opened { path, password: t.password, data, tree, expanded, selected: HashSet::new(), anchor: None, flat: vec![], dirty: true, size, packed: packed.max(fsz), files, folders, cwd: 0, nest });
                if matches!(t.purpose, Purpose::ExtractDialog) {
                    self.cmd_extract();
                }
            }
        }
    }

    // ---- jobs
    /// Queues a progress dialog for a new 7-Zip job: starts the process `args` with `opts` and
    /// puts a `Modal::Progress` on `pending`. `title` is the window title, `verb` the translation
    /// key of the word for the activity and `on_done` what happens after a successful end. Does nothing
    /// without 7-Zip.
    pub fn start_progress(&mut self, title: String, verb: &'static str, args: Vec<String>, opts: JobOpts, on_done: OnDone) {
        let Some(sz) = &self.sz else { return };
        let job = Job::start(&sz.exe, args, opts);
        self.pending.push(Modal::Progress(Box::new(ProgressDlg::new(title, verb, job, on_done))));
    }

    /// Starts the extraction described by `p` with a progress dialog. An empty destination gives an
    /// error message instead.
    pub fn start_extract(&mut self, p: ExtractParams) {
        if p.dest.as_os_str().is_empty() {
            self.msg_err(&err("E_DEST_EMPTY"));
            return;
        }
        let opts = ExtractOpts { archive: p.archive.clone(), dest: p.dest.clone(), password: p.password, keep_paths: p.keep_paths, mode: p.mode, items: p.items };
        let title = self.tr.t("tExtract");
        self.start_progress(title, "vExtract", extract_args(&opts), JobOpts { total: Some(p.total), packed: Some(p.packed), files_total: Some(p.files), cwd: opts.cwd(), ..Default::default() }, OnDone::Extract { dest: p.dest, keep: None });
    }

    /// Starts a checksum job over files on disk; the result opens a `Modal::HashView`.
    pub fn start_hash_disk(&mut self, paths: Vec<PathBuf>) {
        let title = self.tr.t("tHash");
        self.start_progress(title, "vHash", hash_files_args(&paths), JobOpts::default(), OnDone::Hash);
    }

    /// Extracts a single item (node `node` of the open archive) into a new temp folder, with a progress
    /// dialog; when done the extracted file is opened with the system's default program. Used for a
    /// double click on a file. The folder is deleted when the program ends.
    pub fn start_fetch(&mut self, node: usize) {
        let Some(a) = &self.arch else { return };
        let n = &a.tree.nodes[node];
        if !crate::core::valid_file_name(&n.name) {
            return;
        }
        let Ok(dir) = crate::core::private_temp_dir("") else { return };
        self.tmp_dirs.push(dir.clone());
        let file = dir.join(&n.name);
        let args = fetch_args(&a.path, &a.password, &dir, &n.orig);
        let total = n.size;
        let title = self.tr.t("tFetch");
        self.start_progress(title, "vWork", args, JobOpts { total: Some(total), files_total: Some(1), ..Default::default() }, OnDone::Fetch { file });
    }

    /// Starts dragging the selection out of the window, which needs the files to exist first.
    ///
    /// `nid` is the item the drag started on; if it is not selected the selection becomes just it.
    /// Does nothing unless Wayland drag and drop is available (`crate::wldnd::available`) and no
    /// preparation or drag is running. The top-level selected items are extracted (overwriting,
    /// with paths) into a new temp folder by a job without progress window; `poll_drag` finishes
    /// the work. The status bar shows the extract text meanwhile.
    fn begin_drag(&mut self, nid: usize) {
        if !crate::wldnd::available() || self.drag.is_some() || crate::wldnd::dragging() {
            return;
        }
        let (Some(sz), Some(a)) = (&self.sz, &mut self.arch) else { return };
        if !a.selected.contains(&nid) {
            a.selected.clear();
            a.selected.insert(nid);
        }
        let (items, total, _packed, _files) = a.sizing(true);
        let rel: Vec<PathBuf> = a.top_selected().iter().map(|&n| PathBuf::from(&a.tree.nodes[n].orig)).collect();
        let Ok(dir) = crate::core::private_temp_dir("drag-") else { return };
        self.tmp_dirs.push(dir.clone());
        let opts = ExtractOpts { archive: a.path.clone(), dest: dir.clone(), password: a.password.clone(), keep_paths: true, mode: "aoa".into(), items };
        let job = Job::start(&sz.exe, extract_args(&opts), JobOpts { total: Some(total), cwd: opts.cwd(), ..Default::default() });
        self.status = self.tr.t("tExtract");
        self.drag = Some(DragPrep { job, dir, rel });
    }

    /// Called every frame. While a drag is running the cursor is the grabbing hand. While the
    /// preparation job runs it keeps repainting. When it has ended with exit code 0 or 1 (1 is
    /// a warning) and the primary button is still held, the extracted files that exist are handed to
    /// `crate::wldnd::start_drag`; if the button was released meanwhile, the extraction is just
    /// wasted. Afterwards the status bar is restored.
    fn poll_drag(&mut self, ctx: &egui::Context) {
        if crate::wldnd::dragging() {
            ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
            ctx.request_repaint();
        }
        let Some(d) = &self.drag else { return };
        if !d.job.is_done() {
            ctx.request_repaint();
            return;
        }
        let d = self.drag.take().unwrap();
        let ok = matches!(d.job.rc(), Some(0) | Some(1));
        let paths: Vec<PathBuf> = d.rel.iter().map(|r| d.dir.join(r)).filter(|p| p.exists()).collect();
        if ok && !paths.is_empty() && ctx.input(|i| i.pointer.any_down()) {
            crate::wldnd::start_drag(paths);
        }
        self.set_ready_status();
        if let Some(a) = &self.arch {
            self.status = self.tf("statusArc", &[&a.files.to_string(), &fmt_size(a.tree.nodes[0].total), &fmt_size(a.packed)]);
        }
    }

    /// Queues the Add to archive dialog filled with `items` (path and folder flag); empty for a new
    /// archive from scratch.
    pub fn push_create(&mut self, items: Vec<(PathBuf, bool)>) {
        let dlg = CreateDlg::new(self, items);
        self.pending.push(Modal::Create(Box::new(dlg)));
    }

    // ---- batch mode (right-click entries run these)
    /// Starts the next batch task, or closes the window when the queue is empty (which ends the
    /// program; solo dialogs end the same way once they are closed).
    ///
    /// For the extract and test tasks the archive is opened with the matching batch `Purpose`,
    /// which turns into a progress window as soon as the listing is there. `QuickAdd` builds
    /// the options directly (default name, first method of the format) and calls `start_create`.
    pub fn next_batch(&mut self) {
        let Some(task) = self.batch.pop() else {
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        };
        match task {
            Task::ExtractHere(p) => {
                if self.cfg.extract_folder {
                    // into a folder named after the archive (not twice when it has one top folder)
                    let dest = p.parent().map(|d| d.join(folder_name_for(&p))).unwrap_or_default();
                    self.open_archive(p, String::new(), Purpose::BatchExtract { dest, smart: true });
                } else {
                    // loose, into the folder of the archive
                    let dest = p.parent().map(|d| d.to_path_buf()).unwrap_or_default();
                    self.open_archive(p, String::new(), Purpose::BatchExtract { dest, smart: false });
                }
            }
            Task::ExtractTo(p) => {
                let dest = p.parent().map(|d| d.join(folder_name_for(&p))).unwrap_or_default();
                self.open_archive(p, String::new(), Purpose::BatchExtract { dest, smart: false });
            }
            Task::Test(p) => self.open_archive(p, String::new(), Purpose::BatchTest),
            Task::QuickAdd { fmt, sources } => {
                let items: Vec<(PathBuf, bool)> = sources.iter().map(|p| (p.clone(), p.is_dir())).collect();
                let mut o = CreateOpts { fmt: fmt.clone(), sources, ..Default::default() };
                o.out = default_archive_name(&items, &fmt);
                o.method = methods_for(&fmt).first().map(|s| s.to_string()).unwrap_or_default();
                let _ = self.start_create(o);
            }
        }
    }

    // ---- commands
    /// Command "Open": queues a file picker that opens the chosen archive.
    pub fn cmd_open(&mut self) {
        let p = Picker::new(self.tr.t("pickArc"), PickMode::File, PickTarget::OpenArchive, &self.cfg.last_dir);
        self.pending.push(Modal::Picker(Box::new(p)));
    }
    /// Command "New": the Add to archive dialog without items.
    pub fn cmd_new(&mut self) {
        self.push_create(vec![]);
    }
    /// Command "Extract": the Extract dialog for the open archive, preset to the archive's folder and
    /// to the selection if there is one. A message asks to open an archive first if there is none.
    pub fn cmd_extract(&mut self) {
        let Some(a) = &self.arch else {
            let m = self.t("openFirst");
            self.msg(m);
            return;
        };
        let dest = a.shown_path().parent().map(|d| d.to_string_lossy().to_string()).unwrap_or_default();
        let dlg = ExtractDlg { archive: a.path.clone(), password: a.password.clone(), dest, nsel: a.selected.len(), only_sel: !a.selected.is_empty(), mode: "aoa".into(), keep: true };
        self.pending.push(Modal::Extract(Box::new(dlg)));
    }
    /// Command "Test": tests the selected items of the open archive (the whole archive when
    /// nothing is selected) with a progress dialog, or asks to open an archive first.
    pub fn cmd_test(&mut self) {
        let Some(a) = &self.arch else {
            let m = self.t("openFirst");
            self.msg(m);
            return;
        };
        // like 7-Zip File Manager: the selected items (the right-clicked one is selected by the
        // click), the whole archive when nothing is selected
        let (items, size, packed, files) = a.sizing(true);
        let args = if items.is_empty() {
            test_args(a.shown_path(), &a.password, &[])
        } else if a.nest.is_some() {
            // the items belong to the tar inside the compressed file
            test_args(&a.path, "", &items)
        } else {
            test_args(a.shown_path(), &a.password, &items)
        };
        let jo = JobOpts { total: Some(size), packed: Some(packed), files_total: Some(files), ..Default::default() };
        let title = self.tr.t("tTest");
        self.start_progress(title, "vTest", args, jo, OnDone::Test);
    }
    /// Command "Properties": the properties dialog of the open archive, once at a time.
    pub fn cmd_info(&mut self) {
        if self.arch.is_none() {
            let m = self.t("openFirst");
            self.msg(m);
        } else if !self.has_modal(|m| matches!(m, Modal::Props)) {
            self.pending.push(Modal::Props);
        }
    }
    // ---- editing the open archive
    /// Checks that an archive is open and that its format can be changed; otherwise shows the
    /// matching message and returns `false`.
    fn can_edit(&mut self) -> bool {
        let Some(a) = &self.arch else {
            let m = self.t("openFirst");
            self.msg(m);
            return false;
        };
        if !a.editable() {
            let m = self.t("eReadOnly");
            self.msg(m);
            return false;
        }
        true
    }
    /// Runs an archive-changing 7-Zip command with a progress dialog; afterwards the archive is
    /// listed again (`OnDone::Edit`).
    fn start_edit(&mut self, args: Vec<String>, cwd: Option<PathBuf>, stage: Option<TempDirGuard>) {
        let Some(a) = &self.arch else { return };
        let title = self.tr.t("tEdit");
        let (open, password, then, replace) = match &a.nest {
            // a compressed tar: change the inner tar, compress it again, replace the real file
            Some(n) => {
                let out = n.dir.0.join("recompressed.out");
                let _ = std::fs::remove_file(&out);
                (n.outer.clone(), String::new(), vec![recompress_args(n.kind, &out, &a.path)], Some((out, n.outer.clone())))
            }
            None => (a.path.clone(), a.password.clone(), vec![], None),
        };
        self.start_progress(title, "vWork", args, JobOpts { cwd, then, ..Default::default() }, OnDone::Edit { open, password, stage, replace });
    }
    /// Command "Add files": a picker for files and folders that are then added to the open archive.
    pub fn cmd_add_files(&mut self) {
        if !self.can_edit() {
            return;
        }
        let p = Picker::new(self.tr.t("cPickItems"), PickMode::Multi, PickTarget::ArchiveAdd, &self.cfg.last_dir);
        self.pending.push(Modal::Picker(Box::new(p)));
    }
    /// Adds files and folders to the open archive at once (top level, the archive's own format and
    /// password), with a progress dialog. Used by the picker and by files dropped on the window.
    pub fn add_to_open(&mut self, paths: Vec<PathBuf>, dest: &str) {
        if paths.is_empty() || !self.can_edit() {
            return;
        }
        let a = self.arch.as_ref().unwrap();
        if dest.is_empty() {
            let args = add_args(&a.path, &a.password, &paths);
            self.start_edit(args, None, None);
        } else {
            match stage_for_add(dest, &paths) {
                Ok((stage, top)) => {
                    let args = add_args(&a.path, &a.password, &[top]);
                    self.start_edit(args, Some(stage.clone()), Some(TempDirGuard(stage)));
                }
                Err(e) => self.msg(e.to_string()),
            }
        }
    }
    /// The folder of the open archive that files dropped at `pos` (a point in the window, if
    /// known) belong into, as a path with `/` (empty: the top level).
    ///
    /// A folder row or tile under the pointer is the target; a file row or tile stands for the
    /// folder it is in. Without a pointer position the single selected item decides, and in the
    /// icon view the folder being shown.
    pub fn drop_dir(&self, pos: Option<egui::Pos2>) -> String {
        self.drop_target(pos).0
    }
    /// Like [`App::drop_dir`], also giving the rectangle of the row or tile under the pointer (to
    /// highlight it) when there is one.
    fn drop_target(&self, pos: Option<egui::Pos2>) -> (String, Option<egui::Rect>) {
        let Some(a) = &self.arch else { return (String::new(), None) };
        let icons = self.cfg.view == "icons";
        let of_node = |nid: usize| -> String {
            let n = &a.tree.nodes[nid];
            if n.dir {
                n.key.clone()
            } else {
                n.key.rsplit_once('/').map(|x| x.0.to_string()).unwrap_or_default()
            }
        };
        if let Some(p) = pos {
            if let Some((nid, r)) = self.row_rects.iter().find(|(_, r)| r.contains(p)) {
                return (of_node(*nid), Some(*r));
            }
            // not over a row: the folder being shown (icon view) or the top level (list view)
            return (if icons { a.tree.nodes[a.cwd].key.clone() } else { String::new() }, None);
        }
        if icons {
            return (a.tree.nodes[a.cwd].key.clone(), None);
        }
        if a.selected.len() == 1 {
            return (of_node(*a.selected.iter().next().unwrap()), None);
        }
        (String::new(), None)
    }
    /// Command "Delete": asks for confirmation, then removes the selected items from the archive.
    pub fn cmd_delete(&mut self) {
        if !self.can_edit() {
            return;
        }
        let a = self.arch.as_ref().unwrap();
        let top = a.top_selected();
        if top.is_empty() {
            return;
        }
        let items: Vec<String> = top.iter().map(|&i| a.tree.nodes[i].orig.clone()).collect();
        let what = if top.len() == 1 { a.tree.nodes[top[0]].name.clone() } else { self.tr.tf("delItems", &[&top.len().to_string()]) };
        let solid = a.data.props.iter().any(|(k, v)| k == "Solid" && v.starts_with('+')) && a.data.props.iter().any(|(k, v)| k == "Type" && v.eq_ignore_ascii_case("7z"));
        self.pending.push(Modal::ConfirmDel { items, what, solid });
    }
    /// Runs the deletion after it was confirmed.
    pub fn do_delete(&mut self, items: Vec<String>) {
        let Some(a) = &self.arch else { return };
        let args = delete_args(&a.path, &a.password, &items);
        self.start_edit(args, None, None);
    }
    /// Command "Rename": asks for a new name for the single selected item.
    pub fn cmd_rename(&mut self) {
        if !self.can_edit() {
            return;
        }
        let a = self.arch.as_ref().unwrap();
        if a.selected.len() != 1 {
            return;
        }
        let n = &a.tree.nodes[*a.selected.iter().next().unwrap()];
        let (key, input) = (n.key.clone(), n.name.clone());
        if !self.has_modal(|m| matches!(m, Modal::Rename { .. })) {
            self.pending.push(Modal::Rename { key, input });
        }
    }
    /// Renames the item with path `key` to `new_name` (a plain name, not a path). An empty name, a
    /// name with a slash or one that a sibling already has gives a message instead.
    pub fn do_rename(&mut self, key: &str, new_name: &str) {
        let new_name = new_name.trim();
        let Some(a) = &self.arch else { return };
        let (parent, old_name) = match key.rsplit_once('/') {
            Some((p, n)) => (p.to_string(), n.to_string()),
            None => (String::new(), key.to_string()),
        };
        let new_key = if parent.is_empty() { new_name.to_string() } else { format!("{parent}/{new_name}") };
        let taken = a.data.entries.iter().any(|e| e.key == new_key || e.key.starts_with(&format!("{new_key}/")));
        if !crate::core::valid_file_name(new_name) || new_name == old_name || taken {
            let m = self.t("rnInvalid");
            self.msg(m);
            return;
        }
        let pairs = rename_pairs(&a.data.entries, key, &new_key);
        if pairs.is_empty() {
            return;
        }
        let args = rename_args(&a.path, &a.password, &pairs);
        self.start_edit(args, None, None);
    }
    /// Command "Open" for the single selected item: a folder is entered (icon view) or expanded
    /// (list), a file is extracted to a temp folder and opened with the default program.
    pub fn cmd_open_item(&mut self) {
        let icons = self.cfg.view == "icons";
        let Some(a) = &mut self.arch else { return };
        if a.selected.len() != 1 {
            return;
        }
        let nid = *a.selected.iter().next().unwrap();
        if a.tree.nodes[nid].dir {
            if icons {
                a.cwd = nid;
                a.selected.clear();
                a.anchor = None;
            } else {
                if !a.expanded.remove(&nid) {
                    a.expanded.insert(nid);
                }
                a.dirty = true;
            }
        } else {
            self.start_fetch(nid);
        }
    }
    /// Command "Copy path": puts the paths (inside the archive) of the top-level selected items on
    /// the clipboard, one per line.
    pub fn cmd_copy_path(&mut self) {
        let Some(a) = &self.arch else { return };
        let text: Vec<String> = a.top_selected().iter().map(|&i| a.tree.nodes[i].key.clone()).collect();
        if text.is_empty() {
            return;
        }
        self.ctx.copy_text(text.join("\n"));
        self.status = self.tr.t("pathCopied");
    }
    /// Selects every row of the list view, or every tile of the current folder in the icon view.
    pub fn select_all(&mut self) {
        let icons = self.cfg.view == "icons";
        if let Some(a) = &mut self.arch {
            a.selected = if icons { a.tree.nodes[a.cwd].children.iter().copied().collect() } else { a.flat.iter().map(|x| x.0).collect() };
        }
    }
    /// Carries out a choice of the right-click menu.
    pub fn menu_apply(&mut self, act: MenuAct) {
        match act {
            MenuAct::Open => self.cmd_open_item(),
            MenuAct::Extract => self.cmd_extract(),
            MenuAct::AddFiles => self.cmd_add_files(),
            MenuAct::Rename => self.cmd_rename(),
            MenuAct::Delete => self.cmd_delete(),
            MenuAct::Test => self.cmd_test(),
            MenuAct::CopyPath => self.cmd_copy_path(),
            MenuAct::SelectAll => self.select_all(),
            MenuAct::Info => self.cmd_info(),
        }
    }
    /// Whether a dialog accepted by `f` is open or waiting in `pending`; used to avoid duplicates.
    pub fn has_modal(&self, f: impl Fn(&Modal) -> bool) -> bool {
        self.modals.iter().any(|e| f(&e.1)) || self.pending.iter().any(|m| f(m))
    }
    /// Command "Checksum": the dialog that asks what to compute checksums of, once at a time.
    pub fn cmd_hash(&mut self) {
        if !self.has_modal(|m| matches!(m, Modal::HashChoose)) {
            self.pending.push(Modal::HashChoose);
        }
    }
    /// Command "Benchmark": the benchmark dialog (which starts a run at once), once at a time; a
    /// message without 7-Zip.
    pub fn cmd_bench(&mut self) {
        let Some(sz) = self.sz.clone() else {
            let m = self.tr.tf("no7z", &[&app_dir().to_string_lossy()]);
            self.msg(m);
            return;
        };
        if !self.has_modal(|m| matches!(m, Modal::Bench(_))) {
            self.pending.push(Modal::Bench(Box::new(BenchDlg::new(sz, &self.sys))));
        }
    }
    /// Command "Settings": the settings dialog, once at a time.
    pub fn cmd_settings(&mut self) {
        if !self.has_modal(|m| matches!(m, Modal::Settings(_))) {
            self.pending.push(Modal::Settings(Box::new(SettingsDlg::default())));
        }
    }

    /// Routes the result of a picker to whatever asked for it (`target`), which is either the
    /// program itself (open an archive, checksum files on disk) or the topmost dialog of the
    /// matching kind on the stack (Extract destination, Create items, Create output folder).
    /// `cur_dir` is the folder the picker ended in and is remembered as `cfg.last_dir`. A
    /// cancelled picker or a result that does not fit the target does nothing.
    pub fn route_pick(&mut self, target: PickTarget, res: PickResult, cur_dir: String) {
        if !cur_dir.is_empty() {
            self.cfg.last_dir = cur_dir;
            self.cfg.save();
        }
        match (target, res) {
            (PickTarget::OpenArchive, PickResult::Path(p)) => self.open_archive(p, String::new(), Purpose::Normal),
            (PickTarget::ArchiveAdd, PickResult::Multi(v)) => {
                let dest = self.drop_dir(None);
                self.add_to_open(v.into_iter().map(|x| x.0).collect(), &dest)
            }
            (PickTarget::HashDisk, PickResult::Multi(v)) => self.start_hash_disk(v.into_iter().map(|x| x.0).collect()),
            (PickTarget::ExtractDest, PickResult::Path(p)) => {
                if let Some(d) = self.modals.iter_mut().rev().find_map(|e| if let Modal::Extract(d) = &mut e.1 { Some(d) } else { None }) {
                    d.dest = p.to_string_lossy().to_string();
                }
            }
            (PickTarget::CreateItems, PickResult::Multi(v)) => {
                if let Some(d) = self.modals.iter_mut().rev().find_map(|e| if let Modal::Create(d) = &mut e.1 { Some(d) } else { None }) {
                    d.add_items(v);
                }
            }
            (PickTarget::CreateOutDir, PickResult::Path(p)) => {
                if let Some(d) = self.modals.iter_mut().rev().find_map(|e| if let Modal::Create(d) = &mut e.1 { Some(d) } else { None }) {
                    d.set_out_dir(&p);
                }
            }
            (PickTarget::BenchSave, PickResult::Path(p)) => {
                let text = std::mem::take(&mut self.bench_save);
                // never overwrite: an existing name gets " (2)", " (3)" …
                let mut path = p.clone();
                let mut n = 2;
                while path.exists() {
                    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
                    path = p.with_file_name(format!("{stem} ({n}){ext}"));
                    n += 1;
                }
                match std::fs::write(&path, text) {
                    Ok(_) => {
                        let m = self.tf("bnSaved", &[&path.to_string_lossy()]);
                        self.status = m.clone();
                        self.msg(m);
                    }
                    Err(e) => {
                        let m = self.tf("bnSaveFail", &[&e.to_string()]);
                        self.msg(m);
                    }
                }
            }
            (PickTarget::BenchSave, _) => self.bench_save.clear(),
            _ => {}
        }
    }

    /// Files dropped on a window of this program (X11/Windows/macOS through egui, Wayland through
    /// `wldnd`): an open "Add to archive" window gets them as items, an open "Extract" window as the
    /// destination, otherwise the choice window asks what to do.
    ///
    /// Called every frame; collects the Wayland drops and the drops reported by egui (each drop is
    /// one list of paths) and always empties them, but does nothing with them in batch mode. For
    /// each list: when Wayland routing is active (`crate::wldnd::available`) the topmost Create dialog
    /// gets the items, else the topmost Extract dialog gets its destination (a folder itself, a
    /// file its folder), because the dialogs are separate windows that cannot see the drop. Without
    /// that routing, a drop is left alone when a Create or Extract dialog is open and the
    /// dialogs are embedded in the main window (the dialog reads the drop itself). In all other
    /// cases a `Modal::Drop` dialog with the paths is queued.
    fn handle_drop(&mut self) {
        let mut lists: Vec<Vec<PathBuf>> = crate::wldnd::take_drops();
        let native: Vec<PathBuf> = self.ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if !native.is_empty() {
            lists.push(native);
        }
        if self.batch_mode {
            return;
        }
        for dropped in lists {
            if dropped.is_empty() {
                continue;
            }
            // items dragged out of our own archive and dropped back on our own window: ignore, or
            // they would be added to the archive they came from
            let own = format!("u7z-drag-{}-", std::process::id());
            if dropped.iter().any(|p| p.components().any(|c| c.as_os_str().to_string_lossy().starts_with(&own))) {
                continue;
            }
            // windows that are separate OS windows read egui's own drop events themselves
            let routed = crate::wldnd::available();
            if routed {
                if let Some(d) = self.modals.iter_mut().rev().find_map(|e| if let Modal::Create(d) = &mut e.1 { Some(d) } else { None }) {
                    d.add_items(dropped.iter().map(|p| (p.clone(), p.is_dir())).collect());
                    continue;
                }
                if let Some(d) = self.modals.iter_mut().rev().find_map(|e| if let Modal::Extract(d) = &mut e.1 { Some(d) } else { None }) {
                    if let Some(p) = dropped.first() {
                        d.dest = if p.is_dir() { p.clone() } else { p.parent().map(|x| x.to_path_buf()).unwrap_or_default() }.to_string_lossy().to_string();
                    }
                    continue;
                }
            } else if self.modals.iter().any(|e| matches!(e.1, Modal::Create(_) | Modal::Extract(_))) && self.ctx.embed_viewports() {
                continue;
            }
            // an editable archive is open and what arrives is not an archive: add it right there
            let all_arc = dropped.iter().all(|p| p.is_file() && looks_like_archive(p));
            if !all_arc && self.arch.as_ref().is_some_and(|a| a.editable()) && !self.has_modal(|m| matches!(m, Modal::Progress(_))) {
                // where in the archive: the folder under the pointer when it is known
                let pos = if crate::wldnd::available() { crate::wldnd::pos().map(|(x, y)| egui::pos2(x, y)) } else { None }.or_else(|| self.ctx.input(|i| i.pointer.latest_pos()));
                // without a position the folder that was under the pointer last decides
                let dest = if pos.is_some() { self.drop_dir(pos) } else { self.hover_dir.borrow().clone().unwrap_or_else(|| self.drop_dir(None)) };
                self.add_to_open(dropped, &dest);
                continue;
            }
            // the folder of the open archive under the pointer: "add to the open archive" in the
            // dialog puts the files there
            let pos = if crate::wldnd::available() { crate::wldnd::pos().map(|(x, y)| egui::pos2(x, y)) } else { None }.or_else(|| self.ctx.input(|i| i.pointer.latest_pos()));
            let dest = if pos.is_some() { self.drop_dir(pos) } else { self.hover_dir.borrow().clone().unwrap_or_else(|| self.drop_dir(None)) };
            self.pending.push(Modal::Drop(Box::new(DropDlg { paths: dropped, dest })));
        }
    }

    /// While files are dragged over one of the windows (egui's hovered files, or the Wayland hover
    /// state) paints a translucent dark layer with a frame and the drop hint text over the whole main
    /// window. Never in batch mode.
    fn drop_overlay(&self, ctx: &egui::Context) {
        if self.batch_mode || (ctx.input(|i| i.raw.hovered_files.is_empty()) && !crate::wldnd::hovering()) {
            *self.hover_dir.borrow_mut() = None;
            return;
        }
        let r = ctx.content_rect();
        let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("drop_overlay")));
        let col = ctx.global_style().visuals.selection.bg_fill;
        p.rect_filled(r, 0.0, egui::Color32::from_black_alpha(150));
        p.rect_stroke(r.shrink(10.0), 8.0, egui::Stroke::new(3.0, col), egui::StrokeKind::Inside);
        p.text(r.center(), egui::Align2::CENTER_CENTER, self.tr.t("dropHint"), egui::FontId::proportional(26.0), egui::Color32::WHITE);
        if self.arch.as_ref().is_some_and(|a| a.editable()) {
            let pos = if crate::wldnd::available() { crate::wldnd::pos().map(|(x, y)| egui::pos2(x, y)) } else { None }.or_else(|| ctx.input(|i| i.pointer.latest_pos()));
            let (dest, rect) = self.drop_target(pos);
            *self.hover_dir.borrow_mut() = Some(dest.clone());
            if let Some(r) = rect {
                p.rect_stroke(r, 2.0, egui::Stroke::new(2.0, egui::Color32::WHITE), egui::StrokeKind::Inside);
                p.rect_filled(r, 2.0, col.gamma_multiply(0.6));
            }
            let into = if dest.is_empty() { "/".to_string() } else { format!("/{dest}/") };
            p.text(r.center() + egui::vec2(0.0, 40.0), egui::Align2::CENTER_CENTER, self.tr.tf("dropInto", &[&into]), egui::FontId::proportional(18.0), egui::Color32::WHITE);
        }
    }

    /// Runs this program again as a separate process with its own progress window, exactly like the
    /// right-click entries: the command line is `args` followed by `paths` (for example
    /// `extract-here` and the archives). A start failure is shown in a message box.
    pub fn spawn_self(&mut self, args: &[&str], paths: &[PathBuf]) {
        let res = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(args).args(paths).spawn());
        if let Err(e) = res {
            self.msg(e.to_string());
        }
    }

    /// Test hook: runs the next step of the script `U7Z_SCRIPT` as if a user had done it. Used for
    /// screenshots and automated checks; it is called every frame with the frame number.
    ///
    /// # Timing
    ///
    /// The script is a list of steps separated by `;` (empty steps are skipped). Each step is
    /// `key=value`, split at the first `=`; a step without `=` has an empty value. One step runs
    /// at most every 8 frames, the first one not before frame 6. A step waits while an archive is
    /// being opened, and while any dialog is open, with the exception of `close`. Unknown keys and
    /// unknown values are ignored. The screenshot (`SHOT`) is taken only after all steps have run.
    ///
    /// # Steps
    ///
    /// Editing steps: `rename=old/path|newname`, `delete=path|path…` and `addto=folder|file|file…` act on the
    /// open archive like the menu entries (without confirmation).
    ///
    /// | Step | Effect |
    /// |---|---|
    /// | `open=PATH` | Opens the archive (same as the Open command, purpose normal). The next steps wait until it is loaded. |
    /// | `expand=1` | Expands every folder of the open archive in the list view (the value is not looked at). |
    /// | `selall=1` | Selects all rows that the list view has built (`Opened::flat`, so with expanded folders their contents too). Does nothing in the icon view as long as the list view has never been drawn. |
    /// | `cd=1` | Icon view: enters the first child of the current folder (folders sort first); nothing if it has none. |
    /// | `dlg=NAME` | Opens a dialog or runs a command. `NAME` is one of `create` (new archive), `extract`, `props`, `hash`, `bench`, `settings`, `open` (file picker), `test` (runs the test with a progress dialog). The commands that need an archive show the "open an archive first" message if none is open. |
    /// | `add=P1\|P2` | Opens the Add to archive dialog with these files and folders; the paths are separated by `\|`. |
    /// | `hashdisk=P1\|P2` | Calculates the checksums of these files on disk and shows the result window. |
    /// | `drop=P1\|P2` | Opens the drop choice dialog as if these paths had been dropped (separated by `\|`). |
    /// | `theme=NAME` | Sets the theme: `light`, `dark`, `oled` or anything else for the system theme. Like the setting it is saved to the settings file. |
    /// | `lang=CODE` | Sets the language (a code of the translation table such as `en`, `tr`, `de`, `fr`, `es`, `ru`, `zh`). Also saved to the settings file. |
    /// | `close` | Closes the topmost dialog. The only step that does not wait for the dialogs to go away. |
    ///
    /// Example: `open=/tmp/a.7z;expand=1;selall=1;dlg=extract` opens the archive, expands all
    /// folders, selects everything and shows the Extract dialog; `SHOT` then takes the picture.
    /// Because steps wait while a dialog is open, a script that wants several dialogs one after
    /// another has to separate them with `close`, for example `dlg=props;close;dlg=settings`.
    fn run_script(&mut self, frame: u64) {
        if self.script.is_empty() || frame < self.script_next || self.open_task.is_some() {
            return;
        }
        if !self.modals.is_empty() && !self.script[0].starts_with("close") {
            return;
        }
        let a = self.script.remove(0);
        self.script_next = frame + 8;
        let (k, v) = a.split_once('=').unwrap_or((a.as_str(), ""));
        match k {
            "open" => self.open_archive(PathBuf::from(v), String::new(), Purpose::Normal),
            "selall" => {
                if let Some(a) = &mut self.arch {
                    a.selected = a.flat.iter().map(|x| x.0).collect();
                }
            }
            "expand" => {
                if let Some(a) = &mut self.arch {
                    a.expanded = (0..a.tree.nodes.len()).filter(|&i| a.tree.nodes[i].dir).collect();
                    a.dirty = true;
                }
            }
            "close" => {
                self.modals.pop();
            }
            "cd" => {
                if let Some(a) = &mut self.arch {
                    if let Some(&c) = a.tree.nodes[a.cwd].children.first() {
                        a.cwd = c;
                    }
                }
            }
            "rename" => {
                if let Some((k, n)) = v.split_once('|') {
                    self.do_rename(k, n);
                }
            }
            "delete" => self.do_delete(v.split('|').map(|s| s.to_string()).collect()),
            "addto" => {
                // addto=folder/in/archive|file|file…  (an empty folder name is the top level)
                let mut it = v.split('|');
                let dest = it.next().unwrap_or("").to_string();
                self.add_to_open(it.filter(|s| !s.is_empty()).map(PathBuf::from).collect(), &dest);
            }
            "hashdisk" => self.start_hash_disk(v.split('|').filter(|s| !s.is_empty()).map(PathBuf::from).collect()),
            "drop" => {
                let paths: Vec<PathBuf> = v.split('|').filter(|s| !s.is_empty()).map(PathBuf::from).collect();
                self.pending.push(Modal::Drop(Box::new(DropDlg { paths, dest: String::new() })));
            }
            "add" => {
                let items: Vec<(PathBuf, bool)> = v.split('|').filter(|s| !s.is_empty()).map(|s| (PathBuf::from(s), PathBuf::from(s).is_dir())).collect();
                self.push_create(items);
            }
            "dlg" => match v {
                "create" => self.cmd_new(),
                "extract" => self.cmd_extract(),
                "props" => self.cmd_info(),
                "hash" => self.cmd_hash(),
                "bench" => self.cmd_bench(),
                "settings" => self.cmd_settings(),
                "open" => self.cmd_open(),
                "test" => self.cmd_test(),
                _ => {}
            },
            "theme" => self.set_theme(v),
            "lang" => self.set_lang(v),
            _ => {}
        }
    }

    // ---- main window
    /// The button row: New, Open, Extract, Test, Properties, Checksum, Benchmark on the left, Settings
    /// on the right. A click is remembered and the command runs after the row has been drawn.
    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let items: [(&str, fn(&mut App)); 7] = [
            ("bNew", App::cmd_new),
            ("bOpen", App::cmd_open),
            ("bExtract", App::cmd_extract),
            ("bTest", App::cmd_test),
            ("bInfo", App::cmd_info),
            ("bHash", App::cmd_hash),
            ("bBench", App::cmd_bench),
        ];
        let mut run: Option<fn(&mut App)> = None;
        let wide = ui.available_width() > 720.0;
        // wide: Settings sits at the right edge; narrow: all buttons wrap onto further lines
        let buttons = |ui: &mut egui::Ui| -> Option<fn(&mut App)> {
            let mut r = None;
            for (k, f) in items {
                let label = self.tr.t(k);
                if ui.add(egui::Button::new(label).min_size(egui::vec2(70.0, 32.0))).clicked() {
                    r = Some(f);
                }
            }
            r
        };
        if wide {
            ui.horizontal(|ui| {
                run = buttons(ui);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(egui::Button::new(self.tr.t("settings")).min_size(egui::vec2(70.0, 32.0))).clicked() {
                        run = Some(App::cmd_settings);
                    }
                });
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                run = buttons(ui);
                if ui.add(egui::Button::new(self.tr.t("settings")).min_size(egui::vec2(70.0, 32.0))).clicked() {
                    run = Some(App::cmd_settings);
                }
            });
        }
        if let Some(f) = run {
            f(self);
        }
    }

    /// The line under the toolbar with the path of the open archive; nothing if none is open.
    fn archive_bar(&mut self, ui: &mut egui::Ui) {
        if let Some(a) = &self.arch {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(self.tr.t("openWith") + ":").weak());
                ui.label(egui::RichText::new(a.shown_path().to_string_lossy()).strong());
            });
        }
    }

    /// File-manager style view (setting `"icons"`): the contents of the folder `Opened::cwd` as big
    /// icons.
    ///
    /// A header line shows an up button and the path of the folder. Below, a grid of tiles
    /// (104 x 92 points, 6 apart) is laid out in as many columns as fit; only the rows that are
    /// visible are drawn. Interaction:
    ///
    /// * click selects, Ctrl or Cmd click toggles, Shift click selects the range from the anchor
    ///   (positions in the children of `cwd`); a right click selects the tile unless it is
    ///   selected, then offers Extract, Test and Properties;
    /// * double click on a folder enters it (selection and anchor are cleared), on a file it
    ///   starts `start_fetch`; the up button goes to the parent folder;
    /// * pressing on a tile and dragging starts a drag out of the window (`begin_drag`).
    ///
    /// The closures only record what happened (click, double click, menu choice ...) because
    /// the archive is borrowed while drawing; the changes and commands are applied after the grid.
    /// Without an open archive a hint is shown.
    fn grid_ui(&mut self, ui: &mut egui::Ui) {
        let Some(a) = &mut self.arch else {
            ui.centered_and_justified(|ui| ui.weak(self.tr.t("emptyMsg")));
            return;
        };
        let tr = &self.tr;
        let labels = MenuLabels::new(tr);
        let editable = a.editable();
        let mut menu_act: Option<MenuAct> = None;
        let mut click: Option<(usize, egui::Modifiers)> = None;
        let mut dbl: Option<usize> = None;
        let mut go: Option<usize> = None;
        let mut drag_nid: Option<usize> = None;
        let mut rects: Vec<(usize, egui::Rect)> = vec![];
        let mut path = vec![];
        let mut c = a.cwd;
        while c != 0 {
            path.push(a.tree.nodes[c].name.clone());
            c = a.tree.nodes[c].parent;
        }
        path.reverse();
        ui.horizontal(|ui| {
            if ui.add_enabled(a.cwd != 0, egui::Button::new("..")).on_hover_text(tr.t("pickUp")).clicked() {
                go = Some(a.tree.nodes[a.cwd].parent);
            }
            ui.label(egui::RichText::new(format!("/{}", path.join("/"))).weak());
        });
        ui.add_space(4.0);
        let kids: Vec<usize> = a.tree.nodes[a.cwd].children.clone();
        const TW: f32 = 104.0;
        const TH: f32 = 92.0;
        const GAP: f32 = 6.0;
        let cols = (((ui.available_width() + GAP) / (TW + GAP)).floor() as usize).max(1);
        let rows = kids.len().div_ceil(cols);
        let text_col = ui.visuals().text_color();
        let sel_col = ui.visuals().selection.bg_fill;
        let hov_col = ui.visuals().widgets.hovered.weak_bg_fill;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, TH + GAP, rows, |ui, range| {
            ui.spacing_mut().item_spacing = egui::vec2(GAP, GAP);
            for r in range {
                ui.horizontal(|ui| {
                    for cidx in 0..cols {
                        let idx = r * cols + cidx;
                        if idx >= kids.len() {
                            break;
                        }
                        let nid = kids[idx];
                        let node = &a.tree.nodes[nid];
                        let (rect, resp) = ui.allocate_exact_size(egui::vec2(TW, TH), egui::Sense::click_and_drag());
                        rects.push((nid, rect));
                        if resp.drag_started_by(egui::PointerButton::Primary) {
                            drag_nid = Some(nid);
                        }
                        let p = ui.painter();
                        if a.selected.contains(&nid) {
                            p.rect_filled(rect, 6.0, sel_col);
                        } else if resp.hovered() {
                            p.rect_filled(rect, 6.0, hov_col);
                        }
                        let ic = egui::Rect::from_center_size(egui::pos2(rect.center().x, rect.top() + 34.0), egui::vec2(46.0, 46.0));
                        if node.dir {
                            crate::picker::paint_folder(p, ic.shrink2(egui::vec2(0.0, 4.0)));
                        } else {
                            crate::picker::paint_file(p, ic);
                        }
                        let mut job = egui::text::LayoutJob::simple(node.name.clone(), egui::FontId::proportional(12.5), text_col, TW - 8.0);
                        job.wrap.max_rows = 2;
                        job.wrap.break_anywhere = true;
                        job.halign = egui::Align::Center;
                        let g = p.layout_job(job);
                        p.galley(egui::pos2(rect.center().x, rect.top() + 62.0), g, text_col); // centred rows are anchored at their middle
                        let tip = if node.dir { node.name.clone() } else { format!("{}\n{}", node.name, fmt_size(node.size)) };
                        let resp = resp.on_hover_text(tip);
                        if resp.secondary_clicked() && !a.selected.contains(&nid) {
                            a.selected.clear();
                            a.selected.insert(nid);
                            a.anchor = Some(idx);
                        }
                        resp.context_menu(|ui| {
                            if let Some(m) = row_menu(ui, &labels, editable, a.selected.len() == 1) {
                                menu_act = Some(m);
                            }
                        });
                        if resp.double_clicked() {
                            dbl = Some(nid);
                        } else if resp.clicked() {
                            click = Some((idx, resp.ctx.input(|i| i.modifiers)));
                        }
                    }
                });
            }
        });
        if let Some((idx, m)) = click {
            let nid = kids[idx];
            if m.shift && a.anchor.is_some() {
                let (x, y) = (a.anchor.unwrap().min(idx), a.anchor.unwrap().max(idx));
                a.selected = kids[x..=y.min(kids.len() - 1)].iter().copied().collect();
            } else if m.command || m.ctrl {
                if !a.selected.remove(&nid) {
                    a.selected.insert(nid);
                }
                a.anchor = Some(idx);
            } else {
                a.selected.clear();
                a.selected.insert(nid);
                a.anchor = Some(idx);
            }
        }
        if let Some(g) = go {
            a.cwd = g;
            a.selected.clear();
            a.anchor = None;
        }
        if let Some(nid) = dbl {
            if a.tree.nodes[nid].dir {
                a.cwd = nid;
                a.selected.clear();
                a.anchor = None;
            } else {
                self.start_fetch(nid);
            }
        }
        if let Some(n) = drag_nid {
            self.begin_drag(n);
        }
        self.row_rects = rects;
        if let Some(m) = menu_act {
            self.menu_apply(m);
        }
    }

    /// The default list view: a table with the columns name, size, packed, modified, attributes and
    /// encrypted, one row per entry of `Opened::flat` (rebuilt first if `dirty`); only visible rows are
    /// drawn. The name cell is indented by the depth and has a triangle for folders that have children;
    /// a click on the triangle expands or collapses (sets `dirty`). The folder size is the sum of its
    /// files. Selection, right-click menu, drag start and double click work as in `grid_ui`, except that
    /// selection positions are indices into `flat` and a double click on a folder expands or collapses
    /// it instead of entering it. Without an open archive a hint is shown.
    fn table_ui(&mut self, ui: &mut egui::Ui) {
        let Some(a) = &mut self.arch else {
            ui.centered_and_justified(|ui| ui.weak(self.tr.t("emptyMsg")));
            return;
        };
        if a.dirty {
            a.rebuild_flat();
        }
        let tr = &self.tr;
        let heads: Vec<String> = ["colName", "colSize", "colPacked", "colModified", "colAttr", "colEnc", "colCrc", "colMethod", "colCreated", "colAccessed", "colComment", "colHost"].iter().map(|k| tr.t(k)).collect();
        let reset_label = tr.t("colsDefault");
        let mut col_toggle: Option<usize> = None;
        let mut col_reset = false;
        let yes = tr.t("yes");
        let hint = tr.t("colHint");
        let labels = MenuLabels::new(tr);
        let editable = a.editable();
        let order = self.col_order.clone();
        let mut menu_act: Option<MenuAct> = None;
        let mut click: Option<(usize, egui::Modifiers)> = None;
        let mut dbl: Option<usize> = None;
        let mut drag_nid: Option<usize> = None;
        let mut toggle: Option<usize> = None;
        let mut hdr_rects: Vec<(usize, egui::Rect)> = vec![];
        let mut rects: Vec<(usize, egui::Rect)> = vec![];
        let mut hdr_dropped: Option<usize> = None;
        let text_col = ui.visuals().text_color();
        let weak_col = ui.visuals().weak_text_color();
        let n = a.flat.len();
        // narrower than this the list scrolls sideways instead of squeezing the columns
        let need_w: f32 = order.iter().map(|&c| col_width(c)).sum::<f32>() + 8.0 * order.len() as f32 + 20.0;
        let avail_w = ui.available_width();
        egui::ScrollArea::horizontal().auto_shrink([false, false]).show(ui, |ui| {
            let h = ui.available_height();
            ui.allocate_ui(egui::vec2(avail_w.max(need_w), h), |ui| {
                let mut tb = TableBuilder::new(ui)
                    .id_salt(format!("tbl{order:?}"))
                    .striped(true)
                    .sense(egui::Sense::click_and_drag())
                    .resizable(true)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center));
                for &ci in &order {
                    tb = tb.column(match ci {
                        0 => Column::remainder().at_least(200.0).clip(true),
                        1 | 2 => Column::initial(col_width(ci)).at_least(40.0),
                        _ => Column::initial(col_width(ci)).at_least(40.0).clip(true),
                    });
                }
                tb.header(24.0, |mut h| {
                    for &ci in &order {
                        let (rect, _) = h.col(|ui| {
                            let resp = ui.interact(ui.max_rect(), ui.id().with(("hdr", ci)), egui::Sense::click_and_drag()).on_hover_text(hint.as_str());
                            ui.add(egui::Label::new(egui::RichText::new(&heads[ci]).strong()).selectable(false));
                            if resp.dragged() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                            }
                            // right-click on a title: choose which columns are shown
                            resp.context_menu(|ui| {
                                for (c, name) in heads.iter().enumerate() {
                                    let mut on = order.contains(&c);
                                    if ui.add_enabled(c != 0, egui::Checkbox::new(&mut on, name.as_str())).changed() {
                                        col_toggle = Some(c);
                                    }
                                }
                                ui.separator();
                                if ui.button(reset_label.as_str()).clicked() {
                                    col_reset = true;
                                    ui.close();
                                }
                            });
                            if resp.drag_stopped() {
                                hdr_dropped = Some(ci);
                            }
                        });
                        hdr_rects.push((ci, rect));
                    }
                })
                .body(|body| {
                    body.rows(22.0, n, |mut row| {
                        let (nid, depth) = a.flat[row.index()];
                        let node = &a.tree.nodes[nid];
                        row.set_selected(a.selected.contains(&nid));
                        let mut toggled = false;
                        for &ci in &order {
                            match ci {
                                0 => {
                                    row.col(|ui| {
                                        ui.add_space(depth as f32 * 16.0);
                                        let (r, resp) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::click());
                                        if node.dir && !node.children.is_empty() {
                                            let open = a.expanded.contains(&nid);
                                            let c = r.center();
                                            let pts = if open {
                                                vec![c + egui::vec2(-4.0, -2.5), c + egui::vec2(4.0, -2.5), c + egui::vec2(0.0, 3.5)]
                                            } else {
                                                vec![c + egui::vec2(-2.5, -4.0), c + egui::vec2(-2.5, 4.0), c + egui::vec2(3.5, 0.0)]
                                            };
                                            ui.painter().add(egui::Shape::convex_polygon(pts, weak_col, egui::Stroke::NONE));
                                            if resp.clicked() {
                                                toggle = Some(nid);
                                                toggled = true;
                                            }
                                        }
                                        crate::picker::paint_icon(ui, node.dir);
                                        ui.add(egui::Label::new(egui::RichText::new(&node.name).color(text_col)).truncate().selectable(false));
                                    });
                                }
                                1 => {
                                    row.col(|ui| {
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            if node.dir && node.total == 0 && node.nfiles == 0 {
                                                return;
                                            }
                                            ui.add(egui::Label::new(fmt_size(node.size)).selectable(false));
                                        });
                                    });
                                }
                                2 => {
                                    row.col(|ui| {
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            if let Some(p) = node.packed {
                                                ui.add(egui::Label::new(fmt_size(p)).selectable(false));
                                            }
                                        });
                                    });
                                }
                                3 => {
                                    row.col(|ui| {
                                        ui.add(egui::Label::new(node.modified.chars().take(19).collect::<String>()).selectable(false));
                                    });
                                }
                                4 => {
                                    row.col(|ui| {
                                        ui.add(egui::Label::new(&node.attr).truncate().selectable(false));
                                    });
                                }
                                5 => {
                                    row.col(|ui| {
                                        if node.enc {
                                            ui.add(egui::Label::new(&yes).selectable(false));
                                        }
                                    });
                                }
                                _ => {
                                    row.col(|ui| {
                                        ui.add(egui::Label::new(node_text(node, ci)).truncate().selectable(false));
                                    });
                                }
                            }
                        }
                        let r = row.response();
                        rects.push((nid, r.rect));
                        if r.drag_started_by(egui::PointerButton::Primary) {
                            drag_nid = Some(nid);
                        }
                        if r.secondary_clicked() && !a.selected.contains(&nid) {
                            a.selected.clear();
                            a.selected.insert(nid);
                            a.anchor = Some(row.index());
                        }
                        r.context_menu(|ui| {
                            if let Some(m) = row_menu(ui, &labels, editable, a.selected.len() == 1) {
                                menu_act = Some(m);
                            }
                        });
                        if !toggled {
                            if r.double_clicked() {
                                dbl = Some(nid);
                            } else if r.clicked() {
                                click = Some((row.index(), r.ctx.input(|i| i.modifiers)));
                            }
                        }
                    });
                });
            });
        });
        self.row_rects = rects;
        if col_toggle.is_some() || col_reset {
            let mut v = order.clone();
            if col_reset {
                v = default_cols();
            } else if let Some(c) = col_toggle {
                if let Some(p) = v.iter().position(|&x| x == c) {
                    v.remove(p);
                } else {
                    v.push(c);
                }
            }
            self.cfg.cols = v.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(",");
            self.cfg.save();
            self.col_order = v;
        }
        // a column title was dropped: move the column to where the pointer is
        if let (Some(from), Some(pos)) = (hdr_dropped, ui.ctx().input(|i| i.pointer.latest_pos())) {
            let target = hdr_rects.iter().find(|(_, r)| pos.x >= r.left() && pos.x < r.right()).map(|x| x.0).or_else(|| {
                if hdr_rects.first().is_some_and(|(_, r)| pos.x < r.left()) {
                    hdr_rects.first().map(|x| x.0)
                } else {
                    hdr_rects.last().map(|x| x.0)
                }
            });
            if let Some(to) = target.filter(|&to| to != from) {
                let mut v = order.clone();
                let fi = v.iter().position(|&c| c == from).unwrap();
                v.remove(fi);
                let ti = order.iter().position(|&c| c == to).unwrap();
                v.insert(ti, from);
                self.cfg.cols = v.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(",");
                self.cfg.save();
                self.col_order = v;
            }
        }
        if let Some((idx, m)) = click {
            let nid = a.flat[idx].0;
            if m.shift && a.anchor.is_some() {
                let (x, y) = (a.anchor.unwrap().min(idx), a.anchor.unwrap().max(idx));
                a.selected = a.flat[x..=y.min(a.flat.len() - 1)].iter().map(|v| v.0).collect();
            } else if m.command || m.ctrl {
                if !a.selected.remove(&nid) {
                    a.selected.insert(nid);
                }
                a.anchor = Some(idx);
            } else {
                a.selected.clear();
                a.selected.insert(nid);
                a.anchor = Some(idx);
            }
        }
        if let Some(nid) = toggle {
            if !a.expanded.remove(&nid) {
                a.expanded.insert(nid);
            }
            a.dirty = true;
        }
        if let Some(nid) = dbl {
            if a.tree.nodes[nid].dir {
                if !a.expanded.remove(&nid) {
                    a.expanded.insert(nid);
                }
                a.dirty = true;
            } else {
                self.start_fetch(nid);
            }
        }
        if let Some(n) = drag_nid {
            self.begin_drag(n);
        }
        if let Some(m) = menu_act {
            self.menu_apply(m);
        }
    }
}

impl eframe::App for App {
    /// Draws one frame of the whole program.
    ///
    /// Order: reset `prog_title`; `poll_open`; `poll_drag`; `handle_drop`; `run_script`. Unless in
    /// batch mode: toolbar and archive bar on top, status bar (with the selection count) at the
    /// bottom, the shortcuts Ctrl or Cmd + O (open) and Ctrl or Cmd + A (select all rows, or all
    /// tiles of the folder in the icon view) and the central list or icon view. Then the
    /// dialogs (`run_modals`) and the drop overlay.
    ///
    /// In batch mode, once the dialogs are gone, nothing is pending, no archive is being opened
    /// and the program is past its first frames, the finished task is counted and the next one
    /// started (or the window closed). The window title is updated (see the module
    /// documentation). Finally the screenshot hook: from the frame given in `SHOT_FRAME`, after
    /// the script is finished and no archive is loading, a screenshot is requested; when it
    /// arrives it is written as PNG and the process exits at once. Until then repaints are
    /// requested so the frames keep coming.
    fn ui(&mut self, ui: &mut egui::Ui, _f: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let frame = ctx.cumulative_pass_nr();
        self.prog_title = None;
        self.poll_open();
        self.poll_drag(&ctx);
        self.handle_drop();
        self.run_script(frame);

        if !self.batch_mode {
            egui::Panel::top("toolbar").show(ui, |ui| {
                ui.add_space(4.0);
                self.toolbar(ui);
                self.archive_bar(ui);
                ui.add_space(2.0);
            });
            egui::Panel::bottom("status").show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(&self.status);
                    if let Some(a) = &self.arch {
                        if !a.selected.is_empty() {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(self.tr.tf("selCount", &[&a.selected.len().to_string()]));
                            });
                        }
                    }
                });
            });
            if true {
                let (open, sel_all) = ctx.input(|i| (i.modifiers.command && i.key_pressed(egui::Key::O), i.modifiers.command && i.key_pressed(egui::Key::A)));
                if open {
                    self.cmd_open();
                }
                if sel_all {
                    self.select_all();
                }
                if self.modals.is_empty() && self.pending.is_empty() && !ctx.egui_wants_keyboard_input() {
                    let (del, ren) = ctx.input(|i| (i.key_pressed(egui::Key::Delete), i.key_pressed(egui::Key::F2)));
                    if del {
                        self.cmd_delete();
                    } else if ren {
                        self.cmd_rename();
                    }
                }
            }
            egui::CentralPanel::default().show(ui, |ui| {
                if self.cfg.view == "icons" {
                    self.grid_ui(ui);
                } else {
                    self.table_ui(ui);
                }
            });
        }

        self.run_modals(ui);
        self.drop_overlay(&ctx);

        // batch: when nothing is pending go on to the next task
        if self.batch_mode && self.modals.is_empty() && self.pending.is_empty() && self.open_task.is_none() && frame > 3 {
            self.batch_done += 1;
            self.next_batch();
        }

        // window title
        let title = match (&self.prog_title, &self.arch) {
            (Some(t), _) if self.batch_mode => format!("{t} — Universal 7-Zip GUI"),
            (_, Some(a)) if !self.batch_mode => format!("{} — Universal 7-Zip GUI", a.shown_path().file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()),
            _ => "Universal 7-Zip GUI".into(),
        };
        if title != self.last_title {
            self.last_title = title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }

        // test hook: screenshot and exit
        if let Some((p, at)) = self.shot.clone() {
            if frame >= at && self.script.is_empty() && self.open_task.is_none() {
                self.shot = None;
                ctx.request_screenshot(move |img| {
                    save_png(&p, &img);
                    std::process::exit(0);
                });
            }
            ctx.request_repaint();
        }
    }
}

/// Deletes the temporary folders (fetched files and drag-out extractions) when the program ends.
impl Drop for App {
    fn drop(&mut self) {
        for d in &self.tmp_dirs {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

/// Writes an egui screenshot as an 8 bit RGBA PNG file (test hook `SHOT`). Errors are ignored.
pub fn save_png(p: &Path, img: &egui::ColorImage) {
    let Ok(f) = std::fs::File::create(p) else { return };
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), img.width() as u32, img.height() as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    if let Ok(mut w) = enc.write_header() {
        let data: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
        let _ = w.write_image_data(&data);
        let _ = w.finish();
    }
}
