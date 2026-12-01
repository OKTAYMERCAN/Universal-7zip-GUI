//! Right-click integration with the file manager of the current system (`install-shell` /
//! `uninstall-shell`).
//!
//! This module adds entries such as *Extract here*, *Add to archive…* or *Checksum* to the context
//! menu of the file manager, and removes them again. Every entry simply starts this program with a
//! sub-command and the selected paths, for example:
//!
//! ```text
//! /path/to/u7zgui extract-here  /home/me/a.zip /home/me/b.7z
//! ```
//!
//! The sub-commands are parsed by `main.rs`; this module only has to get the command lines into
//! the places where each file manager looks for them.
//!
//! # Entry points
//!
//! * [`install`] writes the entries for the current operating system.
//! * [`uninstall`] removes everything that [`install`] wrote (see the notes there for the few
//!   leftovers).
//!
//! Both are reachable from the command line (`u7zgui install-shell`, `u7zgui uninstall-shell`;
//! a failure is printed to stderr and the exit code is 1) and from the settings dialog.
//!
//! # Everything is per user
//!
//! Nothing is installed system wide and **no administrator rights are needed**. All files are
//! written below the user's own profile and are only seen by that user:
//!
//! * Linux: below the XDG data folder (`XDG_DATA_HOME`, default `~/.local/share`) and the XDG
//!   config folder (`XDG_CONFIG_HOME`, default `~/.config`);
//! * Windows: below `HKEY_CURRENT_USER\Software\Classes`, the per-user part of the registry class
//!   tree, which Explorer merges with the machine wide `HKEY_CLASSES_ROOT`;
//! * macOS: below `~/Library/Services`.
//!
//! The program that the entries start is the **canonicalized path of the running executable**
//! (`std::env::current_exe`, symbolic links resolved). If the executable is moved or renamed
//! afterwards, the entries point to nothing and `install-shell` has to be run again. The menu
//! labels are written in the language chosen at install time (the language setting, or the system
//! language if it is empty), so running `install-shell` again after changing the language updates
//! them.
//!
//! # The menu entries
//!
//! All platforms share one list of eight entries (private `Item`s, built by `items`). The label is
//! translated; the English label is shown here. The labels *Extract to* and *Add to* show a
//! literal `…` because the real folder or archive name depends on the selection and is only known
//! when the entry is run.
//!
//! | id | English label | arguments passed | shown for |
//! |---|---|---|---|
//! | `extract` | Extract files… | `extract` | archives |
//! | `here` | Extract here | `extract-here` | archives |
//! | `to` | Extract to "…" | `extract-to` | archives |
//! | `test` | Test archive | `test` | archives |
//! | `add` | Add to archive… | `add` | any file or folder |
//! | `q7z` | Add to "….7z" | `quick-add 7z` | any file or folder |
//! | `qzip` | Add to "….zip" | `quick-add zip` | any file or folder |
//! | `hash` | Checksum | `hash` | any file or folder |
//!
//! "Archives" are recognised by MIME type on Linux (a fixed list of archive types) and by file
//! extension on Windows (the fixed list of archive extensions, which includes `7z`, `zip`, `tar`,
//! `gz`, `rar`, `iso` and so on). How strictly each file manager honours this differs, see the
//! table below.
//!
//! # Per file manager
//!
//! | File manager | Where the entries go | How they look |
//! |---|---|---|
//! | Dolphin (KDE) | `kio/servicemenus/u7z-archive.desktop` and `u7z-files.desktop` below the XDG data folder; written with the executable bit set | A submenu named *Universal 7-Zip GUI*. The archive file offers the four archive entries for the archive MIME types; the other file offers the four add / checksum entries for `all/allfiles` and `inode/directory`. |
//! | Nemo (Cinnamon) | `nemo/actions/u7z-<id>.nemo_action` below the XDG data folder, one file per entry | Eight separate entries named `Universal 7-Zip GUI: <label>`; the archive entries are limited to the archive MIME types. |
//! | Nautilus (GNOME Files) | `nautilus/scripts/Universal 7-Zip GUI - <label>` below the XDG data folder, executable shell scripts | Entries in the *Scripts* submenu. Scripts cannot be filtered, so all eight appear for every selection. |
//! | Caja (MATE) | `caja/scripts/` below the XDG config folder, same scripts as for Nautilus; only written if the folder `caja` exists there or `/usr/bin/caja` exists | The same as Nautilus. |
//! | Thunar (Xfce) | Custom actions added to `Thunar/uca.xml` in the XDG config folder; only if that file or `/usr/bin/thunar` exists | Entries named `Universal 7-Zip GUI: <label>` with the icon `package-x-generic`. The archive entries match the archive file extensions as patterns, the others match everything. |
//! | "Open with" (all Linux desktops) | `applications/u7z.desktop` below the XDG data folder, and the icon `icons/hicolor/scalable/apps/u7z.svg` | The program is offered for the archive MIME types; the desktop file passes the selection with `%F`. |
//! | Windows Explorer | Registry keys below `HKCU\Software\Classes`, written with `reg add` | A cascading menu *Universal 7-Zip GUI* in the classic context menu (on Windows 11 under *Show more options*). |
//! | macOS Finder | Automator workflows `~/Library/Services/Universal 7-Zip GUI - <label>.workflow` | *Quick Actions* / *Services* entries. |
//!
//! After writing, the Linux installer asks the desktop to re-read its caches (see
//! `linux::install`); a file manager that is already running may still need to be restarted
//! before the entries show up.
//!
//! # Platform status
//!
//! The Linux code path is the one that is used and tried by hand. The Windows and macOS code is
//! **untested on real systems**: it is only compiled and unit tested in CI. The pure parts that
//! produce the data, `registry_plan` and `macos_workflow`, are compiled on every platform so that
//! the unit tests can check them everywhere; the code that actually writes to the registry or to
//! `~/Library/Services` exists only in the platform modules (`windows`, `macos`) selected with
//! `cfg`. On any other platform, [`install`] and [`uninstall`] return the error
//! `unsupported platform`.
use crate::i18n::{self, I18n};
use crate::settings::Settings;
use std::path::PathBuf;

/// File extensions (without the dot) that are treated as archives.
///
/// Used to build the Thunar patterns (`*.7z;*.zip;…`) and the Windows registry keys (one
/// `SystemFileAssociations\.ext` key per extension, plus the `AppliesTo` exclusion of the generic
/// files menu). The list also contains disk images and package formats that 7-Zip can open, such
/// as `iso`, `wim`, `dmg`, `rpm`, `deb`, `jar` and `apk`, and the first part of split archives
/// (`001`).
const ARCHIVE_EXTS: &[&str] = &[
    "7z", "zip", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "wim", "rar", "iso", "cab", "vhd", "vhdx", "dmg", "img", "xar", "lzh", "lha", "arj", "cpio", "rpm", "deb", "lzma", "zst", "jar", "apk", "001",
];
/// MIME types that count as archives.
///
/// Used on Linux only (hence the `dead_code` allowance on other systems): for the `MimeType` line
/// of the `.desktop` launcher and of the Dolphin archive service menu, and for the `Mimetypes`
/// selection of the Nemo archive actions.
#[allow(dead_code)]
const ARCHIVE_MIMES: &[&str] = &[
    "application/zip", "application/x-7z-compressed", "application/x-tar", "application/gzip", "application/x-gzip", "application/x-bzip2", "application/x-bzip", "application/x-xz",
    "application/x-compressed-tar", "application/x-bzip-compressed-tar", "application/x-bzip2-compressed-tar", "application/x-xz-compressed-tar", "application/vnd.rar", "application/x-rar",
    "application/x-cd-image", "application/x-iso9660-image", "application/vnd.ms-cab-compressed", "application/x-cpio", "application/x-rpm", "application/vnd.debian.binary-package",
    "application/x-archive", "application/x-lzma", "application/zstd", "application/x-zstd-compressed-tar", "application/x-apple-diskimage", "application/java-archive", "application/x-ms-wim",
];

/// Absolute path of the running executable, with symbolic links resolved when possible.
///
/// This is the program every menu entry starts. If canonicalizing fails, the path as reported by
/// the operating system is used unchanged. Fails only if the path of the executable cannot be
/// determined at all.
fn exe_path() -> Result<PathBuf, String> {
    let p = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(std::fs::canonicalize(&p).unwrap_or(p))
}

/// Translator for the menu labels: the language from the settings file, or the system language
/// (see `crate::i18n::system_lang`) when the setting is empty.
fn tr() -> I18n {
    let s = Settings::load();
    I18n::load(&if s.lang.is_empty() { i18n::system_lang() } else { s.lang })
}

/// One context-menu entry that this module installs.
struct Item {
    /// Short stable identifier. Used in file names (`u7z-<id>.nemo_action`), in the desktop
    /// action names (`u7z_<id>`), in the Thunar `unique-id` (`u7z-<id>`) and in the registry key
    /// names (`NNid`, for example `01extract`). Uninstalling relies on these prefixes.
    id: &'static str,
    /// Translated label shown in the menu.
    label: String,
    /// Command-line arguments placed between the executable and the list of selected paths,
    /// for example `extract-here` or `quick-add 7z`.
    args: &'static str,
    /// `true` if the entry only makes sense for archives (extract, test), `false` if it applies
    /// to any file or folder (add, checksum). How this is enforced depends on the file manager;
    /// Nautilus, Caja and macOS cannot filter and show every entry for every selection.
    archives_only: bool,
}

/// The eight menu entries in menu order, with labels translated through `t`.
///
/// The ids are `extract`, `here`, `to`, `test` (archive entries) and `add`, `q7z`, `qzip`, `hash`
/// (entries for any file or folder). The table in the module documentation lists the labels and
/// arguments. The translation keys are `mExtractFiles`, `mExtractHere`, `mExtractTo`,
/// `mTestArchive`, `mAddArchive`, `mAddTo` and `mChecksum`; `mExtractTo` and `mAddTo` have a
/// `{0}` placeholder that is filled with a literal `…`, `….7z` or `….zip`.
fn items(t: &I18n) -> Vec<Item> {
    vec![
        Item { id: "extract", label: t.t("mExtractFiles"), args: "extract", archives_only: true },
        Item { id: "here", label: t.t("mExtractHere"), args: "extract-here", archives_only: true },
        Item { id: "to", label: t.tf("mExtractTo", &["…"]), args: "extract-to", archives_only: true },
        Item { id: "test", label: t.t("mTestArchive"), args: "test", archives_only: true },
        Item { id: "add", label: t.t("mAddArchive"), args: "add", archives_only: false },
        Item { id: "q7z", label: t.tf("mAddTo", &["….7z"]), args: "quick-add 7z", archives_only: false },
        Item { id: "qzip", label: t.tf("mAddTo", &["….zip"]), args: "quick-add zip", archives_only: false },
        Item { id: "hash", label: t.t("mChecksum"), args: "hash", archives_only: false },
    ]
}

/// Escapes `&`, `<`, `>` and `"` for use in XML text and attribute values.
///
/// Needed for the Thunar `uca.xml` and the macOS property lists. Unused (hence `dead_code`) on
/// Windows. Single quotes are not escaped, which is fine inside element text and inside
/// double-quoted attributes.
#[allow(dead_code)]
fn xml_esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Installs the right-click entries for the file manager(s) of the current operating system.
///
/// What is written, depending on the platform:
///
/// * **Linux**: Dolphin service menus, Nemo actions, Nautilus scripts, Caja scripts (only if Caja
///   seems to be installed), Thunar custom actions (only if Thunar seems to be installed), a
///   `.desktop` launcher and an SVG icon. See the module documentation for the exact paths.
/// * **Windows**: the registry keys of `registry_plan`, written one by one with `reg add` below
///   `HKCU\Software\Classes`.
/// * **macOS**: one `.workflow` Quick Action per entry in `~/Library/Services`.
/// * **Other platforms**: nothing; returns `Err("unsupported platform")`.
///
/// The entries point to the current executable and use the current UI language, see the module
/// documentation. Running it again overwrites its own previous entries (it is idempotent); on
/// Linux the previous Thunar block is replaced, not duplicated.
///
/// # Errors
///
/// Returns a message describing what failed. On Linux an error is only returned when not a single
/// file could be written (the messages of all failures are joined with `; `); if at least one
/// file was written, individual failures are ignored silently. On Windows the first failing
/// `reg add` aborts the installation and its message is returned, so earlier keys stay in place.
/// On macOS the first failing file operation aborts.
pub fn install() -> Result<(), String> {
    let exe = exe_path()?;
    let t = tr();
    #[cfg(target_os = "linux")]
    return linux::install(&exe, &t);
    #[cfg(windows)]
    return windows::install(&exe, &t);
    #[cfg(target_os = "macos")]
    return macos::install(&exe, &t);
    #[allow(unreachable_code)]
    {
        let _ = (exe, t);
        Err("unsupported platform".into())
    }
}

/// Removes the right-click entries that [`install`] created.
///
/// Only entries belonging to this program are touched (see the platform notes in the module
/// documentation for how they are recognised). Things that are already gone are not an error, and
/// failures while deleting are ignored, so on a supported platform this returns `Ok(())`. On
/// other platforms it returns `Err("unsupported platform")`.
///
/// Known leftovers: on Linux the desktop caches are only refreshed with `update-desktop-database`,
/// so Dolphin and the icon cache may need a moment (or a restart of the session) to forget the
/// entries; on Windows the `Applications` key written for the "Open with" list is not deleted.
pub fn uninstall() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    return linux::uninstall();
    #[cfg(windows)]
    return windows::uninstall();
    #[cfg(target_os = "macos")]
    return macos::uninstall();
    #[allow(unreachable_code)]
    Err("unsupported platform".into())
}

// ---------------------------------------------------------------------------------------------
// Linux: Dolphin, Nemo, Nautilus / Caja scripts, Thunar, plus an "Open with" launcher
// ---------------------------------------------------------------------------------------------
/// The Linux installer (compiled only on Linux).
///
/// Writes plain text files below the XDG data and config folders. Nothing here needs root rights.
#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    /// The user's home folder from `HOME`; an empty path if `HOME` is not set.
    fn home() -> PathBuf {
        std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
    }
    /// The XDG data folder: `XDG_DATA_HOME` if it is set to an absolute path (as the XDG
    /// specification demands), otherwise `~/.local/share`.
    fn data_home() -> PathBuf {
        std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(".local/share"))
    }
    /// The XDG config folder: `XDG_CONFIG_HOME` if it is set to an absolute path, otherwise
    /// `~/.config`.
    fn config_home() -> PathBuf {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(".config"))
    }
    /// Writes `text` to `p`, creating missing parent folders first and overwriting an existing
    /// file. If `exec` is set the file gets the mode `0755` (the failure to set it is ignored).
    /// Errors are returned as `path: message`.
    fn write(p: &Path, text: &str, exec: bool) -> Result<(), String> {
        if let Some(d) = p.parent() {
            fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        fs::write(p, text).map_err(|e| format!("{}: {e}", p.display()))?;
        if exec {
            let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o755));
        }
        Ok(())
    }
    /// Quotes the program path for an `Exec=` line of a desktop entry (and for the Thunar
    /// command): the whole path in double quotes, with backslash, double quote, dollar sign and
    /// backtick escaped by a backslash, as the Desktop Entry specification requires.
    fn q(exe: &Path) -> String {
        format!("\"{}\"", exe.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$").replace('`', "\\`"))
    }
    /// Quotes `s` for a POSIX shell: wrapped in single quotes, an embedded single quote becomes
    /// `'\''`.
    fn sh_q(s: &str) -> String {
        format!("'{}'", s.replace('\'', "'\\''"))
    }

    /// The application icon written to `icons/hicolor/scalable/apps/u7z.svg`: a dark rounded
    /// square with a light zipper strip down the middle and the blue text `7z` below it.
    const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect x="4" y="4" width="56" height="56" rx="12" fill="#1f2937"/><rect x="28" y="4" width="8" height="30" fill="#e5e7eb"/><g fill="#1f2937"><rect x="28" y="8" width="4" height="4"/><rect x="32" y="14" width="4" height="4"/><rect x="28" y="20" width="4" height="4"/><rect x="32" y="26" width="4" height="4"/></g><text x="32" y="55" font-family="sans-serif" font-size="16" font-weight="700" text-anchor="middle" fill="#60a5fa">7z</text></svg>"##;

    /// Writes all Linux files for the program at `exe`, with labels translated through `t`.
    ///
    /// In order:
    ///
    /// 1. the icon `icons/hicolor/scalable/apps/u7z.svg` (data folder);
    /// 2. the launcher `applications/u7z.desktop` (`Exec="exe" %F`, `Icon=u7z`, the archive MIME
    ///    types, categories Utility, Archiving and Compression);
    /// 3. two Dolphin service menus in `kio/servicemenus`, `u7z-archive.desktop` (the four
    ///    archive entries, for the archive MIME types) and `u7z-files.desktop` (the four other
    ///    entries, for `all/allfiles` and `inode/directory`). Each is a `Type=Service` file with
    ///    the submenu `X-KDE-Submenu=Universal 7-Zip GUI` and one `Desktop Action` per entry
    ///    running `"exe" <args> %F`. They are made executable, which KDE requires before it
    ///    trusts a service menu from the user's folder;
    /// 4. one Nemo action file per entry in `nemo/actions` (`Selection=notnone`, archive entries
    ///    with the archive `Mimetypes`, the others with `Extensions=any`; the command is again
    ///    `"exe" <args> %F`);
    /// 5. one executable `/bin/sh` script per entry in `nautilus/scripts`, and the same in
    ///    `caja/scripts` of the config folder if that folder or `/usr/bin/caja` exists. A script
    ///    runs `exec 'exe' <args> "$@"` (the selected local files; for others `${NAUTILUS_SCRIPT_SELECTED_FILE_PATHS}`) (`CAJA_SCRIPT_...` for
    ///    Caja) with `IFS` set to a newline and globbing switched off, so that paths containing
    ///    spaces or wildcard characters survive. A `/` in a label is replaced by `-` in the file
    ///    name;
    /// 6. Thunar custom actions, only if `Thunar/uca.xml` exists or `/usr/bin/thunar` exists:
    ///    the file is read (or a fresh `actions` document is started), any earlier block of this
    ///    program is removed, and eight `action` elements are inserted before the last closing
    ///    `actions` tag. If the file has no such tag it is left alone;
    /// 7. refreshes of the desktop caches: `update-desktop-database` on the applications folder,
    ///    `gtk-update-icon-cache` on the icon theme folder, and `kbuildsycoca6` and
    ///    `kbuildsycoca5` (KDE). Their output is discarded and a missing tool is not an error.
    ///
    /// Returns `Err` only if nothing at all could be written, with the collected messages joined
    /// by `; `. Otherwise it returns `Ok(())` even if some files failed.
    pub fn install(exe: &Path, t: &I18n) -> Result<(), String> {
        let its = items(t);
        let mut done = 0;
        let mut errs: Vec<String> = vec![];
        let mut run = |r: Result<(), String>| match r {
            Ok(()) => done += 1,
            Err(e) => errs.push(e),
        };
        let dh = data_home();
        run(write(&dh.join("icons/hicolor/scalable/apps/u7z.svg"), ICON_SVG, false));

        // "Open with" launcher
        let mimes = ARCHIVE_MIMES.join(";");
        let desktop = format!(
            "[Desktop Entry]\nType=Application\nName=Universal 7-Zip GUI\nGenericName=Archive manager\nComment=GUI for the 7-Zip console program\nExec={} %F\nIcon=u7z\nTerminal=false\nCategories=Utility;Archiving;Compression;\nMimeType={};\nStartupWMClass=Universal 7-Zip GUI\n",
            q(exe),
            mimes
        );
        run(write(&dh.join("applications/u7z.desktop"), &desktop, false));

        // Dolphin / KDE service menus
        let mut kde = |file: &str, mime: &str, only_archives: bool| {
            let sel: Vec<&Item> = its.iter().filter(|i| i.archives_only == only_archives).collect();
            let mut s = format!("[Desktop Entry]\nType=Service\nMimeType={mime}\nActions={}\nX-KDE-Submenu=Universal 7-Zip GUI\nX-KDE-ServiceTypes=KonqPopupMenu/Plugin\nIcon=u7z\n", sel.iter().map(|i| format!("u7z_{}", i.id)).collect::<Vec<_>>().join(";") + ";");
            for i in sel {
                s.push_str(&format!("\n[Desktop Action u7z_{}]\nName={}\nExec={} {} %F\nIcon=u7z\n", i.id, i.label, q(exe), i.args));
            }
            run(write(&dh.join("kio/servicemenus").join(file), &s, true));
        };
        kde("u7z-archive.desktop", &format!("{};", mimes), true);
        kde("u7z-files.desktop", "all/allfiles;inode/directory;", false);

        // Nemo actions
        for i in &its {
            let sel = if i.archives_only { format!("Mimetypes={};\n", mimes) } else { "Extensions=any;\n".to_string() };
            let s = format!("[Nemo Action]\nName=Universal 7-Zip GUI: {}\nExec={} {} %F\nIcon-Name=u7z\nSelection=notnone\n{}", i.label, q(exe), i.args, sel);
            run(write(&dh.join("nemo/actions").join(format!("u7z-{}.nemo_action", i.id)), &s, false));
        }

        // Nautilus (GNOME Files) and Caja scripts
        let script = |var: &str, i: &Item| {
            // Nautilus and Caja hand the selected local files over as arguments (safe for any name,
            // even one with a line break); only for a selection that is not local the list in the
            // environment variable (one path per line) is used
            let e = sh_q(&exe.to_string_lossy());
            format!(
                "#!/bin/sh\n# Universal 7-Zip GUI\nif [ \"$#\" -gt 0 ]; then\n  exec {e} {args} \"$@\"\nfi\n[ -n \"${{{var}}}\" ] || exit 0\nIFS='\n'\nset -f\nexec {e} {args} ${{{var}}}\n",
                args = i.args
            )
        };
        for i in &its {
            let name = format!("Universal 7-Zip GUI - {}", i.label.replace('/', "-"));
            run(write(&dh.join("nautilus/scripts").join(&name), &script("NAUTILUS_SCRIPT_SELECTED_FILE_PATHS", i), true));
            if config_home().join("caja").exists() || Path::new("/usr/bin/caja").exists() {
                run(write(&config_home().join("caja/scripts").join(&name), &script("CAJA_SCRIPT_SELECTED_FILE_PATHS", i), true));
            }
        }

        // Thunar custom actions
        let uca = config_home().join("Thunar/uca.xml");
        if uca.exists() || Path::new("/usr/bin/thunar").exists() {
            let mut cur = fs::read_to_string(&uca).unwrap_or_else(|_| "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<actions>\n</actions>\n".to_string());
            cur = strip_thunar(&cur);
            let mut block = String::new();
            for i in &its {
                let pat = if i.archives_only { ARCHIVE_EXTS.iter().map(|e| format!("*.{e}")).collect::<Vec<_>>().join(";") } else { "*".to_string() };
                let kinds = if i.archives_only { "<other-files/>" } else { "<directories/><audio-files/><image-files/><other-files/><text-files/><video-files/>" };
                block.push_str(&format!(
                    "<action>\n\t<icon>package-x-generic</icon>\n\t<name>Universal 7-Zip GUI: {}</name>\n\t<unique-id>u7z-{}</unique-id>\n\t<command>{} {} %F</command>\n\t<description></description>\n\t<patterns>{}</patterns>\n\t{}\n</action>\n",
                    xml_esc(&i.label), i.id, xml_esc(&q(exe)), i.args, pat, kinds
                ));
            }
            if let Some(pos) = cur.rfind("</actions>") {
                cur.insert_str(pos, &block);
                run(write(&uca, &cur, false));
            }
        }
        for tool in [("update-desktop-database", dh.join("applications")), ("gtk-update-icon-cache", dh.join("icons/hicolor")), ("kbuildsycoca6", PathBuf::new()), ("kbuildsycoca5", PathBuf::new())] {
            let mut c = std::process::Command::new(tool.0);
            if !tool.1.as_os_str().is_empty() {
                c.arg(&tool.1);
            }
            let _ = c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
        }
        if done == 0 {
            return Err(errs.join("; "));
        }
        Ok(())
    }

    /// Removes every `action` element of this program from the text of a Thunar `uca.xml`.
    ///
    /// An element is recognised by `<unique-id>u7z-` inside it. The indentation in front of it
    /// and the line break behind it are removed with it, so repeated install and uninstall runs
    /// do not leave blank lines behind. Other actions and all other text are kept unchanged. If
    /// an opening tag has no closing tag, the rest of the text is copied as it is.
    fn strip_thunar(s: &str) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(a) = rest.find("<action>") {
            let Some(b) = rest[a..].find("</action>") else { break };
            let end = a + b + "</action>".len();
            if rest[a..end].contains("<unique-id>u7z-") {
                out.push_str(rest[..a].trim_end_matches([' ', '\t']));
                rest = rest[end..].trim_start_matches('\n');
            } else {
                out.push_str(&rest[..end]);
                rest = &rest[end..];
            }
        }
        out.push_str(rest);
        out
    }

    /// Deletes the files written by `install` and removes this program's block from Thunar.
    ///
    /// Besides the fixed file names (launcher, two service menus, icon) it deletes every file in
    /// `nemo/actions`, `nautilus/scripts` and the Caja scripts folder whose name starts with
    /// `u7z-` or `Universal 7-Zip GUI - `. Be aware that this is a prefix match, so a file of the
    /// user's own that happens to start with `u7z-` in one of those folders is removed as well.
    /// `Thunar/uca.xml` is rewritten (without the program's actions) only if that changes
    /// something. Afterwards `update-desktop-database` runs on the applications folder; the icon
    /// cache and the KDE service cache are not refreshed. Errors are ignored; always `Ok(())`.
    pub fn uninstall() -> Result<(), String> {
        let dh = data_home();
        let mut files: Vec<PathBuf> = vec![dh.join("applications/u7z.desktop"), dh.join("kio/servicemenus/u7z-archive.desktop"), dh.join("kio/servicemenus/u7z-files.desktop"), dh.join("icons/hicolor/scalable/apps/u7z.svg")];
        for dir in [dh.join("nemo/actions"), dh.join("nautilus/scripts"), config_home().join("caja/scripts")] {
            if let Ok(rd) = fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let n = e.file_name().to_string_lossy().to_string();
                    if n.starts_with("u7z-") || n.starts_with("Universal 7-Zip GUI - ") {
                        files.push(e.path());
                    }
                }
            }
        }
        for f in files {
            let _ = fs::remove_file(f);
        }
        let uca = config_home().join("Thunar/uca.xml");
        if let Ok(s) = fs::read_to_string(&uca) {
            let n = strip_thunar(&s);
            if n != s {
                let _ = fs::write(&uca, n);
            }
        }
        let _ = std::process::Command::new("update-desktop-database").arg(dh.join("applications")).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Windows: per-user registry entries (classic menu; on Windows 11 under "Show more options")
// ---------------------------------------------------------------------------------------------
/// Computes every registry value that the Windows installer writes, as
/// `(key, value name, data)` triples; the value name is an empty string for the key's default
/// value.
///
/// This is a pure function that does not touch the registry and is compiled on every platform,
/// which is what lets the unit test check it on Linux (it is `dead_code` outside Windows and
/// tests). The Windows installer executes the triples in order with `reg add`.
///
/// All keys are below `HKCU\Software\Classes`, the per-user class registry. Writing there needs
/// no administrator rights; Explorer merges it into `HKEY_CLASSES_ROOT`, and per-user entries
/// win over machine wide ones. The layout (`exe` stands for the executable path) is:
///
/// ```text
/// Universal7Zip.Archive\shell\01extract            MUIVerb = <label>
/// Universal7Zip.Archive\shell\01extract\command    (default) = "exe" extract %*
///   ... 02here, 03to, 04test, 05add, 06q7z, 07qzip, 08hash
/// Universal7Zip.Files\shell\01add ...               the four entries for any file or folder
///
/// *\shell\Universal7Zip                  the cascading parent for any file
/// Directory\shell\Universal7Zip          the cascading parent for folders
/// SystemFileAssociations\.7z\shell\Universal7Zip   the parent for each archive extension
///   MUIVerb                = Universal 7-Zip GUI
///   ExtendedSubCommandsKey = Universal7Zip.Files   (.Archive for the archive extensions)
///   MultiSelectModel       = Player
///   Icon                   = "exe",0
///
/// Applications\<exe file name>\shell\open\command   (default) = "exe" "%1"
/// ```
///
/// How it works:
///
/// * `Universal7Zip.Archive` and `Universal7Zip.Files` are two **sub-menu definitions**. They hold
///   one `shell` entry per menu item; the key name `NNid` carries a two digit counter (restarting
///   at 01 in each menu) so that Explorer, which sorts by key name, keeps the intended order. The
///   archive menu contains all eight entries, the files menu only the four that are not
///   archive-only. `MUIVerb` is the displayed (already translated) label.
/// * The **cascading parents** (`shell\Universal7Zip` under `*`, `Directory` and each archive
///   extension) show the entry *Universal 7-Zip GUI* and, through `ExtendedSubCommandsKey`, open
///   one of the two sub-menus. Files and folders get the files menu; the archive extensions get
///   the archive menu.
/// * The parent under `*` also has an `AppliesTo` advanced query,
///   `NOT (System.FileExtension:=".7z" OR System.FileExtension:=".zip" OR ...)`, so that it does
///   not appear for archives, which already have their own parent; otherwise an archive would
///   show two entries.
/// * `MultiSelectModel = Player` makes Explorer start the command **once** for the whole
///   selection, instead of once per selected file (the default `Document` model). In the command
///   line, `%*` is replaced by all selected paths. This is what allows a single *Add to archive*
///   window for ten files. Without `Player`, ten selected files would open ten windows.
/// * `Icon` is the first icon resource of the executable.
/// * The `Applications` key registers the executable as a program offered by *Open with*; its
///   command receives a single file as `%1`. Its name is the executable's file name, or
///   `u7z.exe` if that cannot be determined.
///
/// The labels are the translated item labels from `t`. The context menu is the classic one; on
/// Windows 11 it appears under *Show more options*, because registry verbs do not feed the new
/// compact menu. None of this has been tried on a real Windows machine; the unit test only
/// checks some of the generated keys.
#[allow(dead_code)]
fn registry_plan(exe: &std::path::Path, t: &I18n) -> Vec<(String, String, String)> {
    let base = r"HKCU\Software\Classes";
    let ex = exe.to_string_lossy().to_string();
    let its = items(t);
    let mut v: Vec<(String, String, String)> = vec![];
    for (menu, only_arch) in [("Universal7Zip.Archive", true), ("Universal7Zip.Files", false)] {
        // the archive menu holds everything, the files menu only the "add" entries
        let mut n = 0;
        for i in its.iter().filter(|i| only_arch || !i.archives_only) {
            n += 1;
            let key = format!(r"{base}\{menu}\shell\{n:02}{}", i.id);
            v.push((key.clone(), "MUIVerb".into(), i.label.clone()));
            v.push((format!(r"{key}\command"), String::new(), format!("\"{ex}\" {} %*", i.args)));
        }
    }
    let applies: String = ARCHIVE_EXTS.iter().map(|e| format!("System.FileExtension:=\".{e}\"")).collect::<Vec<_>>().join(" OR ");
    for (root, menu, extra) in [
        (format!(r"{base}\*\shell\Universal7Zip"), "Universal7Zip.Files", Some(format!("NOT ({applies})"))),
        (format!(r"{base}\Directory\shell\Universal7Zip"), "Universal7Zip.Files", None),
    ] {
        v.push((root.clone(), "MUIVerb".into(), "Universal 7-Zip GUI".into()));
        v.push((root.clone(), "ExtendedSubCommandsKey".into(), menu.into()));
        v.push((root.clone(), "MultiSelectModel".into(), "Player".into()));
        v.push((root.clone(), "Icon".into(), format!("\"{ex}\",0")));
        if let Some(a) = extra {
            v.push((root.clone(), "AppliesTo".into(), a));
        }
    }
    for e in ARCHIVE_EXTS {
        let root = format!(r"{base}\SystemFileAssociations\.{e}\shell\Universal7Zip");
        v.push((root.clone(), "MUIVerb".into(), "Universal 7-Zip GUI".into()));
        v.push((root.clone(), "ExtendedSubCommandsKey".into(), "Universal7Zip.Archive".into()));
        v.push((root.clone(), "MultiSelectModel".into(), "Player".into()));
        v.push((root.clone(), "Icon".into(), format!("\"{ex}\",0")));
    }
    v.push((format!(r"{base}\Applications\{}\shell\open\command", exe.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "u7z.exe".into())), String::new(), format!("\"{ex}\" \"%1\"")));
    v
}

/// The Windows installer (compiled only on Windows): executes `registry_plan` with `reg.exe`.
#[cfg(windows)]
mod windows {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    /// Runs `reg.exe` with `args` without opening a console window (`CREATE_NO_WINDOW`, flag
    /// `0x0800_0000`). Returns the trimmed text from stderr as the error if it exits with a
    /// non-zero status.
    fn reg(args: &[&str]) -> Result<(), String> {
        let o = Command::new("reg").args(args).creation_flags(0x0800_0000).output().map_err(|e| e.to_string())?;
        if o.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&o.stderr).trim().to_string()) }
    }
    /// Writes every value of `registry_plan` with `reg add KEY /ve /d DATA /f` (default value) or
    /// `reg add KEY /v NAME /d DATA /f` (named value). `/f` overwrites without asking and the
    /// type is the default `REG_SZ`. Missing keys are created by `reg add`. Stops at the first
    /// error and returns it; values written before that stay.
    pub fn install(exe: &std::path::Path, t: &I18n) -> Result<(), String> {
        for (key, name, data) in registry_plan(exe, t) {
            if name.is_empty() {
                reg(&["add", &key, "/ve", "/d", &data, "/f"])?;
            } else {
                reg(&["add", &key, "/v", &name, "/d", &data, "/f"])?;
            }
        }
        Ok(())
    }
    /// Deletes (`reg delete KEY /f`) the two sub-menu keys, the cascading parents under `*` and
    /// `Directory`, and the parent of every archive extension in `SystemFileAssociations`.
    /// Failures (for example a key that does not exist) are ignored; always `Ok(())`. The
    /// `Applications` key of the "Open with" registration is **not** removed.
    pub fn uninstall() -> Result<(), String> {
        let base = r"HKCU\Software\Classes";
        let mut keys = vec![format!(r"{base}\Universal7Zip.Archive"), format!(r"{base}\Universal7Zip.Files"), format!(r"{base}\*\shell\Universal7Zip"), format!(r"{base}\Directory\shell\Universal7Zip")];
        for e in ARCHIVE_EXTS {
            keys.push(format!(r"{base}\SystemFileAssociations\.{e}\shell\Universal7Zip"));
        }
        for k in keys {
            let _ = reg(&["delete", &k, "/f"]);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// macOS: Finder Quick Actions (Services)
// ---------------------------------------------------------------------------------------------
/// Builds the two files of a macOS Automator Quick Action, as `(Info.plist, document.wflow)`.
///
/// `name` is the menu text (XML-escaped here) and `script` is the shell script that the workflow
/// runs (also XML-escaped here). Both results are complete XML property lists.
///
/// * `Info.plist` declares one Service (`NSServices`) with the menu item `name`, the message
///   `runWorkflowAsService`, and the restriction to the Finder (`com.apple.finder`) and to
///   `public.item` (files and folders).
/// * `document.wflow` is an Automator workflow of the type `servicesMenu` with a single
///   *Run Shell Script* action using `/bin/bash`, with the input passed **as arguments**
///   (`inputMethod` 1), so the selected paths arrive as `"$@"`. The service input type is
///   files or folders and it produces no output. The fixed UUIDs only have to be unique within
///   the workflow.
///
/// Pure function that is compiled on every platform (hence `dead_code` outside macOS and tests).
/// The workflow format was written from the documented structure and has not been verified on a
/// real Mac; only the escaping is unit tested.
#[allow(dead_code)]
fn macos_workflow(name: &str, script: &str) -> (String, String) {
    let info = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>NSServices</key><array><dict><key>NSMenuItem</key><dict><key>default</key><string>{}</string></dict><key>NSMessage</key><string>runWorkflowAsService</string><key>NSRequiredContext</key><dict><key>NSApplicationIdentifier</key><string>com.apple.finder</string></dict><key>NSSendFileTypes</key><array><string>public.item</string></array></dict></array></dict></plist>\n",
        xml_esc(name)
    );
    let wflow = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>AMApplicationBuild</key><string>523</string><key>AMApplicationVersion</key><string>2.10</string><key>AMDocumentVersion</key><string>2</string>\n<key>actions</key><array><dict><key>action</key><dict>\n<key>AMAccepts</key><dict><key>Container</key><string>List</string><key>Optional</key><true/><key>Types</key><array><string>com.apple.cocoa.string</string></array></dict>\n<key>AMActionVersion</key><string>2.0.3</string><key>AMApplication</key><array><string>Automator</string></array>\n<key>AMParameterProperties</key><dict><key>COMMAND_STRING</key><dict/><key>CheckedForUserDefaultShell</key><dict/><key>inputMethod</key><dict/><key>shell</key><dict/><key>source</key><dict/></dict>\n<key>AMProvides</key><dict><key>Container</key><string>List</string><key>Types</key><array><string>com.apple.cocoa.string</string></array></dict>\n<key>ActionBundlePath</key><string>/System/Library/Automator/Run Shell Script.action</string><key>ActionName</key><string>Run Shell Script</string>\n<key>ActionParameters</key><dict><key>COMMAND_STRING</key><string>{}</string><key>CheckedForUserDefaultShell</key><true/><key>inputMethod</key><integer>1</integer><key>shell</key><string>/bin/bash</string><key>source</key><string></string></dict>\n<key>BundleIdentifier</key><string>com.apple.RunShellScript</string><key>CFBundleVersion</key><string>2.0.3</string><key>CanShowSelectedItemsWhenRun</key><false/><key>CanShowWhenRun</key><true/><key>Category</key><array><string>AMCategoryUtilities</string></array><key>Class Name</key><string>RunShellScriptAction</string><key>InputUUID</key><string>5C6B8A6E-0000-4000-8000-000000000001</string><key>OutputUUID</key><string>5C6B8A6E-0000-4000-8000-000000000002</string><key>UUID</key><string>5C6B8A6E-0000-4000-8000-000000000003</string>\n<key>arguments</key><dict/></dict></dict></array>\n<key>connectors</key><dict/>\n<key>workflowMetaData</key><dict><key>serviceInputTypeIdentifier</key><string>com.apple.Automator.fileSystemObject</string><key>serviceOutputTypeIdentifier</key><string>com.apple.Automator.nothing</string><key>serviceProcessesInput</key><integer>0</integer><key>workflowTypeIdentifier</key><string>com.apple.Automator.servicesMenu</string></dict>\n</dict></plist>\n",
        xml_esc(script)
    );
    (info, wflow)
}

/// The macOS installer (compiled only on macOS).
#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::fs;
    /// The user's Services folder, `~/Library/Services` (relative to an empty path if `HOME` is
    /// not set).
    fn dir() -> PathBuf {
        std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join("Library/Services")
    }
    /// Creates `Universal 7-Zip GUI - <label>.workflow/Contents/Info.plist` and `document.wflow`
    /// in `~/Library/Services` for each of the eight entries (a `/` in the label becomes `-`).
    /// The script of an entry is `'exe' <args> "$@"`, with single quotes in the path escaped for
    /// bash. Finally `/System/Library/CoreServices/pbs -flush` is run (result ignored) so that
    /// the Services menu is rebuilt. The first failing file operation aborts with its message.
    /// The entries appear for every selection in Finder, there is no filtering by archive type;
    /// depending on the macOS version they may have to be switched on in the system settings
    /// for keyboard shortcuts, services.
    pub fn install(exe: &std::path::Path, t: &I18n) -> Result<(), String> {
        let ex = exe.to_string_lossy().replace('\'', "'\\''");
        for i in items(t) {
            let name = format!("Universal 7-Zip GUI - {}", i.label.replace('/', "-"));
            let script = format!("'{ex}' {} \"$@\"", i.args);
            let (info, wflow) = macos_workflow(&name, &script);
            let c = dir().join(format!("{name}.workflow")).join("Contents");
            fs::create_dir_all(&c).map_err(|e| e.to_string())?;
            fs::write(c.join("Info.plist"), info).map_err(|e| e.to_string())?;
            fs::write(c.join("document.wflow"), wflow).map_err(|e| e.to_string())?;
        }
        let _ = std::process::Command::new("/System/Library/CoreServices/pbs").arg("-flush").status();
        Ok(())
    }
    /// Deletes every folder in `~/Library/Services` whose name starts with
    /// `Universal 7-Zip GUI - `. Errors are ignored; always `Ok(())`.
    pub fn uninstall() -> Result<(), String> {
        if let Ok(rd) = fs::read_dir(dir()) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().starts_with("Universal 7-Zip GUI - ") {
                    let _ = fs::remove_dir_all(e.path());
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Checks that the Windows plan contains the command with `%*`, that archive extensions get
    /// the archive sub-menu, and that the macOS plist and workflow are XML-escaped.
    #[test]
    fn plan_has_commands() {
        let t = I18n::load("en");
        let p = registry_plan(std::path::Path::new(r"C:\Apps\u7zgui.exe"), &t);
        assert!(p.iter().any(|(k, _, d)| k.ends_with(r"01extract\command") && d.contains("extract %*")));
        assert!(p.iter().any(|(k, n, _)| k.contains(r"\.7z\shell") && n == "ExtendedSubCommandsKey"));
        let (i, w) = macos_workflow("A & B", "echo 'x' \"$@\"");
        assert!(i.contains("A &amp; B") && w.contains("&quot;$@&quot;"));
    }
}
