# Feature matrix

Goal (user, 2026-11-20): replace Windows File Explorer completely — every Explorer feature, every Finder feature, plus our own. Status: ✅ done and verified (tests, `--dev-*` harnesses, window captures) · 🔶 built, not fully verified · ⬜ planned.

Nothing here has been tried by hand in daily use yet; see "Not verified" at the end.

## From Explorer
| Feature | How | Status |
|---|---|---|
| Navigation pane: Home, Desktop…Videos, OneDrive and other sync folders that register there (`cloud.rs`), This PC, drives, Network, Linux (WSL), Recycle Bin, tags; follows drives being plugged in, mapped or ejected; reached by keyboard. Drives and folders open in place as a tree (`tree.rs`; Nastavení › Postranní panel, off by default) | sidebar sections, shell drive notifications | ✅ (drive events not exercised) |
| Vysunout for USB disks, sticks, cards and discs: fm lets go of the drive first, also of what is open through a link to it, says when it can be unplugged or which program holds it | `removal.rs` | ✅ (simulated; no real drive ejected). Thunderbolt and eSATA disks get no sign |
| Folder names in Windows' language (Dokumenty, Uživatelé), real names in paths | `Entry::label` | ✅ |
| Listing a slow or dead drive never freezes a window: it says what it waits for, F5 asks again | `fsys.rs`, `win/watch.rs`, `bg.rs` | ✅ (simulated) |
| Address bar: breadcrumb; a click on its empty part (or Ctrl+L, Alt+D, F4, Ctrl+Shift+G) edits the address: paths, `\\server\share`, `%VARS%`, `shell:` names, `::{CLSID}`, `file:` and web addresses, names of places (Hudba, Control Panel), programs started in the shown folder; suggestions from what was typed before; right-click menu | `address.rs`, `commands.rs`, `suggest.rs`, `history.rs`; every lookup off the UI thread | ✅ (unit tests, harness, captures) |
| Folder menus on the path-bar chevrons (subfolders, drives) | `crumb_menu` | 🔶 |
| Back / Forward / Up, Alt+arrows, Backspace (Back); a right click or long press on Back or Forward lists the places | history per tab | ✅ (unit tests), 🔶 the menu by hand |
| Tabs (Ctrl+T, Ctrl+W, Ctrl+Tab, middle-click opens behind): menu, Ctrl+Shift+T reopens closed ones, drag to reorder, to another window or out into a new one; with many the strip scrolls (wheel) and a button lists them | `tabs.rs` | ✅ (unit tests, harness), 🔶 drags by hand |
| Windows and tabs come back: start choice "Poslední otevřené karty", at sign-in after shutting down with windows open, after a crash (`RegisterApplicationRestart`) | `session.rs`, `session.txt` | ✅ round trip (harness), 🔶 real sign-in and crash |
| Full screen (F11) | `win/full.rs` | ✅ (harness, capture) |
| Several windows (Ctrl+N), one process; a second launch opens a window in it | hub window, `WM_COPYDATA` | ✅ |
| Views: details, icons (S–XL with slider), columns, gallery | Ctrl+1–4 | 🔶 |
| Group by: name, kind, date modified/created, size, tags; Finder-style headers that stay on top while scrolling; a header click selects its group, its arrow or a double-click folds it, hidden items are never selected | `groups.rs`, View menus, palette | ✅ (geometry round-trip tests, harness hit-test over the real window, captures) |
| Tiles view (Ctrl+5) | icon + name, kind, size in a grid; groups too | ✅ (harness hit-test, captures, UIA test) |
| Columns: choose, order and size them; also tags, extension, dimensions, length, artist and more, sorted by them too; folders first | header click and its menu, `columns.rs`, `media.rs` | ✅ (unit tests, harness), 🔶 real music and photo data |
| Each folder opens the way it was left; "Použít pro všechny složky" | `viewstore.rs`, `views.txt` | ✅ |
| Row height: Nízká, Běžná, Vysoká | Nastavení › Vzhled | ✅ |
| Scroll bars that appear when needed, wheel glide, horizontal wheel | `scroll.rs` | ✅ (posted messages), 🔶 real touchpad |
| Tooltips: buttons with their shortcut, cut names whole, kind, size and date of files | `tooltip.rs` | ✅ |
| Marks over icons: links, and what TortoiseGit or a cloud drive says | `overlay.rs` | 🔶 (only Windows' own mark came up) |
| Small windows, down to 420 × 320: the toolbar folds into menus, the sidebar hides | `layout.rs` | ✅ |
| Newest first where people come for the newest: Downloads (grouped by date), Screenshots, Camera Roll, game and screen recordings, the Recycle Bin (by deletion); the user's own choice for a folder or "Použít pro všechny složky" wins | `viewstore.rs` | ✅ (unit tests, harness in a window and in the picker) |
| Full shell context menu (Open with, Send to, Compress to ZIP, Extract all, 7-Zip, Git…) | fm's own entries at once, `IContextMenu` on a thread of its own; items of several folders too | ✅ (harness: slow, crashing and several-folder menus) |
| The Bin, archives and folders that did not open have a slim bar with what can be done there (empty, unpack, sign in, unlock, open as administrator) | `placebar.rs` | ✅ (captures), 🔶 the commands themselves |
| ZIP and other archives opened as folders; pack, unpack, copy out and paste in | the shell's archive folder, `archive.rs` | ✅ (end to end; unpacking not exercised) |
| Phones, cameras, network locations, disconnected drives | `devices.rs`, `shellns.rs` | 🔶 (no phone tried) |
| Sharing (Sdílet…) | Windows' share dialog, `share.rs` | 🔶 |
| Favourites pinned and ordered by dragging in the sidebar | `sidebar.rs` | 🔶 (pinning in the harness; reordering and saving not exercised) |
| New folder / New ▸ any type | shell New menu (same as the dialog helper) | 🔶 |
| Cut / Copy / Paste / Delete / Rename; paste of items from archives and phones, of text and pictures as a file; cut items pale | own data objects, `IFileOperation` with per-item results, in-place rename: Tab goes to the next item, F2 cycles name, extension, all; a slow second click starts it; changing the extension asks; a name that cannot be used keeps the field open | ✅ (unit tests, end to end on a private clipboard; the administrator prompt not exercised) |
| Undo / Redo (Ctrl+Z / Ctrl+Y): rename, batch rename, new folder, duplicate, paste, drop, shortcuts, move, delete to Recycle Bin; selects what came back, unless it took longer than 5 s; says what cannot be taken back | undo stack built from the shell's own results per item | ✅ |
| Which program uses an item, with an offer to end it | Restart Manager, item menu and failure messages | ✅ (naming tested, ending not) |
| Progress of copying, moving and deleting: a quiet strip in the bottom bar (after half a second), a click opens a panel with the amount, speed and remaining time, pause, continue and cancel; big copies on one drive wait for each other ("Spustit hned" skips that), and what would delete or move files an earlier copy or packing into a ZIP still reads waits for it; goes on when the window closes, also the last one; cancelled operations leave no half files and Ctrl+Z takes back what was finished; Windows says how long it takes when it wants to shut down; a drive in use is not ejected. ZIP, archives, phones, the Bin's own commands and the try with an administrator's rights keep Windows' progress window | `progress.rs`, fm's own object in `IFileOperation` | ✅ (engine tests, windows on a desktop of their own); 🔶 by hand |
| Conflict questions | Windows' own, in the older form ("Kopírovat soubor"): the newer one exists only inside Windows' progress window | ✅ |
| Several selected items of one name (from a search, a tag) pasted, dropped or sent into one folder, also through a shortcut to it or out of the Bin, all arrive: the second as „a (2).txt“; undo puts each back where it was. Into a ZIP they do not go together, fm says which name it is | `fileops::transfer` | ✅ (unit tests, harness), 🔶 what archives and phones bring in is still Windows' question |
| A cancel in the middle of a file that was being replaced says which one is missing in the target (Windows deletes the old one first) | `progress/words.rs` | ✅ (unit tests on a slowed copy), 🔶 a move to another drive |
| Drag and drop into the window, tabs, path bar, sidebar, Recycle Bin; right-button menu; spring-loaded folders; drag out | fm's own operation, the target's `IDropTarget` for programs, archives, phones and items without a path; `SHDoDragDrop` | ✅ in (harness), 🔶 out |
| Properties (Alt+Enter) | `SHObjectProperties` | 🔶 |
| Preview / details pane: pictures, text, PDF and Office inside it, facts below (of media also dimensions, date taken, length, artist, album; of a folder how many items it has); of several items their number and size | inspector pane (Alt+P, Ctrl+Shift+P), `preview.rs` shared with Quick Look; without a handler Word, Excel, PowerPoint and OpenDocument as text, lists and tables (`docread.rs`), old Office files and RTF as plain paragraphs, all of it read in a process of its own with low rights | ✅ (harness, documents made in tests; Office's handlers not, none on the test machine) |
| Show hidden items, file name extensions | More menu, Ctrl+Shift+. | 🔶 |
| Search: words, `*.pdf`, `druh:`/`kind:`, `datum:`/`date:`, `velikost:`/`size:` (also from the scope bar's Filtr menu), Explorer's `name:`, `type:`, `datum změny:`, `NOT`/`-` and `OR` (it joins its neighbours), recent searches | whole-disk index (fm-index), not Windows Search; folders outside it (USB, network, `node_modules`) are walked, `walk.rs` | ✅ |
| Search in file contents ("Obsah souborů", `obsah:`): text files, Office documents, PDF, RTF, mail | reads the folder's files in turn, documents in a helper process with low rights and Windows' own filters (`contents.rs`); files that are only online are never opened, but counted | ✅ (unit tests, harness); not OpenDocument, EPUB |
| Protected system files, hidden apart from ordinary hidden files | Nastavení › Soubory, asks first | ✅ (unit test) |
| Taskbar menu: Nové okno, favourites, recent folders; one identity for the pinned button and the windows | `jumplist.rs` | 🔶 (links tested, the menu itself not opened) |
| A moved fm repairs its default registration and its start at sign-in | resident start, `defaultfm::heal_at_start` | ✅ sandbox |
| Windows' text size (100–225 %) | everything in the window grows with it | ✅ (harness with a simulated setting) |
| Open in Terminal, Copy as path (Ctrl+Shift+C) | | 🔶 |
| Recycle Bin: original location, date deleted, Restore, Empty | shell namespace folder | ✅ |
| Network | shell namespace folder (empty while network discovery is off) | 🔶 |
| Disk images (`.iso`) open as a drive | Windows API, `open.rs` | 🔶 |
| Drive menu: rename, format, unlock, properties | Windows' own dialogs | 🔶 (never run on a real drive) |
| Map / disconnect network drive | More menu → Windows' own dialogs | 🔶 |
| Open folders, drives, This PC, Recycle Bin and Network instead of Explorer; Win+E; Explorer windows other apps start with `explorer.exe` | `fm --set-default` (HKCU, undo with `fm --restore-explorer`; the scripts `set-default-fm.ps1` / `restore-explorer.ps1` do the same) and the fm-dialogkit watcher; Control Panel stays Explorer's | ✅ sandbox |
| "Show in folder" (browsers' downloads, Office, Start's "Open file location") selects the item in fm | fm windows join the shell's window list (IShellWindows) like Explorer's; scripts see them in `Shell.Application.Windows()` (LocationURL, Navigate, Quit) | ✅ (window already open; a cold start is the user's check) |
| Explorer's command line: a folder, a file (opens its folder, selects it), `/select,`, `/root,`, `::{CLSID}`, `shell:Name`, `file:///`, `\\server` | `target.rs`; what fm cannot show goes to Explorer | ✅ (unit tests, end-to-end runs) |
| Open in Explorer (escape hatch) | More menu, palette | 🔶 |
| Open/Save dialogs: New file / New folder button | fm-dialogkit | ✅ |
| Replace the system Open dialog (Option 2) | `fm_dialog_shim.dll` and fm's own picker (`pick.rs`), only for Claude and Chrome unless `shim-allow.txt` names more | ✅ (end-to-end tests with a host window, tried in both apps) |

## From Finder
| Feature | Status |
|---|---|
| Unified toolbar, sidebar on Mica, path bar, status bar | 🔶 |
| Column and gallery views | 🔶 |
| Quick Look (Space): images, text (the first 8 MB of a long one, and it says so), Office via preview handlers; a scroll bar; its buttons and content by keyboard; what cannot be shown says why; a stuck file or handler never stops fm; files from the internet are not given to a handler; arrows go in the folder's order; documents without a handler or from the internet simplified: headings, numbered lists, tables, every visible sheet (its first 200 rows and 30 columns), slides in their order, Hebrew and Arabic from the right, no footnotes, comments, headers and footers, a reason for a locked or damaged one | ✅ (harness; Office's handlers not) |
| PDF, also from the internet: the pages below one another with the number of the page, drawn by Windows' own engine in a process of its own with low rights (`pdf.rs`), enlarged and made smaller (Ctrl with +, −, 0 and the wheel, three buttons), sharp also on a large plan; a page that cannot be drawn says why and the others go on, and what another program or the drive was in the way of comes later by itself; a file with a password or an empty one says so, a damaged one or one of more than 100 000 pages when the installed handler shows nothing either; no selecting of text, no links, no entering of passwords | ✅ (tests, harness: renamed, moved, deleted, undone and ejected while a page was drawn) |
| Code in the preview has colours: keywords, strings, numbers, comments, keys and tags, added and removed lines of a diff; up to 1 MB, a longer one is plain | ✅ (tests, renders) |
| Markdown (md, markdown) is laid out: headings, lists, quotes, tables, code, links; „Prostý text“ (P) in Quick Look shows the source, for all Markdown until fm ends. Links lead only to web and mail addresses and say where. Pictures are only named, nothing is loaded; a `<script>`, `<style>` or comment that is never closed is shown as it is written, with all that follows; above 512 KB, or with a table of more than 64 columns, plain text | ✅ (tests, harness with a logged link) |
| Quick Look of a folder: its items with icons and sizes, folders first, the first 500; how many there are; a link to a server says so and is listed when it is opened, in columns too | ✅ (harness; links in tests only; phones and online-only folders are left out by design) |
| Quick Look and the preview pane of an archive (zip, 7z, rar, tar, gz, bz2, xz, zst, cab, jar, apk, nupkg, whl…): a tree with sizes, the number of files and their unpacked size, without unpacking anything. A password on the content or on the names is said, a damaged archive too | ✅ (tests with zip, 7z, tar and gz made by Windows' `tar`, and 7z encrypted by 7-Zip, its names too), 🔶 rar |
| Videos and sounds play in Quick Look by themselves and in the preview pane after a press on ▶: play and pause, position, volume, mute; a sound shows its cover, title and artist; volume and mute are kept. What Windows has no codec for is named, and a video without its sound's codec (or the other way round) plays on, as does one whose last sound device is unplugged. One plays at a time; it ends with the selection, tab or window and pauses when the window is minimised | ✅ (tests, harness, silent: nobody has listened) |
| A previewed file can be renamed, moved, deleted, undone and restored from the Bin: the preview lets go of it and comes back | ✅ (tests with a handler that holds it; the installed ones did not) |
| Get Info (Ctrl+I) | 🔶 (Windows Properties) |
| Colour tags, tag dots, tag sidebar, tag by dropping on a tag | ✅ |
| fm's own icons (Phosphor, MIT): type-coloured glyphs and tinted pages for every ordinary file type, amber folders with emblems on known folders; the shell keeps programs, shortcuts, custom folders, drives and thumbnails. Sidebar with drive fill bars, tag dots, Koš at the bottom | ✅ (unit tests, offscreen renders at 100/125/150 % in light, dark, high contrast; UIA test; sidebar click and tag drop through the dev hooks) |
| Recents | 🔶 |
| Go to Folder (Ctrl+Shift+G) | 🔶 |
| Spring-loaded folders while dragging | ✅ (harness) |
| Type-to-select | 🔶 |
| Rename multiple items: replace, add text, number; all or nothing, whole sheet by keyboard | ✅ |
| Duplicate (Ctrl+D), New Folder with Selection | ✅ |
| Rychlé akce with pictures (item menu, palette), also with many at once: turn right or left, change the size (1280, 1920, 2560 or an own number for the longer side, nothing is enlarged), crop one (it opens Quick Look with the frame), convert to JPG or PNG. JPG and PNG are turned in the file itself without any loss; what cannot be gets a turned copy beside the original. New files never replace anything and keep the colours, the date taken, the camera and the place (PNG not the place). Files that are only online are asked about first. Progress and cancel in the bottom bar, one Ctrl+Z for the whole command | ✅ (unit tests, harness, captures, UIA test), 🔶 real OneDrive files, a HEIC from a real phone, FAT disks and servers |
| Pictures in Quick Look are turned (R, Shift+R) and cropped (C) there. Presses are added up and written once; a crop is always a new file „foto – výřez.jpg“, the original stays. Ctrl+Z and Ctrl+Y undo and redo. Not in a picker, in places that only show files, and for files that are only online | ✅ (unit tests, harness, captures, UIA test), 🔶 a HEIC from a real phone |
| Search scope bar: whole computer / this folder / its contents, filters; the last scope is remembered; Koš and tags are narrowed in place | ✅ |
| Smart folders: saved searches in the sidebar (More → Uložit hledání) | ✅ open (harness), 🔶 save |
| Calculate folder sizes | ✅ always on, from the index (see Our own) |

## Our own
| Feature | Status |
|---|---|
| Instant whole-disk search with Czech diacritics folding (`kun` finds `kůň`), live as files change | ✅ (C: 4.2 M entries, 30 s walk, queries 3–8 ms: `docs/search-bench.md`; index reviewed twice, see `26ad376`) |
| New file/folder from any Open/Save dialog | ✅ |
| Cold start ≈ 200 ms (D3D device built in parallel, power-saving GPU) | ✅ (`--dev-startup`) |
| Folder sizes in list, tiles and column views, live from the index (an empty folder shows 0 bajtů; — while unknown: not indexed, a junction or link, access denied, a cloud placeholder, which is never opened); sort by size moves folders too; in the selection total and the inspector | ✅ (scratch-index harness and capture; the whole C: sums in 15 ms) |
| "Co zabírá místo": what is in a drive or folder by size with each one's share, and its 200 biggest files. From the menu of a drive, folder, path-bar crumb or place, the ⋯ menu and the palette; a place like any other (Enter goes deeper, Back, tabs, F5). Hidden items are shown and asked about before they go to the Bin; links, folders without access and online-only files say so instead of a size; "Co v přehledu není" explains the difference from the drive's occupied space | ✅ (own scratch folders: index and walk, delete and rename with undo, menus, palette, UI Automation; `C:\Windows` read through a test index; captures), 🔶 a whole C:, the Bin's row with a real Bin |
| „Najít duplicity“: files of the same contents in a folder or a drive, each group with the copy fm would keep and why. From the menu of a drive, folder, path-bar crumb or place, the ⋯ menu and the palette, not for Windows, programs and their data. Compared byte by byte (on a whole drive files from 1 MB); left out are links, files with more names, hidden ones unless fm shows them, and files that are only online, which are counted and never opened. The search goes on in a hidden tab and can be stopped, what is proven stays. Boxes (Insert, „Označit navržené“, a whole folder's copies) say what goes into the Bin; one copy always stays, also when files change meanwhile, and a file that took a marked one's name stays too. Ctrl+Z brings all back; there is no Ctrl+Y after that, the files are marked anew | ✅ (`dups.rs`, `content.rs`; unit tests down to the Bin and back, harness, captures, UIA test), 🔶 real photos, an exFAT stick, ejecting during a search |
| Two panes in one window (⋯ › Dva panely, Ctrl+Shift+D): each with its own place, view, selection and history, one tab together. „Otevřít v druhém panelu“ in a folder's menu, „Kopírovat (Přesunout) do druhého panelu“ (from a folder, a search or „Co zabírá místo“), drags from one to the other, a line between them to move; both come back after a restart. Under 521 px for the lists only the pane in use shows. The icon size slider is not there then (Ctrl with the wheel works) | ✅ (`panes.rs`; unit tests, harness, captures, UIA test), 🔶 drags by hand |
| Comparing two panes (⋯ › Porovnat panely, Shift+F2, palette; „Porovnat složky“ in the menu of two selected folders): a column „Porovnání“ says in both lists what is only here, newer, older, of another size or kind, and how much differs inside a folder. Names without regard to case, times to 2 s (an hour of summer time on FAT), links and online files never opened, hidden and protected files always compared. Both panes go through the folders together. „Kopírovat doprava (15)“ in the bar copies what is missing or newer, subfolders included, after a question; old versions go to the Bin, nothing older is copied and nothing deleted; one Ctrl+Z takes all of it back. „Porovnat obsah“ reads files of one size to the end | ✅ (`compare.rs`, `compare/`; unit tests with real files, the Bin and undo, harness, captures, UIA test), 🔶 a FAT32 or exFAT stick, a network folder, real online files |
| Polička: a shelf for files from many folders. „Odložit na poličku“ (item menu, palette, Ctrl+Shift+O, or a drop onto its bar; the first file onto the button that takes the place of the count while files are dragged over the window) notes where they are, nothing is copied. While it holds something, a slim bar at the bottom of every window says how many and which, with „Kopírovat sem“, „Přesunout sem“, ⋯ and emptying; dragging the bar takes everything along. A click on it opens the list as a place: Delete only takes off, „Přesunout do koše“ is a command of its own. What fm renames or moves is followed, what goes to the Bin or was moved from the shelf leaves it and comes back with Ctrl+Z; what is missing stays, dimmed. Survives a restart | ✅ (`shelf.rs`, `shelfbar.rs`; unit tests with real files, harness, captures), 🔶 drags to and from other programs |
| Runs in the background like Explorer: opening a folder is instant, the index stays warm; "Ukončit Soubory" (palette) or `fm --quit` ends it | ✅ (resident test: hand-over 45 ms in a debug build) |
| Domů: one page with the folders and favourites of the sidebar, the drives with their free space and the twelve files opened last. Alt+Home, the palette and the word „Domů“ in the address field; „Nové okno začíná v“ can start there, then it is also the first row of the sidebar. It only points at things: opening, copying, dragging out a link and dropping onto its folders work; deleting, cutting, renaming and moving say where that can be done | ✅ (`home.rs`; unit tests of every way to change a file and of what a folder window of Windows makes of a drag, harness with a hanging and a dead drive, a pretended phone and in a real file dialog, renders), 🔶 a drag with the mouse, a real phone, an unplugged drive |
| Folder shortcuts open in the same window | ✅ |
| Filter the current folder as you type | 🔶 (search scoped to the folder) |
| Welcome note at the very first start; folders pinned in Explorer are taken over once | ✅ (empty profile) |
| Command palette (Ctrl+K): every command (also by its other name: "obnovit" finds Aktualizovat) plus every sidebar place, diacritics-insensitive | 🔶 (filtering tested and captured; running uses the menu handlers) |

## Keyboard
Policy (2026-12): keys that already work in fm stay as they are, except Backspace, which goes Back as in Explorer. Every other standard Explorer key gets Explorer's meaning. A shortcut shown in a menu must work on a Czech keyboard: one named by a character (`/`, `[`, `+`) asks the layout which key types it (`keys.rs`), and AltGr (Ctrl+Alt) is never a shortcut.

| Keys | What they do |
|---|---|
| Ctrl+D; Ctrl+1–5; Ctrl+I | fm's own, different from Explorer: duplicate; icons, list, columns, gallery, tiles; properties |
| Backspace, Alt+←, Alt+→, Alt+↑ or Ctrl+↑ | Back, Back, Forward, Up (an Up arrow in the toolbar is an option in Nastavení › Vzhled; also Ctrl+[ and Ctrl+] where the keyboard has them, and the browser keys) |
| Alt+Home, or the keyboard's own key for the home page | Domů |
| F4, Alt+D, Ctrl+L, Ctrl+Shift+G | Address (F4 with the ones used before) |
| F3, Ctrl+F, Ctrl+E; Ctrl+Shift+F | Search; search starting in the other scope than last time |
| F6, Shift+F6 | Items (with two panes the left ones, then the right ones) → address → sidebar → search and back |
| Ctrl+Shift+D; Ctrl+Shift+K, Ctrl+Shift+M | Opens a second pane, closes the one not in use; copies, moves the selection to the other pane |
| Shift+F2 | Compares the two panes, and ends it |
| Ctrl+Shift+O; Ctrl+Shift+V | Puts the selection on the shelf; copies everything on it into the open folder (in a text field it stays with the field) |
| Tab, Shift+Tab | Round every part of the window: items (of both panes), path bar, progress of file operations and its open panel, the shelf's bar (← and → walk in it), sidebar, toolbar, search, tabs, the place's bar, column headers, the line between two panes (← and → move it, Home halves), the preview pane's text (arrows, page keys, Home and End scroll it), its links and the controls of what plays (`focus.rs`). Arrows, Home and End move inside a part, Enter or Space presses, the Menu key opens its menu, Esc returns to the items; Delete, F2, Enter with Ctrl, Shift or Alt and the page keys leave the items alone there |
| Esc, one step at a time | Closes the panel of file operations; leaves the search; closes a picker; takes back Ctrl+X; leaves full screen; clears the selection |
| F5, Ctrl+R | Refresh; a drive that failed is asked again |
| F11 | Full screen |
| Ctrl+T, Ctrl+W or Ctrl+F4, Ctrl+Shift+T, Ctrl+(Shift+)Tab, Ctrl+N | Tabs and windows |
| Enter or Ctrl+↓; Ctrl+Enter; Shift+Enter; Ctrl+Shift+Enter; Alt+Enter | Open; in a new tab; in a new window; as administrator; properties. In the address field Ctrl+Enter and Alt+Enter open a new tab |
| Ctrl+Shift+1–8 | Explorer's views: icons of 256, 96, 64 and 32 px, list, list, tiles, tiles |
| Alt+P, Ctrl+Shift+P; Ctrl+Shift+S (Ctrl+/ where the keyboard has it) | Preview pane; sidebar |
| Ctrl with + and −, also on the number pad | Icon size. On a Czech keyboard + is the 1 key, which stays Ctrl+1: use the number pad |
| Space; Ctrl+Space | Quick Look; adds or takes the focused item |
| Insert | In the list of duplicates: marks the selected files for the Bin or takes the mark back, and goes to the next one |
| In Quick Look | Arrows, Home, End: other files. Page Up, Page Down, Ctrl+Home, Ctrl+End: scroll a text. Tab goes round the content, „Prostý text“ and „Otevřít“; on the content the arrows scroll. In Markdown Tab goes round the links too, Enter follows one, P is „Prostý text“. Ctrl with +, − and 0 enlarges pages, makes them smaller and fits them to the width. Esc leaves that, then closes, Space closes, Enter opens the item as in the list: a folder or an archive in fm's window. In a picker it picks the file |
| In Quick Look on a picture | R turns it right, Shift+R left, C crops it, Ctrl+Z undoes, Ctrl+Y and Ctrl+Shift+Z redo. In the crop the arrows move the frame by 1 px, Shift with an arrow moves its right or bottom edge, Ctrl adds ten times; Ctrl+A takes the whole picture, Shift while a corner is dragged keeps the ratio, Enter saves, Esc leaves only the crop |
| In Quick Look on a video or a sound | K plays and pauses, as a click on the picture; Shift+← and → jump 5 s; Shift+↑ and ↓ change the volume by 5 %, and so does the wheel over the speaker or the volume; M mutes. Tab goes to the controls, there Space presses and the arrows move a slider |
| Ctrl+K; Ctrl+, | Command palette; settings |
| Ctrl+Z, Ctrl+Y or Ctrl+Shift+Z; Ctrl+C, X, V, A; Ctrl+Shift+C; Ctrl+Shift+N; Ctrl+Shift+.; F2; Delete; Menu key, Shift+F10 | As in Explorer |

From the search and address fields every shortcut works that does not edit text. Not taken over: Ctrl+Shift+E (there is no folder tree to expand to), number pad * + − (the same).

## Not verified
- By hand: real drags from Explorer, the desktop and a browser; the Mica look on the user's machine; idle CPU over hours.
- Two panes by hand: real drags from one to the other with Ctrl and Shift, and from another program into the one not in use (the harness drives fm's own drop target).
- Videos and sounds by ear and by hand: sound and picture together, headphones that come or go while something plays, a stick pulled out while its video plays, Remote Desktop, a second monitor with another scale, HDR.
- The shelf by hand: dragging its bar to Explorer, a mail program and an upload in a browser; from an archive program onto the bar; an item on a USB stick that is pulled out and put back.
- Screen readers: the UI Automation tree (two panes with the line between them, toolbar buttons, sidebar places, tabs and their list, column headers with their sort, group headers that expand and collapse, items with Select / Open / Scroll into view, search and place bars, suggestions, path, preview pane with its text and links, Quick Look, the controls of a player, status bar, the progress of file operations and its panel, sheets, palette, scrolling; focus also outside the list, selection, structure and notification events) passes `scripts/dev/uia-test.ps1` in list, icons, tiles and columns, but nobody has used Narrator or NVDA with it. Not exposed yet: the column view's other columns, and events while something scrolls.
- The switch to fm on the real account (the user's own run of the scripts): Win+E, double-clicked drives, the desktop's This PC and Recycle Bin icons, "Show in folder" when no fm window shows that folder yet, the watcher replacing a window an app opened with `explorer.exe`, "Otevřít v Průzkumníkovi" opening Explorer rather than coming back to fm, the index saved at logoff.
- Hardware and services nobody had at hand: ejecting a real drive, phones, a NAS or a server that is off, a locked BitLocker drive, cloud files that are only online, sleep and resume, a second monitor with another scale.
- "Co zabírá místo" on real things: a whole C:, a stick pulled out while it is measured (its drive leaving is covered by unit tests and by a pretended drive), a network share, OneDrive files that are only online, a drive with compressed or sparse files (sizes are the files' lengths, as elsewhere in fm).
- „Najít duplicity“ on real things: a big folder of photos, a whole drive, an exFAT stick (no file ids, so all is read again before the Bin), a network share, a drive ejected or pulled out during the search, OneDrive files that are only online (faked in the tests).
- Windows' administrator prompt, for file operations and for "Otevřít jako správce".
- File operations by hand: pause and cancel on a USB disk, a server that goes away while one is paused, a real shutdown and sleep during a copy, focus after a conflict question on the real desktop (seen only on a desktop of its own).
- Busy rule (a row press, a drag in or out, an open rename): live search results, file-change and shell reloads, size re-sorts and UI Automation actions wait until it ends. Traced by four review rounds, not exercised with real mouse timing.
- Explorer replacement, known limits: scripts get a window's folder (`.LocationURL`, `.Document.Folder`) but not its selection (`.Document.SelectedItems()` fails on fm windows); the watcher leaves alone Explorer windows open before it started, windows with several tabs, places it cannot read within about 3 s, Fonts and other virtual folders backed by a real folder, and any window while fm itself is not responding (a dropped network share).
- Known limits: while a page of a PDF is being drawn (mostly under a tenth of a second) another program cannot replace the file; when the window is narrower than 900 px at 100 % (sooner with a larger text size) the preview pane stays hidden; numbers and dates follow the region set in Windows, so an English region shows 15.4 GB and 22 December in the Czech window; a folder holding only empty folders shows — (its 0 is not trusted, because a folder of unreadable folders also sums to 0).
