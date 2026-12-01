//! # Universal 7-Zip GUI (`u7zgui`)
//!
//! A native desktop front end, written in Rust with [egui](https://github.com/emilk/egui), for the
//! **7-Zip console program** (`7zz`, `7z` or `7z.exe`). It behaves like a normal archive manager –
//! open, browse, extract, create, test, checksum, benchmark – and it can add right-click entries
//! to the file manager (*Extract here*, *Add to archive…* …), like WinRAR or 7-Zip on Windows.
//!
//! 7-Zip itself is **never embedded**. The user puts the official console program next to the
//! executable (or installs it system wide) and this program only starts it as a child process and
//! reads its output. Updating 7-Zip therefore never needs a new build of this program.
//!
//! ## How the program is put together
//!
//! ```text
//!                 main.rs  (command line  ->  Startup + one eframe window)
//!                    |
//!                    v
//!   +------------------------------- app::App --------------------------------+
//!   | main window: archive list / icon view, toolbar, status bar, drop overlay  |
//!   | `modals`: the stack of open dialogs   `drag`: files being prepared to drag |
//!   +--------+------------------------+------------------------+---------------+
//!            |                        |                        |
//!            v                        v                        v
//!      dialogs (one window       core (7-Zip wrapper:     wldnd (Wayland drag
//!      per dialog, own           find 7-Zip, build        and drop, both ways)
//!      native viewport)          command lines, run
//!            |                   jobs, parse progress)
//!            v                        |
//!      picker (file/folder        shell (file manager integration:
//!      chooser, no GTK)           Dolphin, Nemo, Nautilus, Thunar,
//!                                 Windows registry, macOS services)
//!
//!      i18n (7 languages)   settings (u7zgui-settings.json)
//! ```
//!
//! | Module | Responsibility |
//! |---|---|
//! | [`core`] | Everything that talks to 7-Zip: locating the executable, building command lines, running a [`core::Job`] with live progress, listing archives, checksums, benchmark. No GUI code. |
//! | [`app`] | The application object [`app::App`]: main window, archive tree, selection, command line start-up, drag and drop, test hooks. |
//! | [`dialogs`] | All dialogs (*Add to archive*, *Extract*, progress, properties, checksum, benchmark, settings, drop choice …). Each one is its own native window. |
//! | [`picker`] | The built-in file and folder picker and the painted folder / file icons. |
//! | [`wldnd`] | Native Wayland drag and drop (receive drops, start drags). |
//! | [`shell`] | Installs / removes the right-click entries for the file manager of the current system. |
//! | [`i18n`] | Translations (English, Türkçe, Deutsch, Français, Español, Русский, 简体中文). |
//! | [`settings`] | The small JSON settings file in the user's configuration folder. |
//!
//! ## Windows are separate native windows
//!
//! egui draws immediate-mode user interfaces. Every dialog is shown with
//! `Context::show_viewport_immediate`, so the operating system gives it its own movable,
//! resizable window (see `dialogs::shell`). Where the backend has no multi-window support egui
//! falls back to draggable windows inside the main window. The windows that the file manager
//! starts (*Add to archive*, *Extract files…*, *Checksum*, and the progress-only actions) use a
//! single window that *is* the dialog – there is no empty main window behind them.
//!
//! ## Running 7-Zip
//!
//! A [`core::Job`] starts 7-Zip with `-bsp1 -bb1 -bso1 -bse1`-style switches, reads its output on
//! background threads and exposes a snapshot (percent, files, speed, log …) that the progress
//! window draws every frame. Pausing uses `SIGSTOP` / `SIGCONT` on Unix and `NtSuspendProcess`
//! on Windows; the benchmark runs 7-Zip on a pseudo terminal so that its live table is flushed.
//!
//! ## Drag and drop
//!
//! * **Into the program** – dropping files or archives opens a choice window (open, extract here,
//!   extract to a folder, add to the open archive, add to a new archive, quick 7z/zip). Dropping
//!   onto an open *Add* or *Extract* window adds the items or sets the destination.
//! * **Out of the archive list** – selected items are extracted into a temporary folder and then
//!   handed to the drop target as a `text/uri-list` ([`wldnd`], Wayland).
//!
//! winit 0.30, the window library under egui, supports neither on Wayland, which is why
//! [`wldnd`] speaks the `wl_data_device` protocol itself on a second event queue of the existing
//! connection.
//!
//! ## Testing hooks
//!
//! Screenshots for the documentation are made with environment variables: `SHOT` (output file),
//! `SHOT_FRAME`, `U7Z_SCRIPT` (a `;`-separated list such as `open=a.7z;expand=1;dlg=create`),
//! `U7Z_SIZE`, `U7Z_EMBED` and `U7Z_BENCH_DICT`. They are described at
//! `App::run_script` in `src/app.rs` (visible with `--document-private-items`).
//!
//! ## Building the documentation
//!
//! Most items are private implementation details, so build the documentation with them:
//!
//! ```text
//! cargo doc --document-private-items --no-deps --open
//! ```
//!
//! (`cargo docs` is an alias for exactly that, see `.cargo/config.toml`.)
//!
//! ## Licence
//!
//! GPL-3.0-only. 7-Zip is a separate program by Igor Pavlov and is not part of this repository.

#![allow(dead_code, deprecated)]

pub mod app;
pub mod core;
pub mod dialogs;
pub mod i18n;
pub mod picker;
pub mod settings;
pub mod shell;
pub mod wldnd;
