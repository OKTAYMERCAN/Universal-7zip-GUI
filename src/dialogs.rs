//! Every dialog of the program: state types, drawing code and the "what happens when OK is
//! pressed" logic for the modal stack.
//!
//! # Overview
//!
//! A dialog is a variant of [`Modal`] (defined in `app.rs`) that lives on the stack
//! `App::modals`. Each entry is stored together with a unique, never reused number, its **uid**
//! (`App::next_uid`). Code anywhere in the program opens a dialog by pushing a [`Modal`] onto
//! `App::pending`; the next call of [`App::run_modals`] moves it to the stack and gives it its uid.
//!
//! Every frame `run_modals` walks the stack. For each entry it takes the state out of the stack
//! (leaving `Modal::Taken` behind so that `self` can be borrowed mutably), hands it to
//! `show_modal`, which calls the matching `dlg_*` method, and puts it back if the method returned
//! `true` ("keep me open") or removes it when it returned `false`.
//!
//! ```text
//! pending (new dialogs)         modals: (uid, Modal) ... bottom -> top
//!        |  absorb_pending               |
//!        +------------------------------>|  run_modals, once per frame
//!                                        |    take state -> show_modal -> dlg_*(ui, uid, state)
//!                                        |    keep = true  : put the state back
//!                                        |    keep = false : remove the entry
//! ```
//!
//! # The dialogs
//!
//! | Struct / function | [`Modal`] variant | Window | Purpose |
//! |---|---|---|---|
//! | `dlg_msg` | `Msg` | 440 x 150 | Information or error text with OK and Copy buttons (the text can also be selected). |
//! | `dlg_password` | `Password` | 400 x 170 | Asks for the password of an encrypted archive and retries opening it. |
//! | the picker (in `show_modal`) | `Picker` | 660 x 520 | The built-in file and folder chooser of the `picker` module; its result is routed by `App::route_pick`. |
//! | [`ExtractDlg`], `dlg_extract` | `Extract` | 560 x 330 | Destination, scope, overwrite mode and path handling for extraction. |
//! | [`CreateDlg`], `dlg_create` | `Create` | 740 x 640 | "Add to archive": items, format, method, options, encryption. Also used to add to the open archive. |
//! | `dlg_confirm_delete` | `ConfirmDelete` | 420 x 140 | Confirms "delete files after compression". |
//! | `dlg_exists` | `Exists` | 480 x 150 | The output archive exists: overwrite, add to it, or cancel. |
//! | [`ProgressDlg`], `dlg_progress` | `Progress` | 500 x 340 | Live progress of a running 7-Zip job, pause / background / cancel, log on failure. |
//! | `dlg_props` | `Props` | 560 x 460 | Properties of the open archive. |
//! | `dlg_hash_choose` | `HashChoose` | 520 x 250 | Which files to checksum: selection, whole archive, or files on disk. |
//! | [`HashView`], `dlg_hash_view` | `HashView` | 840 x 520 | Result table of a checksum run with copy buttons. |
//! | [`BenchDlg`], `dlg_bench` | `Bench` | 820 x 620 | The 7-Zip benchmark with live tables. |
//! | [`SettingsDlg`], `dlg_settings` | `Settings` | 540 x 470 | Theme, view, language, file manager integration, About and the technology list. |
//! | [`DropDlg`], `dlg_drop` | `Drop` | 480 x 330 | Asks what to do with files dropped onto the window. |
//!
//! The sizes are the initial inner sizes in logical points; the real height is fitted to the
//! content (see `shell`).
//!
//! # Shared conventions
//!
//! * **One native window per dialog.** The helper `shell` opens each dialog with
//!   `Context::show_viewport_immediate`, so the operating system gives it its own movable and
//!   resizable window that can be placed anywhere on the desktop, also outside the main window.
//!   Where the backend has no multi-window support egui reports the viewport class
//!   `ViewportClass::EmbeddedWindow` and the same content is drawn into an ordinary egui window
//!   inside the main window instead.
//! * **Solo / batch rendering.** In batch mode (`App::batch_mode`: the program was started by a
//!   right-click entry, or as a progress-only process) there is no main window. The dialog is
//!   then drawn straight into the root window with a `CentralPanel`, and only the top dialog of
//!   the stack is shown.
//! * **Unique window ids.** Every dialog builds its window id from a short name and its uid, for
//!   example `format!("create-{uid}")`. Two dialogs of the same kind (two message boxes, two
//!   pickers) therefore never share an egui viewport id, state or frame counter.
//! * **Return value.** Every `dlg_*` method takes the dialog state and returns a `bool`:
//!   `true` keeps the dialog open, `false` closes it.
//! * **Actions after the closure.** The egui closure passed to `shell` borrows the dialog state
//!   and the translations. Buttons therefore only record what happened (a small `act` number, an
//!   enum such as `DropAct`, or an `Option`). The real work, which needs `&mut self` (starting
//!   jobs, pushing new dialogs, saving settings), is done after the closure has returned.
//! * **Escape and the window close button** close a dialog (`esc_ok`), except for the progress
//!   dialog where closing means cancelling the job and Escape is ignored.
//! * **Text** always comes from the translation table (`self.tr`, keys such as `"ok"` or
//!   `"cTitle"`); only the product name is fixed English.
//! * **Bottom buttons** are laid out by `buttons_right`, with a fixed height (see there).
//!
//! # Create, extract and drops
//!
//! Dropped files are routed by `App::handle_drop`: an open Create dialog receives them as items,
//! an open Extract dialog takes the first one as its destination, otherwise a [`DropDlg`] asks
//! what to do. When a dialog is a native window it also reads its own `raw.dropped_files`
//! (see `dlg_create` and `dlg_extract`).
use crate::app::*;
use crate::core::*;
use crate::picker::{PickMode, PickTarget, Picker};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::time::Duration;

// ---------------------------------------------------------------------------------------------
// state types
// ---------------------------------------------------------------------------------------------
/// What to do when a 7-Zip job started by [`ProgressDlg`] ends successfully.
///
/// The value is stored in `ProgressDlg::on_done`, taken out exactly once and handed to
/// `App::finish_job`.
pub enum OnDone {
    /// Extraction finished: the status bar shows where the files went.
    Extract {
        /// Destination folder that is shown in the status line.
        dest: PathBuf,
        /// Temporary folder with the inner tar of a `.tar.gz` that is being extracted; kept alive
        /// until the job is over (dropping the value deletes it).
        keep: Option<TempDirGuard>,
    },
    /// Integrity test finished: status line plus a message box saying the archive is fine.
    Test,
    /// An archive was created or updated: the status line names it and, outside batch mode,
    /// it is opened in the main window.
    Create {
        /// The archive to open afterwards.
        open: PathBuf,
        /// Password used for creation (may be empty); it is passed on so that an encrypted
        /// archive opens without asking again.
        password: String,
    },
    /// Checksum run finished: the output is parsed and shown in a [`HashView`] dialog.
    Hash,
    /// The open archive was changed (files added, deleted or renamed): the status line says so
    /// and the archive is listed again.
    Edit {
        /// The archive to list again.
        open: PathBuf,
        /// Its password (may be empty).
        password: String,
        /// Temporary folder of files staged for adding into a sub folder; deleted when this value
        /// is dropped, however the job ended.
        stage: Option<TempDirGuard>,
        /// `(new file, original)`: after the commands succeeded the new file replaces the original
        /// (a `.tar.gz` that was edited as its inner `.tar` and compressed again).
        replace: Option<(PathBuf, PathBuf)>,
    },
    /// A single item was extracted to a temporary place so that it can be opened: it is handed
    /// to the system's default program.
    Fetch {
        /// The extracted file to open.
        file: PathBuf,
    },
}

/// State of the progress window of one running 7-Zip [`Job`].
///
/// It is created by `App::start_progress`, pushed as `Modal::Progress` and drawn by
/// `App::dlg_progress`, which polls the job every frame (and asks for a repaint every 100 ms so
/// the numbers move even without user input).
pub struct ProgressDlg {
    /// Heading of the window, e.g. "Extracting". In batch mode it names the current item.
    pub title: String,
    /// Translation key of the verb shown in front of the file being processed
    /// (for example `"vAdd"`, `"vExtract"`, `"vHash"`).
    pub verb: &'static str,
    /// The running (or finished) 7-Zip process and its output.
    pub job: Job,
    /// Action for a successful end; `take`n when it is run so that it can never run twice.
    pub on_done: Option<OnDone>,
    /// The Pause button is in its "Resume" state. Only set when the job really got paused.
    pub paused: bool,
    /// The Background button is in its "Foreground" state (the process runs with lowered
    /// priority). Only set when the priority change succeeded.
    pub background: bool,
    /// Warning shown above the buttons, currently "priority could not be changed".
    pub note: String,
    /// Batch mode only: the window was already enlarged once to show the error log, so the
    /// user's own resizing is not overridden again.
    pub resized: bool,
}
impl ProgressDlg {
    /// Creates the dialog state for a freshly started `job`; not paused, not in the background.
    pub fn new(title: String, verb: &'static str, job: Job, on_done: OnDone) -> Self {
        ProgressDlg { title, verb, job, on_done: Some(on_done), paused: false, background: false, note: String::new(), resized: false }
    }
}

/// State of the "Extract" dialog (`App::dlg_extract`).
pub struct ExtractDlg {
    /// The archive to extract (normally the open one).
    pub archive: PathBuf,
    /// Password of the archive, empty if it is not encrypted.
    pub password: String,
    /// Destination folder as typed by the user. Set by the folder picker or by dropping a
    /// file or folder onto the window; it is trimmed when the job is started.
    pub dest: String,
    /// Number of items selected in the archive list when the dialog was opened. When it is 0
    /// the "what to extract" radio buttons are hidden.
    pub nsel: usize,
    /// Extract only the selection (`true`) or the whole archive (`false`).
    pub only_sel: bool,
    /// 7-Zip overwrite switch: `"aoa"` overwrite all, `"aos"` skip existing, `"aou"` rename
    /// the extracted file, `"aot"` rename the existing file.
    pub mode: String,
    /// Keep the full folder structure (`true`) instead of extracting everything flat.
    pub keep: bool,
}

/// Everything `App::start_extract` needs to run one extraction. Built from an [`ExtractDlg`]
/// when OK is pressed.
pub struct ExtractParams {
    /// The archive to extract.
    pub archive: PathBuf,
    /// Destination folder (already trimmed).
    pub dest: PathBuf,
    /// Archive password, empty if none.
    pub password: String,
    /// Keep the folder structure.
    pub keep_paths: bool,
    /// 7-Zip overwrite switch, see `ExtractDlg::mode`.
    pub mode: String,
    /// Archive paths to extract with a flag that is `true` for folders. Empty means the whole
    /// archive.
    pub items: Vec<(String, bool)>,
    /// Uncompressed size in bytes of what is extracted, for the progress bar.
    pub total: u64,
    /// Estimated packed size in bytes of what is extracted, for the progress bar.
    pub packed: u64,
    /// Number of files that are extracted, for the progress display.
    pub files: u64,
}

/// State of the "Add to archive" dialog (`App::dlg_create`).
///
/// The dialog edits a [`CreateOpts`] (`o`) plus a list of items. When OK is pressed the options
/// are cloned, the item paths are copied into `CreateOpts::sources` and the result goes to
/// `App::start_create`. After every frame in which the user changed something, `normalize`
/// repairs combinations that 7-Zip does not support (see there).
///
/// The same dialog serves two purposes: a **new archive** (`CreateDlg::new`, the output name is
/// derived from the items until the user edits it) and **adding to the open archive**
/// (`CreateDlg::for_archive`, the output is fixed to that archive).
pub struct CreateDlg {
    /// The options being edited: format, level, method, dictionary, output path and so on.
    /// `o.sources` is only filled when the job is started; while editing use `items`.
    pub o: CreateOpts,
    /// Files and folders to add, each with a flag that is `true` for folders. Duplicates are
    /// ignored by `add_items`.
    pub items: Vec<(PathBuf, bool)>,
    /// Index into `items` of the row selected for the Remove button.
    sel: Option<usize>,
    /// Content of the "repeat password" field; must equal `o.password` to continue.
    pw2: String,
    /// The "show password" check box: both password fields are shown as plain text.
    show_pw: bool,
    /// The user typed an output name or chose an output folder. From then on the name is no
    /// longer derived automatically from the items and the format.
    touched: bool,
    /// The compression level of the previous frame, used by `normalize` to notice that the user
    /// just left level 0 ("store").
    prev_level: u32,
    /// Set by `App::close_create_below` once the job was started from a dialog on top of this
    /// one (confirm delete, file exists); the next `dlg_create` call then closes the dialog.
    pub dead: bool,
}

/// State of the "what do you want to do with these files" dialog that opens after a drop.
pub struct DropDlg {
    /// The dropped files and folders, in the order they arrived.
    pub paths: Vec<PathBuf>,
    /// The folder of the open archive the files were dropped on (path with `/`, empty: top
    /// level). "Add to the open archive" puts them there.
    pub dest: String,
}

/// The button that was pressed in the drop dialog; acted upon after the egui closure.
enum DropAct {
    /// Nothing happened this frame.
    None,
    /// Cancel: close without doing anything.
    Close,
    /// Open the (single) dropped archive in this window.
    Open,
    /// Extract every dropped archive next to itself (separate process, `extract-here`).
    Here,
    /// Extract every dropped archive into a folder named after it (separate process, `extract-to`).
    To,
    /// Open the (single) dropped archive and show the Extract dialog.
    ExtractDlg,
    /// Add the dropped items to the archive that is currently open.
    AddOpen,
    /// Open the Add to archive dialog with the dropped items.
    AddNew,
    /// Create an archive at once in the given format (`"7z"` or `"zip"`, separate process, `quick-add`).
    Quick(&'static str),
}

/// State of the checksum result dialog (`App::dlg_hash_view`).
pub struct HashView {
    /// The parsed 7-Zip output: totals, one row per hashed object and per-file hashes.
    pub res: HashResult,
    /// The raw output text of 7-Zip; the lower "Copy" button puts all of it on the clipboard.
    pub text: String,
}

/// State of the benchmark dialog (`App::dlg_bench`).
///
/// A run starts immediately when the dialog is created (`BenchDlg::new`) and can be stopped or
/// restarted with other settings.
pub struct BenchDlg {
    /// The 7-Zip installation whose `b` command is run.
    sz: SevenZip,
    /// The current benchmark process, `None` only if no run was ever started.
    job: Option<Job>,
    /// Number of threads (`-mmt`) to use.
    threads: u32,
    /// Dictionary size as a power of two (`-md`), for example 24 for 16 MB.
    dict_log: u32,
    /// Number of passes chosen for the next run.
    passes: u32,
    /// Number of passes of the run that was started last (shown as "5 / 10").
    last_passes: u32,
    /// Dictionary exponent of the run that was started last (its rows are the ones shown).
    last_dict: u32,
    /// CPU name shown in the footer line.
    cpu: String,
    /// Installed memory as text such as `"16000 MB"`, empty if unknown.
    ram: String,
    /// Operating system and architecture shown in the footer line.
    os: String,
}

/// State of the settings dialog (`App::dlg_settings`). Theme, view and language live in the
/// application settings and take effect immediately; only the last message is kept here.
#[derive(Default)]
pub struct SettingsDlg {
    /// Result of the last "install / remove file manager entries" click, empty before.
    msg: String,
}

/// Outcome of `App::start_create`.
pub enum CreateRes {
    /// 7-Zip was started and a progress dialog was queued.
    Started,
    /// The output file already exists; an "Exists" dialog was queued and will start the job
    /// itself once the user decides.
    Asked,
    /// Nothing was started: no 7-Zip, or the options are invalid (an error message was queued).
    Failed,
}

// ---------------------------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------------------------
/// Fits a window to its content: **exactly** during the first frames, afterwards it may only
/// **grow**.
///
/// egui cannot size an operating system window from its content in one go, because the content
/// height is only known after the content has been laid out. So this function, called at the end
/// of every frame, compares the wanted inner height with the current one and sends a
/// `ViewportCommand::InnerSize` when needed.
///
/// * `key` identifies the window; a per-window frame counter is kept in egui's temporary data
///   under this key.
/// * `content_h` is the height of the laid-out content (the content size of the scroll area
///   around it). The wanted height is `content_h + 30`, limited to at least 120 and at most 90 %
///   of the monitor height (at least 200; 900 if the monitor size is unknown).
/// * In the first three frames the window is set to the wanted height whenever it differs by
///   more than 4 points, so it becomes exact even if the first layout was not final (fonts,
///   wrapped text and combo boxes settle within a few frames).
/// * From the fourth frame on the window only grows (by more than 4 points). Content that
///   becomes longer later (an error log, an expanded section) is shown without scrolling, but a
///   window the user made larger is never shrunk again.
/// * `size` is only the fallback for the current inner size when the backend does not report one.
/// * `child` tells whether the window is a separate native window. In its first frame such a
///   window is also asked to take focus so that it never hides behind the main window. For the
///   solo window (the root window itself) and the embedded fallback `child` is `false`; there,
///   if the very first frame has neither an inner rectangle nor content, nothing is done.
fn fit_window(ctx: &egui::Context, ui: &egui::Ui, key: egui::Id, content_h: f32, size: [f32; 2], child: bool) {
    let n = ctx.data_mut(|d| {
        let c: &mut u32 = d.get_temp_mut_or_insert_with(key, || 0u32);
        *c += 1;
        *c
    });
    if child && n == 1 {
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus); // never hide behind the main window
    }
    if !child && n == 1 && !ui.input(|i| i.viewport().inner_rect.is_some()) && content_h <= 0.0 {
        return;
    }
    let inner = ui.input(|i| i.viewport().inner_rect).map(|r| r.size()).unwrap_or(egui::vec2(size[0], size[1]));
    let maxh = ui.input(|i| i.viewport().monitor_size).map(|m| m.y * 0.9).unwrap_or(900.0);
    let want = (content_h + 30.0).clamp(120.0, maxh.max(200.0));
    if (n <= 3 && (want - inner.y).abs() > 4.0) || (n > 3 && want > inner.y + 4.0) {
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(inner.x, want)));
    }
}

/// Draws one dialog in its own window and returns the closure's result together with a flag
/// "the user asked to close the window" (close button or, if `esc_ok`, the Escape key).
///
/// This is the one place that decides how a dialog is shown:
///
/// * **`batch` is true** (batch / solo mode): the dialog *is* the whole window. It is drawn into
///   a `CentralPanel` of the root window. Only when the window is solo (`u7z_solo` in egui's
///   temporary data, set at start-up for the right-click dialogs) the content is wrapped in a
///   vertical `ScrollArea`, Escape is handled, and `fit_window` fits the window height to the
///   content. In a plain batch run (progress only) the panel is used as is and Escape never
///   closes it.
/// * **otherwise** the dialog gets its own native viewport, made with
///   `Context::show_viewport_immediate`. *Immediate* viewports are used because the content
///   closure borrows the dialog state and `App` (no `'static` or `Send` closure is needed) and
///   because the dialog is simply drawn again every frame, like everything else in egui. The
///   viewport id is derived from `id`, so it is stable across frames and different for every
///   dialog (callers include the uid). The window title is `title`, the initial inner size is
///   `size`, the minimum is 320 x 120, and if the main window's position is known the new
///   window is centred on it.
/// * If the backend cannot create real windows, egui calls the closure with
///   `ViewportClass::EmbeddedWindow` and supplies an ordinary draggable egui window; the content
///   is then drawn into it directly, without a `CentralPanel`.
///
/// The content always sits inside a vertical `ScrollArea` that shrinks to the content
/// (`auto_shrink` is `[false, true]`); its content height drives `fit_window`. The closure is
/// `FnOnce`, so it is stored in an `Option` and taken the first (and only) time egui calls the
/// viewport callback. Should egui not call it, the default value of `R` is returned.
///
/// The returned `closed` flag is only a *request*: the caller decides, after the closure, whether
/// the dialog really closes (for example the progress dialog cancels its job first).
fn shell<R: Default>(ui: &mut egui::Ui, batch: bool, id: &str, title: &str, size: [f32; 2], esc_ok: bool, f: impl FnOnce(&mut egui::Ui) -> R) -> (R, bool) {
    if batch {
        // the dialog is the whole window (progress-only runs and right-click dialogs)
        let ctx = ui.ctx().clone();
        let solo = ctx.data(|d| d.get_temp::<bool>(egui::Id::new("u7z_solo"))).unwrap_or(false);
        let mut content_h = 0.0f32;
        let r = egui::CentralPanel::default()
            .show(ui, |ui| {
                if solo {
                    let so = egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| f(ui));
                    content_h = so.content_size.y;
                    so.inner
                } else {
                    f(ui)
                }
            })
            .inner;
        let mut esc = false;
        if solo {
            esc = esc_ok && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
            fit_window(&ctx, ui, egui::Id::new(("frames", id)), content_h, size, false);
        }
        return (r, esc);
    }
    // every dialog is its own native window (movable, resizable); egui falls back to a draggable
    // window inside the main one when the backend has no multi-window support
    let ctx = ui.ctx().clone();
    let vid = egui::ViewportId::from_hash_of(id);
    let mut builder = egui::ViewportBuilder::default().with_title(title).with_inner_size(size).with_min_inner_size([320.0, 120.0]);
    if let Some(r) = ctx.input(|i| i.viewport().outer_rect) {
        let c = r.center();
        builder = builder.with_position(egui::pos2((c.x - size[0] / 2.0).max(0.0), (c.y - size[1] / 2.0).max(0.0)));
    }
    let mut f = Some(f);
    let mut closed = false;
    let out = ctx.show_viewport_immediate(vid, builder, |ui, class| {
        let f = f.take()?;
        let mut res = None;
        let mut content_h = 0.0f32;
        let body = |ui: &mut egui::Ui| {
            let so = egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| f(ui));
            content_h = so.content_size.y;
            res = Some(so.inner);
        };
        let embedded = class == egui::ViewportClass::EmbeddedWindow;
        if embedded {
            body(ui);
        } else {
            egui::CentralPanel::default().show(ui, |ui| body(ui));
        }
        let ctx = ui.ctx().clone();
        closed = ui.input(|i| i.viewport().close_requested());
        if esc_ok && !closed {
            closed = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        }
        fit_window(&ctx, ui, egui::Id::new(("frames", vid)), content_h, size, !embedded);
        res
    });
    (out.unwrap_or_default(), closed)
}

/// A combo box (drop-down list) bound to `cur`. `opts` are pairs of value and visible label.
/// The box shows the label of the current value (empty if it is not in the list), is greyed out
/// when `enabled` is false, and `id` must be unique within the dialog. Returns `true` in the frame
/// in which the user chose a (different) entry.
fn combo<T: PartialEq + Clone>(ui: &mut egui::Ui, id: &str, cur: &mut T, opts: &[(T, String)], enabled: bool, width: f32) -> bool {
    let label = opts.iter().find(|o| o.0 == *cur).map(|o| o.1.clone()).unwrap_or_default();
    let mut changed = false;
    ui.add_enabled_ui(enabled, |ui| {
        egui::ComboBox::from_id_salt(id).selected_text(label).width(width).height(420.0).show_ui(ui, |ui| {
            for (v, l) in opts {
                if ui.selectable_value(cur, v.clone(), l).changed() {
                    changed = true;
                }
            }
        });
    });
    changed
}

/// Lays out the button row at the bottom of a dialog, right to left (so the first button added
/// is the right-most one), after 6 points of space.
///
/// The row is given a **fixed height** of 28 points. A bare `Layout::right_to_left` would take
/// all the remaining vertical space of the window; `shell` measures the content height to fit the
/// window, so the window would then ask for more height every frame and keep growing.
fn buttons_right(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(6.0);
    // fixed height: a bare right-to-left layout would take all the free height and the window would keep growing
    ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 28.0), egui::Layout::right_to_left(egui::Align::Center), add);
}

/// Maximum height of the scrolling body of a tall dialog: 90 % of the monitor height (800 if
/// unknown) minus 150 points for heading and buttons, but never less than 300. It deliberately
/// does not depend on the current window height: the window is fitted to the content, not the
/// content to the window, so a height-dependent limit would feed back into itself.
fn max_body_h(ui: &egui::Ui) -> f32 {
    // independent of the window height (the window is fitted to the content, not the other way round)
    (ui.input(|i| i.viewport().monitor_size).map(|m| m.y * 0.9).unwrap_or(800.0) - 150.0).max(300.0)
}

// ---------------------------------------------------------------------------------------------
// create dialog logic
// ---------------------------------------------------------------------------------------------
/// Formats that 7-Zip can add to or update in place: 7z, zip, tar and wim. All other formats
/// (gzip, xz and so on) can only be written anew.
fn is_updatable(fmt: &str) -> bool {
    ["7z", "zip", "tar", "wim"].contains(&fmt)
}

impl CreateDlg {
    /// Dialog for a **new** archive containing `items` (may be empty).
    ///
    /// Defaults: format 7z, method LZMA2, other options from `CreateOpts::default`. The output
    /// path is derived from the items by `default_archive_name` (next to the first item). With no
    /// items it is `archive.7z`, made unique, in the last used folder (or the home folder if that
    /// is unknown or gone). The name follows format changes and item changes until the user edits
    /// it (`touched`).
    pub fn new(app: &App, items: Vec<(PathBuf, bool)>) -> CreateDlg {
        let mut o = CreateOpts { fmt: "7z".into(), method: "LZMA2".into(), ..Default::default() };
        let out = if items.is_empty() {
            let dir = if app.cfg.last_dir.is_empty() || !Path::new(&app.cfg.last_dir).is_dir() { crate::picker::home_dir() } else { PathBuf::from(&app.cfg.last_dir) };
            unique_path(&dir, "archive", ".7z").to_string_lossy().to_string()
        } else {
            default_archive_name(&items, "7z")
        };
        o.out = out;
        CreateDlg { o, items, sel: None, pw2: String::new(), show_pw: false, touched: false, prev_level: 5, dead: false }
    }
    /// Dialog that adds `items` to an archive that already exists (the open one).
    ///
    /// This is the "add to the open archive" mode, used by the drop dialog and the toolbar:
    ///
    /// * The output path is `archive` itself and is marked as touched, so it is never renamed.
    /// * The format is taken from the archive's extension when it is updatable (7z, zip, tar,
    ///   wim, see `is_updatable`); otherwise it stays at the default 7z. The method is the
    ///   first one the format offers.
    /// * `if_exists` is `"add"`, so 7-Zip adds to the existing file instead of asking whether to
    ///   overwrite it.
    /// * A non-empty `password` (the password the archive was opened with) is put into both
    ///   password fields, so an encrypted archive is updated with the same password without
    ///   typing it again.
    /// * Finally `normalize` makes the combination consistent.
    pub fn for_archive(app: &App, items: Vec<(PathBuf, bool)>, archive: &Path, password: &str) -> CreateDlg {
        let mut d = CreateDlg::new(app, items);
        let ext = archive.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if is_updatable(&ext) {
            d.o.fmt = ext;
        }
        d.o.method = methods_for(&d.o.fmt).first().map(|s| s.to_string()).unwrap_or_default();
        d.o.out = archive.to_string_lossy().to_string();
        d.touched = true;
        d.o.if_exists = "add".into();
        if !password.is_empty() {
            d.o.password = password.to_string();
            d.pw2 = password.to_string();
        }
        d.normalize(true);
        d
    }
    /// Adds items, skipping paths that are already in the list, and refreshes the automatic
    /// output name. Called for files picked with "Add more" and for dropped files.
    pub fn add_items(&mut self, v: Vec<(PathBuf, bool)>) {
        for it in v {
            if !self.items.iter().any(|x| x.0 == it.0) {
                self.items.push(it);
            }
        }
        self.autoname();
    }
    /// Moves the output archive into `dir`, keeping its file name (`archive` if there is none),
    /// and stops the automatic naming. Called with the result of the output folder picker.
    pub fn set_out_dir(&mut self, dir: &Path) {
        let name = Path::new(&self.o.out).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "archive".into());
        self.o.out = dir.join(name).to_string_lossy().to_string();
        self.touched = true;
    }
    /// Re-derives the output path from the items and the format, but only while the user has not
    /// edited it and there is at least one item.
    fn autoname(&mut self) {
        if !self.touched && !self.items.is_empty() {
            self.o.out = default_archive_name(&self.items, &self.o.fmt);
        }
    }
    /// Makes the output name match the format after a format or "self-extracting" change. An
    /// untouched name is derived again from the items; a name the user typed keeps its stem and
    /// only its known archive extension is replaced (`.sfx` or `.exe` for self-extracting 7z).
    fn swap_ext(&mut self) {
        if !self.touched && !self.items.is_empty() {
            self.autoname();
        } else {
            let stem = strip_known_ext(&self.o.out);
            self.o.out = format!("{}{}", stem, out_ext(&self.o.fmt, self.o.sfx));
        }
    }
    /// Repairs the option set after every frame so that it never contains something 7-Zip would
    /// reject. `method_changed` is true when the format or the method was changed in this frame.
    ///
    /// * The method must be one of `methods_for(format)`; an unknown one becomes the first, and
    ///   formats without methods (tar, wim and others) get an empty method.
    /// * A changed method resets dictionary and word size to "auto"; a dictionary or word size
    ///   that the method does not offer is reset as well.
    /// * Only 7z has solid mode, self-extracting archives and header encryption; for other
    ///   formats these are cleared.
    /// * Passwords exist only for 7z and zip; for other formats both password fields are cleared.
    /// * "Delete files after compression" is switched off for tar-based formats.
    /// * Volumes (split archives) exist only for 7z, zip and tar.
    /// * The update mode other than "add" exists only for updatable formats.
    /// * The "shared files" option exists only on Windows.
    /// * Level 0 means "store" and needs the Copy method, which is selected when available.
    ///   Leaving level 0 while Copy is selected switches back to the format's first method
    ///   (`prev_level` tells that the level just changed).
    fn normalize(&mut self, method_changed: bool) {
        let o = &mut self.o;
        let ms = methods_for(&o.fmt);
        if ms.is_empty() {
            o.method.clear();
        } else if !ms.contains(&o.method.as_str()) {
            o.method = ms[0].to_string();
        }
        if method_changed {
            o.dict.clear();
            o.word = 0;
        }
        if !dict_options(&o.method).contains(&o.dict.as_str()) {
            o.dict.clear();
        }
        if !word_options(&o.method).contains(&o.word) {
            o.word = 0;
        }
        if o.fmt != "7z" {
            o.solid.clear();
            o.sfx = false;
            o.enc_names = false;
        }
        if o.fmt != "7z" && o.fmt != "zip" {
            o.password.clear();
            self.pw2.clear();
        }
        let spec = fmt_spec(&o.fmt);
        if spec.map(|s| s.tar).unwrap_or(false) {
            o.sdel = false;
        }
        if !["7z", "zip", "tar"].contains(&o.fmt.as_str()) {
            o.volume.clear();
        }
        if !is_updatable(&o.fmt) {
            o.update = "add".into();
        }
        if !IS_WIN {
            o.shared = false;
        }
        // level 0 means "store": 7-Zip needs the Copy method for that
        if o.level == 0 && ms.contains(&"Copy") {
            o.method = "Copy".into();
        } else if self.prev_level == 0 && o.level != 0 && o.method == "Copy" && !ms.is_empty() {
            o.method = ms[0].to_string();
        }
        self.prev_level = o.level;
    }
}

// ---------------------------------------------------------------------------------------------
// App: modal runner
// ---------------------------------------------------------------------------------------------
impl App {
    /// Moves the dialogs queued in `pending` onto the stack. Every one gets the next uid, which
    /// stays with it until it is closed and is used for its window id.
    fn absorb_pending(&mut self) {
        for m in std::mem::take(&mut self.pending) {
            self.next_uid += 1;
            self.modals.push((self.next_uid, m));
        }
    }

    /// Draws all open dialogs; called once per frame from `App::ui`, after the main window.
    ///
    /// The stack is walked from the bottom to the top. Each state is moved out of its slot
    /// (replaced by `Modal::Taken`) while its `dlg_*` method runs, which may borrow `self`
    /// mutably and may even push to `pending` or edit other dialogs through `route_pick`. Because
    /// dialogs can be closed or added meanwhile, the slot is found again by its uid, not by its
    /// index. If the dialog wants to stay (`true`) the state is put back, otherwise the entry is
    /// removed and the next one slides into the same position. Dialogs queued during the walk
    /// are absorbed after each step and drawn in the same frame.
    ///
    /// In batch mode only the top dialog is drawn (there is only one window).
    pub fn run_modals(&mut self, ui: &mut egui::Ui) {
        self.absorb_pending();
        let mut i = if self.batch_mode { self.modals.len().saturating_sub(1) } else { 0 };
        while i < self.modals.len() {
            let uid = self.modals[i].0;
            let mut m = std::mem::replace(&mut self.modals[i].1, Modal::Taken);
            let keep = self.show_modal(ui, uid, &mut m);
            let pos = self.modals.iter().position(|e| e.0 == uid);
            match pos {
                Some(p) if keep => {
                    self.modals[p].1 = m;
                    i = p + 1;
                }
                Some(p) => {
                    self.modals.remove(p);
                    i = p;
                }
                None => i += 1,
            }
            if self.batch_mode {
                break; // one window: only the top dialog is shown
            }
            self.absorb_pending();
        }
    }

    /// Marks the topmost "Add to archive" dialog on the stack as dead so it closes on its next
    /// frame. Called by the "confirm delete" and "file exists" dialogs when they start the job
    /// for it, because the Create dialog stays open until then (so Cancel returns to it).
    fn close_create_below(&mut self) {
        for e in self.modals.iter_mut().rev() {
            if let Modal::Create(d) = &mut e.1 {
                d.dead = true;
                break;
            }
        }
    }

    /// Draws one dialog and returns whether it stays open. Dispatches on the variant to the
    /// matching `dlg_*` method. The picker is drawn here: when it returns a result (or the window
    /// is closed, which counts as cancel) it is passed to `App::route_pick` together with the
    /// folder it was in, and the picker closes. `Modal::Taken` can only be seen while a dialog is
    /// being drawn and stays open.
    fn show_modal(&mut self, ui: &mut egui::Ui, uid: u64, m: &mut Modal) -> bool {
        match m {
            Modal::Taken => true,
            Modal::Msg { text } => self.dlg_msg(ui, uid, text),
            Modal::Password { text, input, path, purpose } => self.dlg_password(ui, uid, text, input, path, purpose),
            Modal::Picker(p) => {
                let batch = self.batch_mode;
                let tr = &self.tr;
                let title = p.title.clone();
                let (res, closed) = shell(ui, batch, &format!("picker-{uid}"), &title, [660.0, 520.0], true, |ui| p.show(ui, tr));
                let res = if closed { Some(crate::picker::PickResult::Cancel) } else { res };
                match res {
                    Some(r) => {
                        let cur = p.current_dir().to_string();
                        self.route_pick(p.target, r, cur);
                        false
                    }
                    None => true,
                }
            }
            Modal::Extract(d) => self.dlg_extract(ui, uid, d),
            Modal::Create(d) => self.dlg_create(ui, uid, d),
            Modal::Exists { opts, noadd, out } => self.dlg_exists(ui, uid, opts, *noadd, out),
            Modal::ConfirmDelete { opts } => self.dlg_confirm_delete(ui, uid, opts),
            Modal::Progress(d) => self.dlg_progress(ui, uid, d),
            Modal::Props => self.dlg_props(ui, uid),
            Modal::HashChoose => self.dlg_hash_choose(ui, uid),
            Modal::HashView(h) => self.dlg_hash_view(ui, uid, h),
            Modal::Bench(b) => self.dlg_bench(ui, uid, b),
            Modal::Settings(s) => self.dlg_settings(ui, uid, s),
            Modal::Drop(d) => self.dlg_drop(ui, uid, d),
            Modal::ConfirmDel { items, what, solid } => self.dlg_confirm_del(ui, uid, items, what, *solid),
            Modal::Rename { key, input } => self.dlg_rename(ui, uid, key, input),
        }
    }

    // ---- simple dialogs
    /// Message box with a wrapped text and an OK button. Closes on OK or Escape.
    fn dlg_msg(&mut self, ui: &mut egui::Ui, uid: u64, text: &str) -> bool {
        let tr = &self.tr;
        let (ok, esc) = shell(ui, self.batch_mode, &format!("msg-{uid}"), "Universal 7-Zip GUI", [440.0, 150.0], true, |ui| {
            ui.add(egui::Label::new(text).wrap());
            let mut ok = false;
            buttons_right(ui, |ui| {
                ok = ui.add(egui::Button::new(tr.t("ok")).min_size(egui::vec2(80.0, 0.0))).clicked();
                if ui.button(tr.t("copy")).clicked() {
                    ui.ctx().copy_text(text.to_string());
                }
            });
            ok
        });
        !(ok || esc)
    }

    /// Asks for the password of an encrypted archive. The text says whether it is needed or the
    /// previous one was wrong. The field has the focus; Enter or OK calls `open_archive` again
    /// with the typed password and the original `purpose` and closes the dialog, Cancel or Escape
    /// just closes it.
    fn dlg_password(&mut self, ui: &mut egui::Ui, uid: u64, text: &str, input: &mut String, path: &Path, purpose: &Purpose) -> bool {
        let tr = &self.tr;
        let mut act = 0; // 1 ok, 2 cancel
        let (_, esc) = shell(ui, self.batch_mode, &format!("pw-{uid}"), &tr.t("pwTitle"), [400.0, 170.0], true, |ui| {
            ui.heading(tr.t("pwTitle"));
            ui.label(text);
            let r = ui.add(egui::TextEdit::singleline(input).password(true).desired_width(f32::INFINITY));
            r.request_focus();
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                act = 1;
            }
            buttons_right(ui, |ui| {
                if ui.button(tr.t("cancel")).clicked() {
                    act = 2;
                }
                if ui.add(egui::Button::new(tr.t("ok")).min_size(egui::vec2(80.0, 0.0))).clicked() {
                    act = 1;
                }
            });
        });
        if act == 1 {
            let (p, pw, pu) = (path.to_path_buf(), input.clone(), purpose.clone());
            self.open_archive(p, pw, pu);
            return false;
        }
        !(act == 2 || esc)
    }

    // ---- extract
    /// The Extract dialog. Fields: destination (with a Browse button), what to extract (only
    /// shown when items are selected), overwrite mode and "keep folder structure".
    ///
    /// A file or folder dropped onto the window sets the destination (a folder itself, a file its
    /// parent folder); this is how drops reach the dialog when it is a native window of its own.
    /// Browse opens a picker (`PickTarget::ExtractDest`) whose result `route_pick` writes into
    /// this dialog. OK computes the items and sizes with `Opened::sizing` (only if the archive is
    /// still the open one), remembers the destination as the last used folder, starts the job
    /// through `start_extract` and closes. Cancel and Escape close.
    fn dlg_extract(&mut self, ui: &mut egui::Ui, uid: u64, d: &mut ExtractDlg) -> bool {
        let tr = &self.tr;
        let mut act = 0; // 1 ok, 2 cancel, 3 browse
        let modes = [("aoa", tr.t("ow1")), ("aos", tr.t("ow2")), ("aou", tr.t("ow3")), ("aot", tr.t("ow4"))];
        let (_, esc) = shell(ui, self.batch_mode, &format!("extract-{uid}"), &tr.t("exTitle"), [560.0, 330.0], true, |ui| {
            let dropped: Option<PathBuf> = ui.input(|i| i.raw.dropped_files.iter().find_map(|f| { let p = f.path().to_path_buf(); Some(if p.is_dir() { p } else { p.parent()?.to_path_buf() }) }));
            if let Some(p) = dropped {
                d.dest = p.to_string_lossy().to_string();
            }
            ui.heading(tr.t("exTitle"));
            ui.add_space(4.0);
            ui.label(tr.t("exDest"));
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut d.dest).desired_width(ui.available_width() - 100.0));
                if ui.button(tr.t("browse")).clicked() {
                    act = 3;
                }
            });
            if d.nsel > 0 {
                ui.add_space(4.0);
                ui.label(tr.t("exScope"));
                ui.radio_value(&mut d.only_sel, false, tr.t("exAll"));
                ui.radio_value(&mut d.only_sel, true, tr.tf("exSel", &[&d.nsel.to_string()]));
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(tr.t("exIfExists"));
                let mut mode = d.mode.clone();
                let opts: Vec<(String, String)> = modes.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
                combo(ui, "ex_mode", &mut mode, &opts, true, 220.0);
                d.mode = mode;
            });
            ui.checkbox(&mut d.keep, tr.t("exKeep"));
            buttons_right(ui, |ui| {
                if ui.button(tr.t("cancel")).clicked() {
                    act = 2;
                }
                if ui.add(egui::Button::new(tr.t("ok")).min_size(egui::vec2(80.0, 0.0))).clicked() {
                    act = 1;
                }
            });
        });
        match act {
            3 => {
                let p = Picker::new(self.tr.t("exPickDest"), PickMode::Dir, PickTarget::ExtractDest, &d.dest);
                self.pending.push(Modal::Picker(Box::new(p)));
                true
            }
            1 => {
                let (items, total, packed, files) = match &self.arch {
                    Some(a) if a.path == d.archive => a.sizing(d.only_sel),
                    _ => (vec![], 0, 0, 0),
                };
                self.cfg.last_dir = d.dest.clone();
                self.cfg.save();
                let p = ExtractParams { archive: d.archive.clone(), dest: PathBuf::from(d.dest.trim()), password: d.password.clone(), keep_paths: d.keep, mode: d.mode.clone(), items, total, packed, files };
                self.start_extract(p);
                false
            }
            2 => false,
            _ => !esc,
        }
    }

    // ---- create
    /// The "Add to archive" dialog, the biggest one. Returns `false` at once if `d.dead` is set.
    ///
    /// Layout: output name with a folder button, the item list (add, remove), then two columns.
    /// The left one holds format, level, method, dictionary size, word size, solid block size,
    /// CPU threads, memory limit, volume size and free extra parameters. The right one holds
    /// update mode, path mode, the option check boxes (self-extracting, shared files, delete after
    /// compression) and the encryption group (password, repeat, show, method, encrypt names).
    /// Everything that the current format cannot use is greyed out rather than hidden. A warning
    /// is shown for "single file" formats (gzip, bzip2, xz) when more or other than one file is
    /// listed. The body scrolls when taller than `max_body_h`; the buttons stay below it.
    ///
    /// The closure only records user actions: `act` (1 OK, 2 cancel, 3 add items, 4 output
    /// folder), `fmt_changed`, `method_changed`, `sfx_changed` and `remove`. Afterwards, with
    /// `d` and `self` free to borrow:
    ///
    /// 1. A removed item is dropped and the name refreshed.
    /// 2. After a format change `normalize(true)` and `swap_ext` run; otherwise
    ///    `normalize(method_changed)`, and `swap_ext` if the self-extracting box was toggled.
    /// 3. The action is carried out. Folder and add buttons open pickers (`CreateOutDir`,
    ///    `CreateItems`) and keep the dialog open. OK needs at least one item and equal passwords
    ///    (otherwise a message is shown and the dialog stays), then clones the options and fills
    ///    in `sources`. With "delete after compression" it queues a `ConfirmDelete` dialog and
    ///    stays open; otherwise `start_create` runs and the dialog closes only if the job was
    ///    `Started` (it stays open if the file exists, `Asked`, or on `Failed`, so the user can
    ///    correct things).
    ///
    /// Files dropped onto the dialog's own window are added as items (see `handle_drop` for the
    /// case where the program routes drops itself).
    fn dlg_create(&mut self, ui: &mut egui::Ui, uid: u64, d: &mut CreateDlg) -> bool {
        if d.dead {
            return false;
        }
        let sys_threads = self.sys.threads;
        let sz_ver = self.sz.as_ref().map(|z| z.version()).unwrap_or((0, 0));
        let tr = &self.tr;
        let mut act = 0; // 1 ok, 2 cancel, 3 add items, 4 out folder
        let mut fmt_changed = false;
        let mut method_changed = false;
        let mut sfx_changed = false;
        let mut remove: Option<usize> = None;
        let batch = self.batch_mode;
        let maxh = max_body_h(ui);
        let fmt_opts: Vec<(String, String)> = FORMATS.iter().map(|f| (f.key.to_string(), fmt_label(f.key).to_string())).collect();
        let level_opts: Vec<(u32, String)> = [0u32, 1, 3, 5, 7, 9].iter().map(|l| (*l, format!("{} - {}", l, tr.t(&format!("lvl{l}"))))).collect();
        let auto = tr.t("cAuto");
        let (_, esc) = shell(ui, batch, &format!("create-{uid}"), &tr.t("cTitle"), [740.0, 640.0], true, |ui| {
            let dropped: Vec<(PathBuf, bool)> = ui.input(|i| i.raw.dropped_files.iter().map(|f| { let p = f.path().to_path_buf(); let dir = p.is_dir(); (p, dir) }).collect());
            if !dropped.is_empty() {
                d.add_items(dropped);
            }
            ui.heading(tr.t("cTitle"));
            ui.add_space(2.0);
            egui::ScrollArea::vertical().max_height(maxh).auto_shrink([false, true]).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(tr.t("cArchive"));
                    let r = ui.add(egui::TextEdit::singleline(&mut d.o.out).desired_width(ui.available_width() - 100.0));
                    if r.changed() {
                        d.touched = true;
                    }
                    if ui.button(tr.t("cFolderBtn")).clicked() {
                        act = 4;
                    }
                });
                ui.label(tr.t("cItems"));
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical().id_salt("items").max_height(88.0).auto_shrink([false, true]).show(ui, |ui| {
                        if d.items.is_empty() {
                            ui.weak(tr.t("cNone"));
                        }
                        for (i, (p, dir)) in d.items.iter().enumerate() {
                            ui.horizontal(|ui| {
                                let name = format!("{}{}", p.to_string_lossy(), if *dir { std::path::MAIN_SEPARATOR_STR } else { "" });
                                let on = d.sel == Some(i);
                                if ui.selectable_label(on, name).clicked() {
                                    d.sel = Some(i);
                                }
                            });
                        }
                    });
                });
                ui.horizontal(|ui| {
                    if ui.button(tr.t("cAddMore")).clicked() {
                        act = 3;
                    }
                    if ui.add_enabled(d.sel.is_some(), egui::Button::new(tr.t("cRemove"))).clicked() {
                        remove = d.sel;
                    }
                });
                ui.add_space(4.0);
                ui.horizontal_top(|ui| {
                    let spec = fmt_spec(&d.o.fmt);
                    let tarfmt = spec.map(|s| s.tar).unwrap_or(false);
                    let no_level = d.o.fmt == "tar" || d.o.fmt == "wim";
                    let ms: Vec<(String, String)> = methods_for(&d.o.fmt).iter().map(|m| (m.to_string(), m.to_string())).collect();
                    // what 7-Zip uses for the boxes left on "auto" at this level, shown in them
                    let av = if no_level { AutoValues::default() } else { auto_values(&d.o.fmt, &d.o.method, d.o.level, &d.o.dict, sz_ver) };
                    let with = |v: String| if v.is_empty() { auto.clone() } else { format!("{auto} ({v})") };
                    let dict_o: Vec<(String, String)> = std::iter::once((String::new(), with(if av.dict.is_empty() { String::new() } else { dict_label(&av.dict) }))).chain(dict_options(&d.o.method).iter().map(|v| (v.to_string(), dict_label(v)))).collect();
                    let word_o: Vec<(u32, String)> = std::iter::once((0u32, with(if av.word == 0 { String::new() } else { av.word.to_string() }))).chain(word_options(&d.o.method).iter().map(|v| (*v, v.to_string()))).collect();
                    let solid_o: Vec<(String, String)> = std::iter::once((String::new(), with(if av.solid.is_empty() { String::new() } else { dict_label(&av.solid) })))
                        .chain(SOLID_OPTIONS.iter().map(|v| (v.to_string(), match *v { "off" => tr.t("solidOff"), "on" => tr.t("solidOn"), o => dict_label(o) })))
                        .collect();
                    let thr_o: Vec<(u32, String)> = std::iter::once((0u32, if no_level || d.o.level == 0 && d.o.method == "Copy" { auto.clone() } else { format!("{auto} ({})", sys_threads.max(1)) })).chain((1..=sys_threads.max(1)).map(|n| (n, n.to_string()))).collect();
                    let mem_o: Vec<(u32, String)> = std::iter::once((0u32, auto.clone())).chain([10u32, 25, 50, 75, 100].iter().map(|n| (*n, format!("{n}%")))).collect();
                    ui.vertical(|ui| {
                        ui.set_width(330.0);
                        egui::Grid::new("g_left").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                            ui.label(tr.t("cFormat"));
                            if combo(ui, "c_fmt", &mut d.o.fmt, &fmt_opts, true, 170.0) {
                                fmt_changed = true;
                            }
                            ui.end_row();
                            ui.label(tr.t("cLevel"));
                            combo(ui, "c_level", &mut d.o.level, &level_opts, !no_level, 170.0);
                            ui.end_row();
                            ui.label(tr.t("cMethod"));
                            let mut m = d.o.method.clone();
                            if combo(ui, "c_method", &mut m, &ms, !ms.is_empty() && d.o.level != 0, 170.0) {
                                d.o.method = m;
                                method_changed = true;
                            }
                            ui.end_row();
                            ui.label(tr.t("cDict"));
                            combo(ui, "c_dict", &mut d.o.dict, &dict_o, dict_o.len() > 1, 170.0);
                            ui.end_row();
                            ui.label(tr.t("cWord"));
                            combo(ui, "c_word", &mut d.o.word, &word_o, word_o.len() > 1, 170.0);
                            ui.end_row();
                            ui.label(tr.t("cSolid"));
                            combo(ui, "c_solid", &mut d.o.solid, &solid_o, d.o.fmt == "7z", 170.0);
                            ui.end_row();
                            ui.label(tr.t("cThreads"));
                            combo(ui, "c_thr", &mut d.o.threads, &thr_o, !no_level, 170.0);
                            ui.end_row();
                            ui.label(tr.t("cMem"));
                            combo(ui, "c_mem", &mut d.o.memuse, &mem_o, !no_level, 170.0);
                            ui.end_row();
                            ui.label(tr.t("cVol"));
                            ui.add_enabled(["7z", "zip", "tar"].contains(&d.o.fmt.as_str()), egui::TextEdit::singleline(&mut d.o.volume).desired_width(170.0));
                            ui.end_row();
                            ui.label(tr.t("cParams"));
                            ui.add(egui::TextEdit::singleline(&mut d.o.params).desired_width(170.0));
                            ui.end_row();
                        });
                    });
                    ui.vertical(|ui| {
                        ui.set_width(340.0);
                        let upd_o: Vec<(String, String)> = [("add", "uAdd"), ("update", "uUpdate"), ("fresh", "uFresh"), ("sync", "uSync")].iter().map(|(k, l)| (k.to_string(), tr.t(l))).collect();
                        let pm_o: Vec<(String, String)> = [("rel", "pmRel"), ("full", "pmFull"), ("abs", "pmAbs")].iter().map(|(k, l)| (k.to_string(), tr.t(l))).collect();
                        egui::Grid::new("g_right").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                            ui.label(tr.t("cUpdate"));
                            combo(ui, "c_upd", &mut d.o.update, &upd_o, is_updatable(&d.o.fmt) && !tarfmt, 190.0);
                            ui.end_row();
                            ui.label(tr.t("cPath"));
                            combo(ui, "c_pm", &mut d.o.pathmode, &pm_o, true, 190.0);
                            ui.end_row();
                        });
                        ui.add_space(4.0);
                        ui.group(|ui| {
                            ui.set_width(ui.available_width());
                            ui.strong(tr.t("cOpts"));
                            if ui.add_enabled(d.o.fmt == "7z", egui::Checkbox::new(&mut d.o.sfx, tr.t("cSfx"))).changed() {
                                sfx_changed = true;
                            }
                            ui.add_enabled(IS_WIN, egui::Checkbox::new(&mut d.o.shared, tr.t("cShared")));
                            ui.add_enabled(!tarfmt, egui::Checkbox::new(&mut d.o.sdel, tr.t("cDel")));
                        });
                        ui.add_space(4.0);
                        ui.group(|ui| {
                            ui.set_width(ui.available_width());
                            let enc = d.o.fmt == "7z" || d.o.fmt == "zip";
                            ui.strong(tr.t("cEnc"));
                            egui::Grid::new("g_enc").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                                ui.label(tr.t("cPw"));
                                ui.add_enabled(enc, egui::TextEdit::singleline(&mut d.o.password).password(!d.show_pw).desired_width(150.0));
                                ui.end_row();
                                ui.label(tr.t("cPw2"));
                                ui.add_enabled(enc, egui::TextEdit::singleline(&mut d.pw2).password(!d.show_pw).desired_width(150.0));
                                ui.end_row();
                                ui.label("");
                                ui.add_enabled(enc, egui::Checkbox::new(&mut d.show_pw, tr.t("cShowPw")));
                                ui.end_row();
                                ui.label(tr.t("cEncMethod"));
                                let em: Vec<(String, String)> = vec![("AES256".into(), "AES-256".into()), ("ZipCrypto".into(), "ZipCrypto".into())];
                                combo(ui, "c_enc", &mut d.o.enc_method, &em, enc && d.o.fmt == "zip", 150.0);
                                ui.end_row();
                            });
                            ui.add_enabled(enc && d.o.fmt == "7z", egui::Checkbox::new(&mut d.o.enc_names, tr.t("cEncNames")));
                        });
                    });
                });
                if let Some(s) = fmt_spec(&d.o.fmt) {
                    if s.single && (d.items.len() != 1 || d.items[0].1) {
                        ui.add_space(4.0);
                        ui.colored_label(ui.visuals().warn_fg_color, tr.tf("cSingleWarn", &[&d.o.fmt]));
                    }
                }
            });
            buttons_right(ui, |ui| {
                if ui.button(tr.t("cancel")).clicked() {
                    act = 2;
                }
                if ui.add(egui::Button::new(tr.t("ok")).min_size(egui::vec2(80.0, 0.0))).clicked() {
                    act = 1;
                }
            });
        });
        if let Some(i) = remove {
            if i < d.items.len() {
                d.items.remove(i);
            }
            d.sel = None;
            d.autoname();
        }
        if fmt_changed {
            d.normalize(true);
            d.swap_ext();
        } else {
            d.normalize(method_changed);
            if sfx_changed {
                d.swap_ext();
            }
        }
        match act {
            4 => {
                let dir = Path::new(&d.o.out).parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
                let p = Picker::new(self.tr.t("cPickOut"), PickMode::Dir, PickTarget::CreateOutDir, &dir);
                self.pending.push(Modal::Picker(Box::new(p)));
                true
            }
            3 => {
                let start = if self.cfg.last_dir.is_empty() { d.items.first().and_then(|i| i.0.parent().map(|p| p.to_string_lossy().to_string())).unwrap_or_default() } else { self.cfg.last_dir.clone() };
                let p = Picker::new(self.tr.t("cPickItems"), PickMode::Multi, PickTarget::CreateItems, &start);
                self.pending.push(Modal::Picker(Box::new(p)));
                true
            }
            1 => {
                if d.items.is_empty() {
                    let m = self.t("cNoItems");
                    self.msg(m);
                    return true;
                }
                if d.o.password != d.pw2 {
                    let m = self.t("cPwMismatch");
                    self.msg(m);
                    return true;
                }
                let mut o = d.o.clone();
                o.sources = d.items.iter().map(|i| i.0.clone()).collect();
                if o.sdel {
                    self.pending.push(Modal::ConfirmDelete { opts: Box::new(o) });
                    return true;
                }
                !matches!(self.start_create(o), CreateRes::Started)
            }
            2 => false,
            _ => !esc,
        }
    }

    /// Asks for a last confirmation before 7-Zip deletes the source files after compression.
    /// OK closes the Create dialog below (`close_create_below`) and starts the job with the saved
    /// options; Cancel and Escape return to the Create dialog.
    fn dlg_confirm_delete(&mut self, ui: &mut egui::Ui, uid: u64, opts: &mut CreateOpts) -> bool {
        let tr = &self.tr;
        let mut act = 0;
        let (_, esc) = shell(ui, self.batch_mode, &format!("confdel-{uid}"), "Universal 7-Zip GUI", [420.0, 140.0], true, |ui| {
            ui.add(egui::Label::new(tr.t("cDelConfirm")).wrap());
            buttons_right(ui, |ui| {
                if ui.button(tr.t("cancel")).clicked() {
                    act = 2;
                }
                if ui.add(egui::Button::new(tr.t("ok")).min_size(egui::vec2(80.0, 0.0))).clicked() {
                    act = 1;
                }
            });
        });
        if act == 1 {
            self.close_create_below();
            let o = opts.clone();
            self.start_create(o);
            return false;
        }
        !(act == 2 || esc)
    }

    // ---- editing the open archive
    /// Asks for a last confirmation before `items` are deleted from the open archive. OK starts
    /// the deletion (`App::do_delete`), Cancel and Escape close the dialog.
    fn dlg_confirm_del(&mut self, ui: &mut egui::Ui, uid: u64, items: &[String], what: &str, solid: bool) -> bool {
        let tr = &self.tr;
        let mut act = 0; // 1 ok, 2 cancel
        let (_, esc) = shell(ui, self.batch_mode, &format!("confdelitem-{uid}"), &tr.t("mDelete"), [440.0, if solid { 210.0 } else { 150.0 }], true, |ui| {
            ui.add(egui::Label::new(tr.tf("delConfirm", &[what])).wrap());
            if solid {
                ui.add_space(4.0);
                ui.add(egui::Label::new(egui::RichText::new(tr.t("delSolid")).weak()).wrap());
            }
            buttons_right(ui, |ui| {
                if ui.button(tr.t("cancel")).clicked() {
                    act = 2;
                }
                if ui.add(egui::Button::new(tr.t("mDelete")).min_size(egui::vec2(80.0, 0.0))).clicked() {
                    act = 1;
                }
            });
        });
        if act == 1 {
            self.do_delete(items.to_vec());
            return false;
        }
        !(act == 2 || esc)
    }

    /// Asks for the new name of the item with path `key`. The field has the focus and its name (without the
    /// extension) is selected for typing over; Enter or OK calls `App::do_rename`, Cancel and Escape close.
    fn dlg_rename(&mut self, ui: &mut egui::Ui, uid: u64, key: &str, input: &mut String) -> bool {
        let tr = &self.tr;
        let mut act = 0; // 1 ok, 2 cancel
        let (_, esc) = shell(ui, self.batch_mode, &format!("rename-{uid}"), &tr.t("mRename"), [440.0, 150.0], true, |ui| {
            ui.label(tr.t("rnLabel"));
            // until the user touches the field: select the name without its extension, so typing
            // replaces just that (set on every frame, a new window may drop what the first one set)
            let id = ui.make_persistent_id(("rename-input", uid));
            let touched = ui.data(|d| d.get_temp::<bool>(id.with("touched")).unwrap_or(false));
            if !touched {
                let n = input.chars().count();
                let stem = match input.rfind('.') {
                    Some(i) if i > 0 => input[..i].chars().count(),
                    _ => n,
                };
                let mut st = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
                st.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(stem))));
                st.store(ui.ctx(), id);
            }
            let r = ui.add(egui::TextEdit::singleline(input).id(id).desired_width(f32::INFINITY));
            if r.changed() || ui.input(|i| i.pointer.any_pressed() || i.events.iter().any(|e| matches!(e, egui::Event::Key { pressed: true, .. }))) {
                ui.data_mut(|d| d.insert_temp(id.with("touched"), true));
            }
            if !r.has_focus() && !r.lost_focus() {
                r.request_focus();
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                act = 1;
            }
            buttons_right(ui, |ui| {
                if ui.button(tr.t("cancel")).clicked() {
                    act = 2;
                }
                if ui.add(egui::Button::new(tr.t("ok")).min_size(egui::vec2(80.0, 0.0))).clicked() {
                    act = 1;
                }
            });
        });
        if act == 1 {
            let (k, n) = (key.to_string(), input.clone());
            self.do_rename(&k, &n);
            return false;
        }
        !(act == 2 || esc)
    }

    /// Shown when the output archive already exists. Offers Overwrite, Add to (only if the format
    /// can be updated, otherwise `noadd` hides it) and Cancel. Overwrite and Add set `if_exists`
    /// to `"overwrite"` or `"add"` in the saved options, close the Create dialog below and restart
    /// the job through `start_create`, which now no longer asks.
    fn dlg_exists(&mut self, ui: &mut egui::Ui, uid: u64, opts: &mut CreateOpts, noadd: bool, out: &Path) -> bool {
        let tr = &self.tr;
        let mut act = 0; // 1 overwrite 2 add 3 cancel
        let (_, esc) = shell(ui, self.batch_mode, &format!("exists-{uid}"), "Universal 7-Zip GUI", [480.0, 150.0], true, |ui| {
            ui.add(egui::Label::new(tr.tf("cExists", &[&out.to_string_lossy()])).wrap());
            buttons_right(ui, |ui| {
                if ui.button(tr.t("cancel")).clicked() {
                    act = 3;
                }
                if !noadd && ui.button(tr.t("cAddTo")).clicked() {
                    act = 2;
                }
                if ui.button(tr.t("cOverwrite")).clicked() {
                    act = 1;
                }
            });
        });
        if act == 1 || act == 2 {
            self.close_create_below();
            let mut o = opts.clone();
            o.if_exists = if act == 1 { "overwrite".into() } else { "add".into() };
            self.start_create(o);
            return false;
        }
        !(act == 3 || esc)
    }

    /// Starts creating or updating an archive, or explains why not.
    ///
    /// Nothing is started without a 7-Zip installation (`Failed`). `prepare_create` validates the
    /// options and builds the command line; an error becomes a message box (`Failed`); an existing
    /// output that needs a decision queues an `Exists` dialog (`Asked`); otherwise a progress
    /// dialog is queued (`Started`) whose total size and file count come from `walk_size` (left
    /// unknown for huge trees). Its title is the batch item title in batch mode, and its
    /// `OnDone::Create` remembers the archive to open and the password.
    pub fn start_create(&mut self, opts: CreateOpts) -> CreateRes {
        let Some(sz) = self.sz.clone() else { return CreateRes::Failed };
        match prepare_create(&sz.exe, &opts) {
            Err(e) => {
                self.msg_err(&e);
                CreateRes::Failed
            }
            Ok(Prepared::Exists { noadd, out }) => {
                self.pending.push(Modal::Exists { opts: Box::new(opts), noadd, out });
                CreateRes::Asked
            }
            Ok(Prepared::Ready(plan)) => {
                let Plan { args, opts: mut jo, open, .. } = *plan;
                if let Some((b, f)) = walk_size(&opts.sources) {
                    jo.total = Some(b);
                    jo.files_total = Some(f);
                }
                let title = if self.batch_mode { self.batch_title_for(&open) } else { self.tr.t("tCreate") };
                self.start_progress(title, "vAdd", args, jo, OnDone::Create { open, password: opts.password.clone() });
                CreateRes::Started
            }
        }
    }

    // ---- dropped files: ask what to do with them
    /// The dialog that asks what to do with dropped files (`App::handle_drop` opens it when no
    /// Create or Extract dialog could take the files). It shows a summary (the first four names).
    ///
    /// * Only if every dropped path is an archive: Open (single archive only), Extract here,
    ///   Extract to a folder named after the archive, and Extract with a dialog (single archive
    ///   only).
    /// * If an updatable archive (7z, zip, tar, wim) is open: add the items to it, which opens
    ///   `CreateDlg::for_archive`.
    /// * Always: add to a new archive (`push_create`) and the quick 7z and zip buttons.
    ///
    /// The "extract here / to" and quick-add actions start this program again as a separate
    /// process (`spawn_self`) with its own progress window, exactly like the file manager entries.
    /// The pressed button is recorded in a `DropAct` and run after the closure. Every action
    /// closes the dialog.
    fn dlg_drop(&mut self, ui: &mut egui::Ui, uid: u64, d: &mut DropDlg) -> bool {
        let n = d.paths.len();
        let all_arc = n > 0 && d.paths.iter().all(|p| p.is_file() && looks_like_archive(p));
        let name_of = |p: &Path| p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let summary = if n == 1 { name_of(&d.paths[0]) } else { d.paths.iter().take(4).map(|p| name_of(p)).collect::<Vec<_>>().join(", ") + if n > 4 { ", …" } else { "" } };
        let tr = &self.tr;
        let l_open = tr.t("mOpenArchive");
        let l_here = tr.t("mExtractHere");
        let l_to = if n == 1 { tr.tf("mExtractTo", &[&folder_name_for(&d.paths[0])]) } else { tr.tf("mExtractTo", &["…"]) };
        let l_dlg = tr.t("mExtractFiles");
        let l_new = tr.t("mAddArchive");
        let l_q7 = tr.tf("mAddTo", &["….7z"]);
        let l_qz = tr.tf("mAddTo", &["….zip"]);
        let open_arc = self.arch.as_ref().filter(|a| {
            let e = a.path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            a.nest.is_some() || is_updatable(&e)
        });
        let l_open_add = open_arc.map(|a| {
            let nm = name_of(a.shown_path());
            tr.tf("mAddTo", &[&if d.dest.is_empty() { nm } else { format!("{nm}: /{}", d.dest) }])
        });
        let mut act = DropAct::None;
        let (_, closed) = shell(ui, self.batch_mode, &format!("drop-{uid}"), &tr.t("dropTitle"), [480.0, 330.0], true, |ui| {
            ui.heading(tr.t("dropTitle"));
            ui.add(egui::Label::new(egui::RichText::new(&summary).weak()).truncate());
            ui.add_space(8.0);
            let w = ui.available_width();
            let btn = |ui: &mut egui::Ui, label: &str| ui.add_sized([w, 30.0], egui::Button::new(label)).clicked();
            if all_arc {
                if n == 1 && btn(ui, &l_open) {
                    act = DropAct::Open;
                }
                if btn(ui, &l_here) {
                    act = DropAct::Here;
                }
                if btn(ui, &l_to) {
                    act = DropAct::To;
                }
                if n == 1 && btn(ui, &l_dlg) {
                    act = DropAct::ExtractDlg;
                }
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);
            }
            if let Some(l) = &l_open_add {
                if btn(ui, l) {
                    act = DropAct::AddOpen;
                }
            }
            if btn(ui, &l_new) {
                act = DropAct::AddNew;
            }
            if btn(ui, &l_q7) {
                act = DropAct::Quick("7z");
            }
            if btn(ui, &l_qz) {
                act = DropAct::Quick("zip");
            }
            buttons_right(ui, |ui| {
                if ui.add(egui::Button::new(tr.t("cancel")).min_size(egui::vec2(80.0, 0.0))).clicked() {
                    act = DropAct::Close;
                }
            });
        });
        let items = || d.paths.iter().map(|p| (p.clone(), p.is_dir())).collect::<Vec<_>>();
        match act {
            DropAct::None => !closed,
            DropAct::Close => false,
            DropAct::Open => {
                self.open_archive(d.paths[0].clone(), String::new(), Purpose::Normal);
                false
            }
            DropAct::ExtractDlg => {
                self.open_archive(d.paths[0].clone(), String::new(), Purpose::ExtractDialog);
                false
            }
            DropAct::Here => {
                self.spawn_self(&["extract-here"], &d.paths);
                false
            }
            DropAct::To => {
                self.spawn_self(&["extract-to"], &d.paths);
                false
            }
            DropAct::Quick(f) => {
                self.spawn_self(&["quick-add", f], &d.paths);
                false
            }
            DropAct::AddNew => {
                self.push_create(items());
                false
            }
            DropAct::AddOpen => {
                if let Some(a) = &self.arch {
                    if a.nest.is_some() || !d.dest.is_empty() {
                        // a .tar.gz is edited through its inner tar (the quick add keeps the outer
                        // file in sync), and a folder inside the archive is only reachable by the
                        // quick add
                        let dest = d.dest.clone();
                        self.add_to_open(items().into_iter().map(|x| x.0).collect(), &dest);
                    } else {
                        let dlg = CreateDlg::for_archive(self, items(), &a.path, &a.password);
                        self.pending.push(Modal::Create(Box::new(dlg)));
                    }
                }
                false
            }
        }
    }

    // ---- progress
    /// The progress window. It reads a snapshot of the job each frame and decides, in this order:
    ///
    /// 1. Cancelled: set the status line and close.
    /// 2. Finished with exit code 0: run the `OnDone` action via `finish_job` and close, so a
    ///    successful job needs no click.
    /// 3. Otherwise draw: elapsed, remaining, speed, files, processed, ratio and compressed sizes
    ///    (a dash for unknown values), the current file, a progress bar (animated while the percent
    ///    is unknown), and the buttons. While running these are Cancel, Pause / Resume and
    ///    Background / Foreground (lower priority). The percent is also put in the title
    ///    (`prog_title`), so it is visible in the task bar.
    /// 4. Finished with a non-zero exit code: a heading ("warnings" for code 1, "errors"
    ///    otherwise), a note, the log in a text box and Close and Copy log buttons. In batch mode
    ///    the window is enlarged once to 720 x 560 for the log.
    ///
    /// The window cannot be closed with Escape. Closing it with the window button cancels a
    /// running job. After a finished one it behaves like Close: exit code 1 (warnings only, for
    /// example a file in use) of an extract or create job still counts as success and runs
    /// `finish_job`; for everything else the status line says "failed".
    fn dlg_progress(&mut self, ui: &mut egui::Ui, uid: u64, d: &mut ProgressDlg) -> bool {
        let s = d.job.snapshot();
        self.ctx.request_repaint_after(Duration::from_millis(100));
        let rc = s.rc.unwrap_or(0);
        let paused_txt = if d.paused { format!(" ({})", self.tr.t("paused")) } else { String::new() };
        self.prog_title = Some(match s.pct {
            Some(p) if !s.done => format!("{p}%{paused_txt} · {}", d.title),
            _ => d.title.clone(),
        });
        if s.done {
            if s.cancelled {
                self.status = self.tr.t("cancelled");
                return false;
            }
            if rc == 0 {
                let od = d.on_done.take();
                self.finish_job(od, &d.job);
                return false;
            }
        }
        if s.done && self.batch_mode && !d.resized {
            d.resized = true;
            self.ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(720.0, 560.0)));
        }
        let tr = &self.tr;
        let batch = self.batch_mode;
        let wtitle = self.prog_title.clone().unwrap_or_else(|| d.title.clone());
        let mut close = false;
        let mut copy_log = false;
        let (_, closed) = shell(ui, batch, &format!("progress-{uid}"), &wtitle, [500.0, 340.0], false, |ui| {
            ui.heading(&d.title);
            ui.add_space(4.0);
            let dash = "-".to_string();
            let sz = |v: Option<f64>| v.map(|x| fmt_size(x as u64)).unwrap_or_else(|| dash.clone());
            egui::Grid::new("pgrid").num_columns(4).spacing([16.0, 6.0]).min_col_width(90.0).show(ui, |ui| {
                ui.label(tr.t("pElapsed"));
                ui.label(fmt_hms(s.el));
                ui.label(tr.t("pTotal"));
                ui.label(s.total.map(fmt_size).unwrap_or_else(|| dash.clone()));
                ui.end_row();
                ui.label(tr.t("pRemain"));
                ui.label(s.rem.map(fmt_hms).unwrap_or_else(|| dash.clone()));
                ui.label(tr.t("pSpeed"));
                ui.label(s.speed.map(|v| format!("{}/s", fmt_mb(v))).unwrap_or_else(|| dash.clone()));
                ui.end_row();
                ui.label(tr.t("pFiles"));
                ui.label(match (s.files, s.files_total) {
                    (Some(a), Some(b)) => format!("{a} / {b}"),
                    (Some(a), None) => a.to_string(),
                    _ => dash.clone(),
                });
                ui.label(tr.t("pProc"));
                ui.label(sz(s.processed));
                ui.end_row();
                ui.label(tr.t("pRatio"));
                ui.label(s.ratio.map(|v| format!("{v:.0}%")).unwrap_or_else(|| dash.clone()));
                ui.label(tr.t("pComp"));
                ui.label(sz(s.comp));
                ui.end_row();
            });
            ui.add_space(6.0);
            if !s.cur.is_empty() && !s.done {
                ui.add(egui::Label::new(egui::RichText::new(format!("{}: {}", tr.t(d.verb), s.cur)).weak()).truncate());
            }
            let bar = match s.pct {
                Some(p) => egui::ProgressBar::new(p as f32 / 100.0).show_percentage(),
                None => egui::ProgressBar::new(0.0).animate(true),
            };
            ui.scope(|ui| {
                let dark = ui.visuals().dark_mode;
                ui.visuals_mut().extreme_bg_color = if dark { egui::Color32::from_gray(44) } else { egui::Color32::from_gray(214) };
                ui.add(bar.desired_width(ui.available_width()).corner_radius(3.0));
            });
            if s.done {
                ui.add_space(6.0);
                ui.colored_label(ui.visuals().error_fg_color, tr.t(if rc == 1 { "doneWarn" } else { "doneErr" }));
                ui.label(if rc == 1 { tr.t("noteWarn") } else { tr.tf("noteErr", &[&rc.to_string()]) });
                let mut text = d.job.text();
                egui::ScrollArea::vertical().max_height(220.0).stick_to_bottom(true).show(ui, |ui| {
                    ui.add(egui::TextEdit::multiline(&mut text).font(egui::TextStyle::Monospace).desired_rows(8).desired_width(f32::INFINITY));
                });
                buttons_right(ui, |ui| {
                    if ui.add(egui::Button::new(tr.t("close")).min_size(egui::vec2(80.0, 0.0))).clicked() {
                        close = true;
                    }
                    if ui.button(tr.t("pCopyLog")).clicked() {
                        copy_log = true;
                    }
                });
            } else {
                if !d.note.is_empty() {
                    ui.colored_label(ui.visuals().warn_fg_color, &d.note);
                }
                buttons_right(ui, |ui| {
                    if ui.add(egui::Button::new(tr.t("cancel")).min_size(egui::vec2(80.0, 0.0))).clicked() {
                        d.job.cancel();
                    }
                    if ui.add(egui::Button::new(tr.t(if d.paused { "bResume" } else { "bPause" })).min_size(egui::vec2(80.0, 0.0))).clicked() {
                        let on = !d.paused;
                        if d.job.set_paused(on) {
                            d.paused = on;
                        }
                    }
                    if ui.add(egui::Button::new(tr.t(if d.background { "bFg" } else { "bBg" })).min_size(egui::vec2(80.0, 0.0))).clicked() {
                        let on = !d.background;
                        if d.job.set_background(on) {
                            d.background = on;
                            d.note.clear();
                        } else {
                            d.note = tr.t("prioFail");
                        }
                    }
                });
            }
        });
        if closed {
            if s.done {
                close = true;
            } else {
                d.job.cancel();
            }
        }
        if copy_log {
            self.ctx.copy_text(d.job.text());
        }
        if close {
            let od = d.on_done.take();
            if rc == 1 && matches!(od, Some(OnDone::Extract { .. }) | Some(OnDone::Create { .. })) {
                self.finish_job(od, &d.job);
            } else {
                self.status = self.tr.t("doneErr");
            }
            return false;
        }
        true
    }

    /// Runs the action for a successfully ended job (see [`OnDone`] for each case). `None` does
    /// nothing. `job` is only needed for its output (checksum text).
    fn finish_job(&mut self, od: Option<OnDone>, job: &Job) {
        match od {
            Some(OnDone::Extract { dest, .. }) => {
                self.status = self.tf("exStatus", &[&dest.to_string_lossy()]);
            }
            Some(OnDone::Test) => {
                // like 7-Zip's result box: archives, packed size, files, size, "no errors"
                let m = self.t("testOk");
                self.status = m.clone();
                let s = parse_test_summary(&job.text());
                let mut lines = vec![format!("{}: 1", self.t("tArchives"))];
                if let Some(p) = s.packed {
                    lines.push(format!("{}: {}", self.t("pPacked"), self.tf("hBytes", &[&p.to_string(), &fmt_iec_short(p)])));
                }
                if let Some(f) = s.files {
                    lines.push(format!("{}: {}", self.t("pFilesN"), f));
                }
                if let Some(z) = s.size {
                    lines.push(format!("{}: {}", self.t("pSize"), self.tf("hBytes", &[&z.to_string(), &fmt_iec_short(z)])));
                }
                lines.push(String::new());
                lines.push(self.t("tNoErrors"));
                self.msg(if lines.len() > 3 { lines.join("\n") } else { m });
            }
            Some(OnDone::Create { open, password }) => {
                self.status = self.tf("cCreated", &[&open.to_string_lossy()]);
                if !self.batch_mode {
                    self.open_archive(open, password, Purpose::Normal);
                }
            }
            Some(OnDone::Edit { open, password, replace, .. }) => {
                if let Some((from, to)) = replace {
                    if let Err(e) = replace_file(&from, &to) {
                        self.msg(e.to_string());
                        return;
                    }
                }
                self.status = self.tr.t("edDone");
                self.open_archive(open, password, Purpose::Normal);
            }
            Some(OnDone::Hash) => {
                let text = job.text();
                let res = parse_hash(&text);
                if res.rows.is_empty() && res.items.is_empty() {
                    let m = self.t("hNoResult");
                    self.msg(m);
                } else {
                    self.pending.push(Modal::HashView(Box::new(HashView { res, text })));
                }
            }
            Some(OnDone::Fetch { file }) => open_fetched(&file),
            None => {}
        }
    }

    // ---- properties
    /// Properties of the open archive: the property list 7-Zip reported (translated names), then
    /// the sizes (also with digit grouping) and the numbers of folders and files. Closes at once
    /// if no archive is open.
    fn dlg_props(&mut self, ui: &mut egui::Ui, uid: u64) -> bool {
        let tr = &self.tr;
        let Some(a) = &self.arch else { return false };
        // the file itself, as a file manager would show it
        let path = a.shown_path().to_path_buf();
        let md = std::fs::metadata(&path).ok();
        let stats = content_stats(&a.data.entries);
        let ratio = if a.size > 0 { Some(a.packed as f64 * 100.0 / a.size as f64) } else { None };
        let t_or = |r: Option<std::io::Result<std::time::SystemTime>>| r.and_then(|x| x.ok()).map(fmt_local_time).unwrap_or_default();
        let created = t_or(md.as_ref().map(|m| m.created()));
        let modified = t_or(md.as_ref().map(|m| m.modified()));
        let accessed = t_or(md.as_ref().map(|m| m.accessed()));
        let perms = md.as_ref().map(|m| file_perms(m)).unwrap_or_default();
        // everything shown, as plain text for the Copy button
        let lines = std::cell::RefCell::new(Vec::<String>::new());
        let (close, esc) = shell(ui, self.batch_mode, &format!("props-{uid}"), &tr.t("propTitle"), [600.0, 620.0], true, |ui| {
            ui.heading(tr.t("propTitle"));
            ui.add_space(4.0);
            egui::ScrollArea::vertical().max_height(max_body_h(ui)).show(ui, |ui| {
                let section = |ui: &mut egui::Ui, title: String| {
                    ui.add_space(6.0);
                    {
                        let mut l = lines.borrow_mut();
                        if !l.is_empty() {
                            l.push(String::new());
                        }
                        l.push(title.clone());
                    }
                    ui.strong(title);
                };
                let row = |ui: &mut egui::Ui, k: String, v: String| {
                    if v.is_empty() {
                        return;
                    }
                    lines.borrow_mut().push(format!("{k}: {v}"));
                    ui.label(k);
                    ui.add(egui::Label::new(v).wrap());
                    ui.end_row();
                };
                section(ui, tr.t("pSecFile"));
                egui::Grid::new("props_file").num_columns(2).min_col_width(190.0).spacing([16.0, 6.0]).striped(true).show(ui, |ui| {
                    row(ui, tr.t("hName"), path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
                    row(ui, tr.t("pLoc"), path.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default());
                    if let Some(m) = &md {
                        row(ui, tr.t("pDiskSize"), format!("{} ({})", fmt_size(m.len()), group_digits(m.len())));
                    }
                    row(ui, tr.t("pCreated"), created.clone());
                    row(ui, tr.t("pModified"), modified.clone());
                    row(ui, tr.t("pAccessed"), accessed.clone());
                    row(ui, tr.t("pPerm"), perms.clone());
                });
                section(ui, tr.t("pSecArc"));
                egui::Grid::new("props").num_columns(2).min_col_width(190.0).spacing([16.0, 6.0]).striped(true).show(ui, |ui| {
                    for (k, v) in a.data.props.iter().filter(|(k, _)| k != "Path") {
                        row(ui, tr.prop(k), v.clone());
                    }
                    row(ui, tr.t("pMethods"), stats.methods.join(", "));
                    row(ui, tr.t("pHost"), stats.hosts.join(", "));
                });
                section(ui, tr.t("pSecCont"));
                egui::Grid::new("props_cont").num_columns(2).min_col_width(190.0).spacing([16.0, 6.0]).striped(true).show(ui, |ui| {
                    row(ui, tr.t("pSize"), format!("{} ({})", fmt_size(a.size), group_digits(a.size)));
                    row(ui, tr.t("pPacked"), format!("{} ({})", fmt_size(a.packed), group_digits(a.packed)));
                    row(ui, tr.t("pRatio"), ratio.map(|r| format!("{r:.1}%")).unwrap_or_default());
                    row(ui, tr.t("pFolders"), group_digits(a.folders));
                    row(ui, tr.t("pFilesN"), group_digits(a.files));
                    if stats.encrypted > 0 {
                        row(ui, tr.t("pEncFiles"), format!("{} / {}", group_digits(stats.encrypted), group_digits(a.files)));
                    }
                    if stats.comments > 0 {
                        row(ui, tr.t("pComments"), group_digits(stats.comments));
                    }
                    row(ui, tr.t("pOldest"), stats.oldest.clone());
                    row(ui, tr.t("pNewest"), stats.newest.clone());
                    if let Some((n, z)) = &stats.largest {
                        row(ui, tr.t("pLargest"), format!("{n} ({})", fmt_size(*z)));
                    }
                });
            });
            let mut close = false;
            buttons_right(ui, |ui| {
                close = ui.add(egui::Button::new(tr.t("close")).min_size(egui::vec2(80.0, 0.0))).clicked();
                if ui.button(tr.t("copy")).clicked() {
                    ui.ctx().copy_text(lines.borrow().join("\n"));
                }
            });
            close
        });
        !(close || esc)
    }

    // ---- checksums
    /// Asks what to checksum: the selected archive items (offered only if something is selected),
    /// the whole open archive (only if one is open), or files on disk. The archive choices start a
    /// progress job (`hash_archive_args`, `OnDone::Hash`) with sizes from `Opened::sizing`; the
    /// disk choice opens a multi-file picker (`PickTarget::HashDisk`) whose result starts the job.
    /// All three close this dialog.
    fn dlg_hash_choose(&mut self, ui: &mut egui::Ui, uid: u64) -> bool {
        let tr = &self.tr;
        let nsel = self.arch.as_ref().map(|a| a.selected.len()).unwrap_or(0);
        let has_arch = self.arch.is_some();
        let mut act = 0; // 1 selected 2 whole 3 disk 4 cancel
        let (_, esc) = shell(ui, self.batch_mode, &format!("hashc-{uid}"), &tr.t("hTitle"), [520.0, 250.0], true, |ui| {
            ui.heading(tr.t("hTitle"));
            ui.add(egui::Label::new(tr.t("hChoose")).wrap());
            ui.add_space(6.0);
            let w = ui.available_width();
            if nsel > 0 && ui.add(egui::Button::new(tr.tf("hSrcSel", &[&nsel.to_string()])).min_size(egui::vec2(w, 30.0))).clicked() {
                act = 1;
            }
            if has_arch && ui.add(egui::Button::new(tr.t("hSrcAll")).min_size(egui::vec2(w, 30.0))).clicked() {
                act = 2;
            }
            if ui.add(egui::Button::new(tr.t("hSrcDisk")).min_size(egui::vec2(w, 30.0))).clicked() {
                act = 3;
            }
            buttons_right(ui, |ui| {
                if ui.button(tr.t("cancel")).clicked() {
                    act = 4;
                }
            });
        });
        match act {
            1 | 2 => {
                if let Some(a) = &self.arch {
                    let (items, total, packed, files) = a.sizing(act == 1);
                    let args = hash_archive_args(&a.path, &a.password, &items);
                    let title = self.tr.t("tHash");
                    self.start_progress(title, "vHash", args, JobOpts { total: Some(total), packed: Some(packed), files_total: Some(files), ..Default::default() }, OnDone::Hash);
                }
                false
            }
            3 => {
                let p = Picker::new(self.tr.t("hPick"), PickMode::Multi, PickTarget::HashDisk, &self.cfg.last_dir);
                self.pending.push(Modal::Picker(Box::new(p)));
                false
            }
            4 => false,
            _ => !esc,
        }
    }

    /// Shows a checksum result: totals, one row per hash kind (data, and data with names) with a
    /// Copy button for the value, and a collapsible per-file list. The bottom Copy button copies the
    /// complete raw output. Clipboard writes happen after the closure.
    fn dlg_hash_view(&mut self, ui: &mut egui::Ui, uid: u64, h: &mut HashView) -> bool {
        let tr = &self.tr;
        let mut copy: Option<String> = None;
        let maxh = max_body_h(ui);
        let (close, esc) = shell(ui, self.batch_mode, &format!("hashv-{uid}"), &tr.t("hTitle"), [840.0, 520.0], true, |ui| {
            ui.heading(tr.t("hTitle"));
            ui.add_space(4.0);
            egui::ScrollArea::both().max_height(maxh).auto_shrink([false, true]).show(ui, |ui| {
                let n_items = h.res.items.len();
                egui::Grid::new("hrows").num_columns(3).spacing([14.0, 5.0]).striped(true).show(ui, |ui| {
                    // what the checksums are of: the name of the one file or the number of items
                    if n_items == 1 {
                        ui.strong(tr.t("hName"));
                        ui.label("");
                        ui.add(egui::Label::new(&h.res.items[0].name).wrap());
                        ui.end_row();
                    } else if n_items > 1 {
                        ui.strong(tr.t("hName"));
                        ui.label("");
                        ui.label(tr.tf("hItems", &[&n_items.to_string()]));
                        ui.end_row();
                    }
                    if let Some(sz) = h.res.size {
                        ui.strong(tr.t("pSize"));
                        ui.label("");
                        ui.label(tr.tf("hBytes", &[&sz.to_string(), &fmt_iec_short(sz)]));
                        ui.end_row();
                    }
                    if let (Some(f), true) = (h.res.files, n_items != 1) {
                        ui.strong(tr.t("pFilesN"));
                        ui.label("");
                        ui.label(group_digits(f));
                        ui.end_row();
                    }
                    for r in &h.res.rows {
                        for (names, val) in [(false, &r.data), (true, &r.names)] {
                            let Some(v) = val else { continue };
                            ui.strong(if names { tr.tf("hDataNames", &[&r.name]) } else { r.name.clone() });
                            // the button comes before the (possibly very long) value so it is always in view
                            if ui.small_button(tr.t("copy")).clicked() {
                                copy = Some(v.clone());
                            }
                            ui.add(egui::Label::new(egui::RichText::new(v).monospace()).selectable(true));
                            ui.end_row();
                        }
                    }
                });
                // several files: the digests of each one below (one file needs no second list)
                if n_items > 1 {
                    ui.add_space(8.0);
                    for it in &h.res.items {
                        ui.strong(&it.name);
                        for (k, v) in &it.hashes {
                            ui.label(egui::RichText::new(format!("{k}: {v}")).monospace());
                        }
                        ui.add_space(4.0);
                    }
                }
            });
            let mut close = false;
            buttons_right(ui, |ui| {
                close = ui.add(egui::Button::new(tr.t("close")).min_size(egui::vec2(80.0, 0.0))).clicked();
                if ui.button(tr.t("copy")).clicked() {
                    copy = Some(h.text.clone());
                }
            });
            close
        });
        if let Some(c) = copy {
            self.ctx.copy_text(c);
        }
        !(close || esc)
    }

    // ---- benchmark
    /// The benchmark window. While the job runs it repaints every 200 ms and re-parses the
    /// output (`parse_bench`) each frame: dictionary size, thread count, Start / Stop / Restart
    /// button, elapsed time, memory use, a compression and a decompression table with an overall
    /// row, the total rating, an error line for unexpected exit codes (0 and 255, the latter
    /// meaning "stopped", are not reported), a footer with CPU, OS, RAM and threads and the raw
    /// output in a collapsible section (open by default when the environment variable `U7Z_RAW`
    /// is set).
    ///
    /// Start / Restart cancels any old job and starts a new one on a pseudo terminal (not on
    /// Windows) with the chosen settings and 10 passes. Stop, Close and Escape cancel the job;
    /// the last two also close the window. The settings cannot be changed while running.
    fn dlg_bench(&mut self, ui: &mut egui::Ui, uid: u64, b: &mut BenchDlg) -> bool {
        let tr = &self.tr;
        let running = b.job.as_ref().map(|j| !j.is_done()).unwrap_or(false);
        if running {
            self.ctx.request_repaint_after(Duration::from_millis(200));
        }
        let lines = b.job.as_ref().map(|j| j.lines()).unwrap_or_default();
        let mut data = parse_bench(&lines);
        data.keep_dict(b.last_dict);
        let (el, rc) = b.job.as_ref().map(|j| { let s = j.snapshot(); (s.el, s.rc) }).unwrap_or((0.0, None));
        let thr_max = self.sys.threads.max(1);
        let mut act = 0; // 1 start 2 stop 3 close 4 save the raw text
        let maxh = max_body_h(ui);
        let dict_o: Vec<(u32, String)> = (18u32..=30).map(|l| (l, fmt_mb((1u64 << l) as f64))).collect();
        let thr_o: Vec<(u32, String)> = (1..=thr_max).map(|n| (n, n.to_string())).collect();
        let pass_o: Vec<(u32, String)> = [1u32, 2, 3, 5, 10, 20, 50, 100].iter().map(|n| (*n, n.to_string())).collect();
        let raw = b.job.as_ref().map(|j| j.text()).unwrap_or_default();
        // "Current" is the last pass, "Resulting" the average of the passes so far (7-Zip's own
        // average once it has printed it); the values are the same units as the console's
        let cur = data.rows.last().map(|r| (r.c, r.d));
        let avg = |f: &dyn Fn(&BenchRow) -> u64| -> u64 { if data.rows.is_empty() { 0 } else { data.rows.iter().map(f).sum::<u64>() / data.rows.len() as u64 } };
        let res: Option<([u64; 4], [u64; 4])> = if let Some(a) = data.avr {
            Some(a)
        } else if data.rows.is_empty() {
            None
        } else {
            Some((std::array::from_fn(|i| avg(&|r| r.c[i])), std::array::from_fn(|i| avg(&|r| r.d[i]))))
        };
        let finished = !running && data.avr.is_some();
        let gips = |v: u64| format!("{:.3} GIPS", v as f64 / 1000.0);
        let dash = "…".to_string();
        let (_, esc) = shell(ui, self.batch_mode, &format!("bench-{uid}"), &tr.t("bnTitle"), [980.0, 640.0], true, |ui| {
            ui.heading(tr.t("bnTitle"));
            egui::ScrollArea::vertical().max_height(maxh).auto_shrink([false, true]).show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(tr.t("bnDict"));
                    combo(ui, "b_dict", &mut b.dict_log, &dict_o, !running, 100.0);
                    ui.label(tr.t("bnThreads"));
                    combo(ui, "b_thr", &mut b.threads, &thr_o, !running, 70.0);
                    ui.label(tr.t("bnPasses"));
                    combo(ui, "b_pass", &mut b.passes, &pass_o, !running, 70.0);
                    if running {
                        if ui.button(tr.t("bnStop")).clicked() {
                            act = 2;
                        }
                    } else if ui.button(tr.t(if b.job.is_some() { "bnRestart" } else { "bnStart" })).clicked() {
                        act = 1;
                    }
                });
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("{}: {:.3} s", tr.t("bnElapsed"), el));
                    ui.add_space(12.0);
                    if let Some(ru) = data.ram_use {
                        let of = data.ram_total.map(|t| format!(" / {t} MB")).unwrap_or_default();
                        ui.label(format!("{}: {} MB{}", tr.t("bnMem"), ru, of));
                        ui.add_space(12.0);
                    }
                    ui.label(format!("{}: {} / {}", tr.t("bnPasses"), data.rows.len(), b.last_passes));
                });
                ui.add_space(4.0);
                let avail = ui.available_width();
                let wide = avail > 780.0;
                let lw = if wide { avail * 0.62 } else { avail };
                let left = |ui: &mut egui::Ui| {
                    ui.set_width(lw);
                    for (title, which) in [(tr.t("bnComp"), 0usize), (tr.t("bnDec"), 1)] {
                        ui.group(|ui| {
                            ui.set_width(ui.available_width());
                            ui.strong(title);
                            egui::Grid::new(("bg", which)).num_columns(5).spacing([16.0, 4.0]).striped(true).show(ui, |ui| {
                                ui.label("");
                                for h in [tr.t("bnCSpeed"), tr.t("bnCUsage"), tr.t("bnCRU"), tr.t("bnCRating")] {
                                    ui.strong(h);
                                }
                                ui.end_row();
                                for (name, v) in [(tr.t("bnCur"), cur.map(|c| if which == 0 { c.0 } else { c.1 })), (tr.t("bnRes"), res.map(|c| if which == 0 { c.0 } else { c.1 }))] {
                                    ui.label(name);
                                    match v {
                                        Some(v) => {
                                            ui.label(format!("{} KB/s", group_digits(v[0])));
                                            ui.label(format!("{}%", group_digits(v[1])));
                                            ui.label(gips(v[2]));
                                            ui.label(gips(v[3]));
                                        }
                                        None => {
                                            for _ in 0..4 {
                                                ui.label("-");
                                            }
                                        }
                                    }
                                    ui.end_row();
                                }
                            });
                        });
                    }
                    ui.group(|ui| {
                        ui.set_width(ui.available_width());
                        ui.strong(tr.t("bnTotal"));
                        ui.columns(3, |c| {
                            let v = |x: Option<u64>| match x {
                                Some(x) if finished => gips(x),
                                _ => dash.clone(),
                            };
                            c[0].vertical_centered(|ui| ui.label(v(data.avr.map(|a| a.0[3]))));
                            c[1].vertical_centered(|ui| ui.label(v(data.avr.map(|a| a.1[3]))));
                            c[2].vertical_centered(|ui| ui.strong(v(data.tot.map(|t| t[2]))));
                        });
                    });
                };
                let rw = if wide { (avail - lw - 20.0).max(180.0) } else { avail };
                let right = |ui: &mut egui::Ui| {
                    ui.set_max_width(rw);
                    for f in &data.freq {
                        // "1T CPU Freq (MHz):  3195 3209 …"  →  title and values
                        let f = f.replace("CPU Freq", "Frequency");
                        match f.split_once(':') {
                            Some((h, v)) => {
                                ui.label(format!("{h}:"));
                                ui.add(egui::Label::new(egui::RichText::new(v.trim()).monospace().weak()).wrap());
                            }
                            None => {
                                ui.label(f);
                            }
                        }
                    }
                    if !data.rows.is_empty() {
                        ui.add_space(4.0);
                        egui::Grid::new("passes").num_columns(4).spacing([12.0, 2.0]).show(ui, |ui| {
                            for h in [tr.t("bnHC"), tr.t("bnHD"), tr.t("bnHT"), tr.t("bnHCpu")] {
                                ui.strong(h);
                            }
                            ui.end_row();
                            for r in &data.rows {
                                let mono = |s: String| egui::RichText::new(s).monospace();
                                ui.label(mono(format!("{:.3}", r.c[3] as f64 / 1000.0)));
                                ui.label(mono(format!("{:.3}", r.d[3] as f64 / 1000.0)));
                                ui.label(mono(format!("{:.3}", (r.c[3] + r.d[3]) as f64 / 2000.0)));
                                ui.label(mono(format!("{}%", (r.c[1] + r.d[1]) / 2)));
                                ui.end_row();
                            }
                        });
                    }
                };
                if wide {
                    ui.horizontal_top(|ui| {
                        ui.vertical(left);
                        ui.add_space(8.0);
                        ui.vertical(right);
                    });
                } else {
                    ui.vertical(left);
                    ui.add_space(4.0);
                    ui.vertical(right);
                }
                if let (false, Some(c), true) = (running, rc, data.rows.is_empty()) {
                    if c != 0 && c != 255 {
                        ui.colored_label(ui.visuals().error_fg_color, tr.tf("bnErr", &[&c.to_string()]));
                    }
                }
                ui.add_space(4.0);
                let ram = if b.ram.is_empty() { String::new() } else { format!("  |  RAM: {}", b.ram) };
                ui.weak(format!("{}  |  {}{}  |  {} threads", b.cpu, b.os, ram, thr_max));
                egui::CollapsingHeader::new(tr.t("bnRaw")).default_open(std::env::var("U7Z_RAW").is_ok()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        // the raw text can be kept once the run has stopped or ended
                        if ui.add_enabled(!running && !raw.is_empty(), egui::Button::new(tr.t("bnSave"))).clicked() {
                            act = 4;
                        }
                        if ui.add_enabled(!raw.is_empty(), egui::Button::new(tr.t("copy"))).clicked() {
                            ui.ctx().copy_text(raw.clone());
                        }
                    });
                    ui.add(egui::Label::new(egui::RichText::new(raw.clone()).monospace()).wrap());
                });
            });
            buttons_right(ui, |ui| {
                if ui.add(egui::Button::new(tr.t("close")).min_size(egui::vec2(80.0, 0.0))).clicked() {
                    act = 3;
                }
            });
        });
        match act {
            1 => {
                if let Some(j) = &b.job {
                    j.cancel();
                }
                b.last_passes = b.passes;
                b.last_dict = b.dict_log;
                b.job = Some(Job::start(&b.sz.exe, bench_args(b.threads, b.dict_log, b.passes), JobOpts { use_pty: !IS_WIN, ..Default::default() }));
                true
            }
            2 => {
                if let Some(j) = &b.job {
                    j.cancel();
                }
                true
            }
            3 => {
                if let Some(j) = &b.job {
                    j.cancel();
                }
                false
            }
            4 => {
                self.bench_save = raw;
                let name = format!("u7z-benchmark-{}.txt", file_stamp());
                let p = Picker::new_save(self.tr.t("bnPickSave"), PickTarget::BenchSave, &self.cfg.last_dir, &name);
                self.pending.push(Modal::Picker(Box::new(p)));
                true
            }
            _ => {
                if esc {
                    if let Some(j) = &b.job {
                        j.cancel();
                    }
                }
                !esc
            }
        }
    }

    // ---- settings
    /// The settings window: theme (auto, light, dark, OLED), archive view (list or icons),
    /// language, file manager integration (install / remove, with the result shown below), the
    /// path and banner of the 7-Zip in use, and the About block with version, copyright, home
    /// page link and a collapsible "Built with" table generated from `TECH`.
    ///
    /// Theme, view and language take effect at once and are saved; the new value is noted in the
    /// closure and applied afterwards (`set_theme`, `set_lang`, `cfg.view`). The file manager
    /// buttons call `crate::shell::install` or `crate::shell::uninstall` after the closure and
    /// store a success or failure text in `SettingsDlg::msg`. Links are opened with the system's
    /// default program.
    fn dlg_settings(&mut self, ui: &mut egui::Ui, uid: u64, s: &mut SettingsDlg) -> bool {
        let tr = &self.tr;
        let mut new_theme: Option<String> = None;
        let mut new_lang: Option<String> = None;
        let mut new_view: Option<String> = None;
        let cur_view = self.cfg.view.clone();
        let mut shell_act = 0;
        let mut show_tar = self.cfg.show_tar;
        let mut extract_folder = self.cfg.extract_folder;
        let mut opt_changed = false;
        let cur_theme = self.cfg.theme.clone();
        let cur_lang = tr.lang.clone();
        let langs = tr.langs.clone();
        let banner = self.sz.as_ref().map(|z| format!("{}\n{}", z.exe.to_string_lossy(), z.banner)).unwrap_or_default();
        let themes: Vec<(String, String)> = [("auto", "themeAuto"), ("light", "themeLight"), ("dark", "themeDark"), ("oled", "themeOled")].iter().map(|(k, l)| (k.to_string(), tr.t(l))).collect();
        let mut close = false;
        let (_, esc) = shell(ui, self.batch_mode, &format!("settings-{uid}"), &tr.t("settings"), [540.0, 560.0], true, |ui| {
            ui.heading(tr.t("settings"));
            ui.add_space(4.0);
            egui::Grid::new("sgrid").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
                ui.label(tr.t("theme"));
                let mut th = cur_theme.clone();
                if combo(ui, "s_theme", &mut th, &themes, true, 200.0) {
                    new_theme = Some(th);
                }
                ui.end_row();
                ui.label(tr.t("viewMode"));
                let views = vec![("list".to_string(), tr.t("viewList")), ("icons".to_string(), tr.t("viewIcons"))];
                let mut v = cur_view.clone();
                if combo(ui, "s_view", &mut v, &views, true, 260.0) {
                    new_view = Some(v);
                }
                ui.end_row();
                ui.label(tr.t("lang"));
                let lo: Vec<(String, String)> = langs.iter().map(|(c, n)| (c.clone(), n.clone())).collect();
                let mut l = cur_lang.clone();
                if combo(ui, "s_lang", &mut l, &lo, true, 200.0) {
                    new_lang = Some(l);
                }
                ui.end_row();
            });
            ui.add_space(6.0);
            if ui.checkbox(&mut show_tar, tr.t("setShowTar")).on_hover_text(tr.t("setShowTarTip")).changed() {
                opt_changed = true;
            }
            if ui.checkbox(&mut extract_folder, tr.t("setExtractFolder")).on_hover_text(tr.t("setExtractFolderTip")).changed() {
                opt_changed = true;
            }
            ui.add_space(8.0);
            ui.separator();
            ui.strong(tr.t("shellTitle"));
            ui.horizontal(|ui| {
                if ui.button(tr.t("shellInstall")).clicked() {
                    shell_act = 1;
                }
                if ui.button(tr.t("shellRemove")).clicked() {
                    shell_act = 2;
                }
            });
            if !s.msg.is_empty() {
                ui.label(&s.msg);
            }
            ui.weak(tr.t("shellHint"));
            if !banner.is_empty() {
                ui.add_space(6.0);
                ui.weak(&banner);
            }
            ui.add_space(8.0);
            ui.separator();
            ui.strong(tr.t("about"));
            ui.weak(format!("Universal 7-Zip GUI (u7zgui) {} : Copyright (c) 2026 Oktay Mercan", env!("CARGO_PKG_VERSION")));
            let url = "https://github.com/OKTAYMERCAN/Universal-7zip-GUI";
            if ui.add(egui::Link::new(url)).on_hover_text(url).clicked() {
                open_url(url);
            }
            ui.add_space(4.0);
            egui::CollapsingHeader::new(tr.t("builtWith")).default_open(std::env::var("U7Z_TECH").is_ok()).show(ui, |ui| {
                egui::Grid::new("tech_grid").num_columns(2).spacing([12.0, 3.0]).show(ui, |ui| {
                    for (name, url, what, lic) in TECH {
                        if ui.add(egui::Link::new(*name)).on_hover_text(*url).clicked() {
                            open_url(url);
                        }
                        // description and licence in one wrapping label, so nothing is cut off
                        ui.add(egui::Label::new(format!("{what} ({lic})")).wrap());
                        ui.end_row();
                    }
                });
            });
            buttons_right(ui, |ui| {
                close = ui.add(egui::Button::new(tr.t("close")).min_size(egui::vec2(80.0, 0.0))).clicked();
            });
        });
        if let Some(t) = new_theme {
            self.set_theme(&t);
        }
        if let Some(l) = new_lang {
            self.set_lang(&l);
        }
        if let Some(v) = new_view {
            self.cfg.view = v;
            self.cfg.save();
        }
        if opt_changed {
            self.cfg.show_tar = show_tar;
            self.cfg.extract_folder = extract_folder;
            self.cfg.save();
        }
        if shell_act != 0 {
            let r = if shell_act == 1 { crate::shell::install() } else { crate::shell::uninstall() };
            s.msg = match r {
                Ok(()) => self.t("shellDone"),
                Err(e) => self.tf("shellFail", &[&e]),
            };
        }
        !(close || esc)
    }
}

/// Technologies this program is built with, one entry per row of the *Settings → Built with*
/// table: name (a link), home page (the link target), what it is used for, and licence.
/// Keep in sync with `Cargo.toml`; the first entry, 7-Zip, is not a dependency but the external
/// program that is run.
const TECH: &[(&str, &str, &str, &str)] = &[
    ("Claude (Sonnet 5.5)", "https://www.anthropic.com/claude", "AI assistant by Anthropic that wrote, tested and documented this program together with OKTAY MERCAN", "Anthropic"),
    ("7-Zip", "https://www.7-zip.org/", "compression engine (not bundled, run as a child process)", "LGPL, Igor Pavlov"),
    ("Rust", "https://www.rust-lang.org/", "programming language and standard library", "MIT / Apache-2.0"),
    ("egui / eframe", "https://github.com/emilk/egui", "immediate-mode user interface, window and event loop", "MIT / Apache-2.0"),
    ("egui_extras", "https://github.com/emilk/egui/tree/master/crates/egui_extras", "table widget of the archive list", "MIT / Apache-2.0"),
    ("winit", "https://github.com/rust-windowing/winit", "native windows and input (X11, Wayland, Windows, macOS)", "Apache-2.0"),
    ("glow / OpenGL", "https://github.com/grovesNL/glow", "hardware accelerated drawing", "MIT / Apache-2.0 / Zlib"),
    ("wayland-client", "https://github.com/Smithay/wayland-rs", "Wayland drag and drop (wl_data_device)", "MIT"),
    ("raw-window-handle", "https://github.com/rust-windowing/raw-window-handle", "access to the native window for drag and drop", "MIT / Apache-2.0 / Zlib"),
    ("serde_json", "https://github.com/serde-rs/json", "settings file and translations", "MIT / Apache-2.0"),
    ("regex", "https://github.com/rust-lang/regex", "reading the 7-Zip output", "MIT / Apache-2.0"),
    ("png", "https://github.com/image-rs/image-png", "screenshots for the documentation", "MIT / Apache-2.0"),
    ("libc", "https://github.com/rust-lang/libc", "pause (SIGSTOP), pseudo terminal, pipes", "MIT / Apache-2.0"),
    ("Noto Sans CJK SC (subset)", "https://github.com/notofonts/noto-cjk", "embedded fallback font for Chinese, Japanese and Korean", "OFL-1.1"),
    ("Ubuntu, Hack, Noto Emoji fonts", "https://github.com/emilk/egui/tree/master/crates/epaint_default_fonts", "default fonts shipped with egui", "UFL / MIT / OFL"),
];

impl BenchDlg {
    /// Creates the dialog and **starts the first benchmark run at once**, with all available
    /// threads (at least 1), a dictionary of 2^24 bytes unless the environment variable
    /// `U7Z_BENCH_DICT` holds another exponent, and 10 passes. Memory and system information is
    /// taken from `sys` for the footer line.
    pub fn new(sz: SevenZip, sys: &SysInfo) -> BenchDlg {
        let threads = sys.threads.max(1);
        let dict_log: u32 = std::env::var("U7Z_BENCH_DICT").ok().and_then(|v| v.parse().ok()).unwrap_or(24);
        let job = Some(Job::start(&sz.exe, bench_args(threads, dict_log, 10), JobOpts { use_pty: !IS_WIN, ..Default::default() }));
        BenchDlg { sz, job, threads, dict_log, passes: 10, last_passes: 10, last_dict: dict_log, cpu: sys.cpu.clone(), ram: sys.ram_mb.map(|m| format!("{m} MB")).unwrap_or_default(), os: format!("{} {}", sys.os, sys.arch) }
    }
}

/// Opens a file that was just extracted from an archive with the system's default program. What
/// came out of an archive is not trusted: on Unix the execute permission is removed first, and a
/// file that could run code when opened (program, script, shortcut, desktop entry; see
/// [`crate::core::is_risky_file`]) is not opened at all, its folder is shown instead.
fn open_fetched(file: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(md) = std::fs::metadata(file) {
            let mut perm = md.permissions();
            perm.set_mode(perm.mode() & !0o111);
            let _ = std::fs::set_permissions(file, perm);
        }
    }
    let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    if crate::core::is_risky_file(&name) {
        if let Some(dir) = file.parent() {
            open_with_default(dir);
        }
    } else {
        open_with_default(file);
    }
}
