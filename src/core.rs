//! Wrapper around the external 7-Zip console program. **No GUI code lives here.**
//!
//! 7-Zip itself is never embedded or linked: every operation is a child process
//! (`7zz`, `7z`, `7za`, `7z.exe` …) whose output is parsed. This module therefore consists of
//! three kinds of code:
//!
//! 1. **Locating 7-Zip** – [`find_7z`] searches next to the program, in `PATH` and in the usual
//!    install folders and returns a [`SevenZip`].
//! 2. **Building command lines** – pure functions that turn options into argument vectors
//!    ([`extract_args`], [`test_args`], [`prepare_create`], [`hash_files_args`], [`bench_args`] …).
//!    They are cheap, deterministic and unit-tested without running 7-Zip.
//! 3. **Running and parsing** – [`Job`] runs one command on background threads and exposes a
//!    polled [`Snapshot`] (percentage, speed, ETA …) for the UI; [`list_archive`], [`parse_hash`]
//!    and [`parse_bench`] turn 7-Zip's text output into structured data.
//!
//! # Error reporting
//!
//! Errors are *codes*, not sentences: an [`Err`] carries a key such as `E_NO_SOURCES` which the
//! GUI translates through the `e.<code>` entries of the language table (see `i18n`).
//!
//! # Example
//!
//! ```text
//! let sz = find_7z().expect("7-Zip not found");
//! let data = list_archive(&sz, Path::new("photos.7z"), "")?;
//! for e in &data.entries { println!("{} {:?}", e.path, e.size); }
//! ```
//!
//! # Platform notes
//!
//! * Windows: child processes get `CREATE_NO_WINDOW`, `-sccUTF-8` is added so names survive, and
//!   pausing uses `NtSuspendProcess`.
//! * Unix: pausing uses `SIGSTOP`/`SIGCONT`, cancelling `SIGTERM`; the benchmark runs on a
//!   pseudo terminal because 7-Zip only prints live numbers to a tty.
use regex::Regex;
use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// `true` when compiled for Windows (decided at compile time).
pub const IS_WIN: bool = cfg!(windows);
/// `true` when compiled for macOS (decided at compile time).
pub const IS_MAC: bool = cfg!(target_os = "macos");

// ---------------------------------------------------------------------------------------------
// errors (translated by the GUI through the "e.<code>" keys)
// ---------------------------------------------------------------------------------------------
/// Error value returned by the command builders and parsers.
///
/// The GUI never shows `code` directly; it looks up the translation of the key `e.<code>` and
/// substitutes `arg` for the `{0}` placeholder (if any).
#[derive(Debug, Clone)]
pub struct Err {
    /// Stable machine readable key, e.g. `E_NO_SOURCES`.
    pub code: &'static str,
    /// Optional value (a path, a message) inserted into the translated text.
    pub arg: Option<String>,
}
/// Creates an [`Err`] without argument.
pub fn err(code: &'static str) -> Err {
    Err { code, arg: None }
}
/// Creates an [`Err`] with an argument that is substituted into the translated message.
pub fn err_arg(code: &'static str, arg: impl Into<String>) -> Err {
    Err { code, arg: Some(arg.into()) }
}

// ---------------------------------------------------------------------------------------------
// format tables
// ---------------------------------------------------------------------------------------------
/// Static description of one archive format the "Add to archive" dialog offers.
///
/// See [`FORMATS`] for the table. `tar.*` formats are *two stage*: 7-Zip is run twice, the
/// first run writes a tar stream to a pipe, the second compresses it (see [`prepare_create`]).
pub struct FmtSpec {
    /// Key used in the UI and settings (`7z`, `zip`, `tar.gz` …).
    pub key: &'static str,
    /// Value passed to 7-Zip's `-t` switch (`7z`, `gzip`, `bzip2` …).
    pub t: &'static str,
    /// File name extension including the dot (`.tar.gz`).
    pub ext: &'static str,
    /// `true` for single-file compressors (gzip, bzip2, xz) that cannot hold several files.
    pub single: bool,
    /// `true` for the combined `tar.gz`, `tar.bz2` and `tar.xz` formats.
    pub tar: bool,
}
/// All formats offered when creating an archive, in the order shown in the dialog.
pub const FORMATS: &[FmtSpec] = &[
    FmtSpec { key: "7z", t: "7z", ext: ".7z", single: false, tar: false },
    FmtSpec { key: "zip", t: "zip", ext: ".zip", single: false, tar: false },
    FmtSpec { key: "tar", t: "tar", ext: ".tar", single: false, tar: false },
    FmtSpec { key: "gzip", t: "gzip", ext: ".gz", single: true, tar: false },
    FmtSpec { key: "bzip2", t: "bzip2", ext: ".bz2", single: true, tar: false },
    FmtSpec { key: "xz", t: "xz", ext: ".xz", single: true, tar: false },
    FmtSpec { key: "wim", t: "wim", ext: ".wim", single: false, tar: false },
    FmtSpec { key: "tar.gz", t: "gzip", ext: ".tar.gz", single: false, tar: true },
    FmtSpec { key: "tar.bz2", t: "bzip2", ext: ".tar.bz2", single: false, tar: true },
    FmtSpec { key: "tar.xz", t: "xz", ext: ".tar.xz", single: false, tar: true },
];
/// Looks a format up by its [`FmtSpec::key`]; `None` for unknown keys.
pub fn fmt_spec(key: &str) -> Option<&'static FmtSpec> {
    FORMATS.iter().find(|f| f.key == key)
}
/// Human readable label for a format key (`gzip` becomes `gzip (.gz)`); `?` if unknown.
pub fn fmt_label(key: &str) -> &'static str {
    match key {
        "gzip" => "gzip (.gz)",
        "bzip2" => "bzip2 (.bz2)",
        other => FORMATS.iter().find(|f| f.key == other).map(|f| f.key).unwrap_or("?"),
    }
}
/// Compression methods valid for a format key (e.g. `LZMA2`, `PPMd`, `Deflate`).
///
/// An empty slice means the format has no selectable method (plain `tar`, `wim`).
pub fn methods_for(fmt: &str) -> &'static [&'static str] {
    match fmt {
        "7z" => &["LZMA2", "LZMA", "PPMd", "BZip2", "Deflate", "Deflate64", "Copy"],
        "zip" => &["Deflate", "Deflate64", "BZip2", "LZMA", "PPMd", "Copy"],
        "gzip" | "tar.gz" => &["Deflate"],
        "bzip2" | "tar.bz2" => &["BZip2"],
        "xz" | "tar.xz" => &["LZMA2"],
        _ => &[],
    }
}
/// Dictionary (or memory, or block) sizes offered for a method, in 7-Zip notation (`64m`, `900k`).
///
/// Empty for methods without such a setting.
pub fn dict_options(method: &str) -> &'static [&'static str] {
    match method {
        "LZMA2" | "LZMA" => &[
            "64k", "256k", "1m", "2m", "3m", "4m", "6m", "8m", "12m", "16m", "24m", "32m", "48m", "64m", "96m",
            "128m", "192m", "256m", "384m", "512m", "768m", "1024m", "1536m",
        ],
        "PPMd" => &["1m", "2m", "4m", "8m", "16m", "32m", "64m", "128m", "256m", "512m", "1024m"],
        "BZip2" => &["100k", "200k", "300k", "400k", "500k", "600k", "700k", "800k", "900k"],
        _ => &[],
    }
}
/// Word / fast-bytes / model-order values offered for a method.
///
/// The meaning depends on the method: `-mfb` for LZMA and Deflate, `-mo` for PPMd.
pub fn word_options(method: &str) -> &'static [u32] {
    match method {
        "LZMA2" | "LZMA" => &[8, 12, 16, 24, 32, 48, 64, 96, 128, 192, 256, 273],
        "PPMd" => &[2, 3, 4, 5, 6, 8, 12, 16, 24, 32],
        "Deflate" => &[8, 12, 16, 24, 32, 48, 64, 96, 128, 192, 258],
        "Deflate64" => &[8, 12, 16, 24, 32, 48, 64, 96, 128, 192, 257],
        _ => &[],
    }
}
/// Values of the 7z `-ms=` solid block switch offered in the dialog (`off`, block sizes, `on`).
pub const SOLID_OPTIONS: &[&str] = &[
    "off", "1m", "2m", "4m", "8m", "16m", "32m", "64m", "128m", "256m", "512m", "1g", "2g", "4g", "8g", "16g", "32g", "64g", "on",
];
/// The values 7-Zip itself uses for the options of the "Add to archive" dialog that are left on
/// "auto", worked out by [`auto_values`] so the dialog can show them (like the Windows version of
/// 7-Zip, which fills the boxes in when the level changes).
#[derive(Debug, Default, PartialEq, Eq, Clone)]
pub struct AutoValues {
    /// Dictionary / memory / block size in 7-Zip notation (`16m`); empty if the method has none.
    pub dict: String,
    /// Word size (fast bytes) or PPMd model order; 0 if the method has none.
    pub word: u32,
    /// Solid block size (`4g`); empty unless the format is 7z and the level is not "store".
    pub solid: String,
}

/// Finds the first `major.minor` number in a 7-Zip banner (`7-Zip 23.01 (x64)` gives `(23, 1)`).
pub fn parse_version(banner: &str) -> (u32, u32) {
    static VER_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+)\.(\d+)").unwrap());
    VER_RE.captures(banner).map(|c| (c[1].parse().unwrap_or(0), c[2].parse().unwrap_or(0))).unwrap_or((0, 0))
}

/// Parses a 7-Zip size such as `64m`, `900k` or `4g` into bytes (0 if unreadable).
pub fn size_bytes(v: &str) -> u64 {
    if v.len() < 2 {
        return 0;
    }
    let (n, u) = v.split_at(v.len() - 1);
    let n: u64 = n.parse().unwrap_or(0);
    n * match u {
        "k" | "K" => 1 << 10,
        "m" | "M" => 1 << 20,
        "g" | "G" => 1 << 30,
        _ => 0,
    }
}

/// Writes a number of bytes in 7-Zip notation, using the largest unit that divides it evenly.
pub fn size_notation(b: u64) -> String {
    if b >= 1 << 30 && b % (1 << 30) == 0 {
        format!("{}g", b >> 30)
    } else if b >= 1 << 20 && b % (1 << 20) == 0 {
        format!("{}m", b >> 20)
    } else {
        format!("{}k", b >> 10)
    }
}

/// What 7-Zip picks for dictionary, word size and solid block size when they are left on "auto".
///
/// * `fmt`: format key (`7z`, `zip`, `tar.xz` …), `method`: the selected method, `level`: `-mx`,
///   `dict`: the dictionary the user chose (`""` for auto; it changes the solid block size),
///   `ver`: the version of the 7-Zip in use, see [`SevenZip::version`].
/// * **LZMA / LZMA2**: dictionary 256 KB, 4 MB, 16 MB, 32 MB, 64 MB for levels 1, 3, 5, 7, 9
///   (7-Zip before 24.09; since then 256 KB, 4 MB, 32 MB, 128 MB, 256 MB); word
///   size 32 below level 7, else 64. Solid block of **LZMA2**: 64 chunks, a chunk being 4 × the
///   dictionary (at least 1 MB, at most 256 MB, never less than the dictionary, rounded up to whole
///   megabytes), at most 16 GB. Solid block of **LZMA**: 128 × dictionary.
/// * **PPMd**: memory `2^(19+level)` (256 MB at level 9), model order 4, 5, 6, 16, 32 for levels
///   1, 3, 5, 7, 9; solid block 128 × memory.
/// * **BZip2**: block 100 KB × (2·level − 1) up to 900 KB from level 5; solid block 128 × block size.
/// * **Deflate / Deflate64**: fixed 32 KB / 64 KB window, word size 32, 64 or 128; solid block 128 × window.
///
/// Every solid block is at least 16 MB, and at most 4 GB (LZMA2: 16 GB) as stated. These rules are
/// those of the 7-Zip 26.06 source (`7zHandlerOut.cpp`); the LZMA dictionary and the LZMA2 solid
/// block sizes of levels 1 to 9 were also measured with the 7-Zip 23.01 and 26.06 console programs.
/// Level 0 (store) and formats without a method give an empty result.
pub fn auto_values(fmt: &str, method: &str, level: u32, dict: &str, ver: (u32, u32)) -> AutoValues {
    if level == 0 || method.is_empty() || method == "Copy" {
        return AutoValues::default();
    }
    let l = level.min(9);
    let mut v = AutoValues::default();
    let solid_bytes: u64;
    match method {
        "LZMA2" | "LZMA" => {
            let d = match l {
                0..=3 => 1u64 << (l * 2 + 16),
                // 7-Zip 24.09 doubled the dictionaries of the middle and upper levels
                4..=6 if ver >= (24, 9) => 1u64 << (l + 20),
                4..=6 => 1u64 << (l + 19),
                7 if ver >= (24, 9) => 1 << 27,
                8 | 9 if ver >= (24, 9) => 1 << 28,
                7 => 1 << 25,
                _ => 1 << 26,
            };
            v.dict = size_notation(d);
            v.word = if l < 7 { 32 } else { 64 };
            let eff = if dict.is_empty() { d } else { size_bytes(dict) };
            solid_bytes = if method == "LZMA2" {
                let mb = 1u64 << 20;
                let chunk = (eff << 2).clamp(mb, 256 * mb).max(eff);
                (chunk.div_ceil(mb) * mb << 6).clamp(16 * mb, 1 << 34)
            } else {
                (eff << 7).clamp(16 << 20, 4 << 30)
            };
        }
        "PPMd" => {
            let m = 1u64 << (19 + l);
            v.dict = size_notation(m);
            v.word = [3, 4, 4, 5, 5, 6, 8, 16, 24, 32][l as usize];
            let eff = if dict.is_empty() { m } else { size_bytes(dict) };
            solid_bytes = (eff << 7).clamp(16 << 20, 4 << 30);
        }
        "BZip2" => {
            let mult = if l >= 5 { 9 } else { (l * 2 - 1).max(1) } as u64;
            // the dialog lists the block sizes as 100k, 200k … 900k
            v.dict = format!("{}k", mult * 100);
            let eff = if dict.is_empty() { mult * 100_000 } else { size_bytes(dict).clamp(100_000, 900_000) };
            solid_bytes = (eff << 7).clamp(16 << 20, 4 << 30);
        }
        "Deflate" | "Deflate64" => {
            v.dict = if method == "Deflate" { "32k".into() } else { "64k".into() };
            solid_bytes = ((if method == "Deflate" { 1u64 << 15 } else { 1 << 16 }) << 7).clamp(16 << 20, 4 << 30);
            v.word = if l >= 9 { 128 } else if l >= 7 { 64 } else { 32 };
        }
        _ => return v,
    }
    if fmt == "7z" {
        v.solid = size_notation(solid_bytes);
    }
    v
}
/// Formats a 7-Zip size such as `64m` for display (`64 MB`); unknown suffixes are returned unchanged.
pub fn dict_label(v: &str) -> String {
    let (n, u) = v.split_at(v.len() - 1);
    match u {
        "k" | "K" => format!("{n} KB"),
        "m" | "M" => format!("{n} MB"),
        "g" | "G" => format!("{n} GB"),
        _ => v.to_string(),
    }
}
/// Compression levels 7-Zip accepts for `-mx` (store, fastest … ultra).
const LEVELS: [u32; 6] = [0, 1, 3, 5, 7, 9];
/// Formats to which 7-Zip can add or update files of an existing archive.
const UPDATABLE: [&str; 4] = ["7z", "zip", "tar", "wim"];

// ---------------------------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------------------------
/// Control characters stripped from every output line before parsing.
static CTRL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\x00-\x08\x0b-\x1f\x7f]").unwrap());
/// Matches a progress line: percentage, optional file count, optional current file name.
static PROG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(\d{1,3})%(?:\s+(\d+))?(?:\s+(?:([-+UDRT.=!])\s+)?(.+?))?\s*$").unwrap());
/// Looser progress matcher used for partial (not yet newline terminated) output.
static PART_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*(\d{1,3})%(?:\s+(\d+)\s)?").unwrap());
/// Matches the `-bb1` per-file lines (`+ name`, `U name`, `- name` …).
static FILE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([-+UDRT.=!])\s+(.+)$").unwrap());
/// Matches the summary line printed by `a` ("Archive size: … bytes").
static SUM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|:)\s*(?:\d+ folders?,\s*)?(\d+) files?,\s*(\d+) bytes").unwrap());
/// Matches a result row of the `h` command (hash values followed by the file name).
static HASH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\S+)\s+for (data and names|data):\s*(\S+)\s*$").unwrap());
/// Matches the dashed separator lines of the `h` table.
static RULE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^-+(?: +-+)+\s*$").unwrap());

/// Creates a [`Command`] for 7-Zip with the settings every invocation needs.
///
/// * stdin is closed so 7-Zip never waits for input,
/// * on Windows no console window flashes up and `-sccUTF-8` selects UTF-8 console output,
/// * if the locale is not UTF-8 `LC_ALL=C.UTF-8` is forced so non-ASCII names are not mangled.
fn cmd_new(exe: &Path) -> Command {
    let mut c = Command::new(exe);
    c.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        c.arg("-sccUTF-8");
    }
    let loc = std::env::var("LC_ALL")
        .or_else(|_| std::env::var("LC_CTYPE"))
        .or_else(|_| std::env::var("LANG"))
        .unwrap_or_default();
    if !loc.to_lowercase().contains("utf") {
        c.env("LC_ALL", "C.UTF-8");
    }
    c
}

/// Parses an optional string slice as `u64`, trimming whitespace; `None` if absent or invalid.
pub fn to_u64(s: Option<&str>) -> Option<u64> {
    s.and_then(|v| v.trim().parse().ok())
}

/// Minimal shell-like splitter for the "Parameters" field (quotes supported).
pub fn split_params(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut have = false;
    for ch in s.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            None => {
                if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                    have = true;
                } else if ch.is_whitespace() {
                    if have || !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                        have = false;
                    }
                } else {
                    cur.push(ch);
                }
            }
        }
    }
    if have || !cur.is_empty() {
        out.push(cur);
    }
    out
}

// ---------------------------------------------------------------------------------------------
// finding 7-Zip
// ---------------------------------------------------------------------------------------------
/// A located 7-Zip executable together with its version banner.
///
/// Create it with [`find_7z`]; it is cheap to clone and is passed to every job.
#[derive(Clone, Debug)]
pub struct SevenZip {
    /// Absolute (or PATH-resolved) path of the executable.
    pub exe: PathBuf,
    /// First line of 7-Zip's own banner, e.g. `7-Zip 24.08 (x64) : Copyright (c) …`.
    pub banner: String,
}
impl SevenZip {
    /// The version number from the banner as `(major, minor)`: `(26, 6)` for `7-Zip (z) 26.06`,
    /// `(16, 2)` for `7-Zip [64] 16.02`. `(0, 0)` if the banner has none.
    pub fn version(&self) -> (u32, u32) {
        parse_version(&self.banner)
    }
    /// The banner without the copyright part (`7-Zip 24.08 (x64)`), for the status line.
    pub fn short_banner(&self) -> String {
        match self.banner.find(" : Copyright") {
            Some(i) => self.banner[..i].trim().to_string(),
            None => self.banner.clone(),
        }
    }
}

/// Executable names tried in each folder, most preferred first (`7zz` before `7z` before `7za`).
fn candidates() -> Vec<&'static str> {
    if IS_WIN {
        vec!["7zz.exe", "7zzs.exe", "7z.exe", "7za.exe", "7zr.exe"]
    } else {
        vec!["7zz", "7zzs", "7z", "7za", "7zr"]
    }
}

/// Runs the program without arguments and returns the banner line, or `None` if it is not 7-Zip.
fn probe(path: &Path) -> Option<String> {
    let out = cmd_new(path).stdout(Stdio::piped()).stderr(Stdio::piped()).output().ok()?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let banner = text.lines().find(|l| l.contains("7-Zip")).map(|l| l.trim().to_string())?;
    // `-spd` (no wildcards in file names) exists since 7-Zip 9.33
    NO_WILDCARDS.store(parse_version(&banner) >= (9, 33), Ordering::Relaxed);
    // the native Linux/macOS 7-Zip (21.01 and later) reads a password from stdin, see `secure_args`
    PASSWORD_VIA_STDIN.store(cfg!(unix) && parse_version(&banner) >= (21, 0), Ordering::Relaxed);
    Some(banner)
}

/// Set when the password can be given on stdin instead of the command line (see [`secure_args`]).
static PASSWORD_VIA_STDIN: AtomicBool = AtomicBool::new(false);

/// Takes the password out of the argument list so it does not show up in the process list.
///
/// A `-p<password>` argument can be read by every user of the computer (`ps`, `/proc/<pid>/cmdline`).
/// 7-Zip asks for the password on stdin when no `-p` is given and one is needed, and the
/// update commands (`a`, `d`, `rn`, `u`) ask when a bare `-p` is given, so for those the argument
/// is replaced by `-p` and for the others it is removed. The returned password is to be written to
/// the stdin of the process by `feed_password`. Only names before `--` are looked at, so a file
/// called `-pxyz` stays what it is. Nothing changes (the argument stays) on Windows and for 7-Zip
/// versions that were not tested to read stdin, and for an empty password.
pub fn secure_args(args: &[String]) -> (Vec<String>, Option<String>) {
    if !PASSWORD_VIA_STDIN.load(Ordering::Relaxed) {
        return (args.to_vec(), None);
    }
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let Some(i) = args[..end].iter().position(|a| a.starts_with("-p") && a.len() > 2) else {
        return (args.to_vec(), None);
    };
    let pw = args[i][2..].to_string();
    let mut out = args.to_vec();
    if matches!(args.first().map(|s| s.as_str()), Some("a" | "d" | "rn" | "u")) {
        out[i] = "-p".to_string();
    } else {
        out.remove(i);
    }
    (out, Some(pw))
}

/// Starts a thread that writes `pw` (several times, for the verify and the second archive prompt)
/// to the stdin of `child` and then closes it. Does nothing if there is no password.
fn feed_password(child: &mut Child, pw: Option<String>) {
    let (Some(pw), Some(mut stdin)) = (pw, child.stdin.take()) else { return };
    std::thread::spawn(move || {
        use std::io::Write;
        for _ in 0..4 {
            if stdin.write_all(format!("{pw}\n").as_bytes()).is_err() {
                break;
            }
        }
    });
}

/// Set when the 7-Zip in use understands `-spd` (see [`spd_args`]); decided in `probe`.
static NO_WILDCARDS: AtomicBool = AtomicBool::new(false);

/// The `-spd` switch, or nothing for a 7-Zip that is too old to know it.
///
/// Names of archive items and of files to add are passed as they are, but 7-Zip would treat `*`
/// and `?` in them as wildcards: deleting `a*b.txt` also deleted `aXb.txt`, extracting `q?.txt`
/// also extracted `qZ.txt`, and renaming such a name failed with "Unsupported rename command".
/// With `-spd` every name means exactly that file or folder (a folder name includes its content).
pub fn spd_args() -> Vec<String> {
    if NO_WILDCARDS.load(Ordering::Relaxed) { vec!["-spd".to_string()] } else { vec![] }
}

/// Directory containing this program's own executable (symlinks resolved); `.` if unknown.
pub fn app_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::canonicalize(&p).ok().or(Some(p)))
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Minimal `PATH` search: first directory containing a regular file called `name`.
fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

/// Well known install locations per platform that are not necessarily on `PATH`
/// (`Program Files\7-Zip`, Homebrew, `/usr/lib/7zip` …).
fn known_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if IS_WIN {
        for k in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
            if let Some(d) = std::env::var_os(k) {
                v.push(PathBuf::from(d).join("7-Zip"));
            }
        }
    } else if IS_MAC {
        for d in ["/opt/homebrew/bin", "/usr/local/bin", "/Applications/7-Zip"] {
            v.push(PathBuf::from(d));
        }
    } else {
        for d in ["/usr/local/bin", "/usr/lib/7zip", "/usr/libexec/7zip"] {
            v.push(PathBuf::from(d));
        }
    }
    v
}

/// 1) U7Z_7Z env, 2) next to this program (and ./7zip), 3) PATH, 4) known install folders.
pub fn find_7z() -> Option<SevenZip> {
    if let Some(p) = std::env::var_os("U7Z_7Z") {
        let p = PathBuf::from(p);
        if let Some(b) = probe(&p) {
            return Some(SevenZip { exe: p, banner: b });
        }
    }
    let here = app_dir();
    let mut dirs = vec![here.clone(), here.join("7zip"), here.join("7-Zip")];
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd);
    }
    for name in candidates() {
        for d in &dirs {
            let p = d.join(name);
            if p.is_file() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if let Ok(md) = std::fs::metadata(&p) {
                        let mut perm = md.permissions();
                        if perm.mode() & 0o111 == 0 {
                            perm.set_mode(perm.mode() | 0o111);
                            let _ = std::fs::set_permissions(&p, perm);
                        }
                    }
                }
                if let Some(b) = probe(&p) {
                    return Some(SevenZip { exe: p, banner: b });
                }
            }
        }
    }
    for name in candidates() {
        if let Some(p) = which(name) {
            if let Some(b) = probe(&p) {
                return Some(SevenZip { exe: p, banner: b });
            }
        }
    }
    for d in known_dirs() {
        for name in candidates() {
            let p = d.join(name);
            if p.is_file() {
                if let Some(b) = probe(&p) {
                    return Some(SevenZip { exe: p, banner: b });
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// jobs
// ---------------------------------------------------------------------------------------------
/// A running (or finished) 7-Zip process with its reader threads.
///
/// The handle is cheap to poll from the UI thread: [`Job::snapshot`] never blocks on the child.
/// Dropping the handle does *not* kill the process; call [`Job::cancel`] for that.
///
/// ```text
/// let job = Job::start(&sz.exe, extract_args(&opts), JobOpts::default());
/// while !job.is_done() { let s = job.snapshot(); /* draw s.pct … */ }
/// ```
#[derive(Default, Clone)]
pub struct JobOpts {
    /// Total uncompressed bytes the job will process (enables speed, ETA and ratio).
    pub total: Option<u64>,
    /// Total packed bytes of the archive being read, if known.
    pub packed: Option<u64>,
    /// Number of files the job will process, shown as `n / total`.
    pub files_total: Option<u64>,
    /// Archive being written; its (or its `.tmp` / `.001`) growing size gives the compressed size.
    pub out: Option<PathBuf>,
    /// Parse the final "Archive size" summary line (used when creating archives).
    pub parse_sum: bool,
    /// Run on a pseudo terminal so 7-Zip prints live output (benchmark).
    pub use_pty: bool,
    /// Second command of a two-process pipeline: the first job's stdout feeds this one's stdin
    /// (used for `tar.gz`, `tar.bz2`, `tar.xz`).
    pub pipe: Option<Vec<String>>,
    /// Working directory of the 7-Zip process (relative paths in the arguments start there).
    pub cwd: Option<PathBuf>,
    /// Further commands run one after another once the first has succeeded (used to compress an
    /// edited `.tar` back into its `.tar.gz`).
    pub then: Vec<Vec<String>>,
}

/// Point-in-time view of a running [`Job`], produced by [`Job::snapshot`].
///
/// The GUI polls this every frame; it is a plain value so no locks are held while drawing.
#[derive(Clone, Default, Debug)]
pub struct Snapshot {
    /// Percentage 0–100 as printed by 7-Zip, `None` before the first progress line.
    pub pct: Option<u32>,
    /// File 7-Zip is currently working on.
    pub cur: String,
    /// Files processed so far, if 7-Zip reports it.
    pub files: Option<u64>,
    /// Copy of [`JobOpts::files_total`].
    pub files_total: Option<u64>,
    /// Elapsed seconds, not counting time spent paused.
    pub el: f64,
    /// Estimated remaining seconds, `None` while it cannot be estimated.
    pub rem: Option<f64>,
    /// Copy of [`JobOpts::total`].
    pub total: Option<u64>,
    /// Bytes processed so far (derived from `pct` and `total`).
    pub processed: Option<f64>,
    /// Bytes per second averaged over a sliding window of about eight seconds.
    pub speed: Option<f64>,
    /// Compressed size produced so far, measured from the output file.
    pub comp: Option<f64>,
    /// Compressed size divided by processed size, when both are known.
    pub ratio: Option<f64>,
    /// The process has exited.
    pub done: bool,
    /// Exit code once `done`; 0 success, 1 warning, 2 fatal, ≥ 7 usage/memory errors.
    pub rc: Option<i32>,
    /// The user asked to cancel.
    pub cancelled: bool,
    /// The process is currently suspended.
    pub paused: bool,
    /// The process runs at lowered priority.
    pub background: bool,
}

/// Mutable state shared between the reader threads and the UI thread (behind `Arc<Mutex<_>>`).
struct State {
    lines: Vec<String>,
    pct: Option<u32>,
    files: Option<u64>,
    cur: String,
    rc: Option<i32>,
    done: bool,
    cancelled: bool,
    paused: bool,
    background: bool,
    start: Instant,
    end: Option<Instant>,
    pause_at: Option<Instant>,
    paused_total: f64,
    samples: VecDeque<(f64, f64)>,
    total: Option<u64>,
    packed: Option<u64>,
    files_total: Option<u64>,
    out: Option<PathBuf>,
    parse_sum: bool,
    use_pty: bool,
}

impl State {
    /// Records a parsed progress line (percentage and optional file count) and the speed sample.
    fn set_progress(&mut self, pct: u32, files: Option<&str>) {
        self.pct = Some(pct.min(100));
        if let Some(f) = files.and_then(|f| f.parse::<u64>().ok()) {
            if f > 0 {
                self.files = Some(f);
            }
        }
    }
    /// Feeds one chunk of raw bytes: splits it into lines and updates the state for each.
    fn piece(&mut self, bytes: &[u8]) {
        let s = String::from_utf8_lossy(bytes);
        let line = CTRL_RE.replace_all(&s, "").trim_end().to_string();
        let text = line.trim();
        if text.is_empty() {
            return;
        }
        if let Some(m) = PROG_RE.captures(text) {
            let pct: u32 = m[1].parse().unwrap_or(0);
            self.set_progress(pct, m.get(2).map(|x| x.as_str()));
            if let Some(p) = m.get(4) {
                self.cur = p.as_str().to_string();
            }
            return;
        }
        if self.parse_sum {
            if let Some(m) = SUM_RE.captures(text) {
                self.files_total = m[1].parse().ok();
                self.total = m[2].parse().ok();
            }
        }
        if !self.use_pty {
            if let Some(m) = FILE_RE.captures(text) {
                self.cur = m[2].to_string();
                return;
            }
        }
        if self.lines.len() < 5000 {
            self.lines.push(line);
        }
    }
    /// Looks at an unfinished line so progress shows up before 7-Zip prints a newline.
    fn partial(&mut self, buf: &[u8]) {
        let s = String::from_utf8_lossy(buf);
        if let Some(m) = PART_RE.captures(&s) {
            let pct: u32 = m[1].parse().unwrap_or(0);
            self.set_progress(pct, m.get(2).map(|x| x.as_str()));
        }
    }
    /// Seconds since the job started, minus time spent paused.
    fn elapsed(&self) -> f64 {
        let now = self.end.unwrap_or_else(Instant::now);
        let paused_now = self.pause_at.map(|p| now.duration_since(p).as_secs_f64()).unwrap_or(0.0);
        (now.duration_since(self.start).as_secs_f64() - self.paused_total - paused_now).max(0.0)
    }
}

pub struct Job {
    st: Arc<Mutex<State>>,
    children: Arc<Mutex<Vec<Child>>>,
}

/// Reader thread body: reads `rd` to the end and passes the data to [`State::piece`].
///
/// Lines end at `\r`, `\n` or `\b` because 7-Zip redraws its progress line with carriage returns
/// and backspaces. `plain` marks stderr (no progress parsing, text only).
fn feed(st: &Arc<Mutex<State>>, mut rd: impl Read, plain: bool) {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 65536];
    loop {
        let n = match rd.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        buf.extend_from_slice(&chunk[..n]);
        let mut start = 0usize;
        let mut pieces: Vec<(usize, usize)> = Vec::new();
        for (i, b) in buf.iter().enumerate() {
            if *b == b'\r' || *b == b'\n' || *b == 8 {
                if i > start {
                    pieces.push((start, i));
                }
                start = i + 1;
            }
        }
        let mut s = st.lock().unwrap();
        for (a, b) in &pieces {
            if plain {
                let t = String::from_utf8_lossy(&buf[*a..*b]);
                let t = CTRL_RE.replace_all(&t, "").trim_end().to_string();
                if !t.trim().is_empty() && s.lines.len() < 5000 {
                    s.lines.push(t);
                }
            } else {
                s.piece(&buf[*a..*b]);
            }
        }
        let rest = buf[start..].to_vec();
        if !plain {
            s.partial(&rest);
        }
        drop(s);
        buf = rest;
    }
    if !buf.is_empty() {
        let mut s = st.lock().unwrap();
        if plain {
            let t = String::from_utf8_lossy(&buf);
            let t = CTRL_RE.replace_all(&t, "").trim_end().to_string();
            if !t.trim().is_empty() && s.lines.len() < 5000 {
                s.lines.push(t);
            }
        } else {
            s.piece(&buf);
        }
    }
}

/// Opens a pseudo terminal pair (Unix): the master as a [`std::fs::File`] plus two duplicated slave
/// handles for the child's stdout and stderr.
#[cfg(unix)]
fn open_pty() -> Option<(std::fs::File, std::process::Stdio, std::process::Stdio)> {
    use std::os::fd::FromRawFd;
    let mut master: libc::c_int = 0;
    let mut slave: libc::c_int = 0;
    let rc = unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) };
    if rc != 0 {
        return None;
    }
    let s2 = unsafe { libc::dup(slave) };
    unsafe {
        Some((
            std::fs::File::from_raw_fd(master),
            Stdio::from(std::fs::File::from_raw_fd(slave)),
            Stdio::from(std::fs::File::from_raw_fd(s2)),
        ))
    }
}

impl Job {
    /// Spawns `exe` with `args` and starts the reader threads. Never fails: a spawn error is stored and
    /// shows up as a finished job with a non-zero exit code and the message in [`Job::text`].
    pub fn start(exe: &Path, args: Vec<String>, o: JobOpts) -> Job {
        let st = Arc::new(Mutex::new(State {
            lines: Vec::new(),
            pct: None,
            files: None,
            cur: String::new(),
            rc: None,
            done: false,
            cancelled: false,
            paused: false,
            background: false,
            start: Instant::now(),
            end: None,
            pause_at: None,
            paused_total: 0.0,
            samples: VecDeque::new(),
            total: o.total,
            packed: o.packed,
            files_total: o.files_total,
            out: o.out.clone(),
            parse_sum: o.parse_sum,
            use_pty: o.use_pty && !IS_WIN,
        }));
        let children = Arc::new(Mutex::new(Vec::<Child>::new()));
        let job = Job { st: st.clone(), children: children.clone() };
        let exe = exe.to_path_buf();
        std::thread::spawn(move || run_job(exe, args, o, st, children));
        job
    }

    /// Stops the job: `SIGTERM` on Unix, kill on Windows. A paused process is resumed first so it can die.
    pub fn cancel(&self) {
        {
            let mut s = self.st.lock().unwrap();
            s.cancelled = true;
        }
        if self.st.lock().unwrap().paused {
            self.set_paused(false);
        }
        for c in self.children.lock().unwrap().iter_mut() {
            if matches!(c.try_wait(), Ok(None)) {
                #[cfg(unix)]
                unsafe {
                    libc::kill(c.id() as i32, libc::SIGTERM);
                }
                #[cfg(not(unix))]
                {
                    let _ = c.kill();
                }
            }
        }
    }

    /// Suspends (`true`) or resumes (`false`) the process; returns whether the request was applied.
    pub fn set_paused(&self, on: bool) -> bool {
        let mut kids = self.children.lock().unwrap();
        let mut s = self.st.lock().unwrap();
        if s.done {
            return false;
        }
        if on == s.paused {
            return true;
        }
        for c in kids.iter_mut() {
            if !matches!(c.try_wait(), Ok(None)) {
                continue;
            }
            #[cfg(unix)]
            unsafe {
                libc::kill(c.id() as i32, if on { libc::SIGSTOP } else { libc::SIGCONT });
            }
            #[cfg(windows)]
            winapi::suspend(&*c, on);
        }
        if on {
            s.paused = true;
            s.pause_at = Some(Instant::now());
        } else {
            if let Some(p) = s.pause_at.take() {
                s.paused_total += p.elapsed().as_secs_f64();
            }
            s.paused = false;
        }
        true
    }

    /// Windows' "Background" button: lowers the priority of the 7-Zip process.
    pub fn set_background(&self, on: bool) -> bool {
        let mut kids = self.children.lock().unwrap();
        let mut ok = true;
        for c in kids.iter_mut() {
            if !matches!(c.try_wait(), Ok(None)) {
                continue;
            }
            #[cfg(windows)]
            {
                ok = winapi::priority(&*c, on) && ok;
            }
            #[cfg(unix)]
            {
                let pid = c.id();
                let tids: Vec<u32> = std::fs::read_dir(format!("/proc/{pid}/task"))
                    .map(|d| d.filter_map(|e| e.ok()).filter_map(|e| e.file_name().to_string_lossy().parse().ok()).collect())
                    .unwrap_or_else(|_| vec![pid]);
                for tid in tids {
                    let r = unsafe { libc::setpriority(libc::PRIO_PROCESS as _, tid as _, if on { 10 } else { 0 }) };
                    if r != 0 {
                        ok = false;
                    }
                }
            }
        }
        let mut s = self.st.lock().unwrap();
        s.background = (ok && on) || (!ok && !on);
        ok
    }

    /// `true` once the process has exited and its output has been read.
    pub fn is_done(&self) -> bool {
        self.st.lock().unwrap().done
    }
    /// All output lines collected so far (control characters removed).
    pub fn lines(&self) -> Vec<String> {
        self.st.lock().unwrap().lines.clone()
    }
    /// All output joined with newlines.
    pub fn text(&self) -> String {
        self.st.lock().unwrap().lines.join("\n")
    }
    /// Exit code, or `None` while running.
    pub fn rc(&self) -> Option<i32> {
        self.st.lock().unwrap().rc
    }

    /// Computes a [`Snapshot`]: speed over the last ~8 s, ETA, processed bytes and compressed size
    /// (read from the growing output file when [`JobOpts::out`] is set).
    pub fn snapshot(&self) -> Snapshot {
        let mut s = self.st.lock().unwrap();
        let done = s.done;
        let el = s.elapsed();
        let mut pct = s.pct;
        if done && matches!(s.rc, Some(0) | Some(1)) && !s.cancelled && s.total.is_some() {
            pct = Some(100);
        }
        let total = s.total;
        let processed = match (total, pct) {
            (Some(t), Some(p)) => Some(t as f64 * p as f64 / 100.0),
            _ => None,
        };
        let mut speed = None;
        if let Some(pr) = processed {
            let changed = s.samples.back().map(|x| x.1 != pr).unwrap_or(true);
            if changed {
                s.samples.push_back((el, pr));
            }
            while s.samples.len() > 1 && el - s.samples[1].0 >= 8.0 {
                s.samples.pop_front();
            }
            let first = *s.samples.front().unwrap();
            if el - first.0 >= 1.0 {
                speed = Some(((pr - first.1) / (el - first.0)).max(0.0));
            } else if el > 0.3 {
                speed = Some(pr / el);
            }
        }
        let rem = match (speed, total, processed) {
            (Some(sp), Some(t), Some(pr)) if sp > 0.0 => Some(((t as f64 - pr) / sp).max(0.0)),
            _ => None,
        };
        let mut comp = None;
        if let Some(out) = &s.out {
            let mut best: Option<u64> = None;
            let mut name1 = out.clone().into_os_string();
            name1.push(".tmp");
            let mut name2 = out.clone().into_os_string();
            name2.push(".001");
            for p in [out.clone(), PathBuf::from(name1), PathBuf::from(name2)] {
                if let Ok(md) = std::fs::metadata(&p) {
                    best = Some(best.map_or(md.len(), |b| b.max(md.len())));
                }
            }
            comp = best.map(|b| b as f64);
        } else if let (Some(pk), Some(p)) = (s.packed, pct) {
            comp = Some(pk as f64 * p as f64 / 100.0);
        }
        let ratio = match (comp, processed) {
            (Some(c), Some(p)) if p > 0.0 => Some(c / p * 100.0),
            _ => None,
        };
        Snapshot {
            pct,
            cur: s.cur.clone(),
            files: s.files,
            files_total: s.files_total,
            el,
            rem,
            total,
            processed,
            speed,
            comp,
            ratio,
            done,
            rc: if done { s.rc } else { None },
            cancelled: s.cancelled,
            paused: s.paused,
            background: s.background,
        }
    }
}

/// Marks the job finished with exit code `rc`.
fn finish(st: &Arc<Mutex<State>>, rc: i32) {
    let mut s = st.lock().unwrap();
    s.rc = Some(rc);
    s.end = Some(Instant::now());
    s.done = true;
}

/// Marks the job finished with exit code −1 because the process could not be started; `msg` is the OS error.
fn fail_start(st: &Arc<Mutex<State>>, msg: String) {
    st.lock().unwrap().lines.push(msg);
    finish(st, -1);
}

/// Body of the supervisor thread: runs the first command and then every command of
/// `JobOpts::then`, one after the other, as one job. The next command only starts if the previous
/// one ended with exit code 0 or 1 (warning) and the job was not cancelled; the exit code of the
/// job is that of the last command that ran.
fn run_job(exe: PathBuf, args: Vec<String>, o: JobOpts, st: Arc<Mutex<State>>, children: Arc<Mutex<Vec<Child>>>) {
    let mut steps = vec![args];
    steps.extend(o.then.iter().cloned());
    let n = steps.len();
    for (i, a) in steps.into_iter().enumerate() {
        children.lock().unwrap().clear();
        let pipe = if i == 0 { o.pipe.clone() } else { None };
        let Some(rc) = run_step(&exe, a, pipe, o.cwd.as_deref(), &st, &children) else { return };
        let cancelled = st.lock().unwrap().cancelled;
        if i + 1 == n || rc > 1 || cancelled {
            finish(&st, rc);
            return;
        }
    }
}

/// Runs one 7-Zip command (or a two process pipeline) to its end and returns its exit code;
/// `None` if it could not be started (the job is then already finished with that error).
///
/// *Pipe mode* (`pipe` set) starts two processes connected by a pipe. *Pty mode* runs on a
/// pseudo terminal. Otherwise stdout/stderr are plain pipes. After the process exits the readers get a
/// short grace period (3 s) to drain remaining output before the step is declared finished.
fn run_step(exe: &Path, args: Vec<String>, pipe: Option<Vec<String>>, cwd: Option<&Path>, st: &Arc<Mutex<State>>, children: &Arc<Mutex<Vec<Child>>>) -> Option<i32> {
    let mut readers: Vec<std::thread::JoinHandle<()>> = Vec::new();
    let mut master_file: Option<std::fs::File> = None;
    if let Some(pipe_args) = pipe {
        let mut c1 = cmd_new(exe);
        if let Some(d) = cwd {
            c1.current_dir(d);
        }
        c1.args(&args).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut p1 = match c1.spawn() {
            Ok(p) => p,
            Err(e) => {
                fail_start(st, e.to_string());
                return None;
            }
        };
        let p1_out = p1.stdout.take().unwrap();
        let p1_err = p1.stderr.take().unwrap();
        let mut c2 = cmd_new(exe);
        c2.args(&pipe_args).stdin(Stdio::from(p1_out)).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut p2 = match c2.spawn() {
            Ok(p) => p,
            Err(e) => {
                let _ = p1.kill();
                fail_start(st, e.to_string());
                return None;
            }
        };
        let p2_out = p2.stdout.take().unwrap();
        let p2_err = p2.stderr.take().unwrap();
        {
            let mut k = children.lock().unwrap();
            k.push(p1);
            k.push(p2);
        }
        let s1 = st.clone();
        readers.push(std::thread::spawn(move || feed(&s1, p1_err, false)));
        let s2 = st.clone();
        readers.push(std::thread::spawn(move || feed(&s2, p2_out, true)));
        let s3 = st.clone();
        readers.push(std::thread::spawn(move || feed(&s3, p2_err, true)));
    } else {
        let mut c = cmd_new(exe);
        if let Some(d) = cwd {
            c.current_dir(d);
        }
        let (args, pw) = secure_args(&args);
        c.args(&args);
        if pw.is_some() {
            c.stdin(Stdio::piped());
        }
        #[cfg(unix)]
        let pty = if st.lock().unwrap().use_pty { open_pty() } else { None };
        #[cfg(not(unix))]
        let pty: Option<(std::fs::File, Stdio, Stdio)> = None;
        if let Some((m, so, se)) = pty {
            c.stdout(so).stderr(se);
            master_file = Some(m);
        } else {
            c.stdout(Stdio::piped()).stderr(Stdio::piped());
        }
        let mut child = match c.spawn() {
            Ok(p) => p,
            Err(e) => {
                fail_start(st, e.to_string());
                return None;
            }
        };
        drop(c); // closes our copies of the pty slave
        feed_password(&mut child, pw);
        if let Some(m) = master_file.take() {
            let s1 = st.clone();
            readers.push(std::thread::spawn(move || feed(&s1, m, false)));
        } else {
            let out = child.stdout.take().unwrap();
            let err = child.stderr.take().unwrap();
            let s1 = st.clone();
            readers.push(std::thread::spawn(move || feed(&s1, out, false)));
            let s2 = st.clone();
            readers.push(std::thread::spawn(move || feed(&s2, err, false)));
        }
        children.lock().unwrap().push(child);
    }
    // wait for all processes
    let mut rc = 0;
    loop {
        let mut running = false;
        {
            let mut kids = children.lock().unwrap();
            for c in kids.iter_mut() {
                match c.try_wait() {
                    Ok(None) => running = true,
                    Ok(Some(status)) => rc = rc.max(status.code().unwrap_or(-1)),
                    Err(_) => {}
                }
            }
        }
        if !running {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    // recompute rc (try_wait result consumed above only when it returned Some once; do it robustly)
    {
        let mut kids = children.lock().unwrap();
        for c in kids.iter_mut() {
            if let Ok(Some(status)) = c.try_wait() {
                rc = rc.max(status.code().unwrap_or(-1));
            }
        }
    }
    // a pty master only reaches EOF when the slave closes; give readers a moment, never hang
    let deadline = Instant::now() + Duration::from_secs(3);
    for r in readers {
        while !r.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if r.is_finished() {
            let _ = r.join();
        }
    }
    Some(rc)
}

/// Tiny hand-written bindings for the few Windows calls needed (no extra crate).
#[cfg(windows)]
mod winapi {
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtSuspendProcess(h: isize) -> i32;
        fn NtResumeProcess(h: isize) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetPriorityClass(h: isize, class: u32) -> i32;
    }
    /// Suspends or resumes every thread of a process via `NtSuspendProcess` / `NtResumeProcess`.
    pub fn suspend(c: &Child, on: bool) {
        let h = c.as_raw_handle() as isize;
        unsafe {
            if on {
                NtSuspendProcess(h);
            } else {
                NtResumeProcess(h);
            }
        }
    }
    /// Sets the process priority class (`low` = below normal); returns success.
    pub fn priority(c: &Child, low: bool) -> bool {
        unsafe { SetPriorityClass(c.as_raw_handle() as isize, if low { 0x4000 } else { 0x20 }) != 0 }
    }
}

/// Runs 7-Zip to completion and returns (exit code, combined text). Used for quick commands.
pub fn run_capture(exe: &Path, args: &[String]) -> (i32, String) {
    let (args, pw) = secure_args(args);
    let mut c = cmd_new(exe);
    c.args(&args).stdout(Stdio::piped()).stderr(Stdio::piped());
    if pw.is_some() {
        c.stdin(Stdio::piped());
    }
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => return (-1, e.to_string()),
    };
    feed_password(&mut child, pw);
    match child.wait_with_output() {
        Ok(o) => {
            let mut t = String::from_utf8_lossy(&o.stdout).to_string();
            t.push_str(&String::from_utf8_lossy(&o.stderr));
            (o.status.code().unwrap_or(-1), t)
        }
        Err(e) => (-1, e.to_string()),
    }
}

// ---------------------------------------------------------------------------------------------
// archive listing
// ---------------------------------------------------------------------------------------------
/// One file or folder inside an archive, as shown in the archive browser.
#[derive(Clone, Debug, Default)]
pub struct Entry {
    /// Path as 7-Zip prints it (native separators).
    pub path: String,
    /// Path normalised to `/` separators; this is what the tree and `-i!` filters use.
    pub key: String,
    /// Folder entry.
    pub dir: bool,
    /// Unpacked size in bytes.
    pub size: Option<u64>,
    /// Packed size in bytes (absent in solid archives).
    pub packed: Option<u64>,
    /// Modification time, `YYYY-MM-DD HH:MM:SS`.
    pub modified: String,
    /// Attribute string from 7-Zip (`D`, `A`, `-rw-r--r--` …).
    pub attr: String,
    /// The item is encrypted.
    pub enc: bool,
    /// CRC of the contents as printed by 7-Zip (hex), empty if the format has none.
    pub crc: String,
    /// Compression method(s) of the item (`LZMA2:24`, `Deflate`, `Copy` …).
    pub method: String,
    /// Creation time, `YYYY-MM-DD HH:MM:SS`, empty if not stored.
    pub created: String,
    /// Last access time, `YYYY-MM-DD HH:MM:SS`, empty if not stored.
    pub accessed: String,
    /// Comment stored with the item.
    pub comment: String,
    /// Operating system that created the item (`Unix`, `FAT` …).
    pub host_os: String,
}

/// Result of [`list_archive`]: all entries plus archive level information.
#[derive(Clone, Debug, Default)]
pub struct ArchiveData {
    /// Every file and folder.
    pub entries: Vec<Entry>,
    /// Size of the archive file on disk.
    pub file_size: Option<u64>,
    /// Archive properties (`Type`, `Method`, `Solid` …) in the order 7-Zip prints them.
    pub props: Vec<(String, String)>,
}

/// Why [`list_archive`] failed.
pub enum OpenError {
    /// A password is required; `wrong` is `true` if one was supplied and rejected.
    NeedPassword { wrong: bool },
    /// Any other failure; carries the last lines of 7-Zip's output.
    Failed(String),
}

/// Parses the machine friendly `l -slt` listing into one map per entry (`Path`, `Size`, `Folder` …).
///
/// Only the block after the `----------` separator is read. `default_name` is used as the path of
/// single-file formats (gzip …) whose entry has no name.
pub fn parse_slt(text: &str, default_name: &str) -> Vec<std::collections::HashMap<String, String>> {
    let mut entries = Vec::new();
    let mut cur: std::collections::HashMap<String, String> = Default::default();
    let mut in_entries = false;
    let flush = |cur: &mut std::collections::HashMap<String, String>, entries: &mut Vec<_>| {
        if !cur.is_empty() && !cur.contains_key("Path") && !default_name.is_empty() {
            cur.insert("Path".into(), default_name.to_string());
        }
        if cur.contains_key("Path") {
            entries.push(cur.clone());
        }
        cur.clear();
    };
    for line in text.lines() {
        if !in_entries {
            if line.trim() == "----------" {
                in_entries = true;
            }
            continue;
        }
        if line.trim().is_empty() {
            flush(&mut cur, &mut entries);
            continue;
        }
        if let Some((k, v)) = line.split_once(" = ") {
            cur.insert(k.trim().to_string(), v.to_string());
        }
    }
    flush(&mut cur, &mut entries);
    entries
}

/// Parses the archive property block (the `--` section of `l -slt`) into ordered key/value pairs.
pub fn parse_props(text: &str) -> Vec<(String, String)> {
    let mut props = Vec::new();
    let mut started = false;
    for line in text.lines() {
        if line.trim() == "--" {
            started = true;
            continue;
        }
        if started {
            if line.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(" = ") {
                props.push((k.trim().to_string(), v.to_string()));
            }
        }
    }
    props
}

/// Lists an archive with `7z l -slt`.
///
/// # Errors
///
/// [`OpenError::NeedPassword`] for encrypted headers or a wrong password, [`OpenError::Failed`] with
/// the tail of the output otherwise.
pub fn list_archive(sz: &SevenZip, path: &Path, pw: &str) -> Result<ArchiveData, OpenError> {
    let mut args: Vec<String> = vec!["l".into(), "-slt".into()];
    if !pw.is_empty() {
        args.push(format!("-p{pw}"));
    }
    args.push("--".into());
    args.push(path.to_string_lossy().to_string());
    let (rc, text) = run_capture(&sz.exe, &args);
    if rc >= 2 || rc < 0 {
        let low = text.to_lowercase();
        if low.contains("password") || low.contains("encrypted") {
            return Err(OpenError::NeedPassword { wrong: !pw.is_empty() });
        }
        let tail: Vec<&str> = text.trim().lines().collect();
        let tail = tail[tail.len().saturating_sub(8)..].join("\n");
        return Err(OpenError::Failed(if tail.is_empty() { "?".into() } else { tail }));
    }
    let base = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let dflt = Path::new(&base).file_stem().map(|s| s.to_string_lossy().to_string()).filter(|s| !s.is_empty()).unwrap_or(base.clone());
    let mut entries = Vec::new();
    for e in parse_slt(&text, &dflt) {
        let p = e.get("Path").cloned().unwrap_or_default();
        let attr = e.get("Attributes").cloned().unwrap_or_default();
        entries.push(Entry {
            key: if IS_WIN { p.replace('\\', "/") } else { p.clone() },
            path: p,
            dir: e.get("Folder").map(|s| s == "+").unwrap_or(false) || attr.starts_with('D'),
            size: to_u64(e.get("Size").map(|s| s.as_str())),
            packed: to_u64(e.get("Packed Size").map(|s| s.as_str())),
            modified: e.get("Modified").map(|s| s.chars().take(19).collect()).unwrap_or_default(),
            attr,
            enc: e.get("Encrypted").map(|s| s == "+").unwrap_or(false),
            crc: e.get("CRC").cloned().unwrap_or_default(),
            method: e.get("Method").cloned().unwrap_or_default(),
            created: e.get("Created").map(|s| s.chars().take(19).collect()).unwrap_or_default(),
            accessed: e.get("Accessed").map(|s| s.chars().take(19).collect()).unwrap_or_default(),
            comment: e.get("Comment").cloned().unwrap_or_default(),
            host_os: e.get("Host OS").cloned().unwrap_or_default(),
        });
    }
    Ok(ArchiveData { entries, file_size: std::fs::metadata(path).ok().map(|m| m.len()), props: parse_props(&text) })
}

// ---------------------------------------------------------------------------------------------
// extract / test / hash command builders
// ---------------------------------------------------------------------------------------------
/// `-p<password>` switch, or nothing for an empty password.
fn pw_args(pw: &str) -> Vec<String> {
    if pw.is_empty() { vec![] } else { vec![format!("-p{pw}")] }
}

/// Everything needed to build an extraction command; consumed by [`extract_args`].
pub struct ExtractOpts {
    /// Archive to read.
    pub archive: PathBuf,
    /// Destination folder (`-o`).
    pub dest: PathBuf,
    /// Password, empty for none.
    pub password: String,
    /// `true` = `x` (full paths), `false` = `e` (flat).
    pub keep_paths: bool,
    /// Overwrite mode: `aoa` overwrite, `aos` skip, `aou` rename new, `aot` rename existing.
    pub mode: String, // aoa | aos | aou | aot
    /// Selected entries as `(path, is_dir)`; empty extracts everything.
    pub items: Vec<(String, bool)>,
}

/// Turns selected entries into positional 7-Zip arguments; a folder also yields `folder/*`
/// so its content is included.
pub fn item_args(items: &[(String, bool)]) -> Vec<String> {
    let sep = if IS_WIN { "\\" } else { "/" };
    let mut out = Vec::new();
    for (p, d) in items {
        if p.is_empty() {
            continue;
        }
        out.push(p.clone());
        if *d {
            out.push(format!("{}{}*", p.trim_end_matches(['/', '\\']), sep));
        }
    }
    out
}

impl ExtractOpts {
    /// 7-Zip replaces a `*` in the `-o` folder with the name of the archive (`w*ild.zip` would be
    /// extracted to `ww*ildild`) and there is no way to write a literal one. For such a
    /// destination the job is run *in* the folder and given `-o.`: this is the working
    /// folder for [`JobOpts::cwd`] (created here), `None` when the plain `-o<dest>` is fine.
    pub fn cwd(&self) -> Option<PathBuf> {
        if !self.dest.to_string_lossy().contains('*') {
            return None;
        }
        let _ = std::fs::create_dir_all(&self.dest);
        Some(self.dest.clone())
    }
}

/// Builds the `x`/`e` command line: destination, overwrite mode, password, progress and per-file output.
///
/// If [`ExtractOpts::cwd`] is `Some`, the job has to be started with it as its working folder.
pub fn extract_args(o: &ExtractOpts) -> Vec<String> {
    let mode = if ["aoa", "aos", "aou", "aot"].contains(&o.mode.as_str()) { o.mode.as_str() } else { "aoa" };
    let star = o.dest.to_string_lossy().contains('*');
    // the archive is looked up from the destination folder then
    let archive = if star { std::path::absolute(&o.archive).unwrap_or_else(|_| o.archive.clone()) } else { o.archive.clone() };
    let mut a: Vec<String> = vec![
        if o.keep_paths { "x".into() } else { "e".into() },
        if star { "-o.".to_string() } else { format!("-o{}", o.dest.to_string_lossy()) },
        "-y".into(),
        format!("-{mode}"),
        "-bsp1".into(),
        "-bb1".into(),
    ];
    a.extend(spd_args());
    a.extend(pw_args(&o.password));
    a.push("--".into());
    a.push(archive.to_string_lossy().to_string());
    a.extend(item_args(&o.items));
    a
}

/// Builds the `t` (test integrity) command line.
pub fn test_args(archive: &Path, pw: &str, items: &[(String, bool)]) -> Vec<String> {
    let mut a: Vec<String> = vec!["t".into(), "-bsp1".into(), "-bb1".into()];
    a.extend(spd_args());
    a.extend(pw_args(pw));
    a.push("--".into());
    a.push(archive.to_string_lossy().to_string());
    a.extend(item_args(items));
    a
}

/// The totals 7-Zip prints at the end of `t` (`Folders:`, `Files:`, `Size:`, `Compressed:`).
#[derive(Default, Clone, Debug, PartialEq)]
pub struct TestSummary {
    /// Number of folders tested.
    pub folders: Option<u64>,
    /// Number of files tested.
    pub files: Option<u64>,
    /// Unpacked size of the tested files.
    pub size: Option<u64>,
    /// Packed size (`Compressed:`).
    pub packed: Option<u64>,
}

/// Reads the closing totals of a test run out of 7-Zip's output.
pub fn parse_test_summary(text: &str) -> TestSummary {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^(Folders|Files|Size|Compressed):\s+(\d+)\s*$").unwrap());
    let mut s = TestSummary::default();
    for m in RE.captures_iter(text) {
        let v = m[2].parse().ok();
        match &m[1] {
            "Folders" => s.folders = v,
            "Files" => s.files = v,
            "Size" => s.size = v,
            _ => s.packed = v,
        }
    }
    s
}

/// A size with binary units the way 7-Zip's dialogs write it: `12 MiB`, `1.5 KiB`, `930 B`.
pub fn fmt_iec_short(n: u64) -> String {
    let mut v = n as f64;
    let mut unit = "B";
    for u in ["KiB", "MiB", "GiB", "TiB"] {
        if v < 1024.0 {
            break;
        }
        v /= 1024.0;
        unit = u;
    }
    if unit == "B" { format!("{n} B") } else if v < 10.0 { format!("{v:.1} {unit}") } else { format!("{} {unit}", v.round() as u64) }
}

/// Formats a size the way 7-Zip's own dialogs do: `12753039 bytes : 12 MiB`.
pub fn fmt_bytes_iec(n: u64) -> String {
    format!("{n} bytes : {}", fmt_iec_short(n))
}

/// Builds a CRC/checksum command for the *contents* of an archive (`t -scrc…`), optionally limited to `items`.
pub fn hash_archive_args(archive: &Path, pw: &str, items: &[(String, bool)]) -> Vec<String> {
    let mut a: Vec<String> = vec!["t".into(), "-scrc*".into(), "-bsp1".into(), "-bb1".into()];
    a.extend(spd_args());
    a.extend(pw_args(pw));
    a.push("--".into());
    a.push(archive.to_string_lossy().to_string());
    a.extend(item_args(items));
    a
}

/// Builds the `h -scrc…` command that checksums ordinary files.
pub fn hash_files_args(paths: &[PathBuf]) -> Vec<String> {
    let mut a: Vec<String> = vec!["h".into(), "-scrc*".into(), "-bsp1".into()];
    a.extend(spd_args());
    a.push("--".into());
    a.extend(paths.iter().map(|p| p.to_string_lossy().to_string()));
    a
}

/// Builds a command extracting the single entry `path` into the temporary folder `tmp`.
///
/// Used to give a dragged-out archive item a real file before the drag starts.
pub fn fetch_args(archive: &Path, pw: &str, tmp: &Path, path: &str) -> Vec<String> {
    let mut a: Vec<String> = vec!["e".into(), format!("-o{}", tmp.to_string_lossy()), "-y".into(), "-aoa".into(), "-bsp1".into()];
    a.extend(spd_args());
    a.extend(pw_args(pw));
    a.push("--".into());
    a.push(archive.to_string_lossy().to_string());
    a.push(path.to_string());
    a
}

/// Builds the `d` (delete) command that removes `items` from an existing archive.
///
/// `items` are archive paths (`Entry::path`). A folder name removes the folder and everything
/// below it, so no wildcard is needed. 7-Zip rewrites the archive, which can take a while for a
/// big solid archive.
pub fn delete_args(archive: &Path, pw: &str, items: &[String]) -> Vec<String> {
    let mut a: Vec<String> = vec!["d".into(), "-bsp1".into(), "-bb1".into()];
    a.extend(spd_args());
    a.extend(pw_args(pw));
    a.push("--".into());
    a.push(archive.to_string_lossy().to_string());
    a.extend(items.iter().cloned());
    a
}

/// Builds the `rn` (rename) command; `pairs` are `(old path, new path)` inside the archive.
///
/// 7-Zip renames exactly the paths it is given, so renaming a folder needs one pair for the
/// folder and one for every item below it; [`rename_pairs`] produces them.
pub fn rename_args(archive: &Path, pw: &str, pairs: &[(String, String)]) -> Vec<String> {
    let mut a: Vec<String> = vec!["rn".into(), "-bsp1".into()];
    a.extend(spd_args());
    a.extend(pw_args(pw));
    a.push("--".into());
    a.push(archive.to_string_lossy().to_string());
    for (o, n) in pairs {
        a.push(o.clone());
        a.push(n.clone());
    }
    a
}

/// All `(old, new)` path pairs needed to rename the item with normalised key `old_key` to
/// `new_key`: the item itself plus, for a folder, everything below it.
///
/// `entries` is the listing of the archive; the returned paths use the separators 7-Zip reported
/// (backslashes on Windows archives). The result is empty if nothing matches.
pub fn rename_pairs(entries: &[Entry], old_key: &str, new_key: &str) -> Vec<(String, String)> {
    let prefix = format!("{old_key}/");
    let mut v = Vec::new();
    for e in entries {
        if e.key == old_key || e.key.starts_with(&prefix) {
            let tail = &e.key[old_key.len()..];
            let mut new = format!("{new_key}{tail}");
            if e.path.contains('\\') {
                new = new.replace('/', "\\");
            }
            v.push((e.path.clone(), new));
        }
    }
    v
}

/// Builds the `a` command that adds `paths` (files and folders) to an existing archive.
///
/// The format and its settings are taken from the archive itself, so this is the quick way to
/// add files; the full dialog ([`prepare_create`]) is for choosing options. Files are stored at
/// the top level of the archive.
pub fn add_args(archive: &Path, pw: &str, paths: &[PathBuf]) -> Vec<String> {
    let mut a: Vec<String> = vec!["a".into(), "-bsp1".into(), "-bb1".into()];
    a.extend(spd_args());
    a.extend(pw_args(pw));
    a.push("--".into());
    a.push(archive.to_string_lossy().to_string());
    a.extend(paths.iter().map(|p| p.to_string_lossy().to_string()));
    a
}

/// A temporary folder that is deleted (with everything in it) when the value is dropped, whatever
/// the outcome of the job it belongs to.
pub struct TempDirGuard(pub PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Creates a new, empty temporary folder with a name nobody could have guessed in advance and
/// access for the current user only (`0700` on Unix). `kind` is `""`, `"drag-"`, `"stage-"` or
/// `"nest-"`, so the name has the form [`sweep_stale_temp`] recognises. The folder is created with
/// `create_dir` (never `create_dir_all`), so a folder or link that somebody else planted in the
/// shared temp folder under the same name is an error and the next name is tried instead.
pub fn private_temp_dir(kind: &str) -> std::io::Result<PathBuf> {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut last = None;
    for _ in 0..64 {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
        let n = nanos.wrapping_add(COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let dir = std::env::temp_dir().join(format!("u7z-{kind}{}-{n}", std::process::id()));
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        match b.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no temp folder")))
}

/// Whether a file of this name could run code when the system opens it (programs, scripts,
/// shortcuts, installers, desktop entries). Such files are never opened directly after extraction.
pub fn is_risky_file(name: &str) -> bool {
    // Windows ignores trailing dots and spaces in a name
    let n = name.to_lowercase();
    let n = n.trim_end_matches([' ', '.']);
    const EXTS: &[&str] = &[
        "exe", "com", "bat", "cmd", "scr", "msi", "msp", "ps1", "psm1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "lnk", "pif", "reg", "hta", "cpl", "jar", "desktop", "appimage", "sh", "bash",
        "run", "scf", "url", "dll", "gadget", "inf", "app", "command", "workflow", "action", "terminal",
    ];
    n.rsplit_once('.').is_some_and(|(_, e)| EXTS.contains(&e))
}

/// Whether `name` is usable as the name of one file inside a chosen folder: not empty, not `.` or
/// `..`, no path separator and no control character (so it can never leave the folder).
pub fn valid_file_name(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty() && n != "." && n != ".." && !n.chars().any(|c| c == '/' || c == '\\' || c.is_control())
}

/// Removes the temporary folders (`u7z-nest-`, `u7z-stage-`, `u7z-drag-`, `u7z-<pid>-`) that an
/// earlier run left behind because it was killed or crashed. Returns how many were removed.
///
/// A folder belongs to the process whose number is in its name. It is stale when that is not this
/// process and, where `/proc` shows it (Linux), no such process runs and nothing was written to the
/// folder for 10 minutes (a different pid namespace sharing the temp folder must not fool this), or
/// everywhere when it has not been touched for a day. Links inside are removed, never followed.
pub fn sweep_stale_temp() -> usize {
    sweep_stale_in(&std::env::temp_dir(), std::process::id(), Duration::from_secs(86_400), Duration::from_secs(600))
}

fn sweep_stale_in(root: &Path, own: u32, max_age: Duration, proc_age: Duration) -> usize {
    let Ok(rd) = std::fs::read_dir(root) else { return 0 };
    let re = Regex::new(r"^u7z-(?:(?:nest|stage|drag)-)?(\d+)-\d+$").unwrap();
    let mut n = 0;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(pid) = re.captures(&name).and_then(|c| c[1].parse::<u32>().ok()) else { continue };
        if pid == own {
            continue;
        }
        let Ok(md) = e.path().symlink_metadata() else { continue };
        if !md.is_dir() {
            continue;
        }
        let age = md.modified().ok().and_then(|m| m.elapsed().ok()).unwrap_or_default();
        let gone = cfg!(target_os = "linux") && !Path::new(&format!("/proc/{pid}")).exists();
        if (gone && age >= proc_age) || age >= max_age {
            if std::fs::remove_dir_all(e.path()).is_ok() {
                n += 1;
            }
        }
    }
    n
}

/// Copies a file or a whole folder (used where a link cannot be made).
fn copy_any(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            copy_any(&e.path(), &to.join(e.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(from, to).map(|_| ())
    }
}

/// Prepares adding `paths` *into a folder of an archive*.
///
/// 7-Zip stores files under the path they have relative to its working directory, so the files
/// are made to appear in a temporary folder at `<stage>/<dest>/<name>` (symbolic links, which
/// 7-Zip follows; where links are not allowed, for example on Windows without the privilege, a
/// copy). Returns the stage folder, to be used as [`JobOpts::cwd`] and deleted afterwards
/// ([`TempDirGuard`]), and the first component of `dest`, which is the argument for [`add_args`].
/// `dest` uses `/` and must not be empty (an empty destination needs no staging). Files with the same
/// name get a number (`a (2).txt`) so none of them is lost.
pub fn stage_for_add(dest: &str, paths: &[PathBuf]) -> std::io::Result<(PathBuf, PathBuf)> {
    // the folder name comes from the archive: never let it leave the stage folder
    if dest.split('/').any(|c| c == ".." || c.contains('\\') && cfg!(windows) || c.contains(':') && cfg!(windows)) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "unsafe folder name"));
    }
    let stage = private_temp_dir("stage-")?;
    let target = dest.split('/').filter(|s| !s.is_empty()).fold(stage.clone(), |p, c| p.join(c));
    std::fs::create_dir_all(&target)?;
    for p in paths {
        let Some(name) = p.file_name() else { continue };
        let mut link = target.join(name);
        // two dropped files with the same name (from different folders): the later one gets "name (2).ext"
        if link.symlink_metadata().is_ok() {
            let full = name.to_string_lossy().to_string();
            let (stem, ext) = match Path::new(&full).extension().filter(|_| !p.is_dir()) {
                Some(e) => (full[..full.len() - e.len() - 1].to_string(), format!(".{}", e.to_string_lossy())),
                None => (full.clone(), String::new()),
            };
            link = (2..).map(|n| target.join(format!("{stem} ({n}){ext}"))).find(|l| l.symlink_metadata().is_err()).unwrap();
        }
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(p, &link);
        #[cfg(windows)]
        let made = if p.is_dir() { std::os::windows::fs::symlink_dir(p, &link) } else { std::os::windows::fs::symlink_file(p, &link) };
        #[cfg(not(any(unix, windows)))]
        let made: std::io::Result<()> = Err(std::io::ErrorKind::Unsupported.into());
        if made.is_err() {
            copy_any(p, &link)?;
        }
    }
    let first = dest.split('/').find(|s| !s.is_empty()).unwrap_or("");
    Ok((stage, PathBuf::from(first)))
}

/// Moves `from` over `to` (rename, or copy then rename when the two are on different disks),
/// keeping the permissions of the file that is replaced.
pub fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    let perms = std::fs::metadata(to).map(|m| m.permissions()).ok();
    if std::fs::rename(from, to).is_err() {
        let part = to.with_extension("u7z-part");
        std::fs::copy(from, &part)?;
        std::fs::rename(&part, to)?;
        let _ = std::fs::remove_file(from);
    }
    if let Some(p) = perms {
        let _ = std::fs::set_permissions(to, p);
    }
    Ok(())
}

/// What [`unwrap_tar`] found: the listing of the inner tar, its temporary file, the guard of the
/// temporary folder and the 7-Zip type (`gzip`, `bzip2`, `xz`) of the outer compression.
pub type Unwrapped = (ArchiveData, PathBuf, TempDirGuard, &'static str);

/// For `.tar.gz`, `.tar.bz2`, `.tar.xz` (and `.tgz` …): unpacks the single `.tar` inside to a
/// temporary folder and lists *that*, which is what people want to see (this is also what the
/// 7-Zip File Manager does).
///
/// `data` is the listing of the outer archive. Returns `None`, and the caller keeps showing the
/// outer archive, if it is not a gzip/bzip2/xz file containing one tar, or if unpacking fails.
pub fn unwrap_tar(sz: &SevenZip, outer: &Path, pw: &str, data: &ArchiveData) -> Option<Unwrapped> {
    let ty = data.props.iter().find(|(k, _)| k == "Type")?.1.to_lowercase();
    let kind: &'static str = match ty.as_str() {
        "gzip" => "gzip",
        "bzip2" => "bzip2",
        "xz" => "xz",
        _ => return None,
    };
    if data.entries.len() != 1 || data.entries[0].dir {
        return None;
    }
    let ext = outer.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if !(data.entries[0].key.to_lowercase().ends_with(".tar") || ["tgz", "tbz2", "tbz", "txz"].contains(&ext.as_str())) {
        return None;
    }
    let dir = private_temp_dir("nest-").ok()?;
    let guard = TempDirGuard(dir.clone());
    let mut args: Vec<String> = vec!["e".into(), "-y".into(), format!("-o{}", dir.to_string_lossy())];
    args.extend(pw_args(pw));
    args.push("--".into());
    args.push(outer.to_string_lossy().to_string());
    let (rc, _) = run_capture(&sz.exe, &args);
    if rc > 1 {
        return None;
    }
    let inner = std::fs::read_dir(&dir).ok()?.filter_map(|e| e.ok()).map(|e| e.path()).find(|p| p.is_file())?;
    let inner_data = list_archive(sz, &inner, "").ok()?;
    let inner_ty = inner_data.props.iter().find(|(k, _)| k == "Type").map(|x| x.1.to_lowercase()).unwrap_or_default();
    if inner_ty != "tar" {
        return None;
    }
    Some((inner_data, inner, guard, kind))
}

/// Builds the command that compresses `tar` into the new file `out` with the outer format `kind`
/// (`gzip`, `bzip2`, `xz`).
pub fn recompress_args(kind: &str, out: &Path, tar: &Path) -> Vec<String> {
    vec!["a".into(), format!("-t{kind}"), "-y".into(), "-bsp1".into(), "--".into(), out.to_string_lossy().to_string(), tar.to_string_lossy().to_string()]
}

/// Builds the benchmark command (`b <passes> -mmt=<threads> -md<dict_log>`): `passes` passes with one
/// dictionary of 2^`dict_log` bytes, like the 7-Zip benchmark window. 7-Zip 24 and newer still
/// prints the smaller sizes below it in every pass (see [`BenchData::keep_dict`]).
pub fn bench_args(threads: u32, dict_log: u32, passes: u32) -> Vec<String> {
    vec!["b".into(), format!("-mmt={threads}"), format!("-md{dict_log}"), passes.to_string()]
}

/// Splits Unix seconds into UTC `(year, month, day, hour, minute, second)`.
fn civil_utc(s: i64) -> (i64, i64, i64, i64, i64, i64) {
    let (days, rem) = (s.div_euclid(86_400), s.rem_euclid(86_400));
    // civil date from days since 1970-01-01 (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, rem / 3600, (rem / 60) % 60, rem % 60)
}

/// The current UTC time as `YYYYMMDD-HHMMSS`, for suggested file names.
pub fn file_stamp() -> String {
    let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let (y, m, d, hh, mm, ss) = civil_utc(s);
    format!("{y:04}{m:02}{d:02}-{hh:02}{mm:02}{ss:02}")
}

/// A file time as `YYYY-MM-DD HH:MM:SS` in the local time zone (UTC where the platform
/// gives no easy way to find the zone).
pub fn fmt_local_time(t: std::time::SystemTime) -> String {
    let secs = match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    };
    #[cfg(unix)]
    {
        let tt = secs as libc::time_t;
        // SAFETY: `tm` is plain data that `localtime_r` fills in; `tt` outlives the call.
        let tm = unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            if libc::localtime_r(&tt, &mut tm).is_null() { None } else { Some(tm) }
        };
        if let Some(tm) = tm {
            return format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec);
        }
    }
    let (y, m, d, hh, mm, ss) = civil_utc(secs);
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
}

/// The permissions of a file as `-rw-r--r-- (0644)` on Unix, `read only` / `read and write` elsewhere.
pub fn file_perms(md: &std::fs::Metadata) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let m = md.permissions().mode();
        let mut s = String::from(if md.is_dir() { "d" } else { "-" });
        for sh in [6, 3, 0] {
            let b = (m >> sh) & 7;
            s.push(if b & 4 != 0 { 'r' } else { '-' });
            s.push(if b & 2 != 0 { 'w' } else { '-' });
            s.push(if b & 1 != 0 { 'x' } else { '-' });
        }
        format!("{s} ({:04o})", m & 0o7777)
    }
    #[cfg(not(unix))]
    {
        if md.permissions().readonly() { "read only".to_string() } else { "read and write".to_string() }
    }
}

/// What the files of an archive have in common, shown in the properties window.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct ContentStats {
    /// Compression methods in use, without parameters, in order of first appearance.
    pub methods: Vec<String>,
    /// Number of encrypted files.
    pub encrypted: u64,
    /// Oldest and newest modification time of the files.
    pub oldest: String,
    /// Newest modification time.
    pub newest: String,
    /// Name and size of the largest file.
    pub largest: Option<(String, u64)>,
    /// Systems the files were created on (`Unix`, `FAT` …).
    pub hosts: Vec<String>,
    /// Number of files that carry a comment.
    pub comments: u64,
}

/// Collects the [`ContentStats`] of a listing (folders are left out).
pub fn content_stats(entries: &[Entry]) -> ContentStats {
    let mut s = ContentStats::default();
    for e in entries.iter().filter(|e| !e.dir) {
        for m in e.method.split_whitespace() {
            let m = m.split(':').next().unwrap_or(m).to_string();
            if !m.is_empty() && !s.methods.contains(&m) {
                s.methods.push(m);
            }
        }
        if e.enc {
            s.encrypted += 1;
        }
        if !e.modified.is_empty() {
            if s.oldest.is_empty() || e.modified < s.oldest {
                s.oldest = e.modified.clone();
            }
            if e.modified > s.newest {
                s.newest = e.modified.clone();
            }
        }
        if let Some(z) = e.size {
            if s.largest.as_ref().is_none_or(|(_, b)| z > *b) {
                s.largest = Some((e.path.clone(), z));
            }
        }
        if !e.host_os.is_empty() && !s.hosts.contains(&e.host_os) {
            s.hosts.push(e.host_os.clone());
        }
        if !e.comment.is_empty() {
            s.comments += 1;
        }
    }
    s
}

// ---------------------------------------------------------------------------------------------
// hash result parsing
// ---------------------------------------------------------------------------------------------
/// One line of the checksum summary table: algorithm name and the data / names digests.
#[derive(Default, Clone, Debug)]
pub struct HashRow {
    /// Algorithm name (`CRC32`, `SHA256` …).
    pub name: String,
    /// Digest of the file contents.
    pub data: Option<String>,
    /// Digest of contents plus file names.
    pub names: Option<String>,
}
/// Digests of one individual file.
#[derive(Default, Clone, Debug)]
pub struct HashItem {
    /// File name or path.
    pub name: String,
    /// Size in bytes.
    pub size: Option<u64>,
    /// `(algorithm, hex digest)` pairs.
    pub hashes: Vec<(String, String)>,
}
/// Parsed output of a checksum command; see [`parse_hash`].
#[derive(Default, Clone, Debug)]
pub struct HashResult {
    /// Total size of all files.
    pub size: Option<u64>,
    /// Number of files.
    pub files: Option<u64>,
    /// Summary rows.
    pub rows: Vec<HashRow>,
    /// Per-file digests.
    pub items: Vec<HashItem>,
}

/// Parses the text printed by `h` / `t -scrc…` into a [`HashResult`].
pub fn parse_hash(text: &str) -> HashResult {
    let lines: Vec<&str> = text.lines().collect();
    let mut res = HashResult::default();
    let size_re = Regex::new(r"^Size:\s+(\d+)$").unwrap();
    let files_re = Regex::new(r"^Files:\s+(\d+)$").unwrap();
    for ln in &lines {
        let s = ln.trim();
        if let Some(m) = size_re.captures(s) {
            res.size = m[1].parse().ok();
            continue;
        }
        if let Some(m) = files_re.captures(s) {
            res.files = m[1].parse().ok();
            continue;
        }
        if let Some(m) = HASH_RE.captures(s) {
            let (name, kind, val) = (m[1].to_string(), m[2].to_string(), m[3].to_string());
            let idx = match res.rows.iter().position(|r| r.name == name) {
                Some(i) => i,
                None => {
                    res.rows.push(HashRow { name: name.clone(), ..Default::default() });
                    res.rows.len() - 1
                }
            };
            if kind.ends_with("names") {
                res.rows[idx].names = Some(val);
            } else {
                res.rows[idx].data = Some(val);
            }
        }
    }
    let hexrow = Regex::new(r"^[0-9A-Fa-f]{8}").unwrap();
    for i in 1..lines.len() {
        if RULE_RE.is_match(lines[i]) && lines[i - 1].contains("Name") && lines[i - 1].contains("Size") {
            let rule = lines[i];
            let mut spans: Vec<(usize, usize)> = Vec::new();
            let bytes = rule.as_bytes();
            let mut k = 0;
            while k < bytes.len() {
                if bytes[k] == b'-' {
                    let st = k;
                    while k < bytes.len() && bytes[k] == b'-' {
                        k += 1;
                    }
                    spans.push((st, k));
                } else {
                    k += 1;
                }
            }
            if spans.len() < 2 {
                break;
            }
            let head = lines[i - 1];
            let slice = |s: &str, a: usize, b: usize| -> String {
                let a = a.min(s.len());
                let b = b.min(s.len());
                s.get(a..b).unwrap_or("").trim().to_string()
            };
            let heads: Vec<String> = spans[..spans.len() - 1].iter().map(|(a, b)| slice(head, *a, *b)).collect();
            let mut j = i + 1;
            while j < lines.len() && !lines[j].trim().is_empty() && !RULE_RE.is_match(lines[j]) {
                let row = lines[j];
                if !hexrow.is_match(row) {
                    j += 1;
                    continue;
                }
                let mut size = None;
                let mut hashes = Vec::new();
                for (idx, (a, b)) in spans[..spans.len() - 1].iter().enumerate() {
                    let v = slice(row, *a, *b);
                    if heads[idx] == "Size" {
                        size = v.parse().ok();
                    } else {
                        hashes.push((heads[idx].clone(), v));
                    }
                }
                let name = row.get(spans[spans.len() - 1].0..).unwrap_or("").trim().to_string();
                res.items.push(HashItem { name, size, hashes });
                j += 1;
            }
            break;
        }
    }
    res
}

// ---------------------------------------------------------------------------------------------
// creating archives
// ---------------------------------------------------------------------------------------------
/// All settings of the "Add to archive" dialog; consumed by [`prepare_create`].
///
/// String fields use the same vocabulary as the dialog's drop-down lists, so the struct can be
/// filled directly from the UI and from saved settings.
#[derive(Clone, Debug)]
pub struct CreateOpts {
    /// Files and folders to add.
    pub sources: Vec<PathBuf>,
    /// Output file name (extension is fixed up automatically).
    pub out: String,
    /// Format key, see [`FORMATS`].
    pub fmt: String,
    /// Compression level (one of the `LEVELS`).
    pub level: u32,
    /// Compression method, see [`methods_for`]; ignored if invalid for the format.
    pub method: String,
    /// Dictionary size such as `64m`; empty for the default.
    pub dict: String,
    /// Word size / fast bytes; `0` for the default.
    pub word: u32,
    /// Solid block size (7z only), see [`SOLID_OPTIONS`]; empty for the default.
    pub solid: String,
    /// CPU threads; `0` lets 7-Zip decide.
    pub threads: u32,
    /// Memory limit as a percentage of RAM (1–100); `0` for none.
    pub memuse: u32,
    /// Split into volumes, e.g. `100m` or `700m,1g`; empty for a single file.
    pub volume: String,
    /// Extra 7-Zip switches typed by the user; every token must start with `-`.
    pub params: String,
    /// What to do with an existing archive: add, update, fresh or sync.
    pub update: String, // add | update | fresh | sync
    /// Stored paths: relative, full (`-spf`) or absolute (`-spf2`).
    pub pathmode: String, // rel | full | abs
    /// Create a self-extracting archive (7z only).
    pub sfx: bool,
    /// Delete the source files after successful archiving.
    pub sdel: bool,
    /// Also read files opened by other programs (Windows `-ssw`).
    pub shared: bool,
    /// Encryption method for zip: `AES256` or `ZipCrypto`.
    pub enc_method: String, // AES256 | ZipCrypto
    /// Password; only 7z and zip support encryption.
    pub password: String,
    /// Also encrypt file names (7z only).
    pub enc_names: bool,
    /// Decision for an existing output file: empty = ask, `add`, or `overwrite`.
    pub if_exists: String, // "" | add | overwrite
}
/// Defaults of a fresh dialog: 7z, level 5, LZMA2, relative paths, nothing encrypted.
impl Default for CreateOpts {
    fn default() -> Self {
        CreateOpts {
            sources: vec![],
            out: String::new(),
            fmt: "7z".into(),
            level: 5,
            method: String::new(),
            dict: String::new(),
            word: 0,
            solid: String::new(),
            threads: 0,
            memuse: 0,
            volume: String::new(),
            params: String::new(),
            update: "add".into(),
            pathmode: "rel".into(),
            sfx: false,
            sdel: false,
            shared: false,
            enc_method: "AES256".into(),
            password: String::new(),
            enc_names: false,
            if_exists: String::new(),
        }
    }
}

/// Builds the compression switches (`-m0`, `-mx`, `-md`, `-mfb`, `-mmt`, `-ms` …) for archive type `t`.
///
/// An option that is not valid for the format or method is silently left out so a stale value from
/// another format can never produce an invalid command line.
fn comp_switches(t: &str, fmt_key: &str, o: &CreateOpts) -> Vec<String> {
    let mut a = Vec::new();
    let allowed = methods_for(if t == "7z" || t == "zip" { t } else { fmt_key });
    let allowed: &[&str] = if allowed.is_empty() { methods_for(t) } else { allowed };
    let m = o.method.as_str();
    let eff: &str = if allowed.contains(&m) {
        m
    } else {
        match t {
            "7z" | "xz" => "LZMA2",
            "zip" | "gzip" => "Deflate",
            "bzip2" => "BZip2",
            _ => "",
        }
    };
    if allowed.contains(&m) && t == "7z" {
        a.push(format!("-m0={m}"));
    } else if allowed.contains(&m) && t == "zip" {
        a.push(format!("-mm={m}"));
    }
    if t != "tar" && t != "wim" {
        a.push(format!("-mx={}", if LEVELS.contains(&o.level) { o.level } else { 5 }));
    }
    let d = o.dict.as_str();
    let size_ok = !d.is_empty() && d.len() <= 6 && d[..d.len() - 1].chars().all(|c| c.is_ascii_digit()) && d.chars().last().map(|c| "kKmMgG".contains(c) || c.is_ascii_digit()).unwrap_or(false);
    if size_ok {
        if eff == "PPMd" {
            a.push(format!("-mmem={d}"));
        } else if ["LZMA2", "LZMA", "BZip2"].contains(&eff) {
            a.push(format!("-md={d}"));
        }
    }
    if o.word > 0 {
        match eff {
            "PPMd" => a.push(format!("-mo={}", o.word.clamp(2, 32))),
            "LZMA2" | "LZMA" => a.push(format!("-mfb={}", o.word.clamp(5, 273))),
            "Deflate" | "Deflate64" => a.push(format!("-mfb={}", o.word.clamp(3, 258))),
            _ => {}
        }
    }
    if t != "tar" && t != "wim" {
        if o.threads > 0 {
            a.push(format!("-mmt={}", o.threads.min(256)));
        }
        if (1..=100).contains(&o.memuse) {
            a.push(format!("-mmemuse=p{}", o.memuse));
        }
    }
    if t == "7z" && !o.solid.is_empty() && SOLID_OPTIONS.contains(&o.solid.as_str()) {
        a.push(format!("-ms={}", o.solid));
    }
    a
}

/// Extensions recognised (and replaced) when the user edits the output name; longest first.
pub const ALL_EXTS: &[&str] = &[".tar.gz", ".tar.bz2", ".tar.xz", ".7z", ".zip", ".tar", ".gz", ".bz2", ".xz", ".wim", ".exe", ".sfx"];

/// Removes a known archive extension (case-insensitive) from `name`; unchanged if there is none.
pub fn strip_known_ext(name: &str) -> String {
    let low = name.to_lowercase();
    for e in ALL_EXTS {
        if low.ends_with(e) {
            return name[..name.len() - e.len()].to_string();
        }
    }
    name.to_string()
}

/// Extension of the output file for a format (`.exe` / `.sfx` for self-extracting 7z).
pub fn out_ext(fmt: &str, sfx: bool) -> &'static str {
    if fmt == "7z" && sfx {
        return if IS_WIN { ".exe" } else { ".sfx" };
    }
    fmt_spec(fmt).map(|f| f.ext).unwrap_or(".7z")
}

/// Result of [`prepare_create`].
pub enum Prepared {
    /// The output already exists and the user must decide. `noadd` is `true` when the format
    /// cannot be updated (so only *overwrite* is offered).
    Exists { noadd: bool, out: PathBuf },
    /// Everything is checked; the plan can be executed.
    Ready(Box<Plan>),
}
/// A fully prepared create command.
pub struct Plan {
    /// Arguments for the (first) 7-Zip process.
    pub args: Vec<String>,
    /// Job options, including the optional second process of a `tar.*` pipeline.
    pub opts: JobOpts,
    /// Archive that will be written.
    pub out: PathBuf,
    /// File to open afterwards (`out`, or the `.001` part of a volume set).
    pub open: PathBuf,
}

/// Makes `p` absolute relative to the working directory (no symlink resolution).
fn abs_path(p: &str) -> PathBuf {
    let pb = PathBuf::from(p);
    if pb.is_absolute() { pb } else { std::env::current_dir().map(|d| d.join(&pb)).unwrap_or(pb) }
}

/// Validates [`CreateOpts`] and builds the command line.
///
/// Checks, in order: sources exist, format is known, single-file formats get exactly one file, an
/// output name and folder are valid, encryption is allowed for the format, the update mode and
/// volume size make sense and every extra parameter looks like a switch. If the output file exists
/// and no decision was made yet, [`Prepared::Exists`] is returned instead of a plan.
///
/// `tar.*` formats become a two process pipeline: `7z a -ttar -so` feeding `7z a -t<gzip|bzip2|xz> -si`.
///
/// # Errors
///
/// An [`Err`] whose code names the failed check (`E_NO_SOURCES`, `E_NOT_FOUND`, `E_OUT_DIR`, `E_NO_ENC` …).
pub fn prepare_create(_exe: &Path, o: &CreateOpts) -> Result<Prepared, Err> {
    let sources: Vec<&PathBuf> = o.sources.iter().filter(|s| !s.as_os_str().is_empty()).collect();
    if sources.is_empty() {
        return Err(err("E_NO_SOURCES"));
    }
    for s in &sources {
        if !s.exists() {
            return Err(err_arg("E_NOT_FOUND", s.to_string_lossy()));
        }
    }
    let spec = fmt_spec(&o.fmt).ok_or_else(|| err("E_BAD_FORMAT"))?;
    let t = spec.t;
    if spec.single && (sources.len() != 1 || !sources[0].is_file()) {
        return Err(err_arg("E_SINGLE_FILE", o.fmt.clone()));
    }
    let out_s = o.out.trim();
    if out_s.is_empty() {
        return Err(err("E_OUT_EMPTY"));
    }
    let ext = out_ext(&o.fmt, o.sfx);
    let mut out = out_s.to_string();
    if !out.to_lowercase().ends_with(ext) {
        let stripped = strip_known_ext(&out);
        out = if stripped.len() != out.len() { stripped } else { out };
        out.push_str(ext);
    }
    let out = abs_path(&out);
    if !out.parent().map(|p| p.is_dir()).unwrap_or(false) {
        return Err(err_arg("E_OUT_DIR", out.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default()));
    }
    let pw = o.password.as_str();
    if !pw.is_empty() && o.fmt != "7z" && o.fmt != "zip" {
        return Err(err("E_NO_ENC"));
    }
    if o.fmt == "zip" && !pw.is_ascii() {
        return Err(err("E_ZIP_ASCII"));
    }
    if o.sdel && spec.tar {
        return Err(err("E_BAD_REQUEST"));
    }
    let updatable = UPDATABLE.contains(&t) && !spec.tar;
    let upd_sw = match o.update.as_str() {
        "update" => Some("-up1q1r2x2y2z1w2"),
        "fresh" => Some("-up1q1r0x2y2z1w2"),
        "sync" => Some("-up1q0r2x2y2z1w2"),
        _ => None,
    };
    if out.exists() {
        let mut action = o.if_exists.as_str();
        if upd_sw.is_some() && updatable {
            action = "add";
        }
        if !updatable {
            if action != "overwrite" {
                return Ok(Prepared::Exists { noadd: true, out });
            }
        } else if action != "add" && action != "overwrite" {
            return Ok(Prepared::Exists { noadd: false, out });
        }
        if action == "overwrite" {
            if let Err(e) = std::fs::remove_file(&out) {
                return Err(err_arg("E_RM_FAIL", e.to_string()));
            }
        }
    }
    let mut extra: Vec<String> = spd_args();
    match o.pathmode.as_str() {
        "full" => extra.push("-spf".into()),
        "abs" => extra.push("-spf2".into()),
        _ => {}
    }
    let vol: String = o.volume.trim().replace(' ', "");
    if !vol.is_empty() {
        static VOL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d{1,12}[bBkKmMgG]?(,\d{1,12}[bBkKmMgG]?)*$").unwrap());
        if !VOL_RE.is_match(&vol) || !["7z", "zip", "tar"].contains(&t) || spec.tar {
            return Err(err("E_BAD_REQUEST"));
        }
    }
    let mut user: Vec<String> = Vec::new();
    for tok in split_params(&o.params) {
        if !tok.starts_with('-') {
            return Err(err_arg("E_PARAMS", tok));
        }
        user.push(tok);
    }
    let src_s: Vec<String> = sources.iter().map(|s| s.to_string_lossy().to_string()).collect();
    let out_s = out.to_string_lossy().to_string();

    if spec.tar {
        let base = out.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let inner = Regex::new(r"(?i)\.(gz|bz2|xz)$").unwrap().replace(&base, "").to_string();
        let mut c1: Vec<String> = ["a", "-ttar", "-so", "-bsp2", "-bso2", "-bse2", "-bb1"].iter().map(|s| s.to_string()).collect();
        c1.extend(extra);
        c1.push("--".into());
        c1.push("pipe.tar".into());
        c1.extend(src_s);
        let mut c2: Vec<String> = vec!["a".into(), format!("-t{t}"), format!("-si{inner}"), "-bso0".into(), "-bsp0".into(), "-bse2".into()];
        c2.extend(comp_switches(t, &o.fmt, o));
        c2.extend(user);
        c2.push("--".into());
        c2.push(out_s);
        return Ok(Prepared::Ready(Box::new(Plan {
            args: c1,
            opts: JobOpts { out: Some(out.clone()), parse_sum: true, pipe: Some(c2), ..Default::default() },
            open: out.clone(),
            out,
        })));
    }
    let mut cmd: Vec<String> = vec!["a".into(), format!("-t{t}"), "-bsp1".into(), "-bb1".into()];
    cmd.extend(comp_switches(t, &o.fmt, o));
    cmd.extend(extra);
    if updatable {
        if let Some(sw) = upd_sw {
            cmd.push(sw.into());
        }
    }
    if !vol.is_empty() {
        cmd.push(format!("-v{vol}"));
    }
    if !pw.is_empty() {
        cmd.push(format!("-p{pw}"));
        if t == "zip" {
            cmd.push(format!("-mem={}", if o.enc_method == "ZipCrypto" { "ZipCrypto" } else { "AES256" }));
        }
        if t == "7z" && o.enc_names {
            cmd.push("-mhe=on".into());
        }
    }
    if t == "7z" && o.sfx {
        cmd.push("-sfx".into());
    }
    if o.sdel {
        cmd.push("-sdel".into());
    }
    if o.shared && IS_WIN {
        cmd.push("-ssw".into());
    }
    cmd.extend(user);
    cmd.push("--".into());
    cmd.push(out_s.clone());
    cmd.extend(src_s);
    let open = if vol.is_empty() { out.clone() } else { PathBuf::from(format!("{out_s}.001")) };
    Ok(Prepared::Ready(Box::new(Plan {
        args: cmd,
        opts: JobOpts { out: Some(out.clone()), parse_sum: true, ..Default::default() },
        out,
        open,
    })))
}

// ---------------------------------------------------------------------------------------------
// system info + benchmark parsing
// ---------------------------------------------------------------------------------------------
/// Basic facts about the computer, shown in the benchmark window.
#[derive(Default, Clone, Debug)]
pub struct SysInfo {
    /// CPU model name.
    pub cpu: String,
    /// Logical CPU count.
    pub threads: u32,
    /// Installed RAM in MiB, if it could be determined.
    pub ram_mb: Option<u64>,
    /// Operating system and kernel version.
    pub os: String,
    /// CPU architecture in 7-Zip's naming (`x64`, `arm64` …).
    pub arch: String,
}

/// Collects [`SysInfo`] from `/proc` (Linux), `sysctl` (macOS) or the Win32 API (Windows).
pub fn sysinfo() -> SysInfo {
    let mut s = SysInfo { threads: std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1), ..Default::default() };
    s.arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "arm" => "arm",
        "x86" => "x86",
        o => o,
    }
    .to_string();
    #[cfg(target_os = "linux")]
    {
        if let Ok(t) = std::fs::read_to_string("/proc/cpuinfo") {
            s.cpu = t.lines().find(|l| l.starts_with("model name")).and_then(|l| l.split_once(':')).map(|x| x.1.trim().to_string()).unwrap_or_default();
        }
        if let Ok(t) = std::fs::read_to_string("/proc/meminfo") {
            s.ram_mb = t.lines().find(|l| l.starts_with("MemTotal")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok()).map(|kb| kb / 1024);
        }
        if let Ok(t) = std::fs::read_to_string("/proc/sys/kernel/osrelease") {
            s.os = format!("Linux {}", t.trim());
        }
    }
    #[cfg(target_os = "macos")]
    {
        let sc = |k: &str| Command::new("sysctl").args(["-n", k]).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        s.cpu = sc("machdep.cpu.brand_string");
        s.ram_mb = sc("hw.memsize").parse::<u64>().ok().map(|b| b / 1048576);
        s.os = format!("macOS {}", sc("kern.osrelease"));
    }
    #[cfg(windows)]
    {
        s.cpu = std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default();
        s.os = "Windows".into();
        #[repr(C)]
        struct MemStatus {
            len: u32,
            load: u32,
            total_phys: u64,
            avail_phys: u64,
            total_page: u64,
            avail_page: u64,
            total_virt: u64,
            avail_virt: u64,
            avail_ext: u64,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GlobalMemoryStatusEx(m: *mut MemStatus) -> i32;
        }
        let mut m = MemStatus { len: std::mem::size_of::<MemStatus>() as u32, load: 0, total_phys: 0, avail_phys: 0, total_page: 0, avail_page: 0, total_virt: 0, avail_virt: 0, avail_ext: 0 };
        if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 {
            s.ram_mb = Some(m.total_phys / 1048576);
        }
    }
    s
}

/// One row of the benchmark table (one dictionary size).
#[derive(Default, Clone, Debug)]
pub struct BenchRow {
    /// Dictionary size exponent (the number before the colon in 7-Zip's output).
    pub dict: u32,
    /// Compression columns: speed KiB/s, usage %, R/U MIPS, rating MIPS.
    pub c: [u64; 4],
    /// Decompression columns, same meaning as `c`.
    pub d: [u64; 4],
}
/// Parsed benchmark output; see [`parse_bench`].
#[derive(Default, Clone, Debug)]
pub struct BenchData {
    /// One row per dictionary size.
    pub rows: Vec<BenchRow>,
    /// Average compression and decompression columns.
    pub avr: Option<([u64; 4], [u64; 4])>,
    /// Total line: usage %, R/U, rating.
    pub tot: Option<[u64; 3]>,
    /// Raw "CPU Freq" lines.
    pub freq: Vec<String>,
    /// RAM used by the benchmark in MB.
    pub ram_use: Option<u64>,
    /// RAM size reported by 7-Zip in MB.
    pub ram_total: Option<u64>,
}

impl BenchData {
    /// Keeps only the rows of the dictionary size `log` (and, once 7-Zip has printed its
    /// averages, recomputes `avr` and `tot` from those rows). 7-Zip 24 and newer runs every size
    /// from a minimum up to the one asked for in each pass (`-md24`: 22, 23 and 24), so one
    /// pass is several rows and only the last of them is the size the user chose. Output with
    /// one size per pass, or without any row of that size, is left as it is.
    pub fn keep_dict(&mut self, log: u32) {
        let only: Vec<BenchRow> = self.rows.iter().filter(|r| r.dict == log).cloned().collect();
        if only.is_empty() || only.len() == self.rows.len() {
            return;
        }
        self.rows = only;
        if self.avr.is_some() {
            let n = self.rows.len() as u64;
            let mean = |f: &dyn Fn(&BenchRow) -> [u64; 4]| -> [u64; 4] { std::array::from_fn(|i| self.rows.iter().map(|r| f(r)[i]).sum::<u64>() / n) };
            let (c, d) = (mean(&|r| r.c), mean(&|r| r.d));
            self.avr = Some((c, d));
            self.tot = Some([(c[1] + d[1]) / 2, (c[2] + d[2]) / 2, (c[3] + d[3]) / 2]);
        }
    }
}

/// Parses the lines of `7z b` into [`BenchData`]; unknown lines are ignored.
pub fn parse_bench(lines: &[String]) -> BenchData {
    static ROW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d+):\s+(\d+)\s+(\d+)\s+(\d+)\s+(\d+)\s+\|\s+(\d+)\s+(\d+)\s+(\d+)\s+(\d+)\s*$").unwrap());
    static AVR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Avr:\s+(\d+)\s+(\d+)\s+(\d+)\s+(\d+)\s+\|\s+(\d+)\s+(\d+)\s+(\d+)\s+(\d+)").unwrap());
    static TOT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Tot:\s+(\d+)\s+(\d+)\s+(\d+)").unwrap());
    static RAMS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"RAM size:\s+(\d+) MB").unwrap());
    static RAMU: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"RAM usage:\s+(\d+) MB").unwrap());
    let mut d = BenchData::default();
    let n = |m: &regex::Captures, i: usize| m[i].parse::<u64>().unwrap_or(0);
    for ln in lines {
        if let Some(m) = RAMS.captures(ln) {
            d.ram_total = m[1].parse().ok();
        } else if let Some(m) = RAMU.captures(ln) {
            d.ram_use = m[1].parse().ok();
        } else if ln.contains("CPU Freq") {
            d.freq.push(ln.trim().to_string());
        } else if let Some(m) = ROW.captures(ln) {
            d.rows.push(BenchRow { dict: m[1].parse().unwrap_or(0), c: [n(&m, 2), n(&m, 3), n(&m, 4), n(&m, 5)], d: [n(&m, 6), n(&m, 7), n(&m, 8), n(&m, 9)] });
        } else if let Some(m) = AVR.captures(ln) {
            d.avr = Some(([n(&m, 1), n(&m, 2), n(&m, 3), n(&m, 4)], [n(&m, 5), n(&m, 6), n(&m, 7), n(&m, 8)]));
        } else if let Some(m) = TOT.captures(ln) {
            d.tot = Some([n(&m, 1), n(&m, 2), n(&m, 3)]);
        }
    }
    d
}

// ---------------------------------------------------------------------------------------------
// formatting helpers shared by the GUI
// ---------------------------------------------------------------------------------------------
/// Formats a byte count with binary units (`1.5 MB`; exact `B` below 1 KiB).
pub fn fmt_size(n: u64) -> String {
    let mut v = n as f64;
    for u in ["B", "KB", "MB", "GB", "TB"] {
        if v < 1024.0 || u == "TB" {
            return if u == "B" { format!("{} B", n) } else { format!("{v:.1} {u}") };
        }
        v /= 1024.0;
    }
    unreachable!()
}
/// Formats a byte count as whole `MB` (or `KB` below 1 MiB).
pub fn fmt_mb(n: f64) -> String {
    if n >= 1048576.0 { format!("{} MB", (n / 1048576.0).round() as u64) } else { format!("{} KB", (n / 1024.0).round() as u64) }
}
/// Formats seconds as `HH:MM:SS`.
pub fn fmt_hms(s: f64) -> String {
    let s = s.round() as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}
/// Groups digits in threes with spaces (`1 234 567`).
pub fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(' ');
        }
        out.push(ch);
    }
    out
}

/// Unit tests; the ones that need a real 7-Zip skip themselves when none is installed.
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn auto_defaults() {
        let a = |f, m, l, d| auto_values(f, m, l, d, (23, 1));
        let v = a("7z", "LZMA2", 1, "");
        assert_eq!((v.dict.as_str(), v.word, v.solid.as_str()), ("256k", 32, "64m"));
        // the solid block of LZMA2 is 64 chunks (7zHandlerOut.cpp); a 1g dictionary hits the 16 GB limit
        assert_eq!(a("7z", "LZMA2", 9, "1g").solid, "16g");
        assert_eq!(a("7z", "LZMA2", 9, "512m").solid, "16g");
        assert_eq!(a("7z", "LZMA2", 5, "64m").solid, "16g");
        assert_eq!(a("7z", "LZMA2", 7, "").solid, "8g");
        assert_eq!(a("7z", "LZMA", 5, "").solid, "2g");
        assert_eq!(a("7z", "LZMA", 1, "").solid, "32m");
        assert_eq!(a("7z", "PPMd", 9, "").dict, "256m");
        assert_eq!(a("7z", "PPMd", 9, "").solid, "4g");
        assert_eq!(a("7z", "PPMd", 1, "").solid, "128m");
        assert_eq!(a("7z", "Deflate", 5, "").solid, "16m");
        assert_eq!(a("7z", "BZip2", 1, "").solid, "16m");
        assert_eq!(a("7z", "BZip2", 3, "").solid, "62500k");
        let v = a("7z", "LZMA2", 3, "");
        assert_eq!((v.dict.as_str(), v.solid.as_str()), ("4m", "1g"));
        let v = a("7z", "LZMA2", 5, "");
        assert_eq!((v.dict.as_str(), v.word, v.solid.as_str()), ("16m", 32, "4g"));
        let v = a("7z", "LZMA2", 7, "");
        assert_eq!((v.dict.as_str(), v.word), ("32m", 64));
        let v = a("7z", "LZMA2", 9, "");
        assert_eq!((v.dict.as_str(), v.word, v.solid.as_str()), ("64m", 64, "16g"));
        // a chosen dictionary changes the solid block, as measured: -mx=1 -md=1m gives 256 MB
        assert_eq!(a("7z", "LZMA2", 1, "1m").solid, "256m");
        assert_eq!(a("7z", "LZMA2", 1, "64k").solid, "64m");
        // other formats have no solid block, store has nothing
        assert_eq!(a("xz", "LZMA2", 5, "").solid, "");
        assert_eq!(a("7z", "Copy", 0, ""), AutoValues::default());
        let v = a("zip", "Deflate", 9, "");
        assert_eq!((v.dict.as_str(), v.word), ("32k", 128));
        assert_eq!(a("7z", "BZip2", 3, "").dict, "500k");
        assert_eq!(a("7z", "BZip2", 9, "").dict, "900k");
        let v = a("7z", "PPMd", 5, "");
        assert_eq!((v.dict.as_str(), v.word), ("16m", 6));
        assert_eq!(size_bytes("900k"), 900 << 10);
        assert_eq!(size_notation(3 << 20), "3m");
        // 7-Zip 24.09 and later: measured with 26.06 on 300 MB of data
        let n = |l| auto_values("7z", "LZMA2", l, "", (26, 6));
        assert_eq!((n(1).dict.as_str(), n(3).dict.as_str(), n(5).dict.as_str(), n(7).dict.as_str(), n(9).dict.as_str()), ("256k", "4m", "32m", "128m", "256m"));
        assert_eq!((n(5).solid.as_str(), n(7).solid.as_str(), n(9).solid.as_str()), ("8g", "16g", "16g"));
        assert_eq!(parse_version("7-Zip (z) 26.06 (x64) : Copyright"), (26, 6));
        assert_eq!(parse_version("7-Zip [64] 16.02 : Copyright"), (16, 2));
        assert_eq!(parse_version("nothing"), (0, 0));
    }

    #[test]
    fn test_selection() {
        let a = test_args(Path::new("x.zip"), "", &[("dir".into(), true), ("f.txt".into(), false)]);
        let tail: Vec<&str> = a.iter().rev().take(3).map(|s| s.as_str()).collect::<Vec<_>>().into_iter().rev().collect();
        assert_eq!(tail[0], "dir");
        assert!(tail[1].starts_with("dir") && tail[1].ends_with('*'));
        assert_eq!(tail[2], "f.txt");
        assert_eq!(a[a.len() - 4], "x.zip");
        // nothing selected: the whole archive
        assert_eq!(test_args(Path::new("x.zip"), "", &[]).last().unwrap(), "x.zip");
    }
    #[test]
    fn params_split() {
        assert_eq!(split_params("-mqs=on  \"-x!a b\" '-y'"), vec!["-mqs=on", "-x!a b", "-y"]);
    }
    #[test]
    fn progress_lines() {
        let m = PROG_RE.captures("  62% 6      - dir/file.txt").unwrap();
        assert_eq!(&m[1], "62");
        assert_eq!(&m[2], "6");
        assert_eq!(&m[4], "dir/file.txt");
        assert!(PROG_RE.captures("0% path/x").is_some());
    }

    fn wait(j: &Job) -> Snapshot {
        for _ in 0..600 {
            if j.is_done() { break; }
            std::thread::sleep(Duration::from_millis(50));
        }
        j.snapshot()
    }
    #[test]
    fn real_7z_roundtrip() {
        let Some(sz) = find_7z() else { eprintln!("no 7z, skipped"); return; };
        eprintln!("using {:?}: {}", sz.exe, sz.banner);
        let tmp = std::env::temp_dir().join("u7z_test");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("src/sub")).unwrap();
        std::fs::write(tmp.join("src/a.txt"), "hello hello hello\n".repeat(20000)).unwrap();
        std::fs::write(tmp.join("src/sub/b.txt"), "world\n".repeat(5000)).unwrap();
        for (fmt, extra) in [("7z", 0), ("zip", 0), ("tar", 0), ("tar.gz", 0), ("tar.xz", 0), ("wim", 0), ("7z", 1), ("zip", 2)] {
            let mut o = CreateOpts { sources: vec![tmp.join("src")], out: tmp.join(format!("o{extra}")).to_string_lossy().to_string(), fmt: fmt.into(), ..Default::default() };
            if extra == 1 { o.method = "PPMd".into(); o.dict = "16m".into(); o.word = 8; o.password = "pw".into(); o.enc_names = true; o.solid = "off".into(); o.threads = 1; }
            if extra == 2 { o.method = "BZip2".into(); o.password = "pw".into(); o.enc_method = "ZipCrypto".into(); }
            let Prepared::Ready(plan) = prepare_create(&sz.exe, &o).map_err(|e| e.code).unwrap() else { panic!("exists") };
            let j = Job::start(&sz.exe, plan.args.clone(), plan.opts.clone());
            let s = wait(&j);
            eprintln!("{fmt}/{extra}: rc={:?} pct={:?} files={:?}/{:?} total={:?} comp={:?} -> {:?}", s.rc, s.pct, s.files, s.files_total, s.total, s.comp, plan.out);
            assert_eq!(s.rc, Some(0), "{}", j.text());
            let pw = if extra > 0 { "pw" } else { "" };
            let a = list_archive(&sz, &plan.open, pw).map_err(|_| "list failed").unwrap();
            let nfiles = a.entries.iter().filter(|e| !e.dir).count();
            eprintln!("   listed {} entries, {} files, props={}", a.entries.len(), nfiles, a.props.len());
            assert!(nfiles >= 1);
        }
        // extract + hash
        let dest = tmp.join("ex");
        let ex = ExtractOpts { archive: tmp.join("o0.7z"), dest: dest.clone(), password: String::new(), keep_paths: true, mode: "aoa".into(), items: vec![] };
        let j = Job::start(&sz.exe, extract_args(&ex), JobOpts::default());
        assert_eq!(wait(&j).rc, Some(0));
        assert!(dest.join("src/sub/b.txt").is_file());
        let j = Job::start(&sz.exe, hash_files_args(&[tmp.join("src/a.txt")]), JobOpts { parse_sum: true, ..Default::default() });
        assert_eq!(wait(&j).rc, Some(0));
        let h = parse_hash(&j.text());
        eprintln!("hash rows: {:?} size {:?}", h.rows.iter().map(|r| r.name.clone()).collect::<Vec<_>>(), h.size);
        assert!(!h.rows.is_empty());
        // bad password
        assert!(matches!(list_archive(&sz, &tmp.join("o1.7z"), ""), Err(OpenError::NeedPassword { .. })));
        // pause/cancel
        let mut x: u64 = 88172645463325252;
        let big: Vec<u8> = (0..24_000_000).map(|_| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; (x >> 32) as u8 }).collect();
        std::fs::create_dir_all(tmp.join("big")).unwrap();
        std::fs::write(tmp.join("big/r.bin"), big).unwrap();
        let mut o = CreateOpts { sources: vec![tmp.join("big")], out: tmp.join("slow").to_string_lossy().to_string(), level: 9, ..Default::default() };
        o.update = "add".into();
        let Prepared::Ready(plan) = prepare_create(&sz.exe, &o).map_err(|e| e.code).unwrap() else { panic!() };
        let j = Job::start(&sz.exe, plan.args, plan.opts);
        std::thread::sleep(Duration::from_millis(300));
        j.set_paused(true);
        assert!(j.snapshot().paused);
        std::thread::sleep(Duration::from_millis(300));
        let e1 = j.snapshot().el; std::thread::sleep(Duration::from_millis(500)); let e2 = j.snapshot().el;
        assert!((e2 - e1).abs() < 0.05, "elapsed must freeze while paused: {e1} {e2}");
        j.set_background(true);
        j.set_paused(false);
        j.cancel();
        let s = wait(&j);
        eprintln!("cancelled: rc={:?} cancelled={}", s.rc, s.cancelled);
        // benchmark via pty
        let j = Job::start(&sz.exe, bench_args(2, 20, 1), JobOpts { use_pty: true, ..Default::default() });
        let s = wait(&j);
        let b = parse_bench(&j.lines());
        eprintln!("bench rc={:?} rows={} avr={:?} tot={:?} ram={:?}/{:?}", s.rc, b.rows.len(), b.avr, b.tot, b.ram_use, b.ram_total);
        assert!(!b.rows.is_empty());
    }

    #[test]
    fn stale_temp_and_same_names() {
        let tmp = std::env::temp_dir().join(format!("u7z_stale_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let own = std::process::id();
        for n in ["u7z-nest-999999-1", "u7z-stage-999999-22", "u7z-drag-999999-3", "u7z-999999-4", &format!("u7z-nest-{own}-5"), "u7z-nest-abc-1", "other-999999-1"] {
            std::fs::create_dir_all(tmp.join(n).join("sub")).unwrap();
        }
        std::fs::write(tmp.join("u7z-nest-999999-9"), "a file stays").unwrap();
        // nothing is old enough yet
        assert_eq!(sweep_stale_in(&tmp, own, Duration::from_secs(86_400), Duration::from_secs(600)), 0);
        // with no age limit the four of the dead process go (on Linux; elsewhere a day-old rule applies)
        let n = sweep_stale_in(&tmp, own, Duration::ZERO, Duration::ZERO);
        assert_eq!(n, 4);
        assert!(tmp.join(format!("u7z-nest-{own}-5")).is_dir(), "own folder must stay");
        assert!(tmp.join("u7z-nest-abc-1").is_dir() && tmp.join("other-999999-1").is_dir() && tmp.join("u7z-nest-999999-9").is_file());
        // same names are numbered, folders too, and every file is staged
        let d = tmp.join("data");
        for (f, c) in [("x/a.txt", "1"), ("y/a.txt", "2"), ("z/a.txt", "3"), ("x/dir.d/f", "4"), ("y/dir.d/f", "5"), ("x/noext", "6"), ("y/noext", "7")] {
            std::fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            std::fs::write(d.join(f), c).unwrap();
        }
        let paths: Vec<PathBuf> = ["x/a.txt", "y/a.txt", "z/a.txt", "x/dir.d", "y/dir.d", "x/noext", "y/noext"].iter().map(|p| d.join(p)).collect();
        let (stage, top) = stage_for_add("p/q", &paths).unwrap();
        assert_eq!(top, PathBuf::from("p"));
        let mut names: Vec<String> = std::fs::read_dir(stage.join("p/q")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        names.sort();
        assert_eq!(names, ["a (2).txt", "a (3).txt", "a.txt", "dir.d", "dir.d (2)", "noext", "noext (2)"]);
        assert_eq!(std::fs::read_to_string(stage.join("p/q/a (3).txt")).unwrap(), "3");
        let _ = std::fs::remove_dir_all(&stage);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // names with `*` / `?` and the stdin password only exist on Unix
    #[cfg(unix)]
    #[test]
    fn star_in_destination() {
        let Some(sz) = find_7z() else { return };
        let tmp = std::env::temp_dir().join(format!("u7z_star_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(tmp.join("src/f.txt"), "f").unwrap();
        for arc_name in ["w*ild.zip", "plain.zip"] {
            let arc = tmp.join(arc_name);
            let a: Vec<String> = vec!["a".into(), "-tzip".into(), "--".into(), arc.to_string_lossy().to_string(), tmp.join("src").to_string_lossy().to_string()];
            assert_eq!(run_capture(&sz.exe, &a).0, 0);
            let dest = tmp.join("out*dir").join("w*ild");
            let ex = ExtractOpts { archive: arc.clone(), dest: dest.clone(), password: String::new(), keep_paths: true, mode: "aoa".into(), items: vec![] };
            let cwd = ex.cwd();
            assert_eq!(cwd.as_deref(), Some(dest.as_path()));
            let j = Job::start(&sz.exe, extract_args(&ex), JobOpts { cwd, ..Default::default() });
            assert_eq!(wait(&j).rc, Some(0), "{}", j.text());
            assert_eq!(std::fs::read_to_string(dest.join("src/f.txt")).unwrap(), "f", "{arc_name}");
            assert!(!tmp.join("out*dir").join("ww*ildild").exists() && !tmp.join("out*dir").join("wplainild").exists());
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_summary_and_sizes() {
        let t = "Everything is Ok\n\nFolders: 3\nFiles: 4\nSize:       8\nCompressed: 930\n";
        assert_eq!(parse_test_summary(t), TestSummary { folders: Some(3), files: Some(4), size: Some(8), packed: Some(930) });
        assert_eq!(parse_test_summary("nothing"), TestSummary::default());
        assert_eq!(fmt_bytes_iec(12753039), "12753039 bytes : 12 MiB");
        assert_eq!(fmt_bytes_iec(23416900), "23416900 bytes : 22 MiB");
        assert_eq!(fmt_bytes_iec(930), "930 bytes : 930 B");
        assert_eq!(fmt_bytes_iec(1536), "1536 bytes : 1.5 KiB");
        assert_eq!(file_stamp().len(), 15);
        assert_eq!(fmt_local_time(std::time::UNIX_EPOCH).len(), 19);
        assert_eq!(civil_utc(1_000_000_000), (2001, 9, 9, 1, 46, 40));
        let e = |p: &str, m: &str, z: u64, enc: bool| Entry { path: p.into(), key: p.into(), size: Some(z), method: m.into(), modified: "2020-01-02 03:04:05".into(), enc, ..Default::default() };
        let st = content_stats(&[e("a", "LZMA2:24 7zAES:19", 5, true), e("b", "LZMA2:24 BCJ", 9, false)]);
        assert_eq!((st.methods.as_slice(), st.encrypted, st.largest), (&["LZMA2".to_string(), "7zAES".to_string(), "BCJ".to_string()][..], 1, Some(("b".to_string(), 9))));
    }

    // names with `*` / `?` and the stdin password only exist on Unix
    #[cfg(unix)]
    #[test]
    fn password_not_in_args() {
        let Some(sz) = find_7z() else { return };
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        if cfg!(unix) && parse_version(&sz.banner) >= (21, 0) {
            let (a, pw) = secure_args(&s(&["x", "-pS3cret", "-aoa", "--", "-pfile.7z"]));
            assert_eq!(a, s(&["x", "-aoa", "--", "-pfile.7z"]));
            assert_eq!(pw.as_deref(), Some("S3cret"));
            let (a, pw) = secure_args(&s(&["a", "-pS3cret", "--", "x.7z"]));
            assert_eq!(a, s(&["a", "-p", "--", "x.7z"]));
            assert_eq!(pw.as_deref(), Some("S3cret"));
            assert_eq!(secure_args(&s(&["x", "--", "x.7z"])).1, None);
        }
        let tmp = std::env::temp_dir().join(format!("u7z_pw_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("src/d")).unwrap();
        std::fs::write(tmp.join("src/d/a.txt"), "a").unwrap();
        std::fs::write(tmp.join("src/b.txt"), "b").unwrap();
        std::fs::write(tmp.join("new.txt"), "n").unwrap();
        for (fmt, hdr) in [("7z", true), ("7z", false), ("zip", false)] {
            // 7-Zip refuses non-ASCII passwords for zip
            let pw = if fmt == "zip" { "pa ss*\"'$x" } else { "pä ss*\"'$x" };
            let arc = tmp.join(format!("t{hdr}.{fmt}"));
            let mut a: Vec<String> = vec!["a".into(), format!("-t{fmt}"), format!("-p{pw}")];
            if hdr { a.push("-mhe=on".into()); }
            a.extend(s(&["--"]));
            a.push(arc.to_string_lossy().to_string());
            a.push(tmp.join("src").to_string_lossy().to_string());
            let (rc, out) = run_capture(&sz.exe, &a);
            assert_eq!(rc, 0, "{fmt} {hdr}: {out}");
            // listing: needs the password if the names are encrypted, wrong one is reported
            if hdr {
                assert!(matches!(list_archive(&sz, &arc, ""), Err(OpenError::NeedPassword { wrong: false })));
                assert!(matches!(list_archive(&sz, &arc, "nope"), Err(OpenError::NeedPassword { wrong: true })));
            }
            let data = list_archive(&sz, &arc, pw).ok().expect("list with password");
            assert!(data.entries.iter().any(|e| e.key == "src/d/a.txt"), "{fmt} {hdr}");
            // the archive really is encrypted with the whole password, not a prefix of it
            let (rc, _) = run_capture(&sz.exe, &test_args(&arc, "pa", &[]));
            assert_ne!(rc, 0);
            let (rc, out) = run_capture(&sz.exe, &test_args(&arc, pw, &[]));
            assert_eq!(rc, 0, "{out}");
            let pairs = rename_pairs(&data.entries, "src/d", "src/e");
            let (rc, out) = run_capture(&sz.exe, &rename_args(&arc, pw, &pairs));
            assert_eq!(rc, 0, "rename {fmt} {hdr}: {out}");
            let (rc, out) = run_capture(&sz.exe, &add_args(&arc, pw, &[tmp.join("new.txt")]));
            assert_eq!(rc, 0, "add {fmt} {hdr}: {out}");
            let (rc, out) = run_capture(&sz.exe, &delete_args(&arc, pw, &["src/b.txt".to_string()]));
            assert_eq!(rc, 0, "delete {fmt} {hdr}: {out}");
            let keys: Vec<String> = list_archive(&sz, &arc, pw).ok().unwrap().entries.iter().map(|e| e.key.clone()).collect();
            assert!(keys.contains(&"src/e/a.txt".to_string()) && keys.contains(&"new.txt".to_string()) && !keys.contains(&"src/b.txt".to_string()), "{fmt} {hdr}: {keys:?}");
            // extraction through a job, wrong password fails
            let dest = tmp.join(format!("x{hdr}{fmt}"));
            let ex = ExtractOpts { archive: arc.clone(), dest: dest.clone(), password: pw.into(), keep_paths: true, mode: "aoa".into(), items: vec![] };
            let j = Job::start(&sz.exe, extract_args(&ex), JobOpts::default());
            let snap = wait(&j);
            assert_eq!(snap.rc, Some(0), "{}", j.text());
            assert_eq!(std::fs::read_to_string(dest.join("src/e/a.txt")).unwrap(), "a");
            assert!(!j.text().contains("S3cret") && !j.text().contains(pw), "password leaked into the output");
            let bad = ExtractOpts { password: "wrong".into(), dest: tmp.join("bad"), ..ex };
            let j = Job::start(&sz.exe, extract_args(&bad), JobOpts::default());
            assert_ne!(wait(&j).rc, Some(0));
        }
        // a clear message instead of 7-Zip's E_INVALIDARG for a non-ASCII zip password
        let o = CreateOpts { sources: vec![tmp.join("src")], out: tmp.join("z").to_string_lossy().to_string(), fmt: "zip".into(), password: "pä".into(), ..Default::default() };
        assert_eq!(prepare_create(&sz.exe, &o).err().map(|e| e.code), Some("E_ZIP_ASCII"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn edit_commands() {
        let Some(sz) = find_7z() else { return };
        let tmp = std::env::temp_dir().join(format!("u7z_edit_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("src/dir/sub")).unwrap();
        std::fs::create_dir_all(tmp.join("src/other")).unwrap();
        std::fs::write(tmp.join("src/dir/a.txt"), "a").unwrap();
        std::fs::write(tmp.join("src/dir/sub/b.txt"), "b").unwrap();
        std::fs::write(tmp.join("src/other/c.txt"), "c").unwrap();
        std::fs::write(tmp.join("new.txt"), "n").unwrap();
        let arc = tmp.join("t.zip");
        let run = |args: Vec<String>| {
            let (rc, out) = run_capture(&sz.exe, &args);
            assert!(rc == 0, "rc {rc}: {out}");
        };
        let a: Vec<String> = vec!["a".into(), "-tzip".into(), "--".into(), arc.to_string_lossy().to_string(), tmp.join("src/dir").to_string_lossy().to_string(), tmp.join("src/other").to_string_lossy().to_string()];
        run(a);
        let keys = |s: &SevenZip| list_archive(s, &arc, "").ok().unwrap().entries.iter().map(|e| e.key.clone()).collect::<Vec<_>>();
        assert!(keys(&sz).contains(&"dir/sub/b.txt".to_string()));
        let data = list_archive(&sz, &arc, "").ok().unwrap();
        let pairs = rename_pairs(&data.entries, "other", "other2");
        assert_eq!(pairs.len(), 2);
        run(rename_args(&arc, "", &pairs));
        assert!(keys(&sz).contains(&"other2/c.txt".to_string()));
        run(delete_args(&arc, "", &["dir".to_string()]));
        let k = keys(&sz);
        assert!(!k.iter().any(|x| x.starts_with("dir")), "{k:?}");
        run(add_args(&arc, "", &[tmp.join("new.txt")]));
        assert!(keys(&sz).contains(&"new.txt".to_string()));
        // adding into a sub folder of the archive
        let (stage, top) = stage_for_add("other2/deeper", &[tmp.join("new.txt")]).unwrap();
        let mut a = add_args(&arc, "", &[top]);
        let (rc, out) = {
            let mut c = cmd_new(&sz.exe);
            c.current_dir(&stage).args(&a);
            let o = c.output().unwrap();
            (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).to_string())
        };
        a.clear();
        drop(TempDirGuard(stage.clone()));
        assert!(rc == 0, "{out}");
        assert!(!stage.exists());
        assert!(keys(&sz).contains(&"other2/deeper/new.txt".to_string()), "{:?}", keys(&sz));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Names with `*`, `?`, `@`, `[`, a leading `-`, spaces and non-ASCII letters must mean exactly
    /// that file in every command (regression: deleting `a*b.txt` used to delete `aXb.txt` too).
    // names with `*` / `?` and the stdin password only exist on Unix
    #[cfg(unix)]
    #[test]
    fn odd_names() {
        let Some(sz) = find_7z() else { return };
        let tmp = std::env::temp_dir().join(format!("u7z_odd_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("src/we*ird/in")).unwrap();
        std::fs::create_dir_all(tmp.join("src/weXrd")).unwrap();
        let names = ["a*b.txt", "aXb.txt", "q?.txt", "qZ.txt", "@list.txt", "-dash.txt", "sp ace.txt", "ünï ço.txt", "[x].txt"];
        for n in names {
            std::fs::write(tmp.join("src").join(n), n).unwrap();
        }
        std::fs::write(tmp.join("src/we*ird/in/c.txt"), "c").unwrap();
        std::fs::write(tmp.join("src/weXrd/d.txt"), "d").unwrap();
        let run = |args: Vec<String>| {
            let (rc, out) = run_capture(&sz.exe, &args);
            assert!(rc == 0, "rc {rc}: {out}\n{args:?}");
        };
        let arc = tmp.join("t.zip");
        // add the wildcard-named files one by one: only the named file may be added
        let only = tmp.join("only.zip");
        run(add_args(&only, "", &[tmp.join("src/a*b.txt")]));
        let keys = |a: &Path| list_archive(&sz, a, "").ok().unwrap().entries.iter().map(|e| e.key.clone()).collect::<Vec<_>>();
        assert_eq!(keys(&only), vec!["a*b.txt".to_string()]);
        let mut srcs: Vec<PathBuf> = names.iter().map(|n| tmp.join("src").join(n)).collect();
        srcs.push(tmp.join("src/we*ird"));
        srcs.push(tmp.join("src/weXrd"));
        run(add_args(&arc, "", &srcs));
        let all = keys(&arc);
        for n in names {
            // macOS stores names decomposed (NFD), so a name with accents comes back spelled differently
            if cfg!(target_os = "macos") && !n.is_ascii() {
                continue;
            }
            assert!(all.contains(&n.to_string()), "{n} missing: {all:?}");
        }
        // delete: only the named file
        // 7-Zip before 21 still reads `@name` as a list file even after `--`
        let at_ok = sz.version().0 >= 21;
        let mut del = vec!["a*b.txt".to_string(), "q?.txt".to_string()];
        if at_ok {
            del.push("@list.txt".to_string());
        }
        run(delete_args(&arc, "", &del));
        let k = keys(&arc);
        assert!(!k.contains(&"a*b.txt".to_string()) && k.contains(&"aXb.txt".to_string()), "{k:?}");
        assert!(!k.contains(&"q?.txt".to_string()) && k.contains(&"qZ.txt".to_string()), "{k:?}");
        assert!(!at_ok || !k.contains(&"@list.txt".to_string()), "{k:?}");
        // rename a folder whose name has a wildcard, its sibling must stay
        let data = list_archive(&sz, &arc, "").ok().unwrap();
        let pairs = rename_pairs(&data.entries, "we*ird", "renamed");
        assert_eq!(pairs.len(), 3, "{pairs:?}");
        run(rename_args(&arc, "", &pairs));
        let k = keys(&arc);
        assert!(k.contains(&"renamed/in/c.txt".to_string()) && k.contains(&"weXrd/d.txt".to_string()), "{k:?}");
        // extract and test of one wildcard-named item
        let out = tmp.join("out");
        let o = ExtractOpts { archive: arc.clone(), dest: out.clone(), password: String::new(), keep_paths: true, mode: "aoa".into(), items: vec![("qZ.txt".into(), false), ("-dash.txt".into(), false)] };
        run(extract_args(&o));
        assert!(out.join("qZ.txt").exists() && out.join("-dash.txt").exists());
        assert!(!out.join("aXb.txt").exists());
        run(test_args(&arc, "", &[("renamed".into(), true)]));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn nested_tar() {
        let Some(sz) = find_7z() else { return };
        let tmp = std::env::temp_dir().join(format!("u7z_nest_t_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("src/d")).unwrap();
        std::fs::write(tmp.join("src/d/a.txt"), "a").unwrap();
        let run = |args: Vec<String>| {
            let (rc, out) = run_capture(&sz.exe, &args);
            assert!(rc == 0, "rc {rc}: {out}");
        };
        let tar = tmp.join("x.tar");
        run(vec!["a".into(), "-ttar".into(), "--".into(), tar.to_string_lossy().to_string(), tmp.join("src/d").to_string_lossy().to_string()]);
        let gz = tmp.join("x.tar.gz");
        run(recompress_args("gzip", &gz, &tar));
        let outer = list_archive(&sz, &gz, "").ok().unwrap();
        assert_eq!(outer.entries.len(), 1);
        let (data, inner, guard, kind) = unwrap_tar(&sz, &gz, "", &outer).expect("unwrap");
        assert_eq!(kind, "gzip");
        assert!(data.entries.iter().any(|e| e.key == "d/a.txt"));
        // edit the inner tar, compress back, replace the original
        run(delete_args(&inner, "", &["d/a.txt".to_string()]));
        let out = guard.0.join("new.out");
        run(recompress_args(kind, &out, &inner));
        replace_file(&out, &gz).unwrap();
        let again = list_archive(&sz, &gz, "").ok().unwrap();
        let (d2, ..) = unwrap_tar(&sz, &gz, "", &again).expect("unwrap again");
        assert!(!d2.entries.iter().any(|e| e.key == "d/a.txt"));
        drop(guard);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn bench_parse() {
        let lines: Vec<String> = "RAM size:    8024 MB,  # CPU hardware threads:   2\nRAM usage:     24 MB,  # Benchmark threads:      2\n18:       3813    50   6848   3398  |      21513    50   3501   1740\n18:       3985    50   7127   3551  |      21584    50   3509   1745\nAvr:      3899    50   6988   3474  |      21548    50   3505   1743\nTot:              50   5246   2608".lines().map(|l| l.to_string()).collect();
        let d = parse_bench(&lines);
        assert_eq!(d.rows.len(), 2);
        assert_eq!(d.rows[0].c, [3813, 50, 6848, 3398]);
        assert_eq!(d.rows[1].d, [21584, 50, 3509, 1745]);
        assert_eq!(d.avr.unwrap().0[0], 3899);
        assert_eq!(d.tot.unwrap()[2], 2608);
        assert_eq!(d.ram_use, Some(24));
    }
    #[test]
    fn safe_names_and_private_temp() {
        assert!(valid_file_name("a.7z") && valid_file_name("  ünï çode.txt ") && valid_file_name("..a") && valid_file_name("a..b"));
        for bad in ["", "  ", ".", "..", "a/b", "../x", "a\\b", "/etc/passwd", "a\nb", "a\0b"] {
            assert!(!valid_file_name(bad), "{bad:?}");
        }
        assert!(is_risky_file("setup.EXE") && is_risky_file("a.desktop") && is_risky_file("x.tar.sh") && is_risky_file("run.bat.") && !is_risky_file("notes.txt") && !is_risky_file("exe") && !is_risky_file("photo.jpg"));
        let a = private_temp_dir("").unwrap();
        let b = private_temp_dir("drag-").unwrap();
        assert_ne!(a, b);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&a).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let re = Regex::new(r"^u7z-(?:(?:nest|stage|drag)-)?(\d+)-\d+$").unwrap();
        assert!(re.is_match(&a.file_name().unwrap().to_string_lossy()) && re.is_match(&b.file_name().unwrap().to_string_lossy()));
        let _ = std::fs::remove_dir(&a);
        let _ = std::fs::remove_dir(&b);
    }
    #[test]
    fn bench_keeps_chosen_dictionary() {
        let text = "22:  100  200  300  400  |  10  20  30  40\n23:  110  210  310  410  |  11  21  31  41\n24:  120  220  320  420  |  12  22  32  42\n22:  100  200  300  400  |  10  20  30  40\n23:  110  210  310  410  |  11  21  31  41\n24:  140  240  340  440  |  14  24  34  44\nAvr:  1 2 3 4 | 5 6 7 8\nTot:  1 2 3";
        let lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();
        let mut d = parse_bench(&lines);
        assert_eq!(d.rows.len(), 6);
        d.keep_dict(24);
        assert_eq!(d.rows.len(), 2);
        assert_eq!(d.avr.unwrap().0, [130, 230, 330, 430]);
        assert_eq!(d.tot.unwrap(), [(230 + 23) / 2, (330 + 33) / 2, (430 + 43) / 2]);
        // output with one size per pass, or without the size asked for, stays as it is
        let mut e = parse_bench(&lines[..3].to_vec());
        e.keep_dict(30);
        assert_eq!(e.rows.len(), 3);
    }
}
