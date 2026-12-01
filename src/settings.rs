//! Persistent user settings (theme, language, last folder, view mode, columns, how compressed
//! tars are shown, where "extract here" puts the files).
//!
//! Stored as a small JSON file, written whenever a setting changes. The file lives **next to the
//! program** (`u7zgui-settings.json` in the folder of the executable), so the program can be
//! carried around with its settings and leaves nothing behind in the user's profile.
//!
//! If that folder cannot be written to (for example the program is installed below `/usr/bin` or
//! `C:\Program Files`) the per-user location is used instead:
//!
//! | platform | fallback location |
//! |----------|-------------------|
//! | Linux | `$XDG_CONFIG_HOME/u7zgui/settings.json` (default `~/.config/u7zgui/settings.json`) |
//! | macOS | `~/Library/Application Support/u7zgui/settings.json` |
//! | Windows | `%APPDATA%\u7zgui\settings.json` |
//!
//! Loading reads the file next to the program first and then the per-user file, so settings saved
//! by an earlier version are picked up and move next to the program on the first change. The
//! environment variable `U7Z_CONFIG_DIR` overrides both (used by the tests).
//!
//! Loading never fails: a missing or damaged file simply yields the defaults, and saving errors
//! are ignored because losing a preference is not worth interrupting the user.
use std::path::PathBuf;

/// The user's preferences.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    /// Colour theme: `auto` (follow the system), `light`, `dark` or `oled`.
    pub theme: String, // auto | light | dark | oled
    /// Two letter UI language code; empty follows the system language.
    pub lang: String,  // "" = follow the system
    /// Folder last used in a file picker, so the next one opens there.
    pub last_dir: String,
    /// Archive browser layout: `list` (table / tree) or `icons` (file manager style grid).
    pub view: String, // list | icons
    /// Order of the columns of the list view as comma separated column numbers (`0,1,2,3,4,5`);
    /// empty means the default order.
    pub cols: String,
    /// Show a compressed tar (`.tar.gz`, `.tar.bz2`, `.tar.xz`) as the single `.tar` file it
    /// contains, like plain 7-Zip does. Off (the default): the files inside the tar are shown
    /// directly, and can be edited.
    pub show_tar: bool,
    /// "Extract here" puts the files into a folder named after the archive (the default); off:
    /// they go straight into the folder of the archive.
    pub extract_folder: bool,
}

/// The per-user settings file of this platform, or `None` if no home/config folder is known.
fn user_path() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    }?;
    Some(base.join("u7zgui").join("settings.json"))
}

/// The settings file in the folder of the executable.
fn exe_path() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join("u7zgui-settings.json"))
}

/// The files to read, best first, and the files to write, best first.
fn locations() -> Vec<PathBuf> {
    if let Some(d) = std::env::var_os("U7Z_CONFIG_DIR") {
        return vec![PathBuf::from(d).join("settings.json")];
    }
    exe_path().into_iter().chain(user_path()).collect()
}

impl Settings {
    /// Reads the settings file; missing or invalid values fall back to the defaults.
    pub fn load() -> Settings {
        let mut s = Settings { theme: "auto".into(), view: "list".into(), extract_folder: true, ..Default::default() };
        for p in locations() {
            if let Ok(t) = std::fs::read_to_string(p) {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) {
                    s.theme = v["theme"].as_str().unwrap_or("auto").to_string();
                    s.lang = v["lang"].as_str().unwrap_or("").to_string();
                    s.last_dir = v["last_dir"].as_str().unwrap_or("").to_string();
                    s.view = if v["view"].as_str() == Some("icons") { "icons".into() } else { "list".into() };
                    s.cols = v["cols"].as_str().unwrap_or("").to_string();
                    s.show_tar = v["show_tar"].as_bool().unwrap_or(false);
                    s.extract_folder = v["extract_folder"].as_bool().unwrap_or(true);
                    break;
                }
            }
        }
        s
    }
    /// Writes the settings file next to the program, or to the per-user folder when that is not
    /// writable; errors are deliberately ignored.
    pub fn save(&self) {
        let v = serde_json::json!({"theme": self.theme, "lang": self.lang, "last_dir": self.last_dir, "view": self.view, "cols": self.cols, "show_tar": self.show_tar, "extract_folder": self.extract_folder});
        let text = v.to_string();
        for p in locations() {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            if std::fs::write(&p, &text).is_ok() {
                return;
            }
        }
    }
}
