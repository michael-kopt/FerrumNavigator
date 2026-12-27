# Ferrum Navigator — Windows-first implementation plan

**First release** · A free, open-source, keyboard-driven Windows file manager built in Rust with native Win32 controls. Ship as `fn.exe`. Build the macOS app with AppKit after the Windows workflow is proven.

The first question to answer is whether moving the cursor, marking files and switching panels feel as immediate as Total Commander while a large directory is loading. Test that before building the rest of the application.

## 1. Release scope

| Stage | What a user can do | Completion gate |
|---|---|---|
| M0–M1 · Windows prototype | Browse two real directories, mark files and scroll under load | Pass the responsiveness checks in section 5 |
| M2–M3 · Daily use | Navigate by keyboard, filter, view, edit and manage local files safely | Pass the interruption and conflict tests |
| M4–M7 · Feature complete | Combine branch view, multi-rename, archive operations and folder comparison/sync | Pass the end-to-end scenario in section 6 |
| M8 · Windows 1.0 | Unpack and use the app, and learn when an update is available | Release checks pass on a clean Windows machine |
| M9 · macOS | Use the same commands and file operations in AppKit | Pass the shared tests and Mac-specific checks |

**Proposed starting defaults.** Develop and test on Windows 11 x64 using the stable Rust MSVC toolchain. Start with ZIP read/write. Use MIT OR Apache-2.0 for original code after reviewing dependencies. These choices can be revised independently. Defer Linux, remote protocols, plug-ins, cloud accounts, archive editing beyond ZIP and full Total Commander feature parity.

### Feature list

| Feature | Milestone | Notes |
|---|---|---|
| Two-panel virtual list with marks, sorting and status line | M1 | Owner-data `SysListView32`, model-side sorting |
| Asynchronous directory loading and request cancellation | M1 | Late batches never replace the current location |
| Auto-refresh on external changes | M1 | `ReadDirectoryChangesW`, cursor and marks preserved |
| File icons | M1 | Generic glyphs by type (default, no shell calls) or shell icons and overlays on a worker thread |
| Accessible marks and focus (Narrator, high contrast) | M1 | Designed in M1, regression-checked in M8 |
| Tabs, history, editable paths, drive selection | M2 | Persisted with a recoverable settings file |
| Quick filter, type-ahead and mask-based marking | M2 | |
| Configurable shortcuts, menu and function-key strip | M2 | |
| Themes and extension colors | M2 | Light and Dark themes, or like Windows; names colored by group of file types |
| F3 viewer and F4 external editor | M2 | Streaming text/hex viewer |
| Explorer context menu | M2 | Acts on marked files |
| Drag-and-drop between panels and with Explorer | M2 | Routed through the job planner |
| Find files (Alt+F7) | M2 | Name, content, size and date filters; feed to panel |
| Copy, move, rename, create folder, recycle | M3 | Planned, cancellable, crash-identifiable jobs |
| Branch view (Ctrl+B) | M4 | Flat recursive view with relative paths |
| Multi-rename (Ctrl+M) | M5 | Preview, mask grammar, presets, safe undo |
| ZIP archives as folders, pack and extract | M6 | 7z, TAR and RAR reading evaluated: TAR and 7z recommended; RAR read through an installed WinRAR |
| Folder comparison | M7 | By name, size, date and optional content |
| Folder synchronization | M7 | Previewed plan, one- or two-way, through the job planner |
| Portable package and update notice | M8 | Opt-in update check |
| Native macOS frontend | M9 | AppKit, shared core |

## 2. Keep behavior shared and controls native

Start with two Cargo packages. Split modules into more crates only when a clear boundary emerges.

| Package | Owns | Dependency rule |
|---|---|---|
| `ferrum-core` | Panel state, commands, selection, directory snapshots, job planning, file operations, search, rename rules, folder comparison and sync planning, and archive access | No window handles, UI callbacks or toolkit types |
| `ferrum-windows` | Win32 message loop, virtual lists, menus, dialogs, shortcuts, shell integration, clipboard and accessibility | Calls the core and uses Microsoft's `windows` crate |
| `ferrum-macos` (M9) | AppKit windows, tables, menus, services and shortcuts using `objc2` and `objc2-app-kit` | Calls the same core through a separate native adapter |

Use Rust for the application and both frontends. Let the OS draw the controls. Keep unsafe platform calls in small adapter modules with documented lifetime, thread and ownership contracts. Exclude Qt, GTK, webviews and custom rendering engines.

### How input and results travel

1. A native event maps to a command such as `ToggleMarkAndAdvance`. The presenter updates the active panel immediately and returns the rows and status fields that changed.
2. A directory change increments that panel's request number. A worker enumerates entries in bounded batches. The UI thread never waits for disk, shell icons, network shares or archive reads.
3. A worker sends results through a bounded queue and wakes the native event loop. Post at most one wake-up message while results are pending, guarded by an atomic flag that the UI clears when it drains the queue. A thread's message queue holds at most 10,000 posted messages, so never post one per batch. The UI coalesces updates, drops obsolete requests and preserves the current item by identity across reordering.
4. The control requests visible row data from the in-memory snapshot. Keep focus, cursor and marked entries separate. Derive action targets from the marks, falling back to the cursor only when no files are marked.

Store original names as OS strings and paths. Never use a displayed string or row index as the source of a destructive operation. Record each target's file ID (`FILE_ID_INFO`), size and last-write time when it enters a plan. A source is stale when any of them changed before commit. Distinguish an archive member from a local path. Keep location-specific capabilities explicit so unsupported actions can be disabled with a reason.

## 3. Windows build sequence

### M0 · Establish a repeatable Windows build

- [x] Install Git, Visual Studio Build Tools with the **MSVC v143 x64/x86 build tools** component (`Microsoft.VisualStudio.Component.VC.Tools.x86.x64`, about 1.6 GB) and a Windows SDK, then Rust via rustup with the MSVC host (`rustup set default-host x86_64-pc-windows-msvc`). The full C++ workload with recommended components is not needed.
- [ ] Create the workspace, commit `Cargo.lock`, configure formatting and linting, and enable the required Win32 bindings. Use `ferrum-windows` as the package name and stage its release binary as `fn.exe` during packaging. This keeps the Rust keyword `fn` out of crate identifiers.
- [x] Launch a native window with a manifest that enables common controls v6, per-monitor v2 DPI awareness and `longPathAware`. Long paths also require the system `LongPathsEnabled` policy. Shell APIs (recycling, icons, context menus) can still be limited to `MAX_PATH`, so detect long paths before calling them and report the limitation instead of failing silently. Confirm normal exit from the message loop and clean resource disposal.
- [ ] Run the following checks on Windows CI and locally from PowerShell after creating the workspace.

```powershell
rustup default stable-x86_64-pc-windows-msvc
rustup component add rustfmt clippy
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --release --locked -p ferrum-windows
```

**Exit check.** A clean checkout builds without an IDE. The staged executable opens and exits as a standard user.

### M1 · Prove the two-panel interface

- [x] Implement one reusable panel with a path field, name, extension, size and modified columns, and a status line. Place two instances in a resizable split view.
- [x] Use `SysListView32` with `LVS_REPORT | LVS_OWNERDATA`. Set the virtual item count and serve `LVN_GETDISPINFO` from memory. Use `LVN_ODCACHEHINT` for prefetching. Keep sorting in the model. *(Prefetching is not needed while all row data is in memory; `LVN_ODCACHEHINT` becomes the trigger for icon loading.)*
- [x] Enumerate with `FindFirstFileExW` using `FindExInfoBasic` and `FIND_FIRST_EX_LARGE_FETCH`. Each entry already carries size, attributes and timestamps, so never make a per-file metadata call during listing.
- [x] Decide how marks reach accessibility before building custom draw. Either mirror marks into the control's selection state with `LVM_SETCALLBACKMASK` and `LVIS_SELECTED`, so UI Automation and Narrator see them while the model stays authoritative, or implement a custom UI Automation provider. Verify with Narrator and Accessibility Insights that the focused row and its marked state are announced. **Decision:** the list's own input is disabled (keys and clicks become model commands) and marks are pushed into native selection with `LVM_SETITEMSTATE`, the cursor into the focused state. MSAA reports marked rows as *selected* and the cursor row as *focused*. Checked with Narrator in M8; Accessibility Insights was not used.
- [x] Load shell icons and overlays on a worker thread with its own COM initialization. Show a generic icon until the real one arrives. Never call `SHGetFileInfo` or the system image list from the UI thread for an uncached entry.
  - Done: by default rows show generic glyphs by type from an embedded 7 KB subset of the Phosphor Fill font (MIT), like Total Commander's standard icons: no shell call, no third-party handlers in the process, sharp at every DPI, high-contrast aware, with a link arrow for shortcuts, symbolic links and junctions. `FERRUM_ICONS=programs` adds real icons for programs and shortcuts, `all` real icons with overlays for every entry, `none` turns icons off (until the options dialog exists). Real icons come from one STA worker, newest painted rows first, and are copied into the panel image list; a row keeps its glyph until its icon arrives. Limits: real icons are scaled from the system small-icon size; paths of `MAX_PATH` or longer keep their glyph.
- [x] Watch each visible directory with `ReadDirectoryChangesW`. Coalesce notifications, treat buffer overflow as a full rescan, apply changes to the snapshot by identity and preserve the cursor and marks. Refresh affected panels when a job finishes. Watching a network share must not block local panels.
  - Done: the load worker watches before listing, coalesces (50 ms quiet, 300 ms cap), stats changed names, and re-lists on overflow or bursts over 512 names; a deleted location shows "Cannot read". Changes land in 50–75 ms. "Refresh when a job finishes" comes free once jobs exist (M3). Still to check on a real network share.
- [x] Connect real directory workers. Support arrows, Page Up/Down, Home/End, Tab, Enter, Backspace and Insert. Restore the previous cursor when returning to a parent.
- [x] Use native custom-draw notifications for file colors and marks. Distinguish the active panel, focused row and marked files with borders or symbols as well as color. Respect high contrast, DPI scaling and system fonts. *(Cursor: filled bar in the active panel, frame in the inactive one. Marks: bold plus dark red, or the high-contrast hot-light color. Hidden and system entries are dimmed. Configurable extension colors come in M2.)*
- [ ] Add timings for input processing, enumeration, first visible rows and completed sorting. Run section 5 before expanding scope. *(Timings are logged with `FERRUM_TIMINGS=1`; the section 5 run is still to do.)*

**Exit check.** With 100,000 files in one panel, rapidly change folders in the other. Late batches never replace the current location. Selection survives sorting. A slow share cannot block local browsing. Files created, renamed or deleted by another program appear in the panel without losing the cursor. Narrator announces the focused row and whether it is marked.

### M2 · Finish everyday navigation

- [x] Add independent tabs, history, editable paths, drive selection, quick filtering, configurable shortcuts and mask-based marking. Persist tabs and column widths with a recoverable settings file.
  *(Done so far: per-panel history, with Alt+Left and Alt+Right, an Alt+Down menu, and the cursor restored on the entry it was on. Type-ahead by name prefix; repeating a letter cycles through its matches. Ctrl+S quick filter that applies while typing: a substring, or a mask when it has wildcards. It hides entries from the totals and targets, keeps their marks, and Esc removes it. Numpad + and − mark and unmark by mask, using Total Commander syntax (`;`, `|` exclusions, a trailing `\` for folders). Numpad * inverts the file marks; Shift+* includes folders. Editable path: Ctrl+L or a click on the path bar. It accepts relative, root-relative and quoted paths, `/`, bare drives and `%VARIABLES%`. A file opens its folder with the cursor on it, and a missing path keeps the edit open. Alt+F1 / Alt+F2 open a drive menu with the drive letters as mnemonics and the current drive preselected. Choosing a drive returns to the panel's last folder on it, or the root when already there. Tabs per panel: Ctrl+T copies the active tab, Ctrl+W closes it, Ctrl+Tab and Ctrl+Shift+Tab step through them, or click a tab. Each tab keeps its location, cursor entry, marks, filter, sort and history. The tab strip appears only with two or more tabs. The settings file is plain `key=value` text: it holds tabs with their sort, fixed-column widths at 96 DPI, the split, the active panel and the window placement. It is saved on exit and at session end through a temporary file, keeping the previous version as `.bak`. A damaged or torn file (no closing `end` line) is moved to `.damaged`, the backup is used and the user is told. Location: `FERRUM_SETTINGS`, else a portable `settings.ini` next to the exe, else `%APPDATA%\Ferrum Navigator`. Saved folders that are gone fall back to their nearest existing parent, and command-line paths replace the active tabs. Shortcuts: every command is a named action with a default chord from section 4. `key.<action>=<chords>` lines in the settings file remap them; Alt+F4 and plain cursor keys are reserved, and unusable lines are reported. `key.exit=F10` gives the Norton-style F10.)*
- [x] Add a compact menu and function-key strip. Offer a modern system theme and an optional charcoal, silver, teal and yellow Navigator palette. Avoid retro ornament. Make extension colors configurable.
  *(Done: a menu bar (Files, Mark, Navigate, Tabs, View, Options) and a function-key bar, both labelled with the shortcuts in effect. F3–F8 are greyed until their milestones. View switches between system colors and the Navigator palette and hides or shows the bar; both are saved. High contrast always uses system colors. `color=#rrggbb ext …` lines set extension colors. Options opens the settings file and reloads it while running; edits to shortcuts and colors survive the next save. The list headers keep system styling.)*
  *(Changed after 1.0.0: the Navigator palette became two themes, Light (very light grey, with the black on cyan cursor of Dos Navigator) and Dark (the colors of the user's Total Commander), and the default follows Windows; high contrast keeps the Windows colors. File lists use a monospaced font, Consolas 10 unless `font=` names another, and folders are bold. Names have one color per group of file types, 14 groups like the user's in Total Commander (PDF, e-books and presentations are one), with a contrast of at least 5.5:1 in both themes; icons are white (black in Light), and yellow for folders, archives and disk images; the cursor bar covers them and leaves their color. Files that can be run can be shown right after the folders. A right click marks, holding the button opens the Explorer menu, two slow clicks rename in place, and hovering colors nothing; `color=` lines still win. In Dark the menu bar and dialogs stay light. The program has an icon, a compass whose dial is two panels: `scripts/make-icon.ps1` draws it and `build.rs` embeds it without a resource compiler. All 27 live suites passed in the virtual machine; `m2` needed a rerun because its window was not in front the first time.)*
  *(Added after 1.0.0, like in Total Commander: a drive button with the volume name and free space above each panel, read on a thread; tab strips on both panels as soon as one has two tabs; a tab menu with names, two kinds of locks, copying to the other panel, and files of saved tabs; a menu of proportions on the gap between the panels; an Attr column; options for the extension next to the name and for columns that fit their content. Folders are shown as `[name]`, which can be switched off. Live checks: `verify-tabs.ps1`.)*
  *(Added after 1.0.0, like in Total Commander: the copy and move window has the paths typed before, a mask for the files to take, a rule for files that are there already (ask, overwrite all, older, smaller or larger ones, skip, keep both), skipping what cannot be read, replacing read-only files and copying to all marked folders of the other panel, and saves its options as the default. The advanced options are hidden until asked for. F2 queues a transfer behind those before it; Background sends a running one there, too. A bar above the function keys shows how far they are, and a click on it opens the list, where each can be paused, resumed, shown, started at once or cancelled. Progress shows a graph of the speed, the time left, both paths and the counts of files and bytes. Network drives that fail the system's copy or its question for data streams are read and asked in another way. Live checks: `verify-queue.ps1`, `verify-scale.ps1`.)*
- [x] Implement F3 as a bounded, streaming text/hex viewer. Use F4 to launch the configured external editor for local files. Show failures without losing the selection.
  *(Done: F3 opens the cursor file in its own window, reading only the visible rows through a 1 MB block cache, so a 60 MB file opens and jumps to its end at once. Text guesses UTF-8, UTF-16 LE/BE (with or without a byte-order mark) or Windows-1252, and wraps to the window. Binary data starts as hex. Keys: H hex, W wrap, E encoding, F7 or Ctrl+F find (case-insensitive, on a worker thread, Esc stops), F3 and Shift+F3 next and previous, continuing from the other end; Esc closes. Lines longer than 64 KB are paged approximately. F4 runs `editor=` from the settings file (a program and arguments, `%1` for the file; Notepad by default). A file that cannot be opened, a folder or a missing editor is reported and the panel keeps its cursor. Not yet: viewing the marked files in turn, a go-to-offset prompt, and Shift+F4 for a new file.)*
- [x] Show the Explorer context menu (`IContextMenu`) for the action targets from Shift+F10, the Menu key and right-click. Support drag-and-drop between panels and with Explorer using `IDropTarget` and `IDataObject`. Route dropped copies and moves through the job planner in section M3, not through the shell.
  *(Done: Shift+F10, the Menu key, Files > Context menu and right-click show the Explorer menu for the marked files, or the cursor file when nothing is marked. A right-click on empty space, or the `..` row, gives the folder's own menu (New, Paste, Properties). Shift adds the extended verbs; owner-drawn submenus (Send to, Open with) work. Rename is left out, since it needs Explorer's view. Dragging a marked row carries all marked files; an unmarked row carries itself. The drop target (Explorer, other programs) does the copy or move, and the watcher refreshes the panel. Dropping: files from the other panel, Explorer or any program that offers files can be dropped on a panel, or on a folder row to go into that folder. A drop copies, with Shift it moves; it opens the same window as F5 or F6 before anything is written. All files of one drop must come from one folder.)*
- [x] Add Alt+F7 find files: name masks, text content, size and date filters, streamed results, cancellation, and a "feed to panel" view that reuses branch-view commands once M4 exists.
  *(Done: Alt+F7 (Files > Find files) opens a find window over the active panel's folder; Alt+F7 again brings it back with its results. Fields: folders to search (`;` between several), subfolders on or off, name masks (a plain word matches anywhere in the name and also finds folders; `src\` finds folders only; `|` excludes), text in the files (UTF-8, UTF-16 and Windows-1252 in one pass, case folding for ASCII, optional match case), size at least and at most (`500`, `10k`, `2.5 MB`), and modified after and before (`2026-01-31` as local midnight, or `12h`, `7d`, `2w`, `1y` back from now). The search runs on its own thread; results stream into the list and the status bar shows progress. Esc stops it, and Esc again closes the window. Junctions and links are listed but not entered; folders and files that cannot be read are counted. In the results Enter goes to the file in the active panel, F3 views and F4 edits. "Feed to panel" came with M4. Not yet: saved searches, and searching inside archives.)*

- [x] Added after 1.0.0: Ctrl+A marks everything, Space marks like Insert and adds up the size of a folder. The extension stays beside the name in branch views and search results. All tool windows have the colors of the main window in Light and Dark (`skin.rs`); message boxes and file dialogs are drawn by Windows.
- [x] Added after 1.1.0: a settings window (`settings_window.rs`) with the pages General, Display and Programs takes the place of the check marks in the menus. The file is called `fn.ini`; it stays a plain `key=value` file, because paths with backslashes need no escaping in it and no package is needed. An old `settings.ini` is renamed. The window can move the settings beside `fn.exe` (portable) and back, with the memory of synchronized folders. The menu bar is dark in Dark (`menu_bar.rs`), through messages that Windows does not document; without them it stays light.
- [x] Added after 1.1.0: a moved file is flushed to the disk, and its original removed, on a second thread while the next file is copied; before, the job stood still meanwhile. At most four files wait. A copy that cannot be flushed keeps its original, which the report tells. The report after stopping says "13 of 52 items were moved" in a small window; only lists of files get the large one.
- [x] Added after 1.1.0: the Mark and View menus follow Total Commander. New are unmarking everything, marking by the extension under the cursor, saving and restoring marks (in memory, also what a job took off, and in a text file), copying names to the clipboard, comparing with the same files hidden, the filters "programs" and "only marked", unsorted and reversed order. The menus show the filter and the order in effect. They have no icons, because the icon font covers file types and not commands. Not there: brief and comment views, custom columns, the tree, thumbnails and panels one above the other.
- [x] Added after 1.1.0: a quick view panel (Ctrl+Q). It is the F3 viewer as a child window in place of the list of the inactive panel. It follows the cursor after 100 ms and reads on a thread, also files in archives; a file that is only online is not fetched. Tab goes into it and back. A file that changes is read again at the same place. Pictures are not drawn. For a folder it counts files, folders, bytes and the space used in whole clusters on a thread (`branch::contents`), and says how far it is.
- [x] Added after 1.1.0: own message windows (`dialogs::{tell, warn, ask, proceed}`) in place of `MessageBoxW`, except for an error before the main window exists. F7 opens a window (`new_folder.rs`) with typed names and placeholders (`rename::folder_names`); text in brackets that is no placeholder stays as it is. The conflict window has "Overwrite all". Windows are centered on the screen until the user moves them. `lock_split` in `fn.ini` locks the separator.
- [x] Changed after 1.1.0: the live suites are in the repository, in `scripts/live`. Their data, logs and what is special to one computer are in `local\`, which git ignores and which takes the place of the test folder named elsewhere in this plan. `scripts/build.ps1` builds the code as it is into `dist\dev\fn.exe`.

**Exit check.** A keyboard-only user can find, mark, inspect and return to the same files after switching tabs. The context menu acts on the marked files, not the row under the mouse alone. Opening a multi-gigabyte file does not allocate its full size.

### M3 · Make local operations reliable

- [x] Implement F5 copy, F6 move/rename, F7 create folder and F8 recycle. Resolve the opposite panel as the default destination. Show paths, item counts and overwrite choices before committing conflicts.
  *(Done: F7 asks for a name, prefilled with the cursor name; `a\b\c` makes every level, and the cursor lands on the new folder. Names Windows refuses (`<>:"|?*`, a trailing dot or space, `CON`, `NUL.txt`) and existing names are explained, and the prompt stays open to fix them. F8 or Del recycles the marked items, or the cursor item, after a confirmation naming them (Yes by default). Shift+F8 or Shift+Del deletes permanently after a warning where No is the default. Deleting runs through `IFileOperation` on its own thread with `FOFX_RECYCLEONDELETE` and `FOF_WANTNUKEWARNING`, so an item the bin cannot take stops for the shell's permanent-delete question. F5 and F6 open one window that asks where to (the other panel, or a new name when both panels show the same folder), with options to compare contents and to leave out links. Existing items are listed with size and date on both sides, and nothing is written until each has a decision: overwrite, overwrite older, skip or keep both, for the selected rows or for all. Refused items are named with the reason. Until the job starts the panels wait; then they can be used again. Work shorter than 0.4 s shows no progress; longer work shows bytes, speed and Stop. A failure asks: retry, skip, skip all or stop. A report appears only when something did not go as planned. Afterwards both panels are re-listed and the marks of finished items go. Closing the app during a job asks, stops it cleanly and then exits. Shift+F6 renames the cursor item in the status row, with the name selected without its extension; it never replaces anything.)*
- [x] Build an operation plan before writing. Reject self-copy, recursive destinations and stale sources. Treat junctions and symlinks explicitly. Do not follow directory reparse points by default.
  *(Done in the core, used by F5 and F6: `ferrum_core::plan` reads the sources and the destination and writes nothing. It refuses an item copied onto itself, a folder into itself, an item over the folder that holds it, and sources that are gone, also when the paths differ by case, short names or junctions. Folders with the same name merge; a file over a file needs a decision (overwrite, overwrite older, skip, keep both); items of different kinds can only be skipped or kept beside each other. Junctions and symbolic links are kept as links or skipped, never followed, and never merged into at the destination. Same-volume moves become one rename per item. Every file carries the size and time seen while planning, for the source and for a target it may replace, so the job can refuse files that changed since.)*
- [x] Run jobs off the UI thread with progress, cooperative cancellation and per-item outcomes. Stage copies in the destination directory. Perform same-volume moves as an atomic `MoveFileExW` rename without copying. For cross-volume moves, remove the source only after a successful copy, verification and destination commit.
  *(Done. `ferrum_core::job` runs a plan on its own thread. Each file is copied beside its target under a `~fn-….tmp` name, checked for size and time (optionally every byte), and renamed into place only if the target is still absent or still the file that was approved. A moved file's source goes last, after the copy was flushed to the disk, and only if it did not change meanwhile. A failure asks: retry, skip, skip all or stop. The report lists what was done, failed, kept, lost or not run, and any temporary file left behind. Same-volume moves are one `MoveFileExW` each, never allowed to copy; volumes are compared by their real paths, and an unsure answer means copying. A read-only file at the target is not replaced.)*
- [x] Define copy fidelity. Preserve timestamps, attributes and alternate data streams (`CopyFileExW` copies streams). Make ACLs, sparse and compressed state, and hard links explicit options with documented defaults. Report anything the destination cannot hold, such as streams on FAT32, instead of dropping it silently.
  *(Always kept: contents, modification and creation times, attributes, data streams (also on folders) and links. By default the rest works as in Explorer: permissions and compression come from the destination folder, sparse files become ordinary ones and hard links separate files. Three boxes in the copy window, off by default, keep more. **Permissions:** entries set on the item itself, and whether it inherits; not owner or auditing, which need administrator rights. **Sparse and compressed files:** holes are left out by copying only the used ranges. **Hard links:** names of one file that are copied together stay one file. EFS-encrypted files fail rather than be written decrypted. Whatever the destination cannot hold is reported; a move then keeps its source if streams or requested permissions would be lost, but not for the mark of a downloaded file, storage or hard links. Checked on NTFS by unit tests and `verify-keep.ps1`. Not checked on a real FAT32 or exFAT drive, by choice: that part of the script needs the test disks from `fat-disks.ps1` and administrator rights.)*
- [x] Define verification. By default compare size and timestamps after the copy and before removing a moved source. Offer full hash verification as an option, since it doubles the read I/O.
  *(Done: size and time by default; "Compare contents after copying" reads both files again and compares every byte. It is a direct comparison rather than a hash, and Windows may answer it from its cache.)*
- [x] Use the Windows Recycle Bin when available, through `IFileOperation` with `FOFX_RECYCLEONDELETE` and `FOF_WANTNUKEWARNING`. Without those flags the shell can delete permanently when a file is too large for the bin or lives on a share or removable drive. If recycling is unavailable, stop and require a separate explicit decision before permanent deletion. Never silently fall back.
  *(Done. The two flags are not enough: with them, a file on a network share is still deleted for good without a question. So a progress sink looks at each item just before it goes and stops the operation when the shell does not mean to recycle it; the message points to Shift+F8. For a file too big for the bin the shell asks itself.)*
- [x] Preserve enough job state to identify partial work after a crash. Never automatically replay destructive actions on restart.
  *(Done: a running job keeps a small record in `jobs` beside the settings file, with a line before and after each step, and removes it when it ends. At the next start a record whose program is gone is explained: what was copied from where to where, how far it got, and where the last item stands now. The only thing offered is deleting the unfinished `~fn-….tmp` copy; nothing is continued or repeated. The record survives a crash of the program; after a power failure its last lines may be missing, so temporary files are looked for by the job's name too. If the record cannot be written, the job runs without one.)*

**Exit check.** Inject access denied, disk full, conflicting destinations, interrupted copies, locked files and disconnected drives. Recycle a file larger than the bin's quota and a file on a network share, and confirm that both stop for an explicit decision. Check that copied files keep their timestamps, attributes and streams. Verify fixture contents independently. No failed move loses its source and no unapproved overwrite occurs.

*(Checked with real faults by `verify-faults.ps1` in the test folder: unreadable file, folder that takes no files, target changed after approval, source that cannot be deleted, full disk, a drive that vanishes, the program killed during a move, a file too big for the bin, and a share reached through `\\localhost`. Locked files and conflicts are in `verify-copy.ps1`; damaged and truncated copies in the unit tests. Not checked: FAT32 or exFAT, a second physical drive, a remote server, and a power failure.)*

### M4 · Branch view

- [x] Make Ctrl+B toggle a recursive, flat view rooted at the active directory. Stream files with a relative-path column, optional depth limit, exclusions and a count of unreadable locations. Allow cancellation and immediate return.
  *(Done. Files only, with a sortable Folder column. Ctrl+Shift+B asks for `levels|patterns to leave out`, for example `2|.git\;*.tmp`, and the answer is remembered. Junctions and symbolic links are counted but not entered. Esc stops a scan and keeps what was found. Ctrl+B, Backspace and `..` return to the folder with its cursor, marks and filter. A branch view belongs to its tab and is not saved between runs. It does not watch the folders: it follows Ferrum's own copies, moves, renames and deletes in either panel, and Ctrl+R scans again for anything else.)*
- [x] Reuse normal panel commands. Track identical basenames in separate folders independently. When flattening a copy would collide, show the conflicts and offer to preserve relative paths.
  *(Done. Copies go flat by default, or with their folders when "Keep relative folders" is ticked. When names collide in a flat copy the window lists what would be left out and offers "Keep folders". A move that keeps folders leaves the source folders in place. The Explorer menu and dragging work for files of several folders. Drops from several folders of one drive are accepted too.)*
- [x] Keep incomplete results visibly labeled. A bulk operation snapshots its exact targets before confirmation. Later arrivals cannot join the job.
  *(Done: the status line starts with INCOMPLETE while scanning, after a stop, and when folders could not be read. Copy, move and delete questions repeat it.)*
- [x] Feed find results to a panel, as an ordinary list like the branch view. Moved here from M2.
  *(Done: "Feed to panel" in the find window lists what was found so far in the active panel, with the Folder column. All panel commands work as in a branch view. The list is fixed: nothing new joins it, renamed items stay in it under their new name, and Ctrl+R drops what is gone. Results of an unfinished or stopped search, or one that could not read everything, are labeled INCOMPLETE. Folders can be in the list; a marked folder takes marked items inside it along once. Ctrl+B, Backspace and `..` return to the folder from before. Results from different drives cannot share one panel. Checked by `verify-find.ps1`.)*

**Exit check.** Select two identically named files in different directories, sort during scanning, copy both with paths preserved, then leave branch view. The original location and cursor return intact.

*(Passed: `verify-branch.ps1`, on 6,000 folders.)*

### M5 · Multi-rename

- [x] Ctrl+M opens a native preview table of source path, proposed name and validation result. Start with name, extension, counter, case conversion, search/replace, regular expressions and reusable presets.
  *(Done: `multi_rename.rs`. The order is masks, then search and replace on the whole name, then case. Presets are saved in the settings file as `rename_preset=`. Regular expressions use the `regex` crate, MIT OR Apache-2.0, three packages built.)*
- [x] Specify the rename mask grammar before building the parser: `[N]` name, `[E]` extension, `[C]` counter with optional start, step and width (`[C:3]` for three digits, `[C10+5:3]` to start at 10 in steps of 5), `[N2-5]` name characters 2 to 5, `[P]` parent folder name, `[Y][M][D]` modified date, and `[[` / `]]` for literal brackets. Report an unknown or malformed placeholder in the preview instead of passing it through.
  *(Done: the grammar stands at the top of `ferrum-core/src/rename.rs`. `[N2]` and `[N2-]` work too, ranges also apply to `[E]` and `[P]`, and folders have no extension.)*
- [x] Freeze the input order for counters. Validate names per destination directory, including reserved Windows names, trailing dots and spaces, case-only changes, duplicate outputs and existing unselected files.
  *(Done: the order is that of the panel when the window opens. Rename stays disabled while any item has a problem.)*
- [x] Ask each directory whether it is case-sensitive (`FILE_CASE_SENSITIVE_INFO`, set on folders used by WSL) instead of assuming case-insensitive NTFS. Apply duplicate and case-only rules according to the answer.
  *(Done, but tried with simulated folders only: making a real case-sensitive folder was refused without administrator rights.)*
- [x] Recheck sources and destinations at commit time. Resolve swaps and cycles through unique temporary names. Record each step so interrupted jobs can be inspected and safely reversed where possible.
  *(Done: `rename_job.rs`. If anything is in the way at the start, nothing is renamed. A cycle is completed or put back. After a crash the next start offers the old names.)*
- [x] Offer undo only when the affected entries still match the recorded changes. Report conflicts instead of overwriting intervening edits.
  *(Done: "Undo last" covers the last multi-rename of the session. It is all or nothing when a file was exchanged or an old name is taken. A file that was only edited is still the same file.)*
- [x] Added after 1.0.0: the window is arranged like the Multi-Rename Tool of Total Commander, without plugins, and opens maximized. More placeholders (`[A]`, `[G]`, `[S]`, dates and times, ranges from the end, case from a place on, environment variables), buttons and a range window to insert them, a counter defined beside them, several search texts, only the first place, with or without the extension, whole-name substitution, names from a text file or the editor, sorting by a column, a result list, and the masks and texts typed before. Live checks: `verify-rename.ps1`.

**Exit check.** Test swaps, three-way cycles, case-only renames, duplicate targets, mixed parent directories, a case-sensitive folder, cancellation and restart midway through a job. Preview alone never writes files.

*(Passed: `verify-rename.ps1` and unit tests, on 3,000 files for cancellation and restart. The case-sensitive folder was simulated, not real.)*

### M6 · Archives as folders

- [x] Begin with ZIP. Enter opens an archive, Backspace leaves its root, F3 previews a member, F5 extracts or adds files, Alt+F5 packs and Alt+F9 extracts. Keep unsupported edit and move commands disabled.
  *(Slice 1 done, browsing and viewing: Enter on a `.zip` file opens it like a folder, also from a typed path, the history and saved tabs. Backspace leaves it. F3 or Enter views a file inside; it is unpacked and checked once on a thread (Esc stops), then read where needed, so large files need little memory and nothing is written to the disk. The branch view works inside. All commands that need real files say why they are not available. An archive that changes on the disk is shown again on Ctrl+R, not by itself. Checked by `verify-zip.ps1`. Slice 2 done, extracting: F5 inside an archive copies out through the same job as any copy, so conflicts, staging, checking and stopping work alike. Alt+F9 unpacks one or several archives, each into a folder with its name unless that is switched off. Dates, attributes and the mark of a downloaded archive are passed on. Checked by `verify-unpack.ps1`. Slice 3 done, packing: Alt+F5 makes a ZIP archive or adds to one, F5 copies into the archive the other panel shows, or any typed one. Conflicts are decided as in any copy. Junctions and symbolic links are left out and listed. Data streams and permissions of the packed files are not kept, as ZIP has no common way for them. Checked by `verify-pack.ps1`, with .NET and `tar` reading the result. Not done, and not planned here: moving into or deleting from an archive, archives within archives, copying from one archive straight into another, dragging files in or out, setting a password.)*
- [x] Index the directory once per archive revision. Read member data on demand. Build replacements beside the original, verify them and check the original has not changed before replacement.
  *(Reading done: `ferrum-core/src/zip.rs`, our own reader for stored and Deflate members, ZIP64, UTF-8 and code page 437 names. Unpacking uses `miniz_oxide`, MIT OR Zlib OR Apache-2.0, two packages. Files with a password and other methods are listed and refused with the reason. Writing done: `ferrum-core/src/pack.rs`. The new archive is built beside the old one, new files first and then everything old as it was, unread, so also files we could not unpack stay. All new files are read back with their checksums, and the old archive must still be the same before it is replaced. Compression level 4: twice as fast as the usual 6, with results at most 2% larger where measured. Files over 4 GB and more than 65,535 files work.)*
- [x] Reject absolute paths, parent traversal, device paths and unsafe links. Verify destination containment, including existing junctions. Bound expanded bytes and entry counts. Prompt before exceeding configured limits.
  *(For browsing: names that lead outside the archive are not listed, and the status line counts them. Of several members with one name, compared without regard to case, the last is shown. For extracting: names Windows cannot have and symbolic links are left out and listed before anything is written. A junction at the destination is a conflict and never followed, and an archive is never replaced by a file it holds. More than 10 GB or 100,000 files (`unpack_ask_gb`, `unpack_ask_files` in the settings file), or more than the drive has free, asks first. A file that unpacks to another size than recorded is stopped and removed. Running out of space midway was not tried on a full drive.)*
- [x] Evaluate 7z, TAR variants and RAR reading after ZIP passes. Check each dependency's license, supported operations and memory use before adopting it. *(Evaluated 2026-12-22; TAR, 7z and RAR reading then built the same day, see below. Speed and memory measured on 253 MB of programs and source text; "damaged" is 40 seconds of randomly altered archives per library.)*

  | Format | Library | License | New packages | Program grows by | Speed | Peak memory | Damaged input |
  |---|---|---|---|---|---|---|---|
  | TAR | own reader | – | 0 | not measured | – | – | to be written |
  | .gz | `miniz_oxide`, already in use | MIT/Zlib/Apache-2.0 | 0 | – | not measured | – | tested with ZIP |
  | .zst | `ruzstd` 0.9.1 | MIT | 2 | 111 KB | 494 MB/s | 3 MB | no panic |
  | .bz2 | `bzip2` 0.6.1 (`libbz2-rs-sys`) | MIT/Apache-2.0, bzip2 | 2 | 38 KB | 66 MB/s | 3 MB | no panic |
  | .xz | `lzma-rust2` | Apache-2.0 | 11 alone, 8 on top of 7z | 66 KB | 140 MB/s | 12 MB | no panic |
  | 7z | `sevenz-rust2` 0.29.0 | Apache-2.0 | 4 | 287 KB | 185 MB/s | 12 MB | no panic |
  | RAR | `rars` 0.13.5 | Apache-2.0 | 13 | about 1.7 MB | not measured | not measured | no panic |

  - **Built: TAR and 7z reading** (`tar.rs`, `unzip.rs`, `seven.rs`, `packed.rs` in `ferrum-core`): browse, F3, F5 out, Alt+F9 for `.tar`, `.tar.gz`/`.tgz`, `.tar.bz2`/`.tbz2`, `.tar.xz`/`.txz`, `.tar.zst`/`.tzst` and `.7z`. 7z also with BZip2, at no further package. The format is told by the contents, not the name. Files are unpacked in the archive's order, so a compressed TAR is read twice in all: for the index and for the files. A long index shows its progress, and Esc goes back. Decoders may use up to 1 GB. Hard links in TAR become copies; symbolic links are left out and listed; sparse files, passwords and PPMd are refused with the reason. F3 holds a file in memory, up to 256 MB, but for a plain TAR. Checked by `verify-tar.ps1` with archives made by Windows' `tar`, and by an extra test (`FERRUM_ARCHIVES` names a folder) with eleven 7z samples of other origin, among them LZMA2 with BCJ2, BZip2, Delta and an encrypted one.
  - **Was recommended:** TAR with all four compressions, and 7z, for reading and unpacking only. All of it is Rust, none needs a C compiler. Memory depends on the dictionary an archive asks for; the 7z and xz libraries accept a limit.
  - **7z limits:** without further packages no passwords (about 15 more) and no PPMd or BZip2 inside 7z. 7-Zip's usual LZMA and LZMA2 work.
  - **No index:** a compressed TAR must be read from the start to be listed, and a file in it or in a solid 7z needs everything before it unpacked. Listing needs progress and Esc, and unpacking has to go in the archive's own order.
  - **RAR: through an installed WinRAR**, as Michael suggested; built on 2026-12-22 (`ferrum-core/src/rar.rs`, no new package). The line `winrar=` in the settings file names its folder. We read the index ourselves (RAR 1.5 to 5 formats), so browsing works without WinRAR and names are exact: UnRAR 5.11 loses letters when it lists to a pipe. `UnRAR.exe` or `Rar.exe` only prints contents to a pipe, and we write the files. It therefore never chooses where a file goes, and size and CRC-32 are checked. One start unpacks many files, in the archive's order. F3 holds the file in memory, up to 256 MB. Not supported: passwords, archives in several parts, self-extracting ones, making or changing RAR archives (`Rar.exe` could do it later). WinRAR before 7.13 has known security holes, so a current one is advisable. Checked by `verify-rar.ps1` and three tests that need WinRAR: `cargo test -p ferrum-core rar:: -- --ignored` with `FERRUM_WINRAR` set.
  - **RAR libraries: not needed.** `unrar` is C++ (needs a C++ compiler) and its license forbids using it to make a RAR archiver. `rars` has a plain license and read 105 of 205 sample files whole; nearly all others were encrypted or split, which were not enabled or tried. But it is a very large (about 200,000 lines), new library begun as an experiment with AI agents.
  - **Not through Windows:** the system's own `tar.exe` 3.8.9 crashes when packing a file named "Grüße.txt" on this PC and cannot list such names; its library has no documented interface that we found.

**Exit check.** Test large ZIPs, non-ASCII names, corrupt data, duplicates, traversal attempts, insufficient space and cancellation. A failed rewrite leaves the original intact. No extraction escapes the chosen destination.

*(Passed for ZIP, but for insufficient space: only the warning beforehand was tried, not a drive that fills up.)*

- [x] Added after 1.0.0: packing also writes 7z, TAR, TGZ and GZ (`pack_new.rs`, with the encoder of `sevenz-rust2`; no new package), and RAR through the `Rar.exe` of an installed WinRAR. The window has the packers, a compression rate, "Move to archive" and an archive per item, like Total Commander. Only ZIP archives can be added to; the others are written new, under a temporary name, and read back before they get their own. A single `.gz` file opens as an archive, too. Left out: several disks, self-extracting archives and passwords.

### M7 · Folder comparison and synchronization

- [x] Shift+F2 compares the two panels' current directories: mark files that are newer, missing or different on each side, and show a summary. Compare by name, size and modified time by default, with optional byte-by-byte or hash comparison. Allow a configurable timestamp tolerance for FAT and network volumes.
  - **Built** (`compare.rs`): compares on a thread and then marks files that are only on one side, newer or different, and folders that are only on one side; a message sums it up. Folders on both sides are counted, not looked into; branch views in both panels compare whole trees. Names match without regard to case, exact ones first. Ctrl+F2 compares files of the same size byte by byte, with progress and Esc (Ctrl+Shift+F2 is often taken by other programs). `compare_seconds=2` in the settings is the tolerance. Marks nothing if a panel changed meanwhile. Links and unreadable files are named, never called the same. Files in archives are compared too, see below. Checked by `verify-compare.ps1`.
- [x] Open a synchronization view for two directory trees. Scan both sides on workers with cancellation and stream results into a native virtual list showing relative path, left and right size and time, and the proposed action (copy left, copy right, delete, skip, conflict).
  - **Built** (`sync.rs`, `sync_window.rs`): Ctrl+Shift+S opens a window for it. Both trees are walked together, folder by folder, optionally comparing contents. Directions: both ways, update left/right, mirror to left/right; changing it needs no new scan. A folder that cannot be read on either side is one skipped row, so nothing in it can look missing and be deleted. A folder that holds items left out by the mask is never proposed for deletion. Same date but different size, a file against a folder, links to different places, and names the other side cannot hold are conflicts. The same or nested folders are refused, also through links. Checked by `verify-sync.ps1`; 20,000 files take about 0.15 s when cached.
- [x] Support one-way (mirror or update) and two-way modes, include/exclude masks, subdirectory recursion, symlink and junction handling consistent with M3, and case-only differences according to each directory's case sensitivity.
- [x] Never act on a scan directly. Build a full operation plan from the reviewed rows, show counts and bytes per action, and require confirmation. Execute it through the M3 job engine with the same staging, verification, recycle and conflict rules. Recheck each item at commit time and report items that changed since the scan instead of overwriting them.
  - **Built, one way** (`sync_plan.rs`): the action of the selected rows can be changed (copy right or left, delete, skip, as proposed; Del and Ctrl+A in the list). A folder takes what is in it along, and is itself kept or made as its items require. "Synchronize..." shows counts, bytes and how many files are replaced, also newer ones by older; No is the default when anything is replaced or deleted. Only a comparison that came to its end can be carried out. Copies run first, deletions last. Just before each step the source, the file to replace or the item to delete is compared with the scan; a folder is deleted in one piece only if nothing in it is new or changed. A folder replaced by a link or file leaves its items out. Afterwards the same folders are compared again, so what is left shows. Files that are replaced do not go to the Recycle Bin. Checked by `verify-syncrun.ps1`, including the exit check below for one-way modes; 40 single deletions take about 1 s.
- [x] Mark items that exist on both sides but changed on both since the last sync as conflicts. Never resolve a conflict automatically. Deletions in mirror mode go to the Recycle Bin, with the M3 rules when it is unavailable.
  - **Built** (`sync_memory.rs`): "Both ways" passes on what is new, changed or deleted since the last synchronization. Changed on both sides, deleted on one and changed on the other, or new on both and different: a conflict until the user picks a side. The memory is one text file per pair of folders in the `sync` folder beside the settings, with names, sizes and dates; it holds for exchanged sides, but not for another disk with the same drive letter. The first time, or when the file is missing or damaged, nothing counts as deleted and the newer file wins. A side that is suddenly empty gives conflicts, not deletions. Comparing with a mask or without subfolders forgets nothing about the rest. It is renewed after a synchronization in any mode and by later complete comparisons of these folders. Checked by `verify-synctwo.ps1`.
- [x] Reuse the core comparison and plan logic for archives in read-only comparison, so a ZIP can be compared with a folder.
  - **Built:** either side of the synchronization view, or both, can be an archive or a folder in one, in every format that can be browsed. The window then only shows what differs: no action is proposed, nothing can be chosen or run, and nothing is remembered. Contents are compared by CRC-32, the checksum ZIP, RAR and 7z have in their index, so these are not unpacked and damage in an archive does not show here. TAR has none: a compressed one is unpacked once, in order, and its checksums are kept while the program runs. A CRC-32 finds accidental differences, not ones made on purpose. Ctrl+F2 in the panels works with archives the same way. F3 views the files. Links in archives are not compared. Members that are not shown for their names are mentioned in the status bar. Checked by `verify-syncarchive.ps1`.
- [x] Added after 1.0.0: the window is arranged like that of Total Commander and opens maximized. Both sides stand beside the sign for the action, in its color; what is shown is limited by sign and by one or both sides; only what is marked in the panels, empty folders and ignored dates can be chosen; the masks typed before are kept. A last column keeps the action and its reason in words.

**Exit check.** Synchronize two fixture trees containing new, deleted, modified, conflicting, case-only and identically timestamped but different files. Edit a file between scan and commit and confirm it is reported, not overwritten. Cancel midway and confirm both trees are consistent and the remaining plan is identifiable. Verify the result against independently computed fixture hashes.

### M8 · Ship Windows 1.0

Slices: 1 the package, 2 the opt-in update check, 3 the regression pass on this PC (accessibility, displays, paths, responsiveness targets of section 5, scenario of section 6), 4 signing decision, clean machine, version 1.0.0 and tag.

- [x] Run all gates on a clean Windows 11 x64 machine as a standard user. Recheck keyboard focus, Narrator, high contrast, mixed-DPI displays, long paths, UNC paths and removable drives. Accessibility is designed in M1; this is the full regression pass, not the first check.
  - **Done on the development PC, by script:** the scenario of section 6 (`verify-scenario.ps1`); what screen readers get, read through UI Automation, in all windows (`verify-access.ps1`); paths of 378 characters, on a drive and on a share (`verify-paths.ps1`); three displays with 200 % and 150 % (`verify-dpi.ps1`); the targets of section 5 (`measure.ps1`, results there).
  - **Found and fixed:** a typed path on a server that does not answer froze the window for 20 seconds and more, and so could the drive menu, saved tabs on a network drive and the folders of Find files; the window now waits 50 ms at most and leaves the rest to the loader (`probe.rs`). A saved tab on a network drive was dropped when the server was off. The lists of three windows had no name for screen readers and the path field had a wrong one (`accessible.rs`). A failed delete of a long path on a share gave a wrong reason.
  - **Known:** renaming or making a folder in a panel whose server has just stopped answering still waits for Windows. The text in the viewer is not read out. Windows does not delete paths beyond 260 characters on a share.
  - **Done by hand by the user, all passed:** Narrator, a contrast theme, and a USB stick pulled out while its folder was showing.
  - **Done on a clean Windows 11, after the release:** all 27 live suites and `verify-clean.ps1` with the published ZIP, in a virtual machine, see the exit check. No defect found in the program. Five scripts had assumed things about the development PC (visible file extensions, disk speed, a Recycle Bin that refuses very long paths) and were corrected. `verify-keep.ps1` failed once there and then passed four times unchanged; the cause is not known. Narrator, the contrast theme, several displays and the USB stick were checked on the development PC only.
- [x] Publish a portable ZIP containing `fn.exe`, license texts, third-party notices, checksums, release notes and a shortcut guide. Document the settings location, backup and recovery process.
  - **Published** as [v1.0.0](https://github.com/michael-kopt/FerrumNavigator/releases/tag/v1.0.0) (`scripts/package.ps1`, `docs/`): `dist\fn-<version>-windows-x64.zip` with a checksum file beside it. `README.txt` covers settings, backup and recovery, `RELEASE-NOTES.txt` what is not supported, also in archives, and `SHORTCUTS.txt` all keys; a unit test compares it with the program's own table. The C runtime is linked in, because `fn.exe` would otherwise need `VCRUNTIME140.dll`, which a new Windows lacks; packing fails if that comes back. All 38 packages have permissive licenses, so MIT OR Apache-2.0 stands. Checked by `verify-package.ps1`.
  - **Differs from section 4:** there is no "F10 quits" option. Space marks and counts folder sizes since 1.1.0.
  - **Pipelines** (`.github`): `ci.yml` checks, tests and packs every change, `security.yml` runs CodeQL and cargo-deny (`deny.toml`) on every change and weekly, Dependabot proposes updates, and `release.yml` signs where a package was built and prepares a draft release.
- [x] Add an opt-in update check that compares the running version with the latest published release and links to its notes and download. Never download or replace the executable automatically in 1.0. Respect offline use and make the check easy to turn off.
  - **Built** (`update.rs`, `update_check.rs`): Options > "Look for updates at start" (off by default, once a day, `update_check=` in the settings file) and "Look for updates now". It asks `github.com/michael-kopt/FerrumNavigator/releases/latest` through WinHTTP, no new package, and reads the version from the address GitHub redirects to. It sends no version or identification. A newer version shows as an item in the menu bar, never as a window; the item offers the release page in the browser. Failures are told only when the check was asked for. Release tags must be `v1.2.3`; pre-releases are not offered. Checked by `verify-update.ps1` against a server on this PC. **Open:** the real GitHub over HTTPS, to be tried with the first published release.
- [x] Decide on code signing. An unsigned `fn.exe` triggers Microsoft Defender SmartScreen warnings until it builds reputation. Document the warning and checksum verification if 1.0 ships unsigned. Decide separately on signed installers.
  - **Decision:** 1.0 ships unsigned, and only as a ZIP, without an installer. `README.txt` explains the SmartScreen warning, how to compare the checksum, and that Smart App Control can block unsigned programs without a way around it. **Open:** seeing the warning on the clean machine, with the ZIP downloaded by a browser.
- [x] Tag the tested commit, retain performance results and list unsupported archive operations. Require explicit review of any unresolved risk of data loss.

**Exit check.** The packaged build passes section 6 on a second Windows installation without development tools. No known data-loss defect remains open.

**Met after the release.** 1.0 was published without this test, because there was no second PC. It was then made up for with the published ZIP on a new Windows 11 Pro (10.0.26300) in a VMware machine without development tools: `verify-clean.ps1` passed before anything else was added (only DLLs in the Windows folder are loaded, no Visual C++ runtime), then all live suites, `verify-scenario.ps1` for section 6 among them. PowerShell 7 and WinRAR were added for the suites. The test account was a member of Administrators, for the suites that use `\\localhost\C$`; the program itself ran without administrator rights. VMware Tools had brought the Visual C++ runtime along, which the program does not load. **Still open:** the SmartScreen warning, since the ZIP was copied in and not downloaded by a browser.

## 4. Keyboard contract

| Default | Action |
|---|---|
| Tab / Enter / Backspace | Switch panel / open item / go up |
| Alt+F1 / Alt+F2 | Drive selection for the left / right panel |
| Ctrl+T / Ctrl+W / Ctrl+Tab | New tab / close tab / next tab |
| Ctrl+S / typing a letter | Quick filter / jump to the first matching name |
| Alt+Left / Alt+Right / Alt+Down | History back / forward / history list |
| Alt+F7 | Find files |
| Shift+F2 / Ctrl+F2 | Compare panels / by contents |
| Ctrl+Shift+S | Synchronize directories |
| Shift+F10 / Menu key | Explorer context menu for the targets |
| Insert / Space | Toggle mark and advance / toggle mark or request folder size |
| Numpad + / − / * | Select by mask / deselect by mask / invert marks |
| F3 / F4 | View / edit |
| F5 / F6 / F7 / F8 | Copy / move or rename / create directory / recycle |
| Shift+F6 | Rename in place |
| Ctrl+B / Ctrl+M | Branch view / multi-rename |
| Alt+F5 / Alt+F9 | Pack / extract |
| Ctrl+R / Ctrl+F3–F6 | Refresh panel / sort by name, extension, date, size |
| Esc | Cancel the focused interaction or dismiss its dialog |
| F10 / Alt+F4 | Activate the menu bar (Windows convention) / quit |

F10 follows the Windows convention and opens the menu bar. Offer "F10 quits" as an option for users coming from Norton-style file managers. Never intercept Alt+F4.

Route shortcuts by focus. Typing in an editor or filename field must not trigger panel operations. Show the effective shortcut next to the command and allow remapping.

## 5. Responsiveness checks

Use a release build on the Windows development machine. Compare with Total Commander on the same display, drive and fixtures, matching sort mode, visible columns, icon settings and cache conditions. Separate process startup from navigation in a running process. Record hardware, refresh rate, Windows build, software versions and commit.

| Test | Method | Proposed acceptance target |
|---|---|---|
| Startup | Measure process start to first usable two-panel window over 20 launches. Separate first launch from warm launches. | Warm median under 300 ms |
| Keyboard | Record 200 arrow, Insert and Tab events during idle and background work. Measure visible feedback with synchronized input/video capture where available. | 95th percentile within one display refresh of Total Commander |
| Scrolling | Use 1,000, 100,000 and 1,000,000 entries. Scroll for 30 seconds while changing selection. | At 60 Hz, 99th percentile interval between presented frames at most 33 ms |
| Directory entry | Time Enter to first visible rows and separately to stable sort in a cached 100,000-file folder. | First rows within 100 ms at the median |
| Concurrent work | Scan a deep tree while copying, changing directories and marking rows. Repeat with a stalled share. | No local UI stall above 100 ms attributable to background work |
| Resource use | Record private working set, idle CPU, handle count and memory after 100 navigation cycles. | No sustained growth after caches settle |

Treat the numbers as provisional engineering goals. Report the median, 95th percentile and worst outliers when sample size permits. Label event-handler timings separately from visible latency. Use an in-memory million-row fixture for rendering and a real directory for filesystem measurements. Never combine those results. If a target fails, profile the failing step before changing UI technology.

**Results, 23 December 2026** (`measure.ps1`; i9-13980HX, 32 GB, Windows 11 build 26300, build before 1.0.0). Times end when the window has painted; the display's own delay is not included. The PC was in use, and results varied by up to a factor of two between runs. The last run:

| Test | Median | 95 % | 99 % | Worst |
|---|---|---|---|---|
| Start, warm, 20 times | 162 ms | 180 ms | | 180 ms |
| First rows of 100,000 files | 35 ms | 45 ms | | 45 ms |
| 100,000 files complete and sorted | 52 ms | 63 ms | | 63 ms |
| Arrow and Insert, idle | 7 ms | 10 ms | 12 ms | 14 ms |
| Arrow and Insert, during a copy and a search | 6 ms | 12 ms | 37 ms | 46 ms |
| Page down, 100,000 files | 22 ms | 27 ms | 29 ms | 43 ms |
| Page down, 1,000,000 rows (a ZIP) | 22 ms | 26 ms | 29 ms | 37 ms |
| Window answers, during a copy and a search | 1 ms | 5 ms | 21 ms | 38 ms |
| Window answers, a server is silent | 0 ms | 3 ms | 4 ms | 57 ms |

210 folder changes added 0.3 MB and no handles; at rest it uses no processor time. A million rows take 470 MB. Of four runs with a million rows one missed the 33 ms at 99 % (50 ms), with a game open. Not measured: Total Commander beside it, presented frames, and a first start after a restart of the PC.

## 6. End-to-end release scenario

Use a disposable test tree with nested folders, repeated filenames, Unicode names and known file hashes.

1. Open the tree on the left and an empty destination on the right. Enter branch view and filter for JPEGs.
2. Mark images from different folders. Preview a deliberate naming collision and confirm that applying it is blocked.
3. Correct the mask to `Paris_[C:3]` with the extension mask `[E]`, so names become `Paris_001.jpg` and so on. Apply it, check the resulting names, undo and repeat.
4. Pack the selection into a ZIP in the opposite panel. Browse the ZIP, preview a member and extract into a fresh directory.
5. Compare the extracted hashes with the original fixture manifest. Repeat with a cancelled archive rewrite and confirm that the previous ZIP remains readable.
6. Synchronize the extracted directory one-way into a second copy of the fixture after changing, adding and deleting files there. Review the plan, apply it and confirm both trees match the manifest.

Automate command, planning and filesystem tests with isolated temporary directories. Add Windows UI Automation checks for focus and visible results. Keep hands-on keyboard and visual latency checks in the release checklist.

## 7. M9 · Native macOS frontend

Begin after the Windows release gate. Use a Mac with Xcode tools for native builds, profiling, accessibility tests and release signing. Keep Windows as the primary development environment for the shared Rust code.

- [ ] Add an AppKit application using `NSWindow`, `NSSplitView`, `NSTableView` with reusable cells, native menus, Finder integration and Trash.
- [ ] Reuse command identifiers, selection rules, job planning, archive logic and rename previews. Map Command-key conventions and provide configurable function keys.
- [ ] Test case-sensitive and case-insensitive volumes, Unicode filename behavior, permissions, external volumes and keyboard navigation. Keep Windows-specific validation behind the filesystem adapter.
- [ ] Run the shared scenario, check VoiceOver and repeat the responsiveness tests on Mac hardware. Package, sign and notarize the distribution build.

**Completion gate.** Both frontends pass identical operation and selection tests. Native differences are documented in the shortcut guide. Each platform can build without the other platform's UI dependencies.

## Engineering references

- [Rust installation and Windows prerequisites](https://rust-lang.org/install)
- [Microsoft Rust bindings for Windows](https://github.com/microsoft/windows-rs)
- [Win32 virtual list-view controls and cache hints](https://learn.microsoft.com/en-us/windows/win32/controls/list-view-controls-overview)
- [Apple AppKit table views](https://developer.apple.com/documentation/appkit/nstableview)
- [Rust bindings for NSTableView](https://docs.rs/objc2-app-kit/latest/objc2_app_kit/struct.NSTableView.html)

