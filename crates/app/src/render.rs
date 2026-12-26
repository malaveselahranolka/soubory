//! Offscreen rendering for visual checks: the real paint code into a PNG, no window and no screen
//! capture. `fm --render out.png --path C:\x [--w 1100 --h 700 --scale 1.5 --text 1.5 --theme dark
//! --view icons --select 0,2 --hover 3 --tabs 2 --kb --inactive --nosidebar --preview
//! --tree Projekty,Web --pick [--ok Nahrát] --settings 1 --palette --up
//! --split D:\y --split-active left --split-view list --split-select 1
//! --progress run:42,own:30,prepare,pause,wait,ask,windows,cancel,open]`
//! `--split D:\y --compare done|walk|read|hang|gone|much`: the two panes compared.
//! `--usage C:\x [--usage-files]` or `--usage-demo folders|files|measuring`: what takes up space.
//! `--path C:\x --place dup` (debug builds): duplicates, searched for. `--place home [--favorite C:\x;D:\y]`: „Domů“.
//! `--shelf 3;X:\a.txt [--place shelf]`: the first rows and this path are on the shelf; the place itself.
//! `--quicklook file [--keys tab,ctrl+end] [--at 420,22]`: the inside of the Quick Look window instead.
//! `fm --render out.png --glyphs E700-E7FF` draws a labelled glyph sheet.
//! `fm --render out.png --icons [--scale 1.25]` draws fm's own icons on light, dark and high contrast.
//! `fm --render <dir> --brand` writes the app icon frames and the setup wizard's images (`brand.rs`).
use crate::app::{App, Focus, Hit, Loc, View};
use crate::geom::Rect;
use crate::gfx::{Align, Font};
use crate::theme::{AccentPalette, Theme};
use std::path::PathBuf;
use windows::Win32::System::Com::*;

fn arg<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

pub fn cli(args: &[String]) -> i32 {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let Some(out) = args.first().map(PathBuf::from) else {
        eprintln!("usage: fm --render out.png [--path dir] ...");
        return 2;
    };
    let w: f32 = arg(args, "--w")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1100.0);
    let h: f32 = arg(args, "--h")
        .and_then(|v| v.parse().ok())
        .unwrap_or(700.0);
    let scale: f32 = arg(args, "--scale")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1.0);
    // Windows' text size is never read here, so a picture is the same on every machine.
    let text: f32 = arg(args, "--text").and_then(|v| v.parse().ok()).unwrap_or(1.0);
    let (w, h, scale) = (w / text, h / text, scale * text);
    if let Some(range) = arg(args, "--glyphs") {
        return glyph_sheet(&out, range, scale);
    }
    if args.iter().any(|a| a == "--brand") {
        return crate::brand::cli(&out);
    }
    if args.iter().any(|a| a == "--icons") {
        return icon_sheet(&out, scale);
    }
    let loc = arg(args, "--path")
        .map(|p| match p.strip_prefix("tag:").and_then(|n| n.parse::<usize>().ok()) {
            Some(n) => Loc::Tag(n),
            // `::{…}` and archives: places of the shell.
            None if p.starts_with("::") || crate::open::is_archive(std::path::Path::new(p)) => match crate::shellns::ShellId::parse(p) {
                Some(id) => Loc::Shell { name: id.name(), id },
                None => Loc::Folder(PathBuf::from(p)),
            },
            None => Loc::Folder(PathBuf::from(p)),
        })
        .unwrap_or(Loc::Computer);
    let mut app = App::new(loc);
    app.offscreen = true;
    if app.tab().loading || matches!(app.tab().loc, Loc::Shell { .. }) {
        app.reload(None);
    }
    // What takes up space in a folder of the disk, or fixed numbers (`--usage-demo
    // folders|files|measuring`).
    if let Some(p) = arg(args, "--usage") {
        app.go(Loc::Usage { dir: PathBuf::from(p), files: args.iter().any(|a| a == "--usage-files") });
    }
    if let Some(stage) = arg(args, "--usage-demo") {
        crate::usage::demo(&mut app, stage);
    }
    // Files of the same contents: fixed ones, in these states (dups::demo).
    if let Some(stage) = arg(args, "--dups-demo") {
        crate::dups::demo(&mut app, stage);
    }
    if let Some(s) = arg(args, "--shelf") {
        crate::win::dev::shelve(&mut app, s);
        app.status_note = None;
    }
    if let Some(p) = arg(args, "--place").filter(|_| cfg!(debug_assertions)) {
        if p == "home" {
            // As who starts there has it.
            app.prefs.start = "overview".into();
            app.prefs.favorites = arg(args, "--favorite").unwrap_or_default().split(';').filter(|s| !s.is_empty()).map(PathBuf::from).collect();
            crate::sidebar::rebuild(&mut app);
        }
        crate::win::dev::place(&mut app, p);
    }
    app.w = w;
    app.h = h;
    app.scale = scale;
    match arg(args, "--theme") {
        Some("dark") => app.theme = Theme::dark(&AccentPalette::default()),
        Some("light") => app.theme = Theme::light(&AccentPalette::default()),
        Some("hc") => app.theme = Theme::high_contrast(),
        _ => {}
    }
    if let Some(v) = arg(args, "--glass") {
        use crate::theme::Clarity;
        let clarity = match v {
            "calm" => Clarity::Calm,
            "clear" => Clarity::Clear,
            _ => Clarity::Balanced,
        };
        app.prefs.style = crate::theme::Style { look: crate::theme::Look::Glass, clarity, ..app.prefs.style };
        app.theme = app.theme.glassy(clarity);
        app.relayout();
    }
    let view = |v: &str| match v {
        "icons" => View::Icons,
        "columns" => View::Columns,
        "gallery" => View::Gallery,
        "tiles" => View::Tiles,
        "names" => View::Names,
        _ => View::List,
    };
    // Lines of prefs.txt: "boxes=1;rows=2".
    if let Some(v) = arg(args, "--prefs") {
        crate::prefs::parse(&mut app, &v.replace(';', "\n"));
    }
    if let Some(v) = arg(args, "--view") {
        app.tab_mut().view = view(v);
    }
    if let Some(g) = arg(args, "--group") {
        app.set_group(crate::groups::GroupKey::from_pref(g));
    }
    app.side_pref = !args.iter().any(|a| a == "--nosidebar");
    app.preview_on = args.iter().any(|a| a == "--preview");
    app.active = !args.iter().any(|a| a == "--inactive");
    app.kb = args.iter().any(|a| a == "--kb");
    if let Some(n) = arg(args, "--tabs").and_then(|v| v.parse::<usize>().ok()) {
        for _ in 1..n {
            let loc = Loc::Computer;
            app.tabs.push(crate::app::Tab::new(loc, app.tab().view));
        }
    }
    if let Some(s) = arg(args, "--search") {
        app.search_text = s.to_string();
        let from = app.tab().loc.clone();
        // The whole computer; what the index lacks then is FM_FAKE_UNINDEXED.
        let scope = from.folder().filter(|_| !args.iter().any(|a| a == "--everywhere")).map(|p| p.to_path_buf());
        app.tab_mut().find.from = Some(from);
        app.tab_mut().loc = Loc::Search {
            text: s.to_string(),
            scope,
        };
        crate::search::run(&mut app);
    }
    if args.iter().any(|a| a == "--pick") {
        // A picker's bottom bar, with the file types an app might give (`--ok` its button).
        app.pick = Some(crate::pick::Picker::offline(fm_dialog_shim::proto::Request {
            ok: arg(args, "--ok").unwrap_or("").into(),
            filters: vec![("Obrázky".into(), "*.png;*.jpg;*.jpeg".into()), ("Všechny soubory".into(), "*.*".into())],
            index: 1,
            multi: true,
            ..Default::default()
        }));
        app.reload(None);
    }
    if let Some(t) = arg(args, "--theme") {
        app.prefs.style.shade = if t == "dark" { crate::theme::Shade::Dark } else { crate::theme::Shade::Light };
    }
    app.relayout();
    // The sidebar's folder tree, with these rows open.
    if let Some(names) = arg(args, "--tree") {
        app.prefs.side_tree = true;
        app.prefs.favorites = arg(args, "--favorite").map(PathBuf::from).into_iter().collect();
        crate::sidebar::rebuild(&mut app);
        names.split(',').for_each(|n| {
            crate::tree::dev(&mut app, &format!("fold:{n}"), &mut String::new());
        });
        app.relayout();
    }
    if let Some(p) = arg(args, "--settings").and_then(|v| v.parse::<usize>().ok()) {
        crate::settings::open(&mut app);
        crate::settings::show_page(&mut app, p);
    }
    if args.iter().any(|a| a == "--palette") {
        crate::palette::open(&mut app);
    }
    let select = |app: &mut App, sel: Option<&str>| {
        for i in sel.unwrap_or_default().split(',').filter_map(|v| v.parse::<usize>().ok()) {
            if i < app.tab().entries.len() {
                app.tab_mut().sel.toggle(i);
            }
        }
    };
    // Two panes: what the other switches say goes to the left one, `--split-…` to the right one.
    if let Some(p) = arg(args, "--split") {
        select(&mut app, arg(args, "--select"));
        app.prefs.split = arg(args, "--split-share").and_then(|v| v.parse().ok()).unwrap_or(0.5);
        crate::panes::open(&mut app, Loc::Folder(PathBuf::from(p)));
        crate::panes::activate(&mut app);
        app.tab_mut().view = view(arg(args, "--split-view").or(arg(args, "--view")).unwrap_or(""));
        if let Some(stage) = arg(args, "--split-usage") {
            crate::usage::demo(&mut app, stage);
        }
        app.relayout();
        select(&mut app, arg(args, "--split-select"));
        crate::views::sync_columns(&mut app);
        if arg(args, "--split-active") == Some("left") {
            crate::panes::activate(&mut app);
        }
        match arg(args, "--split-hover") {
            Some("line") => app.hover = Hit::PaneResize,
            Some("close") => app.hover = Hit::PaneClose(app.tab().right as usize),
            _ => {}
        }
    } else {
        select(&mut app, arg(args, "--select"));
    }
    // `--attrs "3=800;4=4000"`: rows with attributes they do not have (hex).
    for (k, a) in arg(args, "--attrs").unwrap_or_default().split(';').filter_map(|p| p.split_once('=')) {
        if let (Ok(k), Ok(a)) = (k.parse::<usize>(), u32::from_str_radix(a, 16)) {
            app.tab_mut().entries[k].attrs |= a;
        }
    }
    if let Some(stage) = arg(args, "--compare") {
        crate::compare::demo(&mut app, stage);
    }
    if args.iter().any(|a| a == "--cut") {
        crate::shell::set_cut(&app.tab().selected_paths());
    }
    // `--batch MODE[:FOCUS]`: the batch rename sheet (with `--kb` also its focus ring).
    if let Some((m, f)) = arg(args, "--batch").map(|v| v.split_once(':').unwrap_or((v, "1"))) {
        let at = |v: &str| v.parse::<usize>().unwrap_or(0);
        crate::batch::open(&mut app);
        crate::batch::set_mode(&mut app, crate::batch::MODE[at(m)].1);
        if let Some(b) = &mut app.batch {
            b.a = "Foto".into();
            b.focus = crate::batch::TABS[at(f)];
        }
    }
    // `--resize SIZE[:FOCUS[:TEXT]]`: the sheet for the selected pictures (with `--kb` also its focus ring).
    if let Some(v) = arg(args, "--resize") {
        let mut v = v.splitn(3, ':');
        let mut at = || v.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        let (size, focus) = (at(), at());
        crate::resize::open(&mut app);
        crate::resize::click(&mut app, size);
        v.next().into_iter().for_each(|t| crate::resize::typed(&mut app, t.into()));
        if let Some(r) = &mut app.resize {
            r.focus = crate::resize::TABS[focus as usize];
            r.size = crate::picture::size(&r.items[0].0);
        }
    }
    // `--merge PICKED[:FOCUS[:WAITING[:GB]]]`: the merge sheet for the selected files; so many at the end are not read yet,
    // and the first one is so large.
    if let Some(v) = arg(args, "--merge") {
        use crate::actions::merge::{C_ROW, Is, TABS, click, open};
        let v: Vec<usize> = v.split(':').map(|v| v.parse().unwrap_or(0)).collect();
        open(&mut app);
        app.relayout();
        click(&mut app, C_ROW + v[0]);
        if let Some(m) = &mut app.merge {
            m.focus = TABS[v.get(1).copied().unwrap_or(0)];
            m.rows.iter_mut().rev().take(v.get(2).copied().unwrap_or(0)).for_each(|r| r.is = Is::Loading);
            v.get(3).iter().for_each(|gb| m.rows[0].size = (**gb as u64) << 30);
        }
    }
    // File operations under way, in these states.
    if let Some(v) = arg(args, "--progress") {
        app.relayout();
        v.split(',').for_each(|s| if s == "open" { crate::progress::view::toggle(&mut app) } else { crate::progress::fake(s) });
    }
    crate::views::sync_columns(&mut app);
    if let Some(f) = arg(args, "--focus-row").and_then(|v| v.parse::<usize>().ok()) {
        app.tab_mut().sel.focus = Some(f);
    }
    // How many times Tab was pressed.
    if let Some(n) = arg(args, "--focus-part").and_then(|v| v.parse::<usize>().ok()) {
        app.relayout();
        (0..n).for_each(|_| crate::focus::next(&mut app, false));
    }
    // `--cols taken,System.Author`: these columns too; `--sort [-]System.Author`: what `--group` goes by is read as well.
    if let Some(s) = arg(args, "--cols") {
        s.split(',').filter_map(crate::columns::from_id).filter(|c| *c != crate::fsys::SortKey::Name).for_each(|c| crate::columns::toggle(&mut app, c));
    }
    if let Some(s) = arg(args, "--sort") {
        if let Some(c) = crate::columns::from_id(s.trim_start_matches('-')) {
            app.sort_by(c, !s.starts_with('-'));
        }
    }
    crate::media::read_here(&mut app);
    // `--more TEXT`: the list Další… of the header's menu.
    if let Some(s) = arg(args, "--more") {
        app.relayout();
        crate::palette::columns(&mut app);
        crate::palette::filter(&mut app, s);
    }
    // `--sieve "kind=Složka|Dokument PDF;size"`: the filter in the column headers (sieve::dev).
    if let Some(s) = arg(args, "--sieve") {
        app.relayout();
        crate::sieve::dev(&mut app, s);
    }
    // `--hover-head kind[:arrow]`
    if let Some(s) = arg(args, "--hover-head") {
        let (id, arrow) = s.split_once(':').map_or((s, false), |x| (x.0, true));
        app.hover = crate::columns::from_id(id).map_or(Hit::None, |c| if arrow { Hit::HeaderMenu(c) } else { Hit::Header(c) });
    }
    if let Some(hv) = arg(args, "--hover").and_then(|v| v.parse::<usize>().ok()) {
        app.hover = Hit::Row(hv);
    }
    if let Some(hs) = arg(args, "--hover-side").and_then(|v| v.parse::<usize>().ok()) {
        app.hover = Hit::SideRow(hs);
    }
    // The pointer on the sidebar's edge.
    if args.iter().any(|a| a == "--hover-edge") {
        app.hover = Hit::SideResize;
    }
    if args.iter().any(|a| a == "--focus-search") {
        app.focus = Focus::Search;
        app.relayout();
    }
    if let Some(n) = arg(args, "--note") {
        app.note(n);
    }
    if let Some(k) = arg(args, "--rows").and_then(|a| a.parse().ok()) {
        app.prefs.rows = k;
        app.relayout();
    }
    if args.iter().any(|a| a == "--up") {
        app.prefs.up_btn = true;
        app.relayout();
    }
    if let Some(f) = arg(args, "--quicklook") {
        let mut at = arg(args, "--at").unwrap_or("").split(',').filter_map(|v| v.parse::<f32>().ok());
        return match crate::quicklook::render(&mut app, &out, std::path::Path::new(f), arg(args, "--keys").unwrap_or(""), at.next().zip(at.next())) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("render failed: {e}");
                1
            }
        };
    }
    app.bars.forced = args.iter().any(|a| a == "--bars");
    app.side.bars.forced = app.bars.forced;
    if let Some(a) = arg(args, "--bar-hover") {
        use crate::scroll::Area;
        app.hover = Hit::Scroll(match a {
            "side" => Area::Side,
            "across" => Area::Across,
            "preview" => Area::Preview,
            "doc" => Area::Doc,
            _ => Area::Main,
        });
    }
    if let Some(y) = arg(args, "--scroll").and_then(|v| v.parse::<f32>().ok()) {
        app.tab_mut().scroll = y;
        app.clamp_scroll();
    }
    if let Some(n) = arg(args, "--fail") {
        app.fail(n);
    }
    let Some(gfx) = app.gfx.take() else { return 1 };
    let g = std::rc::Rc::new(gfx);
    app.gfx_ref = Some(g.clone());
    let r = g.render_png(&out, w, h, scale, |c| {
        // The window's Mica would be behind the chrome; the PNG shows the opaque fallback.
        app.mica = false;
        // `--desktop picture`: what the glass look would have behind it (an already blurred one).
        if let Some(b) = arg(args, "--desktop").and_then(|p| crate::preview::decode_image(std::path::Path::new(p), 4096)).and_then(|(w, h, px)| c.bitmap_from_bgra(w, h, &px)) {
            app.see_through = true;
            c.bitmap(&b, Rect::new(0.0, 0.0, w, h), 1.0);
        }
        crate::paint::paint(&mut app, c);
    });
    match r {
        Ok(()) => {
            println!("{}", out.display());
            0
        }
        Err(e) => {
            eprintln!("render failed: {e}");
            1
        }
    }
}

fn glyph_sheet(out: &std::path::Path, range: &str, scale: f32) -> i32 {
    let Some(gfx) = crate::gfx::Gfx::new().ok() else {
        return 1;
    };
    let (a, b) = range.split_once('-').unwrap_or((range, range));
    let (a, b) = (
        u32::from_str_radix(a, 16).unwrap_or(0xE700),
        u32::from_str_radix(b, 16).unwrap_or(0xE7FF),
    );
    let cols = 16;
    let n = (b - a + 1) as usize;
    let rows = n.div_ceil(cols);
    let (cw, ch) = (64.0, 56.0);
    let (w, h) = (cols as f32 * cw, rows as f32 * ch);
    let theme = Theme::light(&AccentPalette::default());
    let r = gfx.render_png(out, w, h, scale, |c| {
        c.fill(Rect::new(0.0, 0.0, w, h), theme.card);
        for k in 0..n {
            let cp = a + k as u32;
            let (x, y) = ((k % cols) as f32 * cw, (k / cols) as f32 * ch);
            if let Some(chr) = char::from_u32(cp) {
                c.glyph(chr, Rect::new(x, y + 4.0, cw, 30.0), 20, theme.ink);
            }
            c.text(
                &format!("{cp:04X}"),
                Rect::new(x, y + 36.0, cw, 16.0),
                Font::Caption,
                theme.ink3,
                Align::Center,
            );
        }
    });
    if r.is_ok() { 0 } else { 1 }
}

/// fm's icons on each theme: today's Segoe sidebar glyphs for comparison, the Phosphor sidebar set
/// idle (bold) and selected (fill), file glyphs at list size, pages and folders at icon-view sizes.
fn icon_sheet(out: &std::path::Path, scale: f32) -> i32 {
    use crate::fileicons::Own;
    use crate::phosphor::{Ico, Weight};
    let Some(gfx) = crate::gfx::Gfx::new().ok() else {
        return 1;
    };
    let pal = AccentPalette::default();
    let themes = [Theme::light(&pal), Theme::dark(&pal), Theme::high_contrast()];
    let side = [
        Ico::ClockCounterClockwise, Ico::House, Ico::Monitor, Ico::FileText, Ico::DownloadSimple, Ico::Image,
        Ico::MusicNotes, Ico::FilmStrip, Ico::Cloud, Ico::HardDrive, Ico::Usb, Ico::Network, Ico::DesktopTower,
        Ico::Folder, Ico::Eject, Ico::Trash, Ico::FileMagnifyingGlass,
    ];
    let segoe = [
        '\u{E81C}', '\u{E80F}', '\u{E7F4}', '\u{E8A5}', '\u{E896}', '\u{EB9F}', '\u{EC4F}', '\u{E714}', '\u{E753}',
        '\u{EDA2}', '\u{E88E}', '\u{E968}', '\u{E7F8}', '\u{E8B7}', '\u{F847}', '\u{E74D}', '\u{E721}',
    ];
    let files = [
        "Poznámky.txt", "README.md", "Smlouva.pdf", "Nabídka.docx", "Rozpočet.xlsx", "Prezentace.pptx", "Fotky.zip",
        "Logo.png", "Podcast.mp3", "Video.mp4", "main.rs", "config.json", "Inter.ttf", "Windows.iso", "záloha.dat",
    ];
    let entry = |name: &str, dir: bool| crate::fsys::Entry {
        name: name.into(),
        is_dir: dir,
        size: 0,
        modified: 0,
        created: 0,
        attrs: 0,
        full: None,
        shell: None,
        origin: None,
        sized: false,
        label: None,
    };
    let (w, band) = (1220.0, 480.0);
    let h = band * themes.len() as f32;
    let r = gfx.render_png(out, w, h, scale, |c| {
        for (n, t) in themes.iter().enumerate() {
            let y0 = n as f32 * band;
            c.fill(Rect::new(0.0, y0, w, band), t.card);
            for (s, y) in [("Segoe dnes 16", 10.0), ("Bold 16 | 18", 40.0), ("Fill 18 vybraná", 70.0), ("Soubory 16", 100.0)] {
                c.text(s, Rect::new(12.0, y0 + y, 150.0, 24.0), Font::Caption, t.ink3, Align::Start);
            }
            for (k, ico) in side.iter().enumerate() {
                let x = 170.0 + k as f32 * 44.0;
                c.glyph(segoe[k], Rect::new(x, y0 + 10.0, 24.0, 24.0), 16, t.ink2);
                c.icon(*ico, Weight::Bold, Rect::new(x, y0 + 40.0, 20.0, 24.0), 16.0, t.ink2);
                c.icon(*ico, Weight::Bold, Rect::new(x + 20.0, y0 + 40.0, 22.0, 24.0), 18.0, t.ink2);
                c.icon(*ico, Weight::Fill, Rect::new(x, y0 + 70.0, 24.0, 24.0), 18.0, t.accent_glyph);
            }
            let mut all: Vec<(&str, bool)> = files.iter().map(|f| (*f, false)).collect();
            all.push(("Faktury", true));
            for (k, (name, dir)) in all.iter().enumerate() {
                let e = entry(name, *dir);
                let own = crate::fileicons::own(&e, false).unwrap_or(Own::Folder(None));
                crate::fileicons::draw(c, t, own, &e, Rect::new(170.0 + k as f32 * 44.0, y0 + 104.0, 16.0, 16.0), None, 1.0);
            }
            let mut x = 12.0;
            for size in [48.0f32, 64.0, 96.0, 128.0] {
                for (name, dir) in [("Faktury", true), ("Dokumenty", true), ("Poznámky.txt", false), ("Smlouva.pdf", false), ("záloha.dat", false)] {
                    let e = entry(name, dir);
                    let own = if name == "Dokumenty" {
                        Own::Folder(Some(Ico::FileText))
                    } else {
                        crate::fileicons::own(&e, false).unwrap_or(Own::Folder(None))
                    };
                    crate::fileicons::draw(c, t, own, &e, Rect::new(x, y0 + 136.0 + (128.0 - size), size, size), None, 1.0);
                    x += size + 6.0;
                }
                x += 12.0;
            }
            for (k, name) in files.iter().enumerate() {
                let e = entry(name, false);
                let own = crate::fileicons::own(&e, false).unwrap_or(Own::Folder(None));
                crate::fileicons::draw(c, t, own, &e, Rect::new(12.0 + k as f32 * 80.0, y0 + 278.0, 72.0, 72.0), None, 1.0);
            }
            for (k, name) in files.iter().take(12).enumerate() {
                let e = entry(name, false);
                let own = crate::fileicons::own(&e, false).unwrap_or(Own::Folder(None));
                crate::fileicons::draw(c, t, own, &e, Rect::new(12.0 + k as f32 * 100.0, y0 + 360.0, 96.0, 96.0), None, 1.0);
            }
        }
    });
    if r.is_ok() { 0 } else { 1 }
}
