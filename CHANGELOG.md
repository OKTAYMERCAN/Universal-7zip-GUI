# Changelog

## v2.0.0
**New**
- **Benchmark window** like the 7-Zip original: live and total ratings, compress/decompress speed, usage and rating columns, dictionary size and thread selection. The raw console output stays available and can be **saved to a file** when the test is stopped or finished.
- **Checksum window** shows what is being hashed (file, folder or several items) and a table of CRC32, CRC64, SHA-1, SHA-256, BLAKE2sp and more, each with its own **Copy** button.
- **Test window** shows the 7-Zip result summary (folders, files, size, compressed size, errors) instead of raw text.
- **Properties window** with more information, in three sections (archive, contents, file), including the same details as the original 7-Zip; it has a **Copy** button.
- **Languages:** Chinese (简体中文) and **Japanese (日本語)** added, now **8 languages**. All characters are shown correctly: system fonts are loaded for any script, and a small CJK font is built in as a fallback.
- **Settings → Built with** now lists Claude (Sonnet 5.5), the AI assistant that wrote and tested this version together with OKTAY MERCAN.

**Fixed**
- **Copying works everywhere:** text copied with the Copy buttons or Ctrl+C now reaches other programs (the clipboard was not connected before). Text in all windows can be selected with the mouse.
- Archive names with `*`, `?`, `[ ]` or a leading `-`/`@` are handled correctly when adding, deleting and renaming; a destination folder with `*` in its name works; zip passwords with non-ASCII characters give a clear message.
- Passwords are no longer put on the command line where the 7-Zip version allows it (Linux/macOS, 7-Zip 21+).
- Better automatic dictionary size and memory values for each method.
- Nautilus right-click script handles any file name (even one with a line break).

**Security**
- Temporary folders are created private (owner only) with unpredictable names.
- A file opened from inside an archive loses its execute permission first, and programs, scripts and shortcuts (exe, bat, sh, desktop, lnk, jar, …) are never opened directly, their folder is shown instead.
- Windows: no more command injection through file names with `&` when opening a file.
- File-name boxes (save dialog, new folder, rename) reject `/`, `\`, `.` and `..`.
- The release workflow no longer inserts the tag name directly into a shell script.

**Tested with** 7-Zip 26.06 and 25.01, Dolphin 23.08 and Dolphin of Plasma 6 (25.08), Nautilus 46 and 49 on Linux. The Windows and macOS builds are compiled and unit-tested by the workflow but have not been tried on a real machine yet.

## v1.1.0
- Drag and drop choice window (add to the open archive, extract, or open as a new archive).
- Dialogs are separate, movable windows.
- Right-click context menu on archive rows.

## v1.0.0
- First release of the native Rust version (egui): archive browser, Add to Archive window with all 7-Zip options, encryption, progress window with pause/cancel, checksums, benchmark, 7 languages, light/dark/OLED themes.
- Right-click entries for Dolphin, Nemo, Nautilus, Caja and Thunar (Linux), Windows Explorer and macOS.
- Builds for Linux, Windows and macOS (x86_64 and arm64) from GitHub Actions.
