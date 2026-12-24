#![windows_subsystem = "windows"]
//! fm — a Finder-style file manager for Windows.
//!
//! `fm [place]` opens a window on a folder, file or shell place in Explorer's syntax (`target.rs`). `fm --render <out.png> [options]` paints one frame offscreen
//! (visual tests; see `render.rs`). `fm --set-default` / `fm --restore-explorer` make fm the
//! default for folders for the current user and undo it (`defaultfm.rs`; the installer runs them).
//! `fm --pick <pipe>` is another app's Open dialog (`pick.rs`, started by fm_dialog_shim.dll).

mod address;
mod app;
mod archive;
mod batch;
mod bg;
mod brand;
mod cloud;
mod commands;
mod contents;
mod columns;
mod defaultfm;
mod devices;
mod devlist;
#[allow(dead_code)] // A stub, not all of it used yet.
mod docread;
mod droptarget;
mod focus;
mod filters;
#[allow(dead_code)] // Used from step 5 on.
mod flow;
mod fsys;
mod geom;
mod gfx;
mod glass;
mod groups;
mod health;
mod helper;
#[allow(dead_code)] // A stub, not all of it used yet.
mod highlight;
mod guard;
mod history;
mod facts;
mod fileicons;
mod icons;
mod jumplist;
mod keys;
mod layout;
mod open;
#[allow(dead_code)] // A stub, not all of it used yet.
mod listing;
mod listsort;
#[allow(dead_code)] // A stub, not all of it used yet.
mod markdown;
mod paint;
mod panes;
#[allow(dead_code)] // A stub, not all of it used yet.
mod pdf;
#[allow(dead_code)] // The player's icons and those for turning a picture come before their use.
mod phosphor;
mod placebar;
mod pick;
mod picture;
#[allow(dead_code)] // A stub, not all of it used yet.
mod player;
mod playhost;
mod media;
mod overlay;
mod pool;
mod palette;
mod prefs;
mod preview;
mod progress;
mod quicklook;
mod removal;
mod render;
mod scroll;
mod search;
mod sel;
mod session;
mod settings;
mod share;
mod shell;
mod shellns;
mod shellwin;
mod sidebar;
mod suggest;
mod svgpath;
mod tabs;
mod tags;
mod target;
mod tooltip;
mod trace;
mod tree;
mod uia;
mod undo;
mod usage;
mod theme;
mod thumbs;
#[cfg(test)]
mod together;
mod viewmenu;
mod viewstore;
mod views;
mod walk;
mod win;

fn main() {
    win::trace("main");
    guard::install();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--render") {
        std::process::exit(render::cli(&args[1..]));
    }
    // Before the hub: these never join or become the resident fm.
    match args.first().map(String::as_str) {
        Some("--set-default") => std::process::exit(defaultfm::cli(true)),
        Some("--restore-explorer") => std::process::exit(defaultfm::cli(false)),
        // The second processes of the preview.
        Some("--read-pdf") => std::process::exit(pdf::serve()),
        Some("--list-archive") => std::process::exit(listing::serve()),
        Some("--play") => std::process::exit(playhost::serve()),
        // The reader of documents for a search in contents (contents.rs).
        Some("--read-text") => std::process::exit(contents::serve()),
        #[cfg(debug_assertions)]
        Some("--dev-helper") => std::process::exit(helper::dev_child()),
        _ => {}
    }
    if args.iter().any(|a| a == "--quit") {
        win::ask_quit();
        return;
    }
    // `fm --pick <pipe>`: fm_dialog_shim started this picker because no resident fm took the
    // request. It runs inside the dialog host's app package view (an MSIX app's AppData), so it
    // never joins or becomes the resident fm, keeps no index and saves nothing (pick.rs).
    let pick = (args.first().map(String::as_str) == Some("--pick")).then(|| args.get(1).cloned().unwrap_or_default());
    // Test runs (`--dev-*`, `--new-instance`) never join a running instance and end with their
    // last window; any other fm stays resident like Explorer (`--background`: no window, at logon).
    let solo = pick.is_some() || args.iter().any(|a| a.starts_with("--dev-") || a == "--new-instance");
    let background = args.iter().any(|a| a == "--background");
    let raw = target::raw_tail();
    let cwd = std::env::current_dir().unwrap_or_default();
    let resident = !solo
        && match win::hand_over(&cwd, &raw, background, win::is_elevated()) {
            win::Join::Owner => true,
            win::Join::HandedOver => return,
            win::Join::Unjoinable if background => return,
            win::Join::Unjoinable => false,
        };
    if resident {
        // Living on, it must not hold the launcher's folder (a USB stick, a repo) open: the
        // folder Explorer and sign-in launches start in. `cwd` keeps resolving this line.
        if let Some(sys) = std::env::var_os("SystemRoot") {
            let _ = std::env::set_current_dir(std::path::Path::new(&sys).join("System32"));
        }
        // Nor its environment (a terminal's, an installer's).
        win::refresh_env();
    }
    if !solo {
        jumplist::identify();
    }
    let code = win::run(&raw, &cwd, background, resident, pick.as_deref());
    // Everything is saved by now (prefs on close, the index in search::stop, the clipboard
    // flushed). Leave without running any DLL's exit code: the Intel D3D11 driver
    // (igd10um64xe.dll) can spin forever in its process-detach after ExitProcess has killed the
    // thread it waits for, leaving a windowless fm at 100% of a core that even Task Manager
    // cannot end.
    unsafe {
        let _ = windows::Win32::System::Threading::TerminateProcess(windows::Win32::System::Threading::GetCurrentProcess(), code as u32);
    }
    std::process::exit(code);
}
