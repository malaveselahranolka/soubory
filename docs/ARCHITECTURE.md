# Architecture v1

Working name: `fm`. Written 2026-11-19 for Windows 11 x64, build 26300, Rust 1.100, edition 2024. Revised the same day after the review (Review log at the end): the dialog helper now follows the committed spikes `da5354d` (thread hook) and `e5970e8` (New menu).

## 1. Goals and non-goals

Priorities, in order:
1. **Option 1 (must work).** Add "Nová složka" / "Nový soubor" to every system Open/Save dialog, creating the item in the dialog's current folder.
2. **Instant filename search**, without Windows Search.
3. **Fast browsing in the style of Finder.** The design gets reworked later, so the UI layer stays swappable.
4. **Option 2 (experiment).** Replace the system dialog: opt-in, allowlisted, removable by script.

Coverage of "every dialog" in v1:

| Dialog | v1 |
|---|---|
| Common Item Dialog (IFileDialog): Notepad, Chrome/Edge/Electron, Firefox, most 32- and 64-bit apps | **Yes, target 100%** |
| Explorer-style legacy `GetOpenFileName` | **Yes** (same hook; spike `da5354d`) |
| Hook/template legacy dialogs, packaged-app pickers | Measured in the M1 matrix |
| Elevated apps | **No** (UIPI). Later via an explicit elevated instance |
| Private pickers (Office Backstage, Qt/GTK) | **No**. They are not system dialogs |
| Virtual locations (This PC, Home, Search) | Our button is disabled with a hint. The dialog's own "Nová složka" still works |

## 2. Decisions

**UI: one Win32 window drawn with Direct2D/DirectWrite on a DirectComposition swap chain** (revised 2026-11-20). The user made the Finder look a hard requirement (unified toolbar, translucent sidebar, inset rounded selection, icon/list/column/gallery views); a stock ListView cannot get there, and the earlier plan already named Direct2D as the reskin target.
- Native where Windows does it better: rename is a child `EDIT` (IME), context menus are the shell's `IContextMenu`, conflicts and the administrator prompt are the shell's (`IFileOperation`), whose progress fm shows itself, items without a path (a phone, an archive, a mail) are pasted and dropped by the place's own `IDropTarget`.
- Mica (`DWMSBT_MAINWINDOW`) shows through transparent pixels of the composition swap chain (`WS_EX_NOREDIRECTIONBITMAP`). Nothing in the layout depends on it: the opaque fallback colour is a token.
- Paint code takes an `ID2D1RenderTarget`, so `fm.exe --render` draws the same frame into a WIC bitmap and writes a PNG. That is the visual test harness; no screen capture is used.
- Pure state (selection, layout rects, sorting, history, tabs, type-to-select) has modules and unit tests of its own; `fm.exe --dev-keys` drives a real window for end-to-end checks (see [Checking](#checking-without-hands)).
- Accessibility: full keyboard operation, high-contrast tokens and a UI Automation provider for everything drawn (`uia.rs`: toolbar, sidebar, tabs and their list, column headers with their sort, items, groups that fold, the search and place bars, suggestions, path, the progress of file operations, the line between two panes, preview pane, sheets, palette; scrolling through ScrollPattern; keyboard focus outside the list; notes are announced as notifications). What is not drawn is not in the tree: buttons folded away in a narrow window, items of a folded group. Windows' text size multiplies the window's scale (`win::scale_on`), at most until the smallest window (`layout::WIN_MIN`) fills the monitor.
- **One answer for each shared strip of the window.** `paint::bar_slots` divides the bottom bar (path, progress strip, count, icon-size slider, a pane's close button; what is not there has width 0), and `placebar::above` says what fills the bar above the list (search, place, overview). Painting, clicks, Tab and screen readers take both from there. The count gets 260 px at most; an overview's numbers get the width they need beside the path, and what does not fit goes in whole parts (`paint::bar_text`).
- **Two panes** (`panes.rs`). A pane is a `Tab`. A divided card is two tabs in a row, the second with `Tab::right`; strip, session, closing and moving count cards, and every tab goes in and out through the functions of `panes.rs`, so no half is ever left alone.
  - `App::cur` is the pane in use, so everything that asks for `app.tab()` means that one. The other pane's layout, hover, drop highlight and scroll bars lie in `App::side`. `panes::with_pane` swaps the two for a moment and sets `App::guest`: painting, hit-testing, the wheel, drop targets and answers for the other pane run that way. Inside it only data, geometry and pixels change. **Never a menu, a dialog, a file operation or COM**: messages handled there would act on the wrong pane (the window procedure asserts it). `panes::look` is the same for reading through `&App` (the UI Automation provider).
  - Answers that come later (listings, columns, sorting, a search, sizes) find their tab by `Tab::id`, not by who is active. What only changed is marked `Tab::stale` and listed by `panes::catch_up` before the next paint. Both folders are watched (`win/watch.rs`).
  - `panes::press` comes first in every mouse-down message: it makes the pane under the pointer the one in use, then the press acts there. Like the click that brings the window forward, the one that changed the pane does not begin a rename.
  - What belongs to the window and not to a pane exists once: the progress strip lies in the bar at the bottom right corner (`panes::last`, `paint::slots_of`), whichever pane is in use, its panel above it, and neither changes the pane in use.
- **Comparing two panes** (`compare.rs` without a window: how two items compare, the walk of both trees, what a row says; `compare/pair.rs` the two panes and their bars; `compare/copy.rs` the copy). `App::compare` is the pair, `Tab::compare` what one of its tabs knows.
  - The walk goes through both trees on a worker, breadth first, each side listed on a thread of its own, so a drive that hangs costs a thread and the bar says so. It keeps the differences by their path below the roots and, for each folder both sides have, only the hashes of the names that are the same. A pane gets the `Marks` of its folder from that; while the folders are walked again the old marks stay. Links are not entered, a file that is only online is never opened and a folder that is only online never listed (`Diff::cloud`: how much is in it is not known, and the question before the copy says so). What both roots really are is found out by those same threads, so a drive that is silent from the start is said like any other. Hidden items are always compared, also those marked as protected system files, for a virus on a stick marks the user's folders so; only what Windows itself puts there is left out (`windows_own`, `NOT_OURS`).
  - The list, its sort and its columns while compared belong to the comparison. The look of the place is kept aside (`Part::plain`): `Look::of` and `Look::put` read and write that one, so history, session and remembered views never see the other.
  - `compare::follow` runs before every painting (`panes::catch_up`), never as a guest: it sees which pane went elsewhere inside the pair and sends the other one after it, a step of the history when the history has it, or ends the comparison when the pair was left. Where both panes should be is written down first (`Pair::at`), so nobody is sent back and forth. A compared tab that came from another window is out of its pair: whatever acts for a bar asks `of_tab`, never `App::compare` alone.
  - **The copy never lets the engine replace a file.** Every item is asked about on the disk once more, and what was seen then is what every later step holds on to. Then one operation copies what is missing under its own name and newer versions beside the old ones as „~fm-name“ (`fileops::aside`); `ops::only_if` leaves out what has come to such a place while the copy waited in the queue or for the user. Only when the new versions are whole do the old ones go into the Bin (`ops::run_bin_first`: one by one and only as long as the Bin has room, because Windows would make room by throwing out its oldest items, the first of these among them; what does not fit is asked about before it goes for good). `only_if` asks right before each whether it is still the version that was seen, and each new version is renamed to the free name without replacing. A cancel ends the copying and the exchanges to come; one whose old version is in the Bin already is finished (`progress::regardless`), or the old version is put back. A copy whose old version stayed (in use, a cancel, a no to deleting for good where there is no Bin) is deleted again, by the engine's own record and never by the look of a name. When somebody takes the name in between, the new version stays under „~fm-…“ and the note says so. It is one step for Ctrl+Z: undo takes the new versions away, brings the old ones back and then removes the copies of what was missing. A new version whose old one is no longer in the Bin stays where it is, and so does one whose old one is gone for good: undo never takes the only version left. New versions go only into the Bin, never past a full one, and an old version whose place is still taken stays in the Bin for the next Ctrl+Z. With a saved page Windows takes along the folder of its pictures („stránka.htm“ and „stránka_soubory“) in a copy, a move and a deletion; `only_if` and every undo (`Ask::KeepBoth`) tell it not to, since each of these items is compared or was written down by itself. An elevated copy (a target only an administrator may write to) runs in a process of its own that asks neither `only_if` nor for the room in the Bin. Should fm or Windows end during the copying, new versions stay beside the untouched old ones as „~fm-…“; between the Bin and the renaming, the old version is in the Bin and the new one beside its place under that name. Nothing is lost, and nothing tidies that up by itself.
  - „Porovnat obsah“ is a walk that then reads all files of one size (`content.rs`). What it learns against the times is kept with the facts of both files, and later walks believe it as long as those are the same. A stick (FAT, exFAT) tells neither a file's number nor when it was changed: there a „stejné“ is not believed later and a „jiný obsah“ is read again by the next walk.
  - While such a copy runs, every comparison that has to do with one of its folders waits for its end, in all windows (`copy::runs_in`): what is only half done would look like differences.
- **Foreign code never runs on the UI thread.** Thumbnails, shell icons, and reading for previews go through a `Pool` (`pool.rs`): a few STA threads, 10 s per file, a stuck thread is replaced and the file (for preview handlers its type) left alone until fm starts anew. When every thread waits for one dead drive, a job for another drive gets a thread of its own. A drawing asks, shows a placeholder and is repainted when the answer comes. Preview handlers run out of process, driven by one thread of their own (`preview.rs` `Host`), and become children of the window only once they have drawn; Quick Look and the preview pane share it. Whatever else waits for a disk or a server goes through `bg::run(app, work, done)`; `done` runs on the UI thread, in the window that asked.
- **What takes up space** (`usage.rs`) is a place, `Loc::Usage { dir, files }`: in the history, in tabs and sessions like a folder, with rows that are the folder's own items. The numbers come from the index (`Service::usage`: every child with what lies in it, a hard-linked file once; the lock is let go between pieces of work, also inside one big folder, so a search never waits for the whole sum; a compaction in between starts the question anew). It is asked at most every 5 s, at once only after fm's own operations. The folders the index leaves out (`SKIPPED_DIRS`) are measured after that, one at a time, by the index's own walker with `WalkOptions::all`, resting half of the time; until then a folder holding one says "aspoň". What each held is remembered for ten minutes with the ids of its files, and a file with names in several of them counts in the first one by path (`usage::Skipped`, `Tree::others`), whichever was measured first. Without an index the whole folder is walked, into a tree kept for this run of fm, so going deeper and back measures nothing again; F5 measures anew. The work runs on a thread of its own and hands over what it has; the UI thread never takes a tree's lock. Every operation of fm's own leaves the folders it changed in `usage::changed`, whichever pane or window it was started in; a walked tree lists those again before it answers (the index hears of them by itself). Nothing here ever deletes on its own: Delete is the ordinary one.
- **Duplicates** (`dups.rs`) are a place too, `Loc::Duplicates(root)`. The search reads the disk itself, not the index, on a thread of its own: names and sizes (`walk`), a sample of each file that has the size of another one (`content::sample`), then byte by byte (`content::same_bytes`), the biggest possible saving first, so a stopped search has the best of it. There are no hashes: what the list calls the same was compared. A second thread waits for the first, sends news once a second and hands over the result, so „Zastavit“ works also while a disk does not answer. The result is a list of `Class`es (files with the `content::Facts` they were compared with); rows, groups, sums and the texts are derived from it, and the ticks are a set of paths that only `set_ticks` changes: one copy that is there stays unticked. At most 1 000 groups are on show; what is not on show is neither ticked nor moved. The last result no tab shows is kept with its ticks for the way back (`LAST`), F5 searches anew, a drive that is ejected takes it along. After every operation of fm's the files of the list are looked for again (`check`).
  - **`dups::discard` is the only way out for a file**, and it believes nothing the list says. After the question, for each group: a copy that is not ticked is opened so that nobody can write to, move or delete it, its facts must be those of the search; then each ticked file, which must be unchanged and another file than the copy. Where the file system gives no id or no change time (FAT, exFAT, some servers), or the file came back from the Bin, both are read once more, each right before its turn. With all of them open one `ops::run_binned` within `ops::only_if` moves the files, which never deletes: what has no Bin or does not fit stays and is counted. Without a proven copy the whole group stays.
  - **An open file does not hold its name.** Programs save by writing a new file and renaming it over the old one, also while fm says that the old one is in use, and the Bin takes what lies at the path. So `ops::only_if` asks before every file and at every try whether that is still the open one (`content::lies_at`: the same id, else the same place). The path is opened there as Windows' own functions read it, which take `foo.\a.txt` for `foo\a.txt`; names that end in a dot or a space are not searched at all. What is left is the moment inside Windows' own call.
  - Such a move is not put on the redo stack (`Report::once`): Ctrl+Y would do it without looking at the copies. It opens nothing before its turn in the queue has come (`progress::ready`), and the smallest file goes first: a disk without a Bin is found out by it, and the others are not read for nothing.
  - `content.rs` is shared with comparing: a file is only opened through `content::open`, which refuses links and files that are only online from the attributes of the open handle, before a byte is read.
- **Places that list files lying elsewhere.** Two of them only point at their files and change none: `Loc::only_shows()` (duplicates, „Domů“). **Whoever changes files from a selection asks it first**, in a command through `App::refuses()`, which also says why. The doors that do are `delete`, cutting, `begin_rename` and `apply_rename`, `batch::open`, `new_folder_with_selection`, `archive::pack`, `actions::ready`, the move in `panes::across` and `drag_effects` (files go out as a copy or a link, folders and drives only as a link); each has its test, `door_*` in `shell/fileops_tests.rs`. Rows of the item menu that change files stand in `CHANGES` (`shell/menus.rs`), Windows' own there at the end of `OWN_ITEM` and in `own_verb`. In Columns a place keeps its `Loc` while a folder beside it is the active one (`views::Pane::place`). Its search or measurement goes on in the tab, but **an answer for a place is shown only while that place is the active column** (`Tab::loc`); whoever writes rows checks that, or Delete would take files the title does not speak of. On the way back the place lists again (`search::returned`). A new command goes through a door that asks, or asks itself, and gets a test there.
  - In `session.txt` duplicates are kept as their folder.
  - Such a place hands over its rows with `App::fill`. It lists in its own order until a column is clicked (`Tab::ranked`), and duplicates and „Domů“ also name their groups themselves (`Tab::given`, `GroupKey::Given`, which is in no menu and never remembered).
- **„Domů“** (`home.rs`, `Loc::Home`) points at the folders and favourites of the sidebar, at the drives and at the twelve files opened last. **It asks no disk**: folders and drives are the rows the sidebar has at that moment, their space is what `facts` has read, so the page is listed before its window is made, as "Tento počítač" is, and whole in the first frame also when a drive hangs. The recent files are read by a worker (`home::look`), at every listing, which F5 and fm's own operations bring; `win::open_window` asks for them once there is a window for the answer. They are the last group, so nothing above them moves, and what was read last is kept for the next time the page opens.
  - `sidebar::rebuild` and `home::look` end in `home::follow`: it puts together what the page would hold, and only when that differs from the rows on screen it fills them anew, with the selection kept.
  - One folder or drive selected has the menu of its row in the sidebar (`home::side_row`). A drive among the rows is one for `Tab::is_drive`, which keeps it away from commands for files (`shellns::selected_files`).
  - A phone has only a shell ID, and the shell takes several IDs together only from one folder: of others it makes items nobody selected. So `shellns::selection` gives IDs for a phone alone or with drives that have a letter and answer; with anything else it gives the paths without the phone, and the command says that it was left out (`shellns::left_out`). No other path is turned into an ID on the UI thread, which could wait for its disk or server.
  - Folders have no date and no size there, for their disk would have to be asked: sorting by those orders only the files. Nor is a server asked what kind of drive a share is (`facts::drive_kind`).
  - It is the only place with an order of its own that remembers a sorting: `views.txt` has `Opened` there for that order (`viewstore::OWN_ORDER`).
  - The start choice is `start=overview`. `home` and an empty value mean the user's own folder, from the time before the page, and must stay so. An older version takes `overview` for a folder: it opens an empty window with „Složka neexistuje nebo byla přesunuta.“ until another start is chosen there. In a session it leaves the tab out, and where that was the only one it opens the user's folder.
- **The shelf** (`shelf.rs`, `shelfbar.rs`) is a list of paths, one for all windows, never a copy of a file. The bar at the bottom of every window is there while the list holds something (never in a picker); `Loc::Shelf` shows it as a place whose commands work on the files themselves, except that Delete only takes them off.
  - **Every operation tells it what it did.** `undo::finish` and both ways out of the Bin call `shelf::follow` with the engine's facts, beside `tags::moved`. An item goes where fm moves it. Into the Bin it leaves (a copy of a bin in the backup of an old disk is a folder like any other: `Bins` asks the disk, for 300 ms at most, and only `shelf::add` and `follow` do, since `takes` is asked while files are dragged), and it returns when a restore brings the file back to its folder. Each item, also one that has left, writes down what every operation did to it (`Item::done`, by the number of the undo step): it went along, it left, or only another file came to where it is. An undo takes back just that for that item, and a redo does it again (`Item::undone`), so nothing has to be guessed from paths: the undo that takes another file away leaves the row where it is, as „Nenalezeno“. Two items may be at one path; it is shown once. Paths are kept by their real names, never by short ones (`shell::long_form`). An undo step has a number for the shelf and knows nothing else of it. `shelf_model.rs` runs random operations, undo and redo through the real list against a small model of a disk; a new kind of `Fact` belongs in there too.
  - „Přesunout sem“ and a drag from the shelf also take items off, but only by that operation's own report (`shelf::at_work`): what was skipped, failed or cancelled stays. When another program moved the files, the disk is asked on a thread, several times over a minute and a half, since the program may still be at it; an item goes only when it is not there and its drive is.
  - Two things of one name get distinct names from `fileops::transfer` before the engine starts; a name that is taken in the folder is still Windows' question.
  - An item that is not there stays, as „Nenalezeno“ (`Entry::missing`: no attributes; `fsys::entries_kept`). An unplugged drive answers the same as a deleted file, so nothing is ever removed for being absent. A drive that hung when a list of paths asked is owed the question (`fsys::owed`): the lists ask again once it answers.
  - `shelf.txt` has a path a line and is written whole on a worker (temporary file, flush, rename). A name that is not valid Unicode is a line of its UTF-16 units (`utf16:005a…`). An unreadable file is put aside as `.bak`, once and with a note. A second fm process (an elevated one, `--new-instance`) has its own copy of the list and the last one that writes wins; only the list can suffer, never a file.
  - Onto the bar and into the open „Polička“ files are dropped as a link whatever keys are held (`Want::Shelf`); a source that does not allow a link is refused, its files may be temporary. While there is no bar and such files are over the window, a button for the first of them stands where the count is (`shelfbar::chip`), unless the path or the progress strip needs the room.
- **Previews** (`preview.rs`, `flow.rs`, `quicklook.rs`). Quick Look and the preview pane show a file through one type, `Preview`; it differs only in what the pane leaves out (no buttons for enlarging, a sound or a video only after a press).
  - `ways` says for every type which readers may be tried and in which order. A reader is `fn(&Job) -> Made` on a thread of the pool; one that finds nothing is followed by the next, and when none is left the reason of the first shows, never an empty area. (In the pane a picture is its thumbnail's matter; the reader is asked only when there is none, `Preview::no_thumbnail`.) Work that takes longer than some 100 ms asks `Job::wanted`: the pool drops only jobs that still wait. Answers come back through one message with the preview's number and generation, so a late one changes nothing. **One reason has one sentence**, whoever reads: the constants in `preview.rs`, `ops::reason` for what Windows says, and whoever fails, `Preview::came` asks first whether the drive is silent; then that is the reason, and no other way is tried.
  - Text, tables, listings and pages are a `Doc`, a list of pieces that `Flow` scrolls. Only what is in view is laid out; the length of the rest is guessed, so the end of an 8 MB text is there at once. **A reader may send any document**, for `Flow::set` bounds it first (`bounded`): it goes through the pieces once, no text laid out at once is longer than `flow::WHOLE`, and what a cell or a wide table loses is said where it was lost. Whatever a drawing needs of the whole document is counted in `set`, never in a drawing. Layouts carry the colours of one theme and one device: `forget_bitmap` drops them when either goes.
  - `highlight.rs` gives code its colours: one pass over the whole text (some 20 ms for 1 MB) with a table for every family of languages. A language it does not know has none. `markdown.rs` turns the events of pulldown-cmark into pieces. Only web and mail addresses leave it; every other link is plain text, HTML is only its text (what a tag hides only once the tag is closed) and a picture only its name, so a file leads nowhere by itself. `follow_link` checks the address once more; a dev run writes it into `fm.log` instead of opening a browser.
  - `listing.rs` lists a folder as the window itself would (`fsys::list_guarded`, the same order, hidden files only when they are shown) and an archive through `fm --list-archive`: a helper at low integrity, so it may write nowhere, that reads the lent handle with Windows' own libarchive (`archiveint.dll`). Its functions are looked up by name; without one of them the preview says the content cannot be shown. It asks only for names and sizes and unpacks nothing to the disk, up to 100 000 entries, 32 MB of names or 8 s. fm builds the tree from the names, which are never used as paths; a character that turns the direction of reading is shown as �, for it could make an `exe` look like a `pdf`.
  - What can be pressed, set and scrolled is a `Part` (`preview/controls.rs`): painting, mouse, Tab, tooltips and both accessibility trees (`quicklook/uia.rs`, `uia.rs`) ask the same functions. A click never moves the keyboard focus, so arrows go on to other files. The number of a link counts for one reading only: when another comes (`Preview::fresh`), the window lets go of it.
  - **Nobody opens a file for a preview without `preview::hold`** (`preview/hold.rs`). fm's own move, rename, delete and undo call `preview::let_go` first, and so does what fm has Windows do with a file (out of the Bin, in a library, a cut into an archive): previews of these files and of what is below a folder step back, whatever holds them is told to let go, for 2 s at most, and they come back afterwards; one whose file was taken away, or was not there when it was read, comes back when a later operation (undo) has brought it back (`hold::missing`). A file asked for meanwhile says „Se souborem se právě pracuje.“ A reader that keeps a file open hands `hold` the way to take it back. `let_go` waits, so it is never called on the UI thread; a drop onto an archive is done there by Windows, therefore the preview of an archive must not keep it open. What a `Hold` owned may close a file, which can wait for a server: `hold.rs` never drops it under its lock, which the UI thread takes too.
  - **Libraries that read other people's files run in a second fm process** (`helper.rs`): a crash, a hang or too much memory costs that process. `Child::start(switch, memory, longest)` starts fm with one switch (`main.rs`) in a job that ends with fm, allows no further process and may limit the memory. It runs in System32, for a process keeps the folder it runs in, and its drive, in use. A request is one line on its input, an answer one frame on its output: `u32` length of the payload, `u8` kind, the payload; one longer than `longest` ends the child before fm reads it (16 MB for documents, 33 for archives, 4 KB for the player, 256 for pictures of PDF pages), for what a child says is kept in fm, whose memory has no limit. An `ask` that fails, runs out of time or is not wanted any more ends it too. `--dev-helper` (debug builds) is the child that misbehaves for `tests/helper.rs`.
  - The child never gets a path. fm opens the file and lends the handle (`Child::lend`), so it can take the file back at any moment. **Only fm closes a lent handle, and a child that may still use a closed one is ended, never asked again**: its number could already mean another file. Lent handles are overlapped, so the child reads them only through `Borrowed` (`read_at`, `stream`).
  - **Pages of a PDF** (`pdf.rs`, `pdf/engine.rs`) come from Windows' engine in `fm --read-pdf`, which first lowers itself to low integrity. Each `Preview` has a desk: one thread with at most one such process, for one file after the other, and it ends with the preview, after a minute without work, or a few seconds after the last PDF when something else is shown. The document stays open in the process, the file does not: it is lent for each request and compared with the size and date it had at first. A frame paints what it has and names the one page most needed (`Pages::ask`), so nothing queues. A drawing that fails is remembered alone (`Bad`), not its page and not the document: what is on screen stays, and what may pass (a drive or another program in the way, no room on the graphics card) is asked for again, each time later. The document goes only with its file, or after three crashes while nothing of it was shown. A process that has drawn before and fails is replaced and asked once more. A picture from which no bitmap could be made counts as such a failure too. What the engine could not read counts as failed even where the engine draws on without it. Opening asks the pages for their sizes for two seconds; after that a page tells its own with its picture. Above 8 megapixels the page comes roughly with a sharp cut-out over what is in view. More than 100 000 pages (`engine::PAGES`) are refused, when the 10 s the engine has were not over before; 99 999 in groups of a thousand, as programs write them, open in some seconds. `PdfCreateRenderer` is looked up by hand, for in the import table the engine would be loaded with every start of fm; `tests/pdf.rs` reads that table.
  - **Documents** (`docread.rs`, a module in it for each kind). A preview handler comes first, since it shows the real layout; without one, or for a downloaded file, fm shows text and structure itself („zjednodušený náhled“). **No document is read in fm's own process**, not even by our own safe Rust, for a file of a few KB can ask for all the memory or the stack: `fm --read-text` does it (low integrity, at most 1 GB, `docread/host.rs`), for a preview (`doc`, within 8 s) and for the search in contents (`text`). Each `Preview` has a `Desk` with at most one such process, kept for the next file; it ends with the preview, after a minute without work, a few seconds after the last document when something else is shown, or when it crashes or takes too long, and the next file gets a new one. One that only starts slowly, on a busy machine, is waited for by the files after the first. While an arrow key is held down a file that is passed over may take 250 ms more, or as long as the process took to start, since a new one costs the next file as much; when the preview closes, an operation needs the file or its drive is to be removed it ends at once. The answer is a `Doc` in an encoding of our own (`docread/wire.rs`), and `decode` believes nothing in it: every count has its limit and is paid for by bytes that are there, and an answer that cannot be is a damaged document, never a panic.
  - The readers go through the ZIP package (`zip.rs`) and its XML (`xml.rs`), and trust neither sizes nor names in the file. `Stop` holds the limits (3000 pieces, 512 K of text, 3 s) and the scanner asks it, so at a limit every part just ends as if the text did; what was read is shown with „Náhled tu končí, dokument pokračuje.“ The main part is found through the relationships and known by its root element, headings by the name of a style and not by its id, which Word translates. Text that is cut says so: a cell that is too long for one goes on in the next rows, a single line of a sheet ends with „…“. The old formats and RTF are read by Windows' own filters from System32 only (`contents::filter_text`): paragraphs without a look. What is in a file decides, its name only when that says nothing (`docread::old_type`): an old document under a new name goes to the filters and a new one under an old name does not, and since an old one starts with the same bytes as a new one with a password, the names inside tell them apart (`docread::old_kind`).
  - `Para::rtl` is the direction a document gives a paragraph; without it the first letter that has one decides. What is cut because it is too long is pinned to it before (`docread::put`, `highlight::cut`), for a later piece may begin with a word of the other direction. Code and plain text stay as an editor shows them. A table or a sheet that begins at the right gets its columns in that order from the reader (`docread::mirrored`), so `flow.rs` knows nothing of it but where a wide sheet is shown from.
  - A link (http, https, mailto) goes to the user's browser only on a press; dev and test runs write it to the log.
- **PDFs into one** (`pdfmerge.rs`). `look` says how many pages a file has or why it cannot be used, `write` makes the document. A reader and a writer of fm's own, on a worker inside fm, so everything in a file is bounded and paid from its budget (`Pdf::burn`, also what is only skipped), and an error is a reason for the list and a fact for a count, never a quotation. Objects stay the text they were written in; only the references in them get new numbers, and the page tree of each file hangs whole below the new one, with all that its pages inherit. What cannot be copied whole is refused, never left out in silence.
  - The newest version of an object counts. In a file with a table for old readers and a stream for new ones that is what the table names, then what the stream knows, then the older table; a stream that a program copied with the trailer belongs to the oldest table that names it. An object that is not in the stream where the table says it is refuses the file.
  - What would clash or lie is changed: places by name and by the number of a page become pages (a place in another file stays as it is), the fields of each form hang under one of its own, a signature loses its value. A button that sends, empties or fills in a form loses that action: it means all fields of the document, and there are those of other files now. The rules by which a layer is hidden go along.
  - Viewers are asked to draw the fields anew (`NeedAppearances`) only when every form wants it. Some then draw also those that have their look (MuPDF does; Windows' engine never listens), and both draw a field that has none without being asked. The fonts of all forms stand together by their names, and of two the first counts: who draws anew, or types later, may get the font of another file.
  - Scripts, the tag structure, attached files, page labels, the colours meant for print (`OutputIntents`), the base of relative web links, groups of layers and how the document wants to be opened stay out. `Made::left` says of which file something is missing that its reader may miss, by the format's word for it. Names of places are compared as they are written: a link that writes the name in another way leads nowhere, and `left` has "Dests".
  - The budget is a gigabyte and twice the length of the file. A tagged manual of 5000 pages (600,000 objects, 69 MB of them packed in streams) needs half of it and some 3 s. Memory: the longest file, or the whole new one for the last check, and about twice what the streams of objects unpack to.
  - `write` works in a file beside the target, which gets its name, never a taken one, only after both this reader and `fm --read-pdf` have found all pages in it.
  - Pictures are not read yet: a picture among the items is refused like a damaged PDF.
  - `FM_PDF_DIR=folder cargo test -p fm-app real_documents -- --ignored` merges each real document behind another one, compares every page before and after and says only numbers. Windows' engine draws some pages a little differently each time, also without any merge (the gate counts that as its control); there one of several pictures has to be as near as those of the old page are to each other, and every page has to be built of the same pieces, whatever their numbers.
- **Playing videos and sounds** (`playhost.rs`, `player.rs`). A second fm process (`fm --play`, by `helper.rs`) plays one file with Windows' own Media Foundation and ends with it, because a process whose handle was taken back is never asked again. It runs with low integrity, gets a handle and no path, and looks at the first bytes itself: what is no known container is refused, whatever its name says, since a playlist would have Windows ask a server.
  - fm says in lines what to do (`open`, `play`, `pause`, `seek`, `volume`, `mute`, `size`), the process sends frames (length and size, the surface, the first picture, the position four times a second, state, problem with the codec's name or, for a file that cannot be read, Windows' number of the error). `preview::reason` and `preview::silent` make the sentence of that, for PDF too, and the drive is asked first: a file is damaged only when it could be read. Whoever got no answer from one of these processes in time calls `fsys::ask_drive`, which reads a little of the file itself: a drive that stops while they read is known to nobody else. It is asked for one jump at a time; the newest wish follows when that is answered. When the device for the sound or the picture goes, another engine goes on from the same place, a video then without sound.
  - The picture never goes through fm's memory: the process draws on a DirectComposition surface, fm copies the handle (`Child::copy`) and shows it in a child window of its own, `FmVideo`, above what `gfx` paints. So only what is another window lies above a video; the pane hides it while a sheet or the open progress panel is over it.
  - Media Foundation is loaded with `LoadLibraryExW` in that process only: linked, fm.exe would not start on Windows N. `tests/pdf.rs` reads the import table of fm.exe.
  - One player in all of fm: `player::start` ends the one before. It ends too when its preview goes on to another file or closes, with the tab of the window it is in (`player::stop`), and by `let_go` before a file operation or an eject; a minimised window pauses. Loudness is one setting for all windows (`volume=`, `muted=`), saved when the slider is let go.
- **One way to list a folder.** `fsys::list_dir` lists off the UI thread; each request has a number and only the newest answer counts, so a slow drive never overwrites what came later. A drive that does not answer is marked hung and is not asked again until F5 or a device message. Which drive that is follows the links in the path (`links.rs`): a junction on C: that leads to a dead stick makes the stick hung, not C:. `links::key` says what is known without asking a disk, a listing goes through the links itself and moves its guard from drive to drive before it touches one. A link to a server is listed or looked into only once the user goes there: columns, previews, thumbnails, icons, marks and the values of media ask `links::barred` or pass `opened: false`. **What cannot be reached is never called missing**: Windows says "not found" of a drive that is out and of a server that is off too, so whoever would say that something is gone asks `fsys::Ways` first (a listing, a failed operation in `ops::find_out`, undo, a drop on a shortcut, copying and dragging). It asks each root once, on a worker, and gives the error to tell. A drive that is just being asked is not called silent yet, only one that is `hung` (or, on a drop, one that does not even give the shortcut in time). `fsys::left_out` drops protected system files from everything shown: folders, columns, search, suggestions, path-bar menus, pickers. Batch rename reads the raw folder instead, because a name it cannot see is still taken.
- **Safe removal** (`removal.rs`): fm holds a registered handle on every drive that can be ejected and lets go of the drive (watches, index, Quick Look, preview pane and its handler, folders on screen) before Windows is asked; whatever is on it only through a link is let go too (`links::on`). Disks on Thunderbolt or eSATA say they are NVMe or SATA and get no eject sign.
- **Messages:** results go through `app.note`, everything that went wrong through `app.fail`, which stays longer and carries the warning sign.
- Drawing errors: only a lost device is made again; other failures wait longer each time (`gfx::Trouble`) and the window repaints when it works. A closed window takes its device, bitmaps and thumbnails with it.
- The taskbar: one app identity (`Soubory.FileManager`, also on the installer's shortcut) and a jump list with "Nové okno", favourites and Windows' own recent folders (`jumplist.rs`), written only by the resident fm.
- Pivot rule: if the custom list is not navigable in time, a virtual ListView goes behind the same model.
- Rejected:
  - Tauri 2: WebView2 memory, weak native drag and context menu.
  - egui 0.37.0, iced 0.14.0.
  - gpui 0.2.2: pre-1.0.
- Other crates: `rayon` 1.12.0, `memchr` 2.8.3, `unicode-normalization` 0.1.26.
- Crates using `#[implement]` (`dialog-shim`, `app` for drag and drop) also need a direct `windows-core = "0.62.2"`, because the macro expands to `::windows_core::…`. **Never 0.100.0**: windows-core and windows-implement 0.100.0 are a separate 2026-09 line, and `windows` 0.62.2 depends on core 0.62.2. This corrects the research report.
- Sources: https://crates.io/api/v1/crates/windows/0.62.2/dependencies, https://crates.io/api/v1/crates/{rayon,memchr,unicode-normalization,slint}

**File operations: shell verbs, `IFileOperation` and `MoveFileExW`.**
- File operations (`shell/ops.rs`): every copy, move, delete, rename and new folder is one `IFileOperation` on a worker with a progress sink. The sink's per-item results (source, final path, HRESULT, replaced or merged) are the only truth: undo (`undo.rs`) is built from them, failures are listed in one message with "Zkusit znovu", and one vanished item stops nothing. A folder that is whole on another disk only after „Zkusit znovu“ is reported as one move in the end, like one that went at once (`Report::whole`), so undo, tags and the shelf need not know. Items refused for lack of rights run once more together, with the shell's administrator prompt. (What undo puts into the Bin goes another way, `ops::run_binned`, see below.) A file in use names the program (`shell/lockers.rs`, Restart Manager).
- Progress (`progress.rs`; `progress/engine.rs`, `words.rs`, `view.rs`): every operation is an `Op` in a list from `undo::spawn` to `undo::finish`. The engine reports to an object of fm's own (`IOperationsProgressDialog` with `IOleWindow`), on the worker; the result sink stays the only source for undo. The object's `GetOperationStatus` is the one gate: a pause, the queue and a cancel happen there. It answers "running" or "cancelled" and never "paused", which does not stop the data and kills an operation that still counts; a pause is an answer that does not come yet. The windows draw from a snapshot that a hub timer takes four times a second, and only when a text or the bar changed; nothing is drawn for the first 500 ms. An operation that has not come to the engine after 3 s (its files are asked for first) is shown too, so that it can be cancelled.
- Work of fm's own without the engine (converting pictures, joining documents) is an `Op` too: its worker calls `progress::own(title)`, then `step(done, total, name)`, and `stopped()` before each item and within a long one. `stopped` also waits while the user has it paused; `helper` lets other threads speak for the same operation. It runs through `undo::run_plan` with a plan of no kind that lists the files it reads, so a deletion started meanwhile waits for them. It never queues, and after the last window closes it ends without one.
- Questions belong to a hidden window of the operation (`FmAnchor`), owned by the fm window that started it. When that window closes the anchor is given to another one; after the last one Windows' own progress window (`CLSID_ProgressDialog`) takes the operation over and a paused one goes on there. Without that the engine would cancel the rest silently at the next conflict. The second try with an administrator's rights always runs in Windows' windows.
- Who waits: a copy, or a move to another drive, of 256 MB or 2 000 items waits for an earlier big one on the same drive, unless that one is paused or asks. Apart from that, whatever deletes or moves away files that an earlier unfinished copy or move still has to read waits for it, always. Both rules look only at earlier operations, so nobody waits in a circle. A drop that holds up another program (see below) never waits. "Spustit hned" ends either wait.
- Shutting down: a running operation makes the windows refuse and say what runs and for how long. When Windows ends the session anyway, the hub cancels everything first, saves, and gives the operations 3 s to take away half-written files. With no fm window open nobody refuses: the hub answers yes, and an operation in Windows' own progress window is cut off. The engine keeps the computer awake by itself from the start of an operation to its end, also while fm holds it paused or in the queue; there is no way to switch that off.
- Items of one name never replace each other. Files that may come from several folders go into one through `fileops::transfer` alone (paste, drop, the other pane, duplicating), and its `distinct` shares the names out before anything starts: the first item keeps its name, which may still be asked about when the folder has it, the next ones get " (2)". Otherwise a yes to replacing would cost an item moved there a moment ago. Windows' archive folder takes only the first of them and says nothing, so `archive::twins` refuses such a selection. A shortcut to a folder or an archive is what it points to (`linked` in droptarget.rs); a folder that was renamed since is found by its number, never by its name, and one in the Bin is not there. When its disk does not answer in time (it may only be waking up), the path in the shortcut is taken and the operation waits for it; one that is known to hang or to be out is refused with that reason, like any folder there. Files dragged or pasted out of the Bin go the same way under the names they had (`undo::name_before`, from the bin's `$I…` notes; `$R…` itself when the note is lost), with their previews let go. What is a deleted item is decided by `tags::bin_item` alone: `$Recycle.Bin` may lie in any folder (a disk connected as a folder, a redirected Dokumenty) and need not have a folder for each user. The bin in a backup of an old disk gives names too, but it is not Windows' own (`tags::real_bin`, which may ask the disk; on a server only the bin in a folder of the user's that is kept there is, such as Dokumenty, because one taken for a backup by mistake loses nothing): undo puts things back into it as anywhere else, its notes stay, and tagged files in it are listed. In a move, items inside another moved folder are left out because they go with it.
- A cancel or an error in the middle of a file that replaces another leaves neither in the target: the engine deletes the old one first. When another program has the old one open without letting it be deleted, the engine writes over it, and what it got to stays (`Report::half`). What another program wrote to its own file, while the question about it was open or later, is not taken for that: each file is looked at when it ends, not when the operation does (`ops::wrote`). The engine's count of its work (`Sink::work`) proves that it wrote, but moves only with whole megabytes; a smaller file is known by having the size of the new one, which the engine gives it first, and by an error that says it could not be opened at all. Nothing is held back for that, but the note names it (`Report::torn`, `words::torn_note`, `half_note`), and says it instead of what was finished when both do not fit. The failure message says it too, Ctrl+Z does not reach past it (`undo::lost`), and a later try that gets the file there counts as a replacement (`Report::refilled`).
- New files of fm's own are made with `fileops::put_new`: written aside in the target folder (`aside`, „~fm-…“), then renamed without replacing to the first free name.
- Undo touches exactly what a step reported: a moved item goes back only if it is still there, never over another file (one on a drive that is out is not called gone); a recycled one comes back by its own `$R…` file. What came out of the Bin is the only one there is: it goes into a deleted folder that is still there, otherwise into the Bin as an item of its own (`undo::goes_to_bin`), and **undo never deletes it for good and never asks to**. The engine is not used for that: it puts an item into the bin with one call (`ITransferSource::RecycleItem`) and, when that refuses, deletes it with another (`RemoveItem`), for a single file without telling the sink. `ops::run_binned` makes only the first call, so no refusal and no later try turns into a deletion; a folder goes whole or stays whole. (Tried on NTFS with what is too big, with a path too long and on a share; not with a damaged bin.) A file is held meanwhile so that nobody can write to it. There is no try with an administrator's rights, because his process would run the engine again. A bin that gets too full throws out its oldest things for good, so undo puts into it only what is **known** to have room beside all that is there. What is not known stays: a folder that cannot be counted whole (something in it may not be read or is only online), a bin whose fill or limit cannot be read. The same goes for a bin on a server (a redirected folder has one, but nobody says how full it may be), a `subst` drive (Windows has no bin for it) and a disk that is connected only as a folder (asked by that folder, Windows may mean the bin around it). A bin is counted by its volume (`ops::disks_of`, by the real path), so every way of writing a path means the same one; through a link to another disk there must be room in both. All operations that run at the same time have one account of it (`ops::bin_of`), and each has it for itself from the question until the thing is in, or two would give away the same room. Windows is asked again after five seconds, because other programs delete too, and at once after an ordinary deletion of fm's own. The things go one disk after another, so that two slow bins are not asked in turns. The limit is `MaxCapacity`, which Windows writes down for each user and volume. Where there is none, Windows takes a tenth of the first 40 GB and a twentieth of the rest; fm takes a twentieth of all, which is never more. The policy `RecycleBinSize` (percent of the disk) can only lower either; with `NukeOnDelete` or the policy `NoRecycleFiles` nothing goes there. What did not go into the bin, for any of these reasons, comes back in `Report::no_bin`, stays, and undo says where. A cancel or a pause works also while a folder is counted; after a pause it is counted again, because others go on writing to it. (What grows during the counting itself is not seen.) A disk that keeps somebody waiting is mostly healthy and busy with a long listing in another tab: it is waited for, up to 30 s, and then its things stay as failures („jednotka neodpovídá“) that can be tried again. One that has failed is not waited for. It is the door for anything that may go "into the Bin or not at all". A step of which nothing could be taken back stays for one more try and then goes, also when its drive is still out: it would stand in front of the older ones for ever. The note says what the next Ctrl+Z does then. What came back is selected in the pane that shows its folder (`shell::show`), and with it the previews are back, but only when it took no longer than `fileops::SOON`: after that the user has gone on, and the next key is meant for what they selected. Replaced and permanently deleted files are said to be gone, and what the shell did by itself is a barrier that Ctrl+Z names.
- Tags are kept by path. A deleted item keeps them under its `$R…` name, and `trace.rs` writes down in `bin.tsv` which file it is (disk and file number) and where it was. After each listing the tagged items that left the bin without fm are looked up by that number, so what Explorer restored gets its tags back wherever it went on the same disk; the tags of what is gone for good are dropped. A file another program moves from the bin to another disk loses them.
- Clipboard (`shell/clip.rs`) and drops (`droptarget.rs`): items of any folders go out as one data object (`shell/ids.rs`). `CF_HDROP` coming in is run by fm's own operation; text and pictures become new files. While a drag hovers, the effect is worked out from paths and keys alone, so a dead network drive cannot freeze it. A drag source without `IDataObjectAsyncCapability` is held until the work ends, because archivers delete their temporary files when the drop returns. A drop where the item already is does nothing without Ctrl. What is dropped on programs, archives and items without paths is Windows' work and fm cannot undo it. Cut items are drawn pale (clipboard listener on the hub window). The disk is asked about copied items on a worker; what it finds comes back as plain ID lists.
- Shell menus, verbs and properties run on a thread of their own (`shell/host.rs`), which is replaced when an extension hangs or crashes (`guard.rs`, `health.rs`). The menu opens with fm's own entries (`shell/menus.rs`, `shell/places.rs`) and takes the shell's when they are ready. A command left to the shell sets the undo barrier on the UI thread when it is chosen, because undo is kept there. Only commands known just to open or show something set none, so an unknown harmless one costs an extra Ctrl+Z.
- Places without paths (`shellns.rs`: archives, phones, the Bin) keep ID lists. Paste, drop and packing go through the place's own drop target; `archive::hand_over` stays until the shell's thread is done, and one packing runs at a time because Windows drops a second one silently. Disk images are attached through the Windows API, because the shell's verb opens Explorer; `.vhd` and `.vhdx` stay Windows'. Opening an item in the Bin shows its properties. A picker offers neither emptying the Bin nor packing.
- Delete: `IFileOperation` with `FOFX_RECYCLEONDELETE|FOF_ALLOWUNDO` (Recycle Bin) and `FOF_WANTNUKEWARNING` for permanent deletion, plus the shell's UAC elevation. Items inside another folder that goes too are left out (`fileops::discard`), or the engine would offer to delete them for good. Items that a place without a bin would delete for good are held back and asked about first. A yes to what is too big for the bin is carried out on the first item of an operation, so each disk or server has an operation of its own, the biggest item first and a folder that could not be counted in time alone (`ops::batches`). A path of 260 characters or more is an operation of its own as well, because with one of them the engine keeps the others out of the bin too. For names too long for the bin Windows asks itself, also when undo throws a copy away; a yes there means redo is not offered. Explicit flags keep rule 1 testable and independent of the user's shell settings.
- Rename: `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`, which fails with `ERROR_ALREADY_EXISTS` and never shows a prompt, then `SHChangeNotify`. A case-only rename (same file ID) is allowed. One that lacks the rights goes once more through `IFileOperation`, which can ask for the administrator. `shell::rename` stays on the UI thread because the tags live there; background code uses `rename_on_disk`.
- New: Ctrl+Shift+N creates a folder (`fm-fs`, then in-place rename). Other types come from the New submenu of the shell's context menu.
- Never `FOF_NOCONFIRMATION`. No `trash` crate.
- **Quick actions on pictures** (`actions.rs`, menu „Rychlé akce“ and the palette): turning, another size (`resize.rs` is the sheet), another format. An original changes only by turning, and only when that provably loses nothing; everything else is a new file beside it. `actions` has what a selection offers (nothing for a file that lies in the Bin, which a search lists too), the run as one operation and one undo step (up to 4 files at once, those of more than 200 MB of pixels one after another; one file is turned by one run at a time, and once when it is selected under two names; a turn waits for the whole of fm's own work that began earlier with the same file, until its undo step is there, because turns can be taken back only in the order they were made), and the words; `picture.rs` has the work on one file, with Windows' codecs. A new action is an arm of `Act`, a row in `rows` and its words. Without rights for the folder the new files are written under %TEMP% and the engine moves them, because it can ask for an administrator.
  - A JPEG is turned by its EXIF orientation (`exif.rs`), so by one byte when the tag is there. (That needs the file for writing, which Windows refuses while it reads it for a thumbnail, 2.3 s at the longest measured: tried for 3 s.) Otherwise a small block is added, through the swap below. What `exif.rs` does not understand (the tag twice, a block that is too long, a block that moves what lies behind a list of several pictures) gets a copy.
  - A PNG is turned as its rows of bytes (`png.rs`); every block that is not the picture stays as it was. Windows' reader then has to see the old picture, turned, in the new file, to the last bit and with the same palette. An animation, an interlaced file or an unknown block that depends on the picture is not touched. A file with more names (hard links) is never replaced, it gets a copy, because the others would keep the old picture; the one byte of a JPEG changes under all of them.
  - **New contents under an old name go through `swap.rs` alone.** The new file is made whole beside the old one, as a copy that Windows makes (attributes, named streams) with the old time of creation and rights, and takes the name in one step: `FileRenameInfoEx` with replacing and POSIX semantics. Not `ReplaceFileW`: it moves the old file out of the way first, and two processes that only looked at the name found none in 23 % of some 170 000 looks (a crash there leaves none); with the one step it was there every time. Whether a volume knows the step it says itself (`FILE_SUPPORTS_POSIX_UNLINK_RENAME`). On any other one (FAT, some servers) the old file steps aside under a name of its own, the new one takes the name, and only then the old one goes: Windows' own replacing would do on FAT what its driver's source calls beyond repair, take the entries of both files away before it writes the new one. So one failure never costs both. What an error leaves is read from the disk, not from the error, and a file that cannot get its name back is named to the user (`No::Aside`). That way is tested on NTFS only, through a parameter. The old file is held so that nobody can write to it, whoever has it open keeps the old contents, and one that others hold without sharing it is left as it is, with the reason. A crash can leave a „~fm-…“ file beside it, and on a volume without the one step, in the moment between two renames, the picture itself under such a name. Its owner, its audit rules and NTFS compression are not taken along.
  - `Fact::Turned` keeps the size and time the turn left. `undo::reverse` turns back only a file that still has both, otherwise it says so; it has an arm of its own there because the facts without one go to the engine. Both are asked through the handle that holds the file, never by its path: another program may save it in between. The time is set by fm (`swap::time_after`): an even second, later than the one before by more than comparing folders lets pass, which every file system keeps as it is, FAT too, so nobody takes the turned file for the old one. An undo gives the old time back; it downloads nothing that is only online, and waits for a disk that is out. After every turn `undo::finish` has the thumbnails (`thumbs::forget`), the dimensions (`media::forget`) and the previews (`preview::changed`) of those files read anew, because the rows of a search keep the old time. New files are taken back as copies are, by `ops::run_back`.
  - No picture may end fm: what grows with a picture is reserved first (`png::zeroes`), and one of more than 400 megapixels is refused by its first bytes. Phone pictures (HEIC, AVIF) come out of Windows' reader already standing upright, so only the tag of a JPEG is applied (`picture::orientation`).
  - New files keep the colour profile, unless it is one for greys or for ink: those colours are worked out for a screen, with the bits and with what can be seen through (ink with more than 8 bits or with alpha by Windows' own profile, not by the one in the file). They also keep a list of photo properties (`picture::KEPT`), never all the metadata: the old thumbnail would show what was cut off. PNG has no place for GPS. XMP keeps its own orientation, which Windows does not read, and a signature of the contents (C2PA) no longer holds after a turn.

**Search v1: a non-admin walk, a watcher and a snapshot.**
- **Walk.** Parallel `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)` on each directory handle (`\\?\`, 64 KB buffer) over fixed NTFS volumes. One batch gives names, FileId, size, times and attributes without opening any file.
- **Index layout:**
  - Structure-of-arrays: a folded name arena and a display name arena, plus `parent`, `attrs`, `size`, `mtime`, the 64-bit `file_id` and an extension id.
  - Paths are assembled lazily.
- **Matching:**
  - `fold()` = lowercase + strip diacritics (NFD).
  - Parallel `memchr::memmem` scan.
  - A refining keystroke filters the previous result.
  - A generation counter cancels stale queries.
- **Syntax:** AND, `"phrases"`, `ext:`, `path:`, `folder:`, `file:`. Hidden and system files are a query-time toggle.
- **Ranking:** exact, then prefix, then word boundary, then substring. Ties: shorter name, then newer.
- **Snapshot:**
  - `%LOCALAPPDATA%\fm\index-<serial>.bin`. The header holds magic, version, serial, total length and a checksum. Every offset and parent index is validated on load.
  - Written to a temp file, `FlushFileBuffers`, then `MoveFileExW(REPLACE_EXISTING|WRITE_THROUGH)`. Written on exit, on `WM_ENDSESSION`, and hourly while dirty (every 5 min would be ~43 GB/day at 150 MB).
  - A corrupt snapshot means a rebuild, never a panic.
- **Changes:**
  - One `ReadDirectoryChangesExW` (`ReadDirectoryNotifyExtendedInformation`) per volume root, coalesced over 50–100 ms. Each record carries FileId, ParentFileId, size, times and attributes, so size and mtime stay exact.
  - Removes and renames match by FileId inside the parent found via ParentFileId, because an event may carry the 8.3 short name (which name is unspecified). An add whose name contains `~` goes through `GetLongPathNameW`.
  - Overflow (zero-byte completion or `ERROR_NOTIFY_ENUM_DIR`), app start and a daily timer all run the same thing: a background re-walk at low I/O priority (only the very first walk, with nothing to search yet, runs at normal priority), merged into the live index, one at a time per volume (a request during a running re-walk only marks it to run once more). There is no separate dir-mtime reconcile, because a directory's mtime does not change when a child's contents change.
- **Upgrade behind the same API:** v2, an elevated USN service installed by script, with a named pipe for the user only.

**Dialog helper: a separate process, plus a hook DLL loaded only for one request.** Proved on build 26300 by spikes `da5354d` and `e5970e8` (`spikes/dialog-probe/`): exact folder in ~2 ms in item and legacy dialogs, Chrome and Edge upload dialogs and 32-bit hosts.
- **Parts:**
  - `fm-dialogkit.exe` (64-bit): detection, the button, the New menu.
  - `fm_dialog_hook.dll`: loaded into the dialog's UI thread by a `WH_GETMESSAGE` *thread* hook for one request, then unhooked.
  - 32-bit hosts: `x86\fm-dialogkit.exe --inject` and the i686 DLL, because a hook DLL must match the host's bitness.
- **Owned risk:** a bug in the DLL can crash the host app. So the DLL only answers "query folder" and "select and rename", follows §4 rule 7, retries from `SetTimer` instead of blocking, and pins itself (`GET_MODULE_HANDLE_EX_FLAG_PIN`) so a pending timer never calls into an unloaded DLL. Consequence: once used, it stays mapped until the host exits (§4 rule 4).
- **Detection:**
  - Out-of-context `SetWinEventHook` for SHOW, DESTROY and FOREGROUND, global.
  - LOCATIONCHANGE is registered only for the tracked dialog's process and thread, filtered to `hwnd == dialog` and `OBJID_WINDOW`. A global one would wake on every caret and cursor move in any app.
  - Watch `#32770` windows. About 150 ms after one appears (3 retries), classify its children: `SHELLDLL_DefView`, plus `DUIViewWndClassName` for an item dialog, otherwise legacy.
- **Current folder**, read at the moment of the action:
  1. The hook DLL sends `CWM_GETISHELLBROWSER` (WM_USER+7, undocumented) to the dialog, then `IShellBrowser::QueryActiveShellView` → `IFolderView::GetFolder` → `SIGDN_FILESYSPATH`.
  2. Only when the hook cannot run (DLL blocked, x86 helper missing): the address bar text, used only if it is an absolute path to an existing directory.
  - Otherwise the action is refused. There is no breadcrumb or known-folder resolver.
- **Creating items:**
  - The button opens **Windows' own New menu**: `CLSID_NewMenu` hosted in dialogkit and initialized with the folder. It has Explorer's entries, templates, localized names and unique naming ("Nová složka", "Nový textový dokument.txt").
  - Then the hook DLL selects the new item in the dialog's view in rename mode (`IShellView::SelectItem(SVSI_EDIT)`), retrying from a timer until the view has it (≤2 s).
  - Fallback if the New menu is empty or fails: `fm-fs` `create_new_dir` / `create_new_file` (`CREATE_NEW`, " (2)", " (3)"…), `SHChangeNotify`, then the same select and rename.
  - Refused with an inline message, creating nothing, when the new path would reach 260 characters: the host app may not be long-path aware.
  - No input is ever synthesized: `SendInput` goes to whatever window is in the foreground.
  - The helper never presses Open or Save. In a Save dialog the system asks about overwriting, which is expected.
- **Never block on a host:**
  - The event thread waits at most 500 ms for a query reply. Select and rename is asynchronous: the reply is a `WM_COPYDATA` handled in the message loop, with a 2.5 s deadline. The hook is removed on reply or deadline.
  - Any cross-process `SendMessage` is `SendMessageTimeoutW(SMTO_ABORTIFHUNG)` with ≤500 ms.
  - UIA (button placement) runs on an MTA worker with connection and transaction timeouts of 1 s; the default transaction timeout is 20 s.
- **Attaching to the dialog:**
  - One **Nový** button (pending Q2 in §9): an unowned `WS_EX_TOPMOST|NOACTIVATE|TOOLWINDOW` popup, Per-Monitor-V2 DPI. It sits after the dialog's left command group (item dialog) or under the Places bar (legacy). It is visible only while the dialog or our menu is in the foreground, and follows LOCATIONCHANGE.
  - **No cross-process owner**: that would attach input queues, so a hang in one process would freeze the other ([Raymond Chen](https://devblogs.microsoft.com/oldnewthing/20130412-00/?p=4683)).
  - Ctrl+N opens the menu, registered only while a dialog is in the foreground. Never a Ctrl+Alt chord: Ctrl+Alt+N is AltGr+N, which types `}` on the Czech layout. The dialog's native Ctrl+Shift+N still creates folders.
- **Higher-integrity targets:** skipped, logged once.

**Option 2: HKCU COM override plus a forwarding shim** (built in M10, 2026-11-20; `crates/dialog-shim`, `crates/app/src/pick.rs`).
- **Registration.** `fm_dialog_shim.dll` under `HKCU\Software\Classes\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}`, 64-bit view only, by script or the installer's `shim` task (checked by default). This is [Files'](https://github.com/files-community/Files/tree/main/src/Files.App.OpenDialog) technique; see their failures in [#15275](https://github.com/files-community/Files/issues/15275) and [#6314](https://github.com/files-community/Files/issues/6314).
- **Default path.** `DllGetClassObject` returns **comdlg32's own factory** (path taken from HKLM `InprocServer32`) outside the allowlist, and also for elevated processes, AppContainer processes, `explorer.exe`, or when the kill switch is set. The allowlist is `Claude.exe` and `chrome.exe` (both tried on the user's machine, 2026-11-20) plus `shim-allow.txt`.
- **Allowlisted processes** get our class factory. Its dialog is a hand-written COM object (`wrap.rs`, not `#[implement]`: an unknown `QueryInterface` must hand back the real dialog's interface) that forwards every call to comdlg32's real dialog and records what the picker needs: title, OK label, `SetFolder`, `SetDefaultFolder`, `SetFileName`, `SetFileTypes`/`SetFileTypeIndex`. Every method is inside `catch_unwind`.
- **Event sinks.** `Advise` goes to the real dialog too and the sink is kept: after the picker, each sink's `OnFileOk` sees the result through the wrapper, and only `S_FALSE` (refused) brings the real `Show()`. Chrome and Claude (Chromium's `ui/shell_dialogs`) advise two: one closes the dialog when its owner window is destroyed, one refuses an accept while Enter is held; neither needs folder or selection events, which the picker never sends.
- **Delegate** (the real `Show()`, logged with the reason) when the host called `SetFilter`, successfully asked for any other interface (`IFileDialogCustomize`, `IFileDialog2`, `IObjectWithSite`, …; COM's own marshaling and agility probes are answered "no" and change nothing), or the options (read from the real dialog) include `FOS_PICKFOLDERS`, `FOS_ALLNONSTORAGEITEMS`, `FOS_CREATEPROMPT` or `FOS_NODEREFERENCELINKS`. Multiselect is supported.
- **Transport: a named pipe**, `\\.\pipe\fm-pick-<pid>-<random>`, created by the shim (message mode, one instance, local clients only, the client's process id checked). Not a file: an MSIX host such as Claude has its `%LOCALAPPDATA%` writes redirected into its package, and a process it starts inherits that view.
  1. **The resident fm** (preferred: it runs outside the package with the real prefs, tags and index). The shim sends its door window a `WM_COPYDATA` (`COPY_PICK`, a versioned request: pipe, owner, title, OK label, folders, file name, file types and index, multiselect, hidden files). Only the return value `ACK` counts; an older fm answers 0.
  2. Otherwise **`fm.exe --pick <pipe>`**: the exe from the Run value "Soubory" or App Paths, started only if it carries the `fm-pick=1` RCDATA marker (an older fm would read `--pick` as a folder to open). It never joins or becomes the resident fm, keeps no index (search filters the folder's listing) and saves nothing.
  3. Otherwise, or on any failure before the picker answers, the real `Show()`.
- **Protocol** (`proto.rs`, shared by both sides): fm connects and reads the request from the pipe (both ways in), sends `Ready` with its window handle once the window is up, which ends the shim's 10 s connect clock, then exactly one `Picked(paths)` or `Cancelled`. A pipe that breaks without an answer means the picker is gone (killed, crashed): the real `Show()`. Cancel returns `HRESULT_FROM_WIN32(ERROR_CANCELLED)`.
- **Waiting** on the dialog's thread: `MsgWaitForMultipleObjectsEx` on the pipe and the started process, pumping messages (a `WM_QUIT` is posted again and counts as cancel). The owner is disabled meanwhile if it was enabled, enabled again on every path, and given the foreground back: fm answers while its window is still the foreground one, waits (≤ 300 ms) for the shim to enable the owner and activates it itself, because Chrome and Claude run the dialog in a helper process that could not take the foreground (closing the picker first left the host behind another app). The picker has no owner, so every 250 ms the shim checks the foreground: when it is the owner or another window of the host (its taskbar button, Alt+Tab), the picker is restored if minimized and brought forward. The shim holds a reference to the dialog for the whole `Show()` and takes replies up to 8 MB (longer: the real `Show()`).
- **After `Show()`**, `GetResult`, `GetResults` (every picked item, `SHCreateShellItemArrayFromIDLists`) and `GetFolder` answer from our result; the shim checks first that each path is an existing file. `GetFileName` still answers what `SetFileName` set (Electron never asks).
- **The picker** is a normal top-level fm window (no cross-process owner, see dialog helper), centred over the owner and in the foreground, with the same sidebar, views and search, starting in `SetFolder`, else the last picker's folder, else `SetDefaultFolder`, else Documents. A bottom bar holds "Nový" (one dropdown button, as the dialog helper's: the background menu's "Nová složka" and the shell's New items, shared code; the new item is selected and renamed, then picked with OK; greyed outside a folder on disk), the file type (a native menu; non-matching files are hidden, folders and shortcuts always shown), "Zrušit" and the dialog's OK label ("Otevřít" by default). Double-click and Enter pick files (a shortcut gives its target) and open folders; other shell items (a phone's file) are neither picked nor launched; Enter and „Otevřít“ in Quick Look do the same (`quicklook::open_shown`), so a picker never starts a program; a single-select dialog keeps one item selected; Esc and closing the window cancel (answered before the window goes). It cannot be minimized, like the system dialog: the host stays disabled until it answers. The bar is a UI Automation toolbar ("Výběr souboru") with named buttons. It saves no prefs (`prefs::save` refuses a picker, also for favorites and saved searches), opens no new window (Ctrl+N), stays out of the shell's window list and closes by itself once a second check finds the host gone.
- **Log:** one `shim.log` line per `Show()`: options, decision with its reason (`picker (resident|child)`, `delegate: …`, `fallback: …`) and outcome (`picked N`, `cancelled`, the system dialog's result). Never a path or a title.

**Explorer replacement (2026-11-20, the user's answers):** folder windows only; the desktop, taskbar and Start stay Windows'. Control Panel and other places fm does not show stay Explorer's.
- Per-user verbs (`fm --set-default` / `fm --restore-explorer` in `defaultfm.rs`, the installer's way; `scripts/set-default-fm.ps1` / `restore-explorer.ps1` write the same keys and backup, so either undoes the other; HKCU only, per-entry backup): Directory and Drive `open`, Folder `explore`, Win+E (`{52205fd8…}`), This PC, Recycle Bin and Network. Every command key carries an empty `DelegateExecute`, or HKLM's leaks through the merged view.
- `target.rs` reads Explorer's command line from the raw `GetCommandLineW` tail (std's argv rules turn the shell's `"C:\"` into `C:"`). What fm cannot show goes to `explorer.exe` with the event `Local\fm.explorer-allow` signalled for 8 s, so nothing loops.
- Each window registers in the shell's window list (`shellwin.rs`, IShellWindows), which is where "Show in folder" looks first. Calls arrive from other processes, also inside modal loops, so they only post to the window. fm's own calls into Explorer are made on a separate thread: a hung Explorer never holds fm.
- `explorer.exe` started directly by an app cannot be redirected per user: the fm-dialogkit watcher closes such a window once fm has been started for the same place and fm's UI thread answers (only while `HKCU\Software\fm\Redirect` exists).
- Resident like Explorer (old Q1: yes): instant opens and a warm index for ~450 MB. A hidden top-level window hears the session end and writes the index; "Ukončit Soubory" ends the process. At the resident start `defaultfm::heal_at_start` points the registration at the running fm when the registered `fm.exe` is gone and its drive is there. A folder opened as administrator is a process of its own, without the index.
- Plan and research: `docs/explorer-replacement-plan.md`.

**Process model:**

| Process | Runs as | Lifetime | IPC |
|---|---|---|---|
| `fm.exe` | user | Single instance (`Local\fm.main`); a second launch hands over its command line and folder via `WM_COPYDATA`. Owns the index. Resident: `--background` at sign-in (HKCU Run), stays when the last window closes. Opens pickers for the shim | door window: `WM_COPYDATA` (handover, `--quit`, pick requests); named pipe per picker |
| `fm.exe --pick <pipe>` | user, inside the host's package view | One per dialog call when no resident fm takes it; never resident, no index, saves nothing | named pipe |
| `fm-dialogkit.exe` | user | HKCU `Run`, set by the install script | none |
| `x86\fm-dialogkit.exe --inject` | user | One per request to a 32-bit dialog | stdout |
| `fm_dialog_hook.dll` (x64, x86) | dialog host's UI thread | Loaded per request, pinned until the host exits | registered message → `WM_COPYDATA` |
| `fm_dialog_shim.dll` | every 64-bit host's Open dialog; the picker only for allowlisted ones (Claude.exe, chrome.exe) | One dialog object per dialog | `WM_COPYDATA` to fm's door, or starts `fm.exe --pick`; named pipe |
| `fm-indexd` (v2) | service | Elevated script | named pipe |

## 3. Cargo workspace

```
Cargo.toml            [workspace] members = ["crates/*"]; versions in [workspace.dependencies]
.cargo/config.toml    target-dir outside OneDrive  (exists)
crates/
  fm-fs/           lib    fold, name validation, unique_name, create_new_file/dir, rename, placeholder flags
  fm-index/        lib    arena, query, ranking, snapshot (pure); win::{walker, watcher}
  dialog-hook/     cdylib+rlib  fm_dialog_hook.dll (x64 and i686): query folder, select and rename
  dialogkit/       bin    fm-dialogkit.exe: detect, inject, New menu, button, tray, --act, --inject; pure modules unit-tested in place
  app/             bin    fm.exe: window, views, shell integration, search, --pick (modules below)
  dialog-shim/     cdylib depends only on `windows` (runs inside other processes)
scripts/  install-/uninstall-dialogkit.ps1, install-/uninstall-dialog-shim.ps1 (each takes -InstallDir and -RegRoot),
          dev/test-dialogkit.ps1 (fixture and matrix: WinForms dialogs in own processes, own temp folder)
docs/     ARCHITECTURE.md, DESIGN.md, FEATURES.md, explorer-replacement-plan.md, search-bench.md, index-report.md
```

Crate dependencies: `dialogkit` → `dialog-hook` (protocol constants), `fm-fs`; `fm-index` → `fm-fs`; `app` → `fm-index`, `fm-fs`. Library tests run without a GUI. Tests that need a desktop are marked `#[ignore]`.

### Modules of `crates/app/src`

Every file starts with what it is for; this is the map.

| Part | Modules |
|---|---|
| Window and input | `win` (messages, hub window, timers), `win/edits` (text fields), `win/watch` (folder watching), `win/full` (F11), `app` (state, navigation), `panes` (cards of one or two panes, the lists on screen), `app/input` (mouse, keys), `keys` (keys by what they type), `focus` (Tab, F6, arrows outside the list), `scroll` (bars, wheel, held tracks), `tooltip`, `uia` |
| Drawing | `gfx`, `glass`, `theme`, `layout`, `geom`, `paint`, `views` (columns, gallery, preview card), `icons`, `fileicons`, `overlay` (marks over icons), `phosphor`, `svgpath`, `thumbs`, `brand`, `render` |
| Listing and how it looks | `fsys`, `listsort`, `groups`, `columns`, `links` (where a link leads, and what hangs then), `media` (columns read from the files), `facts` (free space, last opened), `viewstore` (how each place was last shown), `viewmenu`, `sel` |
| Places | `sidebar`, `tree` (folders open in place there), `home` („Domů“), `devices` (phones, network), `cloud` (sync folders, Linux), `shellns` (places without paths), `archive`, `placebar`, `tabs`, `session`, `address`, `suggest`, `history`, `commands`, `target` (Explorer's command line), `open`, `tags`, `trace` (tagged items in the Bin), `removal`, `usage` (what takes up space), `dups` (duplicate files) over `content` (files compared through open handles), `shelf` (paths put aside) with `shelfbar` |
| Search | `search`, `filters` (words of the field), `walk` (folders outside the index), `contents` (inside files) |
| Shell and file operations | `shell`, `shell/ops` (the engine and its results), `shell/fileops`, `shell/clip`, `shell/ids`, `shell/lockers`, `shell/host` (menus on their own thread), `shell/menus`, `shell/places`, `shell/site`, `droptarget`, `undo`, `progress` (running operations: registry, engine object, texts, strip and panel), `batch`, `actions` (quick actions on pictures) over `picture`, `exif`, `png` and `swap` (new contents under an old name), `share`, `pdfmerge` (PDFs into one) |
| Previews | `preview` (which reader, the pool, handlers), `preview/controls` (what can be pressed), `preview/hold` (files that fm itself has open), `flow` (what scrolls), `highlight`, `markdown`, `listing` (what they read into it), `pdf` with `pdf/engine`, `docread` with `docread/{word,sheet,slides,odf}` (documents), `docread/host` and `docread/wire` (their process) over `zip` and `xml`, `quicklook` with `quicklook/uia`, `picture`, `player` and `playhost` (videos and sounds) |
| Sheets | `settings`, `palette`, `batch`, `resize` |
| Standing in for Explorer | `defaultfm`, `shellwin`, `jumplist`, `pick` |
| Underneath | `bg` (work off the UI thread), `pool` (threads that may hang), `helper` (a second fm process for readers that may crash or hang), `guard` (shell extensions), `health` (panics, crashes and freezes in `fm.log`), `prefs` |
| Tests on a real window | `win/dev`, `devlist`, `shell/menudev` |

Kept in `%LOCALAPPDATA%\fm\`: `prefs.txt`, `views.txt` (view, sort, groups and columns per place), `session.txt` (windows and tabs; `pane=` is the right half of the tab before it), `history.txt` (addresses and searches), `tags.tsv`, `bin.tsv` (tagged items in the Bin), `shelf.txt` (the shelf's paths), `fm.log`, the index snapshots.

### Checking without hands

- `fm --render out.png --path C:\x …` paints one frame (flags in `render.rs`; `--split C:\y` for two panes, `--progress run:42,open` for running operations and `own:30` for work without the engine, `--shelf 3;C:\x` the shelf with the first three rows and this path, `--place shelf|home|dup` (debug builds) that place, duplicates searched for in the folder, `--resize 1:0:800` the resize sheet for the selected pictures (size, focus, typed number), `--usage C:\x`, `--usage-files` the overview of a folder, `--usage-demo folders|files|measuring` one with made-up numbers, `--split-usage` the same in the right pane, `--dups-demo running|comparing|silent|found|ticked|stopped|halted|none|many` made-up duplicates).
- `fm <folder> --new-instance --dev-keys "step,step" --dev-out log.txt` runs steps in a real window through its own message handlers; the system's mouse and keyboard are never touched (steps: `win::dev_keys`, `win/dev.rs`; `copyto:`, `moveto:` and `progress:run:42` for file operations, `own:N:MS` for work without the engine, `place:shelf|home|dup` in debug builds, `dups` searches the open folder for duplicates and `dups?` writes down what is found and ticked, `resize:800` opens the resize sheet and types the number, `shelve:3;C:\x` puts rows and paths on the shelf, `shelf?` writes down its bar, `drop;shelf:0:7;C:\x` is a drop as `--dev-drop` has it (where, keys, allowed effects), `devlist.rs`, `tree::dev`, `shell/menudev.rs`). For two panes: `panes` writes down both, `mid` and `rpress` are the other mouse buttons, `pdrop` drops a file on the pane beside. `ended` and `gone:PATH` wait until no operation runs, until a file is no longer there. A dev run writes no settings and stays out of the shell's window list; `--dev-views`, `--dev-session` and `--dev-shelf` give it files of its own (without the last the shelf is empty and kept nowhere), `--dev-first-run` shows the first start's note, `--dev-usage` opens the overview of the folder (steps `usage`: its rows and texts, `overview`: there and back).
- `scripts/dev/uia-test.ps1` reads a window through UI Automation, with one pane and with two (`-Bin` also opens the Recycle Bin, for a test machine only), `scripts/dev/shot-app.ps1` saves a picture of fm's own window.
- Quick Look: `fm --render out.png --quicklook file [--keys tab,ctrl+end] [--at 420,22]` paints the inside of its window. In a dev run `ql` opens it and `ql:…` acts on it: a key (`ql:tab`, `ql:pgdn`, `ql:zoom+`, `ql:fit`, `ql:start`, `ql:end`), `ql:click:x:y`, `ql:drag:…`, `ql:wheel:…`, a size (`ql:900x700`), `ql:place` (parts, focus, scrolling), `ql:?` (what it shows); `pane?` says the same of the preview pane, both also of what plays. `until:TEXT` waits until Quick Look, or without it the pane, says that (of pages: `opening`, `drawing`, `drawn`; `until:plays`), a minute at most; `min` minimises the window, `wheel:x:y:notches` turns the wheel. Every dev and test run plays with volume 0. Enter and „Otevřít“ open the file in its program: set `FM_FAKE_OPEN`.
- Debug builds only, as environment variables:

| Variable | Effect |
|---|---|
| `FM_FAKE_HANG=D`, `FM_FAKE_HANG_MS` | listings on the drive take 60 s (or this long), then answer |
| `FM_FAKE_DEAD=D:` | every read on the drive stalls 5 s and fails |
| `FM_FAKE_HANG_READ=<part of a path>` | the drive lists its folders, but opens such files only after 20 s; with `FM_FAKE_STUCK` it stops only while a process reads them |
| `FM_FAKE_EXTERNAL=D:` | the drive looks like one on a USB cable; ejecting only pretends |
| `FM_FAKE_EJECT=busy`, `failed` | how the pretended eject ends |
| `FM_FAKE_SLOW_COPY=<ms>` | the file engine waits this long at each of its questions, also while it counts (40 is plenty) |
| `FM_FAKE_NO_PROGRESS=1` | Windows' own progress window cannot be made: the last window's operation opens a new fm window |
| `FM_FAKE_STUCK=<part of a name>` | thumbnails and previews of such files hang for a minute, their player does not answer, and neither does the process that reads documents for a search in contents; `strana 3` makes the third page of every PDF hang, `--list-archive` the process that reads archives |
| `FM_FAKE_DEVICE=1` | a phone and a disconnected network drive in Tento počítač |
| `FM_FAKE_PLACES=<dir>` | Downloads, Pictures, Videos and theirs lie in that folder |
| `FM_FAKE_RECENT=<dir>` | the recent files are the shortcuts in that folder |
| `FM_FAKE_TEXT=150` | Windows' text size in per cent |
| `FM_FAKE_DRAW=attach:3`, `lost`, `error` | the first tries at drawing fail |
| `FM_FAKE_CRASH_MENU=<dll>` | a shell menu extension that crashes |
| `FM_FAKE_CRASH_COMMAND=<dll>` | a shell menu extension whose command crashes |
| `FM_FAKE_SERVER=<ms>` | a `\\server` answers only after this long; none is really asked |
| `FM_FAKE_SLOW_PLACE=<ms>` | the first listing of a shell place (ZIP, phone) takes this long |
| `FM_FAKE_SILENT=<part of a name>` | the preview handler of such files never answers |
| `FM_FAKE_OPEN=1` | files are not opened in their programs, the log says which would be |
| `FM_FAKE_DOC=1`, `pages` | the preview of any text file shows one of each kind of piece, or blank pages |
| `FM_FAKE_PLAYER=playing`, `paused`, `3:HEVC` | with `--render`, where nothing plays: the player in this state, or with this `playhost::Problem` and codec |
| `FM_FAKE_NO_MF=1`, `FM_FAKE_NO_SOUND=1` | the player process finds no Media Foundation (Windows N), no sound device |
| `FM_FAKE_ELEVATED=1` | fm behaves as if started as administrator |
| `FM_FAKE_CLOUD=<dir>` | a sync client ("Dropbox") keeps its files in that folder |
| `FM_MENU_LOW=1` | test menus open low on the screen |
| `FM_REDIRECT_TEST=<fm.exe>` | dialogkit: the watcher for Explorer windows without the registry switch |

  Also in release builds: `FM_DEV_DIALOGS=1` (dev runs show message boxes instead of only logging them), `FM_DIALOGKIT_TRACE` (dialogkit's log says more).

## 4. Safety rules

1. **No silent data loss.**
   - Delete goes to the Recycle Bin. Permanent deletion (Shift+Delete, or a file too large for the bin) always asks first.
   - New items use `CREATE_NEW`, a unique name, or the shell's New menu.
   - Copy and move use the native conflict dialog.
   - Renaming onto an existing name fails (`MoveFileExW` without replace). A case-only rename is allowed.
2. **Never hydrate OneDrive placeholders.**
   - Nothing reads the content of an item with `OFFLINE`, `RECALL_ON_OPEN` or `RECALL_ON_DATA_ACCESS`.
   - Icons come from `SHGFI_USEFILEATTRIBUTES`.
   - The walker only opens directories (checked by a mock test).
   - Hydration happens only on an explicit user action.
3. **No silent system changes.**
   - The registry and autostart are touched only by the installer, by `scripts/*.ps1` run by the user and by the user's switches in Nastavení (`defaultfm.rs`), in HKCU only. The one exception repairs what was already set: `heal_at_start`, see Explorer replacement.
   - Automated tests run the scripts only against a sandbox: `-RegRoot HKCU\Software\fm-test` (the Rust tests: `fm-test-rs-<process>-<test>`, so runs side by side do not meet) and an `-InstallDir` in a temp dir. A guard test fails if the real `Run` value or CLSID key differs before and after the test run.
   - Uninstall removes exactly what install added.
   - The app never raises itself. Elevation comes from the shell (IFileOperation), or from the user's "Otevřít jako správce" on a folder that refused access: a window of its own that never becomes the resident fm.
4. **Install paths.**
   - One directory per component: `%LOCALAPPDATA%\Programs\fm\dialogkit\` (with `x86\`), `…\fm\shim\`, `…\fm\app\`. Never the target dir or OneDrive. A dangling override would break dialogs in every 64-bit process.
   - Each uninstaller deletes only its own directory. The dialogkit uninstaller stops `fm-dialogkit.exe` first. The shim uninstaller deletes the CLSID key and checks that it is gone before touching files.
   - Each installer grants read and execute to ALL APPLICATION PACKAGES (`*S-1-15-2-1`) on its directory, because `%LOCALAPPDATA%` has no such entry and an AppContainer host would otherwise fail to load the DLL.
   - A loaded DLL (the pinned hook DLL, the shim in any dialog host) cannot be deleted. Uninstall deletes the keys first, renames such files to `*.del` and registers an HKCU `RunOnce` cleanup, so removal finishes at the next sign-in. Install and upgrade rename a locked old DLL aside instead of overwriting it.
   - Recovery: `reg delete "HKCU\Software\Classes\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}" /f`
5. **Shim kill switch.** The file `%LOCALAPPDATA%\fm\disable-shim`, checked on every call.
6. **Data location.** Index and logs live only in `%LOCALAPPDATA%\fm\`.
7. **Code inside other processes** (hook DLL, shim): every export is wrapped in `catch_unwind`, it never blocks the host's thread, and it keeps no state beyond one request (the hook) or one dialog (the shim).

## 5. Performance budgets

Gated (a failure blocks the milestone):

| Area | Budget | Measured by |
|---|---|---|
| Dialog shown → button visible | ≤300 ms | dialogkit log |
| Folder query | ≤200 ms including the x86 helper (spike: ~2 ms in-process) | M1 matrix test |
| dialogkit idle | ~0% CPU, <15 MB, also while typing and moving the mouse in another app | `Get-Process` after 10 min (manual) |
| Query, 2M entries, 1–3 terms | p99 <50 ms | `cargo test -p fm-index --release -- --ignored perf` |
| Snapshot load (2M entries) | ≤1 s | same |
| First full scan of C: | ≤90 s, UI usable meanwhile | M4a → `docs/search-bench.md` |
| fm.exe start → folder shown | ≤300 ms | `fm.exe <folder> --new-instance --dev-startup <out>` (2026-11-20, release, 290-item folder: median ~220 ms, 160–355 ms; after `876f499`, 4-item folder: 98–109 ms in 4 of 6 runs, 438 and 517 ms in 2 — the phase trace puts all of the excess in creating the D3D11 device on the Intel iGPU, 330–420 ms instead of ~5 ms) |
| Folder with 100k items | first rows ≤200 ms, all ≤1.5 s | lister test + manual scroll |

Reported only, in `docs/search-bench.md`: query p50 (target <15 ms), refining keystroke (<5 ms), index memory (≤100 B/entry), live update (≤1 ms/event), snapshot size (≤150 MB), overflows per day, fm.exe memory without index (≤60 MB).

## 6. Milestones

History: the plan as it was written, with statuses of their day. `app-core` was never split off; its parts are modules of `app`. What works now is in `FEATURES.md`.

Each milestone uses the `.ai/work/TASK.md` format.
- **[A]** = checked automatically (`cargo test` or a script).
- **[M]** = manual check by the lead from screenshots, or a step the user runs.

Tracks: dialog (M1–M2), search (M3–M5), browser (M6–M8), Option 2 (M9–M10). M3 and M4a can run in parallel with M1.

Preconditions:
- `cargo` is in `%USERPROFILE%\.cargo\bin`, which is **not on PATH**. Add it for the session only.
- The 32-bit hook needs `rustup target add i686-pc-windows-msvc`.
- `#[ignore]` dialog tests need an interactive desktop.

**M1: dialog helper core (Option 1 mechanism)**
- Built on spikes `da5354d` and `e5970e8`; `spikes/dialog-probe/` is the reference.
- Status: most of M1 and M2 landed in `5337897` before this review. That commit still has a global LOCATIONCHANGE hook, 3–4 s blocking waits, no `hung` mode, no 260-character refusal and no `matrix.md`. The next run closes those gaps against the acceptance below.
- Scope:
  - `fm-fs`: `unique_name`, `create_new_file`/`create_new_dir`, name validation.
  - `dialog-hook` for x64 and i686: query folder, select and rename (§2, §4 rule 7).
  - `dialogkit`: detection and classify, inject (with `x86\fm-dialogkit.exe --inject` for 32-bit hosts), the address-bar fallback, the New menu with the `fm-fs` fallback, select and rename, the 260-character refusal, the timeouts from §2.
  - `--act {query|anchor|list|new <index>} --hwnd H` and `--dump` (as in `5337897`). The query reply names the rung (hook or address bar) and the time taken.
  - The matrix and fixture script `scripts/dev/test-dialogkit.ps1`: WinForms dialogs in their own processes, modes open, save, legacy and hung, each x64 or x86. `hung` blocks the dialog's UI thread for 10 s after it shows (a WinForms timer that sleeps).
- Acceptance:
  - [A] `cargo test -p fm-fs -p fm-dialogkit`:
    - `unique_name` gives " (2)" and " (3)", and `CREATE_NEW` leaves an existing file's bytes unchanged;
    - validation rejects CON, NUL, `<>:"/\|?*`, and a trailing dot or space;
    - the address-bar fallback accepts only an absolute path to an existing directory, and rejects display names such as `Dokumenty` and `Tento počítač`;
    - the 260-character check.
  - [A, desktop] `scripts/dev/test-dialogkit.ps1` (needs an interactive desktop) over the modes open, save and legacy, each x64 and x86:
    - **Creation runs only in the test's own temp tree**: plain, `Žluťoučký kůň`, a decoy named `Dokumenty`, a deep folder where both new names still fit under 260 characters, and an over-limit folder.
    - **Real user folders are resolve-only**: Desktop, Documents (OneDrive), `D:\`, This PC.
    - Pass when:
      - resolve equals the actual folder, and the log shows which rung answered;
      - This PC gives Unresolved and creates nothing;
      - the New menu lists a Folder and a Text Document entry;
      - Folder twice gives the menu's default name, then its " (2)" variant (on this cs-CZ system `Nová složka`, `Nová složka (2)`); Text Document likewise (`Nový textový dokument.txt`, `Nový textový dokument (2).txt`);
      - the hook reports each new item selected in rename mode;
      - the over-limit folder is refused and nothing is created;
      - every resolve takes ≤200 ms;
      - the Desktop, Documents and Downloads listings are identical before and after the run.
  - [A, desktop] With a `hung` fixture open, query returns Err within 1 s, and a second fixture dialog opened meanwhile still resolves and creates.
  - [M] In Chrome and Edge upload dialogs and in Notepad Open and Save As, on Desktop and `D:\`, `--act new` with the Text Document entry creates the file in the dialog's folder and the dialog shows it in rename mode. After a name is typed, the Save dialog's file-name box holds it, and Save shows the overwrite prompt.
  - [M] Elevated Notepad: no action, one line in the log, no hang.
  - [M] `docs/dialog-dumps/matrix.md` is committed: one line per dialog with process, bitness, integrity level, AppContainer status, kind, folder, rung and ms. It also records Chrome's dialog process and whether hook/template legacy dialogs or packaged-app pickers occur.
- Escalation: if the hook fails in Chrome or Notepad, stop and decide with the lead before M2. The address-bar fallback alone does not cover known folders.
- Out of scope: the button, the menu UI, the tray and the installer.

**M2: dialog helper (product)**
- Scope:
  - The button, Ctrl+N and the New menu popup. Errors show inline.
  - Tray with Pause and Quit.
  - Single-instance mutex.
  - `install-/uninstall-dialogkit.ps1` per §4 rules 3 and 4.
- Acceptance:
  - [M] In Chrome and Notepad, the button's New menu creates a folder and a text file in the dialog's current folder, shown in rename mode.
  - [M] The button:
    - appears ≤300 ms after the dialog and follows it when moved or resized;
    - hides when the dialog is in the background or minimized, and stays while the menu is open;
    - is correct at 100% and 150% DPI;
    - never takes focus from the file-name box.
  - [M] With the Czech layout active, Ctrl+N opens the menu and AltGr+N still types `}` in the file-name box.
  - [M] The idle budget in §5 holds, including while typing and moving the mouse in another app.
  - [A] Sandbox only: install writes the `Run` value and the files with the ALL APPLICATION PACKAGES grant. Uninstall stops the process and removes the value and only its own directory. A locked DLL is renamed and a `RunOnce` cleanup is registered. The real-keys guard passes.
  - [M] The user runs the real install. After signing in again, it works in Chrome and Notepad. Uninstall removes the `Run` value at once and the files after the next sign-in.

**M3: index core**
- Scope: the pure parts of `fm-index`:
  - fold, the arena (with `file_id`), upsert/remove/rename/move, compaction;
  - the query parser, ranking, refinement;
  - the snapshot;
  - a seeded generator with Czech names.
- Acceptance:
  - [A] Semantics table: case, diacritics, AND, phrases, `ext:`/`path:`/`folder:`/`file:`, the hidden toggle, ranking.
  - [A] Snapshot round-trip. A truncated, corrupt or wrong-version snapshot, or one with an intact header and a zeroed tail, returns `Err` with no panic.
  - [A, release, ignored] The gated search budgets in §5 hold on 2M entries, and the reported ones are printed.

**M4a: scanner and bench**
- Scope:
  - Walker: thread pool, `FileIdBothDirectoryInfo` (§2), no reparse points except cloud folders, access denied counted and skipped, `SKIPPED_DIRS` (node_modules, WinSxS, npm-cache, site-packages, Code Cache; Temp and Cache only inside AppData) listed but never entered, and the watcher drops changes inside them, depth cap 512.
  - `examples/scan.rs`.
- Acceptance:
  - [A] The walker matches `std::fs::read_dir` on a tree with a junction loop, a path over 260 characters and diacritics.
  - [A] The mock records 0 file opens; only directories are opened.
  - [M-run] C: and D: put the entry count, cold and warm scan time, B/entry and 5 query times into `docs/search-bench.md`. The warm time is the cost of each re-walk (§2).
- Escalation: if C: takes over 90 s, tune threads and buffer size, then move the USN service up from Later.

**M4b: watcher**
- Scope: `ReadDirectoryChangesExW` with coalescing, FileId matching, `GetLongPathNameW` for names with `~`, and the background re-walk on overflow, start and daily (§2).
- Acceptance:
  - [A] Changes reach the index within ≤500 ms. After a 50k-file storm, the index equals a fresh walk.
  - [A] A forced overflow (test hook: tiny buffer) runs the re-walk. Afterwards added, removed and renamed entries, sizes and mtimes equal a fresh walk.
  - [A] A remove and a rename event carrying a short 8.3 name are applied by FileId.
  - [M-run] Overflows per day go into `docs/search-bench.md`.

**M5: search window**
- Scope:
  - The index loads from the snapshot (or scans) in the background, then re-walks, watches and saves (§2).
  - A standalone window: a query box and a virtual ListView with Name, Folder, Modified and Size.
  - Enter opens the item. Ctrl+Enter shows it in its folder (`SHOpenFolderAndSelectItems` until M6a exists).
  - Status line: entry count and scan progress.
  - Only if the user says yes to Q1: `fm.exe --background` at sign-in (a second `Run` value in the install script) and a global hotkey that opens the window.
- Acceptance:
  - [A] An end-to-end query runs through the window's own query function.
  - [M] No visible lag (p99 <50 ms in the log). With a 2M-entry snapshot, the window answers queries ≤1 s after start.

**M6a: browsing core (read-only)**
- Scope:
  - The window and an asynchronous, cancellable listing.
  - Virtual details view: Name, Modified, Type, Size, cloud. Sorted with `StrCmpLogicalW`.
  - Icons per rule 2.
  - Ctrl+H, type-to-select, Enter.
- Acceptance:
  - [A] `app-core`: sorting, cancellation, and "zlu" finds "Žluťoučký".
  - [A] A 100k-item folder meets the §5 budget.
  - [M] Screenshots of C:, Desktop and OneDrive.
  - [M] A cloud-only file's attributes are unchanged after browsing (`attrib`).

**M6b: navigation**
- Scope:
  - Sidebar: known folders, drives, pinned folders.
  - Address bar: Ctrl+L, `%env%`.
  - Back, forward and up (Alt+arrows, mouse buttons). The navigation state holds one tab, so a tab list can be added later.
  - Ctrl+F opens the M5 search window.
- Acceptance:
  - [A] `app-core`: history.
  - [M] Screenshots of the sidebar and address bar on C:, Desktop and OneDrive.

**M7: file operations**
- Scope (§2 File operations):
  - F2 (stem selected), Ctrl+Shift+N, the New submenu.
  - Delete and Shift+Delete.
  - Ctrl+C/X/V and Alt+Enter through the canonical verbs.
  - IContextMenu3.
  - Auto-refresh.
- Acceptance:
  - [A] A deleted item is in the Recycle Bin.
  - [A] The flags never include `FOF_NOCONFIRMATION`.
  - [A] Renaming onto an existing name fails and both files remain. Renaming `a.txt` to `A.txt` succeeds.
  - [M] The conflict dialog appears, third-party menu items are present, cut/paste works with Explorer in both directions, and Properties opens.
  - [M] A cloud-only file's attributes are unchanged after opening its context menu.

**M8: drag and drop**
- Scope: OLE `DoDragDrop` (`SHCreateDataObject`) and `IDropTarget` via IFileOperation.
- Acceptance:
  - [M] Drag and drop to and from Explorer, the desktop and a Chrome upload.

**M9: Option 2 probe and pass-through shim**
- Gate first, at most one day: a shim that only logs and returns comdlg32's factory. The user installs it for real. If the log does not show Notepad and Chrome creating the dialog through it, Option 2 stops here and M10 is not built.
- Scope: routing (§2), a wrapper that logs every method call, the kill switch, the scripts per §4 rules 3 and 4.
- Acceptance:
  - [A] Routing tests: allowlist, kill switch, elevated, explorer.exe.
  - [A] Sandbox only: after install, `InprocServer32` under the sandbox root points to an existing file in the temp `shim\` directory. After uninstall, nothing is left under the sandbox root. Installing dialogkit and the shim, then uninstalling dialogkit, leaves the shim DLL in place. The real-keys guard passes.
  - [M] Notepad, Chrome, Paint and Office are unchanged.
  - [M] The log shows the processes, methods, integrity level and AppContainer status, and whether legacy `GetOpenFileName` is routed through the shim.
- Status (gate build, 2026-11-20): `crates/dialog-shim`, `scripts/install-shim.ps1`, `scripts/uninstall-shim.ps1`.
  - The shim always returns comdlg32's own factory (from the HKLM `InprocServer32`, never through COM). It logs one line per `DllGetClassObject` to `%LOCALAPPDATA%\fm\shim.log`: process, interface, integrity level, AppContainer, the routing decision for `shim-allow.txt` (empty by default), and the modules on the call stack, which shows whether `comdlg32` (legacy `GetOpenFileName`) or the app itself created the dialog. No paths are logged.
  - The per-method wrapper is deliberately not built: it is the risky part and only makes sense if the gate passes.
  - Gate result (user's machine, 2026-11-20): `Claude.exe FileOpenDialog IClassFactory medium appcontainer=0 pass (not allowlisted) hr=0 combase.dll<Claude.exe`: Claude's dialog comes through the override, so M10 was built for it. Nothing is known yet about Notepad, Chrome, Paint or Office.
  - [A] passed: routing unit test; `tests/harness.rs` loads a temp copy of the DLL with no registry and creates a real `IFileOpenDialog` through it, with the kill switch off (one log line) and on (none); `scripts/dev/test-shim.ps1` (21 checks: key written last and removed first, ThreadingModel copied from HKLM, a locked DLL set aside with its own RunOnce cleanup, another app's override neither replaced nor removed, dialogkit uninstall leaves the shim, real-keys guard).
  - Gate run (user, own 64-bit PowerShell): `scripts\build-release.ps1 -SkipX86`, `scripts\install-shim.ps1`, open File → Open in Notepad, Chrome, Paint and Office, then read `%LOCALAPPDATA%\fm\shim.log` and `scripts\uninstall-shim.ps1`. Recovery: `reg delete "HKCU\Software\Classes\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}" /f`.

**M10: Option 2 picker**
- Scope: the forwarding wrapper and pipe transport in the shim, the picker in fm (the resident's door and `fm.exe --pick`), built on the M6 and M7 views; the `Show()` integration (§2). First host: Claude.exe (Electron's `file_dialog_win.cc`: raw `IFileOpenDialog`, `SetOptions` once, `SetFileName` always, `SetFolder` only for an absolute default path, no `Advise`, no `IFileDialogCustomize`, `GetResults` even for one item; `Show()` may run on a dialog thread).
- Acceptance:
  - [A] Delegation tests for customize, `FOS_PICKFOLDERS` and `Advise` (`FOS_ALLNONSTORAGEITEMS` and `SetFilter` take the same path). Save never reaches the shim (only CLSID_FileOpenDialog is registered).
  - [A] A filter round-trip: the setters reach the picker, and `GetResult`, `GetResults` (one and several items) and `GetFolder` return the pick; cancel returns `ERROR_CANCELLED`; a picker that never connects, an fm that refuses and no fm.exe all end in the system dialog; the owner is disabled while the picker is up and enabled after.
  - [A] A real `fm --pick` through the shim's transport: file types filter the folder, a single pick, a multiselect pick, Ctrl+A in a single-select dialog, Esc. A running fm (door under a test class, `--dev-door`) takes the request and answers when its picker closes.
  - [M] Claude's "attach file" returns the file(s) picked in our picker, and cancel works.
  - [M] Killing the picker brings up the system dialog with no hang.
  - [M] Uninstall leaves no registry keys at once and no files after the next sign-in.
- Status (2026-11-20, branch of `window-fixes`):
  - [A] passed: `cargo test -p fm-dialog-shim` (protocol round trips and refusals, routing, `tests/harness.rs` with a stand-in door: every case above, plus a dialog made by `CoCreateInstance` itself, an answer longer than the pipe buffer, an fm.exe without the marker), `cargo test -p fm-app` (file-type matching, start folder, the filtered listing and single-select clamp), `cargo test -p fm-app --test pick -- --ignored` (the real `fm --pick` and a real door), `scripts/dev/test-shim.ps1`.
  - Not covered automatically: anything inside the real Claude (does its packaged process see fm's door and `shim-allow.txt`, does the foreground come back, which thread and interface Electron really uses). The `shim.log` lines of the next real run answer these.
  - Try it (user, own 64-bit PowerShell, in the main checkout, whose `.cargo\config.toml` keeps the build out of OneDrive): `scripts\build-release.ps1 -SkipX86`; `& "$env:LOCALAPPDATA\Programs\Soubory\fm.exe" --quit`, then `Start-Process dist\app\fm.exe --background` (this build is the resident fm until the next sign-in; an older resident makes the shim show the system dialog); `scripts\install-shim.ps1`; quit Claude completely and start it again; attach a file. Log: `%LOCALAPPDATA%\fm\shim.log`, for Claude probably `%LOCALAPPDATA%\Packages\Claude_pzs8sxrjxfjjc\LocalCache\Local\fm\shim.log`. Off again: the file `%LOCALAPPDATA%\fm\disable-shim`, or `scripts\uninstall-shim.ps1`.

**Later:** column view, Quick Look, Recents, view memory, tabs, the USN service (and a probe of the undocumented `FSCTL_READ_UNPRIVILEGED_USN_JOURNAL` for an exact catch-up after restart), an elevated dialogkit, the redesign.

## 7. Risks and unknowns

| Risk | Resolved by |
|---|---|
| `CWM_GETISHELLBROWSER` is undocumented and may change in a future build | M1 matrix, re-run after feature updates; address-bar fallback for absolute paths |
| The hook DLL crashes or hangs a host app | §4 rule 7, asynchronous requests, `hung` fixture; it only runs on a user action |
| Chrome DLL blocking, antivirus vs the hook | M1 matrix (spike: Chrome and Edge work), M2 manual check with Defender on |
| Topmost button z-order | M2 manual check |
| Slow scan of C:; index stale after the app was closed | M4a escalation, re-walk at start, Q1, USN service later |
| Shell calls hydrating files (`.exe`/`.lnk` icons, menu handlers) | Rule 2, M6a and M7 attribute checks |
| Option 2: legacy routing, antivirus vs the HKCU COM override, orphaned keys | M9 gate, per-component directories, kill switch, `RunOnce` cleanup |

## 8. Deliberately skipped

- **Items in the dialog's own context menu:** the button opens the same New menu.
- **Breadcrumb and known-folder resolver:** the hook gives the exact folder.
- **Trigrams:** a memmem scan is enough. Revisit if the M4a numbers fail.
- **`trash`, `notify`, `walkdir`, `jwalk`, `rkyv`, `bincode`, `memmap2`, `criterion`:** IFileOperation, Win32, std and ignored tests cover these.
- **Regex in searches:** not requested. (Content search and the `size:`/`date:`/`kind:` filters came in 2026-12: `contents.rs`, `fm-index/src/query.rs`.)
- **Network drives in the index:** RDCW is unreliable over SMB. Searches there read the folders (`walk.rs`).
- **Option 2 Save, folder pickers, 32-bit and ARM64:** outside the experiment (multiselect is in since M10).
- **`IExplorerBrowser`:** it brings Explorer's slowness and can't be reskinned.

## 9. Open questions for the user

- **Q1** (answered: yes, see Explorer replacement). Should `fm.exe` start hidden at sign-in, keeping the index live, with a global hotkey that opens search? It costs up to ~200 MB of RAM at 2M entries. Without it, search opens from the snapshot in ≤1 s and catches up in the background (up to ~90 s).
- **Q2.** One **Nový** button with Windows' New menu (Složka, Textový dokument, Word…), as built in `5337897`, or two separate buttons, "Nová složka" and "Nový soubor", as originally asked? The mechanism is the same either way.

## Review log

Review of 2026-11-19, 24 findings (1–14 feasibility, 15–24 scope). Findings cite the old milestone numbers. Old → new: M1a+M1b → M1; M2, M3 unchanged; M4 → M4a+M4b; M7 (search) → M5; M5 (browsing) → M6a+M6b; M6 (file operations) → M7; M8 → M8 without tabs; M9, M10 unchanged.

| # | Finding | Decision | Reason |
|---|---|---|---|
| 1 | [A] runs install scripts on the live hive | Accepted | Scripts take `-RegRoot`/`-InstallDir`; [A] uses the sandbox, the real install is [M]. The guard compares the real keys before and after, because they exist legitimately once the user installs. |
| 2 | Two uninstallers share one folder | Accepted | One directory per component; each uninstaller deletes only its own; sandboxed test in M9. |
| 3 | A mapped DLL cannot be deleted | Accepted, extended | Also hits the hook DLL, which pins itself. Rename to `*.del` plus HKCU `RunOnce`; M2 and M10 reworded. |
| 4 | No timeouts on cross-process calls | Accepted (modified) | Applied to the hook request (≤500 ms query, asynchronous select), `SendMessageTimeoutW` and UIA on a worker; `hung` fixture test in M1. |
| 5 | `SendInput` Ctrl+Shift+N can hit another app | Accepted (superseded by spike `da5354d`) | No synthesized input at all: the shell's New menu plus hook select and rename. The "nothing outside the temp tree" listing check is kept. |
| 6 | Option 2 routing ignores folder pickers, `Advise`, filters | Accepted | Routing excludes PICKFOLDERS, multiselect, ALLNONSTORAGEITEMS, Advise and customize; Set*/Get* honored; M10 tests added. |
| 7 | The reconcile cannot repair size and mtime | Accepted (modified) | `ReadDirectoryChangesExW` records carry size and mtime; overflow, start and daily run one re-walk instead of a dir-mtime reconcile; forced-overflow test in M4b. |
| 8 | 8.3 short names in events | Accepted | Extended records plus a stored FileId; the walker moves to `FileIdBothDirectoryInfo` so FileIds exist from the first scan. |
| 9 | Ctrl+Alt+N equals AltGr+N | Accepted (modified) | Verified on kbdlayout.info: AltGr+N gives `}` on KBDCZ. The dialog uses Ctrl+N (already in `5337897`), only while a dialog is in the foreground, with a Czech-layout check in M2; `fm.exe` uses Ctrl+Shift+N and the New submenu. |
| 10 | Global LOCATIONCHANGE wakes dialogkit constantly | Accepted | Scoped to the tracked dialog; CPU measured while typing and moving the mouse. |
| 11 | AppContainer hosts cannot load from `%LOCALAPPDATA%` | Accepted | `icacls` confirms no ALL APPLICATION PACKAGES entry; each installer grants it on its own directory, which may also let the hook DLL load into AppContainer hosts (not verified); AppContainer status is logged. |
| 12 | Rename collision through IFileOperation may prompt | Accepted | `MoveFileExW` without replace; collision and case-only tests in M7. |
| 13 | Snapshot writes ~43 GB/day, no integrity | Accepted | Hourly while dirty plus exit and end of session; flush and write-through rename; length and checksum; zeroed-tail test. |
| 14 | 240-character case collides with MAX_PATH | Accepted | Refuse at 260; a fitting case and an over-limit case. |
| 15 | Search arrives only at old M7 | Accepted | Standalone search window as new M5, before the browser (new M6a). |
| 16 | Nothing keeps the index resident | Accepted as a design point | `--background` and a hotkey are designed in; whether they ship is the user's call (Q1). |
| 17 | Use the dialog's own New menu | Accepted (modified, spike `e5970e8`) | `CLSID_NewMenu` is hosted in dialogkit instead of driving the dialog's menu across processes; the resolver table is gone. |
| 18 | Rust fixture crate | Accepted | The WinForms fixture in `scripts/dev/test-dialogkit.ps1` (from the spike scripts) gains a `hung` mode; a legacy-hook mode only if the matrix finds such dialogs. |
| 19 | Four change-tracking layers; split M4 | Partly accepted | USN probe moved to Later; reconcile and daily re-walk merged into one re-walk; M4 split into M4a/M4b. Rejected: walker before M3, because M3 is already being built in the `hydrogen/index` worktree; M4a runs in parallel instead. |
| 20 | Query features and gates exceed the request | Partly accepted | §5 split into gated and reported. Rejected: dropping `folder:`/`file:`, word boundary and the newer tie-break, which are already in the `hydrogen/index` task, cost a few lines, and now have exact mtimes. |
| 21 | Use shell verbs instead of own clipboard code | Partly accepted | Copy, cut, paste and Properties use the canonical verbs; the old optional file-operations split (M6a/M6b) is merged into one new M7. Rejected for delete: the verb depends on the user's settings and Shift state, so IFileOperation keeps rule 1 testable; rename uses `MoveFileExW` (#12). |
| 22 | Tabs are not requested | Accepted | Moved to Later; the navigation state holds one tab. |
| 23 | Extra crate, double kill switch, tray Pause | Partly accepted | No `dialogkit-core` crate, file-only kill switch. Rejected: removing tray Pause, which is already built in `5337897`, and dropping the 150% DPI check, which is one screenshot and catches positioning bugs over other processes' windows. |
| 24 | Old M5 too big; Option 2 needs a gate | Accepted | The browsing split (new M6a/M6b) is mandatory; M9 starts with a one-day go/no-go gate. |
