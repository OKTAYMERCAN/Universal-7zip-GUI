# 🗜️ Universal 7-Zip GUI

![Dependencies](https://img.shields.io/badge/runtime%20dependencies-none-brightgreen.svg)
![Platform](https://img.shields.io/badge/platform-Linux%20%7C%20Windows%20%7C%20macOS-darkred.svg)

A native desktop program for the 7-Zip console version (`7zz` / `7z` / `7z.exe`), written in Rust. It opens like any normal archive program, with no browser and no web server, and it can add **right-click entries to your file manager** (Extract here, Extract to folder, Add to archive…), like WinRAR, WinZip or 7-Zip on Windows.

This is the native (Rust) version; it replaces the earlier Python/browser version (1.x, still available in the git history and the v1.0.0 / v1.1.0 tags). Same windows, same options, 8 languages. The compression itself is still done by 7-Zip, so the packing speed is exactly the speed of 7-Zip; what you gain is a fast-starting program of a few MB, no Python, and the file manager integration.

7-Zip stays a separate, replaceable part: put the 7-Zip files in the same folder as the program, and to update, drop the new release over the old files. The program never has to change.

## 🚀 Key Features

* ✅ **Native window:** One executable, no runtime, no browser. Starts instantly and uses little memory.
* ✅ **Right-click integration:** `Extract files…`, `Extract here` (into a folder named after the archive, so nothing is scattered; an archive that consists of one folder or one single file is extracted as it is; **Settings → "Extract here" puts the files into a folder** can be switched off to extract them loosely into the archive's own folder), `Extract to "folder"`, `Test archive`, `Add to archive…`, `Add to "….7z"`, `Add to "….zip"` and `Checksum`, installed per user with one button (Settings) or `u7zgui install-shell`. No administrator rights.
* ✅ **Modular 7-Zip:** Looks for 7-Zip next to the program first, then in `PATH` and the usual install folders.
* ✅ **All packing formats:** 7z, zip, tar, gzip, bzip2, xz and wim, plus `tar.gz`, `tar.bz2` and `tar.xz`. Opens and extracts everything else 7-Zip can read (RAR, ISO, CAB, VHD, DMG and many more).
* ✅ **"Add to Archive" window:** Compression level and method (LZMA2, LZMA, PPMd, BZip2, Deflate, Deflate64, Copy), dictionary size, word size, solid block size, CPU threads, memory limit, split to volumes, extra parameters, update mode, path mode, SFX, shared files (Windows), delete after compression. Choices follow the selected format and method.
* ✅ **Encryption:** Password with confirmation and show/hide, AES-256 or ZipCrypto, encrypted file names for 7z. On Linux and macOS the password is handed to 7-Zip through its standard input, so it never appears in the process list (`ps`); on Windows 7-Zip only accepts it on the command line. 7-Zip itself accepts only ASCII passwords for zip.
* ✅ **Progress window:** Elapsed and remaining time, files, total size, speed, processed, compressed size, ratio, plus Background, Pause and Cancel. Right-click actions show only this window and close themselves when finished (they stay open with the log if something fails).
* ✅ **Archive browser:** Folder tree with sizes, double-click a file to open it with the default program. The columns can be **reordered by dragging their titles** and **shown or hidden with a right-click on the title row** like in 7-Zip File Manager (CRC, method, created, accessed, comment and host OS are available besides size, packed size, modified, attributes and encrypted; the choice is remembered). Files dropped on a folder row (list view) or folder tile (icon view) are added to that folder, which is highlighted while you drag, and a horizontal scroll bar appears when the window is too narrow.
* ✅ **Manage the open archive (7z, zip, tar, wim, tar.gz, tar.bz2, tar.xz):** The right-click menu offers Open, Extract files…, Add files…, Rename, Delete, Test (the selected items, or the whole archive when nothing is selected, like 7-Zip File Manager), Copy path, Select all and Info (`Del` deletes, `F2` renames; the rename box has the name without its extension selected). Files dropped onto the window are added straight to the open archive, **into the folder under the mouse pointer** (the window says "Into: /folder/" while you drag; without a folder it is the top level; "Add files…" uses the selected folder). New files are compressed with 7-Zip's default settings; existing data is not recompressed. In a *solid* 7z, deleting makes 7-Zip compress the affected block again (slow for big archives; the confirmation says so). `tar.gz`, `tar.bz2` and `tar.xz` are unpacked to a temporary `.tar` so that you see and edit the files inside, and compressed back into the same file afterwards (Settings → "Show compressed tar files as the .tar file inside" turns this off and shows the single `.tar` as before). Other formats (RAR, ISO …) are read-only.
* ✅ **Real defaults in the "Add to archive" dialog:** boxes left on *Auto* show what 7-Zip will use for the chosen format, method and level (e.g. *Auto (64 MB)* dictionary, *Auto (64)* word size, *Auto (16 GB)* solid block at Ultra; they change with the level, like in 7-Zip on Windows).
* ✅ **Portable settings:** Your choices (theme, language, view, columns, tar and extract-here options) are saved in `u7zgui-settings.json` **next to the program**. If that folder is not writable (for example below `/usr/bin` or `C:\Program Files`) the per-user config folder is used instead, and settings from older versions are picked up from there.
* ✅ **Drag and drop:** Drop files on a window with an editable archive open and they are added to that archive at once. Drop archives (or files with no archive open) and choose: open, extract here, extract to a folder, extract with options, add to the open archive (into the folder under the pointer, shown in the button), add to a new archive or quick `.7z` / `.zip`. Drop files onto the "Add to archive" window to add them, or a folder onto the "Extract" window to set the destination. 
* ✅ **Drag out of the archive (Linux, Wayland):** Select one or more files or folders in the archive list and drag them onto the desktop or into a file manager window: they are extracted to a temporary folder first and then handed over through the Wayland data-device protocol (`text/uri-list`). Dropping files *onto* the window works the same way. This is implemented natively (`src/wldnd.rs`) because the windowing library has no Wayland drag and drop. On Windows and macOS use *Extract* or the right-click menu.
* ✅ **Icon view:** Settings → View → *Icons* shows the archive like a file manager (big icons, double-click a folder to enter it). The default is the list/tree.
* ✅ **Right-click dialogs are single windows:** *Add to archive*, *Extract files…* and *Checksum* from the file manager show only that window, no empty main window behind it.
* ✅ **Separate, movable windows:** Every dialog opens as its own window that you can move, resize and place on another screen.
* ✅ **Archive properties, checksums (CRC32, CRC64, SHA-1, SHA-256, BLAKE2sp…) and a benchmark**, laid out like the Windows 7-Zip:
  * *Benchmark:* dictionary size, threads and number of passes; memory use, elapsed time and `passes done / passes`; **Current** and **Resulting** rows for compressing and decompressing (speed, CPU usage, rating / usage, rating in GIPS), the total rating, the CPU frequency lines and the per-pass table. The raw console output stays available in a collapsible section, and once a run has ended or was stopped it can be **saved to a text file** (or copied). With 7-Zip 24 and newer, which tests every size up to the chosen one in each pass, only the rows of the chosen dictionary size are counted and averaged; the raw output shows everything.
  * *Checksum:* the name of the file (or the number of items), its size and one row per algorithm, each with a copy button (all text in the program's windows can also be selected with the mouse and copied with Ctrl+C; message and properties windows have a Copy button too); for several files the digests of every file are listed below.
  * *Test:* the progress window, then a result box with archives, packed size, files, size and "There are no errors".
  * *Properties:* the file on disk (name, location, size, created / modified / accessed, permissions), the archive (type, method, solid, blocks, headers size, comment, methods used, created on) and the contents (sizes, ratio, folders, files, encrypted files, oldest / newest / largest file).
* ✅ **Themes:** System (follows light/dark automatically, the default), Light, Dark and a pure `#000000` OLED theme.
* ✅ **8 languages:** English, Türkçe, Deutsch, Français, Español, Русский, 简体中文 and 日本語, selected automatically from the system language.
* ✅ **Every script is readable:** file names and texts in Chinese, Japanese and Korean show correctly even on a computer without such fonts, because a compact Noto Sans CJK subset (about 10 000 Han characters, kana, Hangul; SIL OFL, see `assets/fonts`) is built in. Fonts found on the computer are used first (also for Arabic, Hebrew, Thai and Devanagari); characters that no font has are shown as boxes.
* ✅ **Private by design:** No network access at all. Settings are a tiny JSON file (`u7zgui-settings.json`, next to the program or in your user config folder).
* ✅ **Careful with what comes out of an archive:** temporary folders are private to your user with unpredictable names; a file opened from an archive loses its execute permission first and programs, scripts and shortcuts (exe, bat, sh, desktop, lnk, jar…) are never started, their folder is shown instead; file names typed into the program cannot leave the chosen folder; names with `*`, `?`, `[`, a leading `-` or `@` are passed to 7-Zip safely.

## 💻 Usage

[!NOTE] Download the archive for your system from the [Releases](../../releases) page (Linux x86-64 `.tar.gz`, macOS arm64 and x86-64 `.tar.gz`, Windows x86-64 `.zip`; each contains only the program), or build it yourself with `cargo build --release`. Put a copy of the original 7-Zip console program next to it. 7-Zip is not bundled: you add the official files yourself, so updating 7-Zip is just copying the new files over the old ones. What changed in each version: [CHANGELOG.md](CHANGELOG.md).

**Linux**

1. Download the `Linux x86-64` archive (the current version is **7-Zip 26.06**; the program is tested with it; other recent versions work too) from [7-zip.org](https://www.7-zip.org/) and extract it into the same folder as `u7zgui` (it contains `7zz`), or install `7zip` / `p7zip-full` with your package manager
2. Run `./u7zgui`
3. Settings → **Add right-click menu entries**. Supported: Dolphin (KDE), Nemo, Nautilus and Caja (Scripts menu; tested with Nautilus 46 and 49, Dolphin 23.08 and Plasma 6 Dolphin 25.08), Thunar and an "Open with" launcher. Restart the file manager once.

**Windows**

1. Install 7-Zip, or put `7za.exe` / `7zr.exe` from the 7-Zip "Extra" package next to `u7zgui.exe`
2. Run `u7zgui.exe`, Settings → **Add right-click menu entries** (writes only to `HKCU`, undone with the remove button). On Windows 11 the entries are under "Show more options".

**macOS**

1. `brew install sevenzip`, or put `7zz` next to `u7zgui`
2. Run `./u7zgui`, Settings → **Add right-click menu entries** (creates Finder Quick Actions in `~/Library/Services`)

**Command line**

```
u7zgui                              # main window
u7zgui archive.7z                   # open an archive
u7zgui file1 folder2                # "Add to archive…" with these items
u7zgui add <paths...>               # same, explicit
u7zgui quick-add 7z <paths...>      # archive with defaults, only a progress window
u7zgui extract <archive>            # "Extract…" window
u7zgui extract-here <archives...>   # next to the archive
u7zgui extract-to <archives...>     # into a folder named after the archive
u7zgui test <archives...>
u7zgui hash <paths...>              # checksum window
u7zgui install-shell | uninstall-shell
```

**Updating 7-Zip:** extract the new release into the same folder and overwrite the old files.

Notes: The program is **Wayland first**: it runs natively on Wayland and does not force X11. X11 is only a fallback for sessions without Wayland; there, dropping files onto the window works through the windowing library but dragging files *out* of the archive is not available. Drag and drop was verified with two instances in a headless sway session, not yet with every desktop's file manager. 7-Zip itself is not included and is not part of this repository. Developed and tested on Linux with 7-Zip 26.06. The Windows and macOS code paths (registry entries, Quick Actions, priority and pause calls) are written but have **not been tested yet**; the GitHub Actions workflow compiles all three systems. `gzip`, `bzip2` and `xz` hold a single file only, so for folders choose `tar.gz`, `tar.bz2` or `tar.xz`. Opening a `tar.*` file shows the files inside the tar (switch it off in Settings to see the `.tar` itself). For Chinese the program loads a system CJK font; if none is installed the text shows as boxes.

## 🛠️ Build

```
cargo build --release      # needs Rust; on Linux also libxkbcommon, wayland and X11 development packages
cargo test --release       # uses the real 7-Zip if it is found
cargo docs                 # builds the API documentation (rustdoc) and opens it: cargo doc --document-private-items --no-deps --open
```

GUI: [egui](https://github.com/emilk/egui) / eframe. Wayland drag and drop: [`wayland-client`](https://github.com/Smithay/wayland-rs). Everything else is the standard library plus `regex`, `serde_json`, `png`, `libc` and `egui_extras`. The full list with licences is also shown in the program: **Settings → Built with**.

**Version 2.0** was written, tested and documented together with **Claude (Sonnet 5.5)**, an AI assistant by Anthropic, and OKTAY MERCAN; Claude is listed in **Settings → Built with** as well.

The source code is documented for rustdoc: run `cargo docs` (or `cargo doc --document-private-items --no-deps --open`) and start at the `u7zgui` crate page, which has an architecture overview and a module table.

## 📸 Screenshots

(Light theme)
<img src="screenshots/main_light.png" alt="Main window, light theme"> 

<br>
(Pure Black OLED theme)
<img src="screenshots/main_oled.png" alt="Main window, OLED theme">  

<br>
(Add to Archive)
<img src="screenshots/add_dialog.png" alt="Add to Archive window">  

<br>
(Progress, as shown by the right-click actions)
<img src="screenshots/progress.png" alt="Progress window">  

<br>
(Drop choice)
<img src="screenshots/drop_dialog.png" alt="Drop choice window">  

<br>
(Archive properties)
<img src="screenshots/properties.png" alt="Archive properties">  

<br>
(Checksum information)
<img src="screenshots/checksum.png" alt="Checksum information">  

<br>
(Test result)
<img src="screenshots/test_result.png" alt="Test result">  

<br>
(Benchmark)
<img src="screenshots/benchmark.png" alt="Benchmark">  

<br>
(Settings and About)
<img src="screenshots/settings.png" alt="Settings and About">  

## 📄 License

Copyright (C) 2026 Oktay Mercan https://github.com/OKTAYMERCAN/Universal-7zip-GUI

This program is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License version 3. See [LICENSE](LICENSE).

---
AI used.
