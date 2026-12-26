//! Mouse and keyboard: what lies under a point, and what a click, a drag or a key does.
use super::*;
use crate::panes;
use crate::placebar::Above;
use crate::shelfbar::Part;

impl App {
    pub fn hit(&self, x: f32, y: f32) -> Hit {
        let l = &self.lay;
        if crate::paint::note_rect(self).is_some_and(|r| r.contains(x, y)) {
            return Hit::Note;
        }
        if self.palette.is_some() {
            return crate::palette::hit(self, x, y);
        }
        if self.settings.is_some() {
            let h = crate::settings::hit(self, x, y);
            return if h == Hit::None && l.toolbar.contains(x, y) { Hit::Drag } else { h };
        }
        if self.batch.is_some() || self.resize.is_some() || self.merge.is_some() {
            // The sheet is modal for the window, as in Finder; the title bar still moves it.
            let h = if self.batch.is_some() { crate::batch::hit(self, x, y) } else if self.merge.is_some() { crate::actions::merge::hit(self, x, y) } else { crate::resize::hit(self, x, y) };
            if h != Hit::None {
                return h;
            }
            return if l.toolbar.contains(x, y) { Hit::Drag } else { Hit::None };
        }
        if let Some(h) = crate::suggest::hit(self, x, y) {
            return h;
        }
        if let Some(h) = crate::progress::view::hit(self, x, y) {
            return h;
        }
        if let Some(h) = crate::sieve::hit(self, x, y) {
            return h;
        }
        if l.pick.is_some_and(|b| b.contains(x, y)) {
            return crate::pick::hit(self, x, y);
        }
        if let Some(h) = crate::shelfbar::hit(self, x, y) {
            return h;
        }
        if l.toolbar.contains(x, y) {
            if l.sidebar_btn.contains(x, y) {
                return Hit::SidebarBtn;
            }
            if l.back.contains(x, y) {
                return Hit::Back;
            }
            if l.fwd.contains(x, y) {
                return Hit::Fwd;
            }
            if l.up.contains(x, y) {
                return Hit::Up;
            }
            for (k, v) in l.views.iter().enumerate() {
                if v.contains(x, y) {
                    return Hit::View(k);
                }
            }
            if l.view_btn.contains(x, y) {
                return Hit::ViewMenu;
            }
            if l.more.contains(x, y) {
                return Hit::More;
            }
            if l.search.contains(x, y) {
                return Hit::Search;
            }
            return Hit::Drag;
        }
        if self.sidebar_on && l.side_resize.contains(x, y) {
            return Hit::SideResize;
        }
        if !self.guest && l.divider.is_some_and(|d| d.contains(x, y)) {
            return Hit::PaneResize;
        }
        if let Some(a) = crate::scroll::hit(self, x, y) {
            return Hit::Scroll(a);
        }
        if let Some(p) = l.preview.filter(|p| p.contains(x, y)).and_then(|_| self.pane.at(x, y)) {
            return Hit::Preview(p);
        }
        if self.sidebar_on && l.sidebar.contains(x, y) {
            return crate::paint::side_row_at(self, x, y)
                .map(Hit::SideRow)
                .unwrap_or(Hit::Drag);
        }
        if let Some(tabs) = l.tabs {
            if tabs.contains(x, y) {
                return crate::paint::tab_hit(self, x, y);
            }
        }
        if let Some(s) = l.scope {
            if s.contains(x, y) {
                return crate::paint::scope_hit(self, x, y);
            }
        }
        if let Some(h) = l.header {
            if h.contains(x, y) {
                if crate::boxes::head(self).is_some_and(|r| r.inset(-4.0, -4.0).contains(x, y)) {
                    return Hit::CheckAll;
                }
                return crate::columns::hit(self, x);
            }
        }
        if l.status.contains(x, y) {
            return crate::paint::status_hit(self, x, y);
        }
        if l.body.contains(x, y) && self.tab().view == View::Columns {
            return crate::views::columns_hit(self, x, y);
        }
        if l.body.contains(x, y) {
            if let Some(g) = self.group_header_at(x, y) {
                let head = self.pinned_header().filter(|p| p.0 == g).map_or_else(|| self.group_header_rect(g), |p| p.1);
                return if crate::paint::group_parts(self, head, &self.shown_groups()[g]).1.contains(x, y) { Hit::GroupFold(g) } else { Hit::Group(g) };
            }
            let i = self.item_at(x, y).filter(|&i| self.tab().view != View::List || x < self.row_rect(i).r() - crate::scroll::GUTTER);
            return i.map(Hit::Row).unwrap_or(Hit::Empty);
        }
        panes::close_beside(self, x, y)
    }

    // ---- mouse --------------------------------------------------------------------------------

    pub fn mouse_move(&mut self, x: f32, y: f32) {
        self.bars_near(x, y);
        if matches!(self.drag, Drag::None) {
            panes::beside(self, |a| a.bars_near(x, y));
        }
        match &mut self.drag {
            Drag::Sidebar { start_x, start_w } => {
                let w = (*start_w + x - *start_x).clamp(layout::SIDEBAR_MIN, layout::SIDEBAR_MAX.min((self.w - layout::CONTENT_MIN).max(layout::SIDEBAR_MIN)));
                if (w - self.sidebar_w).abs() > 0.1 {
                    self.sidebar_w = w;
                    self.relayout();
                    self.invalidate();
                }
                return;
            }
            Drag::Band { now, .. } => {
                *now = (x, y);
                self.update_band();
                crate::scroll::hold_band(self, x, y);
                self.invalidate();
                return;
            }
            Drag::Pending { at, band, .. } => {
                let (at, band) = (*at, band.take());
                let (dx, dy) = (x - at.0, y - at.1);
                if dx * dx + dy * dy <= 16.0 {
                    if let Drag::Pending { band: b, .. } = &mut self.drag {
                        *b = band;
                    }
                } else if let Some(keep) = band {
                    // The press selected the row; the band starts from what was selected before.
                    self.pressed = Hit::Empty;
                    self.begin_band(at, keep);
                    self.mouse_move(x, y);
                } else {
                    self.drag = Drag::None;
                    if self.pressed == Hit::Shelf(Part::Body) {
                        crate::shell::drag_shelf(self);
                    } else {
                        let Some(i) = self.tab().sel.focus else { return };
                        crate::shell::drag_out(self, i);
                    }
                    // The modal drag loop ate the button-up.
                    self.pressed = Hit::None;
                    self.flush_deferred();
                }
                return;
            }
            Drag::Slider => {
                crate::paint::slider_set(self, x);
                return;
            }
            Drag::Scroll { .. } => return self.bar_drag(x, y),
            Drag::ColWidth { .. } | Drag::ColMove { .. } => return crate::columns::drag(self, x),
            Drag::Panes { .. } => return panes::drag(self, x),
            Drag::Page { .. } => return,
            Drag::Preview => {
                if self.pane.drag(x, y) {
                    self.invalidate();
                }
                return;
            }
            Drag::Out => return,
            Drag::Tab { .. } => {
                crate::tabs::drag(self, x, y);
                return;
            }
            Drag::None => {}
        }
        if crate::sidebar::drag(self, x, y) {
            return;
        }
        let h = self.hit(x, y);
        if h != self.hover {
            self.hover = h;
            self.invalidate();
        }
        panes::hover(self, x, y);
        crate::tooltip::moved(self, x);
    }

    pub fn update_band(&mut self) {
        if let Drag::Band { .. } = &self.drag {
            let Some(band) = self.band_rect() else { return };
            let Drag::Band { keep, now, .. } = &mut self.drag else {
                return;
            };
            *now = self.bars.mouse;
            let keep = keep.clone();
            let items = self.items_in(&band);
            self.tab_mut().sel.set_many(items, &keep);
            crate::pick::clamp(self);
        }
    }

    /// Rubber band in window coordinates.
    pub fn band_rect(&self) -> Option<Rect> {
        match &self.drag {
            Drag::Band { origin, now, .. } if !self.guest => {
                let (sx, sy) = self.band_offset();
                Some(Rect::from_points((origin.0 - sx, origin.1 - sy), *now))
            }
            _ => None,
        }
    }

    /// How far the content is scrolled under a band, both ways.
    fn band_offset(&self) -> (f32, f32) {
        let t = self.tab();
        match t.view {
            v if v.sideways() => (t.scroll, 0.0),
            View::Columns => (t.col_scroll, t.scroll),
            View::List => (t.scroll_x, t.scroll),
            _ => (0.0, t.scroll),
        }
    }

    /// The origin is kept in content space so it scrolls with the items.
    fn begin_band(&mut self, at: (f32, f32), keep: Vec<usize>) {
        let (sx, sy) = self.band_offset();
        self.drag = Drag::Band { origin: (at.0 + sx, at.1 + sy), now: at, keep };
    }

    /// The part of row `i` that is the item itself: icon and name. In the list the rest of the row
    /// selects on a click too, but a drag from there is a rubber band.
    pub fn on_name(&self, i: usize, x: f32) -> bool {
        let view = self.tab().view;
        if !matches!(view, View::List | View::Names) {
            return true;
        }
        let w = self.gfx().map_or(f32::MAX, |g| g.measure(self.tab().entries[i].shown(self.prefs.show_ext), crate::gfx::Font::Body));
        if view == View::Names {
            let n = crate::names::name_rect(self, self.item_rect(i));
            return x < n.x + w.min(n.w) + 6.0;
        }
        let pad = crate::boxes::indent(self);
        x < self.row_rect(i).x + layout::INSET + 28.0 + pad + w.min(crate::paint::name_col_width(self) - 36.0 - pad) + 6.0
    }

    pub fn mouse_down(&mut self, x: f32, y: f32, ctrl: bool, shift: bool) {
        crate::win::slow_off();
        let h = self.hit(x, y);
        if self.palette.is_some() {
            match h {
                Hit::Palette(_) => self.pressed = h,
                Hit::PaletteCard => crate::win::palette_field(self, true),
                _ => crate::palette::close(self),
            }
            return;
        }
        self.pressed = h;
        self.kb = false;
        if !matches!(h, Hit::Sieve(_) | Hit::HeaderMenu(_)) {
            crate::sieve::close(self);
        }
        // (A click in the preview leaves the arrows with it, or with the list.)
        if matches!(self.focus, Focus::Bar(f) if !matches!((f, h), (Hit::Preview(_), Hit::Preview(_)))) {
            self.focus = Focus::Content;
        }
        match h {
            Hit::SideResize => {
                self.drag = Drag::Sidebar {
                    start_x: x,
                    start_w: self.side_w(),
                }
            }
            Hit::PaneResize => self.drag = Drag::Panes { grab: x - self.lay.divider.unwrap_or_default().cx(), was: self.prefs.split },
            Hit::Shelf(Part::Body) => self.drag = Drag::Pending { at: (x, y), band: None, up: Release::Nothing },
            Hit::Preview(_) => {
                self.pane.down(x, y);
                self.drag = Drag::Preview;
            }
            Hit::SideRow(_) if crate::tree::press(self, h, x) => self.pressed = Hit::None,
            Hit::Row(i) if crate::dups::press(self, i, x) || crate::boxes::press(self, i, x, y) => self.pressed = Hit::None,
            Hit::Row(i) => {
                if !ctrl && !shift {
                    crate::win::slow_press(self, i, x, y);
                }
                self.focus = Focus::Content;
                crate::quicklook::chosen(self, &self.tab().path_of(i));
                let was = self.tab().sel.is(i);
                // A selected row carries the selection from anywhere, as in Explorer.
                let band = (!was && !self.on_name(i, x)).then(|| if ctrl || shift { self.tab().sel.indices() } else { Vec::new() });
                let sel = &mut self.tab_mut().sel;
                let up = match (was, shift, ctrl) {
                    (true, true, _) => Release::Extend { ctrl },
                    (true, false, true) => Release::Toggle,
                    (true, false, false) => Release::SelectOnly,
                    (false, true, _) => {
                        sel.extend_to(i, ctrl);
                        Release::Nothing
                    }
                    (false, false, true) => {
                        sel.toggle(i);
                        Release::Nothing
                    }
                    (false, false, false) => {
                        sel.select_only(i);
                        Release::Nothing
                    }
                };
                if was {
                    sel.focus = Some(i);
                }
                self.drag = Drag::Pending { at: (x, y), band, up };
            }
            Hit::Empty => {
                self.focus = Focus::Content;
                let keep = if ctrl || shift {
                    self.tab().sel.indices()
                } else {
                    Vec::new()
                };
                if keep.is_empty() {
                    self.tab_mut().sel.clear();
                }
                self.begin_band((x, y), keep);
            }
            Hit::Group(g) => {
                // Explorer: a header click selects its group (Ctrl adds it).
                self.focus = Focus::Content;
                if let Some(gr) = self.shown_groups().get(g).filter(|g| !g.closed).cloned() {
                    let t = self.tab_mut();
                    if !ctrl {
                        t.sel.clear();
                    }
                    t.sel.anchor = Some(gr.start);
                    t.sel.extend_to(gr.start + gr.len - 1, true);
                    t.sel.focus = Some(gr.start);
                }
            }
            Hit::GroupFold(g) => self.fold(g),
            Hit::ColRow(k, r) => {
                crate::views::column_click(self, k, Some(r));
                // Its column is the active one now: the press goes on as on any row there.
                self.pressed = Hit::Row(r);
                self.drag = Drag::Pending { at: (x, y), band: None, up: Release::Nothing };
            }
            Hit::ColEmpty(k) => crate::views::column_click(self, k, None),
            Hit::IconSlider => {
                self.drag = Drag::Slider;
                crate::paint::slider_set(self, x);
            }
            Hit::Header(_) | Hit::HeaderEdge(_) => return crate::columns::press(self, h, x),
            Hit::Search => crate::win::focus_search(self),
            Hit::Tab(i) => crate::tabs::press(self, i, x, y),
            Hit::Back | Hit::Fwd => crate::tabs::hold(self),
            Hit::Scroll(a) => return self.bar_down(a, x, y, shift),
            _ => {}
        }
        self.deselect_folded();
        crate::pick::clamp(self);
        crate::views::sync_columns(self);
        self.invalidate();
    }

    pub fn mouse_up(&mut self, x: f32, y: f32, ctrl: bool, shift: bool) {
        if crate::tabs::drop(self, x, y) {
            return;
        }
        let was = std::mem::replace(&mut self.drag, Drag::None);
        let h = self.hit(x, y);
        let pressed = std::mem::take(&mut self.pressed);
        if matches!(was, Drag::Slider) {
            crate::viewstore::record(self);
        }
        if matches!(was, Drag::Preview) {
            self.pane.up(x, y);
            self.invalidate();
            return self.flush_deferred();
        }
        if let Drag::Panes { was, .. } = was {
            panes::keep_share(self, was);
        }
        if crate::columns::release(self, &was) {
            self.invalidate();
            return self.flush_deferred();
        }
        if let (Drag::Pending { up, .. }, Some(f)) = (was, self.tab().sel.focus) {
            // No drag came of it: a click on an already selected item changes the selection now.
            let sel = &mut self.tab_mut().sel;
            match up {
                Release::Nothing => {}
                Release::SelectOnly => sel.select_only(f),
                Release::Toggle => sel.toggle(f),
                Release::Extend { ctrl } => sel.extend_to(f, ctrl),
            }
            self.deselect_folded();
            crate::pick::clamp(self);
            crate::views::sync_columns(self);
        }
        if h != pressed {
            self.invalidate();
        } else if let Some(root) = crate::paint::eject_at(self, h, x) {
            crate::removal::eject(self, &root);
        } else if ctrl && self.prefs.side_tree && matches!(h, Hit::SideRow(_)) {
            self.middle_click(x, y);
        } else {
            self.activate(h);
            if matches!(h, Hit::Row(_)) {
                crate::win::slow_release(self);
            }
            if self.prefs.single_click && matches!(h, Hit::Row(_)) && !ctrl && !shift {
                self.eat_dblclk = true;
                self.double_click(x, y);
            }
        }
        self.flush_deferred();
    }

    /// A sheet over the window (palette, batch rename, resizing, settings) has the mouse and the keyboard.
    pub fn sheet_open(&self) -> bool {
        self.palette.is_some() || self.batch.is_some() || self.resize.is_some() || self.merge.is_some() || self.settings.is_some()
    }

    /// A press, drag or rename holds the rows in place: nothing may move the item under the
    /// pointer or the field (search replies, file-change reloads and size re-sorts wait).
    pub fn busy(&self) -> bool {
        !matches!(self.drag, Drag::None) || matches!(self.pressed, Hit::Row(_)) || crate::win::renaming(self)
    }

    /// Runs what waited while the window was busy: a search reply, a re-sort by folder size.
    pub fn flush_deferred(&mut self) {
        if self.busy() {
            return;
        }
        if !self.guest {
            crate::bg::flush(self);
            crate::shelf::lay_out(self);
            panes::catch_up(self);
        }
        crate::search::replay(self);
        if self.tab().stale {
            // A listing that landed under the press (shell places, drives, folders).
            let sel = self.tab_mut().pending_select.take();
            self.reload(sel.as_deref());
            self.invalidate();
            return;
        }
        if !self.tab().resort_pending {
            return;
        }
        let folders_first = self.prefs.folders_first;
        let t = self.tab_mut();
        t.resort_pending = false;
        t.resort(folders_first);
        self.invalidate();
    }

    /// What a click on `h` does (also UI Automation's Invoke).
    pub fn activate(&mut self, h: Hit) {
        match h {
            Hit::SidebarBtn => self.toggle_sidebar(),
            Hit::Back => self.back(),
            Hit::Fwd => self.forward(),
            Hit::Up => self.up(),
            Hit::View(k) => {
                self.set_view([View::Icons, View::List, View::Columns, View::Gallery][k])
            }
            Hit::ViewMenu => crate::viewmenu::view_menu(self),
            Hit::More => crate::shell::more_menu(self),
            Hit::SideRow(i) => {
                self.focus = Focus::Content;
                match self.side_rows.get(i).cloned() {
                    Some(Row::Item { loc: Loc::Search { text, scope }, .. }) => self.open_search(text, scope),
                    Some(Row::Item { loc, .. }) => self.go(loc),
                    Some(Row::Tag(t)) => self.go(Loc::Tag(t)),
                    _ => {}
                }
            }
            Hit::Tab(i) => self.switch_tab(i),
            Hit::TabClose(i) => self.close_tab(i),
            Hit::PaneClose(k) => panes::close(self, panes::start(&self.tabs, self.cur) + k),
            Hit::Preview(p) => self.pane.press(p),
            Hit::NewTab => {
                let loc = self.tab().loc.clone();
                self.new_tab(loc);
            }
            Hit::TabList => crate::tabs::list_menu(self),
            Hit::Header(c) => self.set_sort(c),
            Hit::HeaderMenu(c) if self.sieve.as_ref().is_some_and(|m| m.col == c) => _ = crate::sieve::close(self),
            Hit::HeaderMenu(c) => crate::sieve::open(self, c),
            Hit::Sieve(k) => crate::sieve::pick(self, k),
            Hit::SieveOff => crate::sieve::clear(self),
            Hit::CheckAll => crate::boxes::toggle_all(self),
            Hit::Batch(code) => {
                self.eat_dblclk = true;
                crate::batch::click(self, code)
            }
            Hit::Resize(code) => {
                self.eat_dblclk = true;
                crate::resize::click(self, code)
            }
            Hit::Merge(code) => {
                // Quick clicks on the other buttons each move the row.
                self.eat_dblclk = matches!(code, crate::actions::merge::C_CANCEL | crate::actions::merge::C_OK);
                crate::actions::merge::click(self, code)
            }
            Hit::Settings(code) => crate::settings::click(self, code),
            Hit::Palette(k) => {
                self.eat_dblclk = true;
                crate::palette::run(self, Some(k))
            }
            Hit::Scope(k) => match crate::placebar::above(self) {
                Some(Above::Search) => crate::search::pick_pill(self, k),
                Some(Above::Place) => crate::placebar::click(self, k),
                Some(Above::Usage) => crate::usage::click(self, k),
                Some(Above::Compare) => crate::compare::click(self, k),
                Some(Above::Duplicates) => crate::dups::click(self, k),
                None => {}
            },
            Hit::Crumb(k) => {
                if let Some(p) = crate::paint::crumb_path(self, k) {
                    self.go(p);
                }
            }
            Hit::CrumbMenu(k) => crate::shell::crumb_menu(self, k),
            Hit::PathMore => crate::shell::hidden_crumbs_menu(self),
            Hit::PathBar => crate::win::go_to_folder(self),
            Hit::Suggest(k) => crate::suggest::pick(self, k),
            Hit::Pick(k) => crate::pick::click(self, k),
            Hit::Note => self.close_note(),
            Hit::Progress => crate::progress::view::toggle(self),
            Hit::ProgressBtn(id, what) => crate::progress::view::press(self, id, what),
            Hit::Shelf(p) => crate::shelfbar::click(self, p),
            _ => {}
        }
        self.invalidate();
    }

    /// The second press of a quick pair (no WM_LBUTTONDOWN comes for it): a press like any other,
    /// and what a double click does besides.
    pub fn second_press(&mut self, x: f32, y: f32, ctrl: bool, shift: bool) {
        // The first click left only its item selected: another item under the pointer
        // means the list moved in between (a re-sort, live results), so this is a click.
        let moved = !ctrl && !shift && matches!(self.hit(x, y), Hit::Row(i) if !self.down_on_row || !self.tab().sel.is(i));
        self.mouse_down(x, y, ctrl, shift);
        self.drag = Drag::None;
        if !moved {
            self.double_click(x, y);
        }
    }

    pub fn double_click(&mut self, x: f32, y: f32) {
        match self.hit(x, y) {
            // The press itself turned the box.
            Hit::Row(i) if crate::dups::at(self, i, x) || crate::boxes::at(self, i, x, y) => {}
            Hit::Row(i) if self.tab().view == View::Columns && self.tab().entries[i].is_dir => {
                crate::views::column_right(self, true);
                self.invalidate();
            }
            // With Ctrl in a new tab, as Explorer.
            Hit::Row(i) => self.open(i, !self.offscreen && crate::win::mods().0),
            Hit::HeaderEdge(c) => crate::columns::fit(self, c),
            Hit::PaneResize => panes::move_share(self, None),
            // (The arrow turns with each press.)
            Hit::Group(g) => self.fold(g),
            Hit::Drag => crate::win::caption(self, Cap::Max),
            Hit::Empty if self.lay.tabs.is_some_and(|t| t.contains(x, y)) => {
                let loc = self.tab().loc.clone();
                self.new_tab(loc);
            }
            _ => {}
        }
    }

    pub fn middle_click(&mut self, x: f32, y: f32) {
        match self.hit(x, y) {
            Hit::Row(i) => crate::tabs::behind(self, |a| a.open(i, true)),
            Hit::Tab(i) | Hit::TabClose(i) => self.close_tab(i),
            Hit::SideRow(i) => match self.side_rows.get(i).cloned() {
                Some(Row::Item { loc, .. }) => crate::tabs::behind(self, |a| a.new_tab(loc)),
                Some(Row::Tag(t)) => crate::tabs::behind(self, |a| a.new_tab(Loc::Tag(t))),
                _ => {}
            },
            Hit::Crumb(k) => {
                if let Some(l) = crate::paint::crumb_path(self, k) {
                    crate::tabs::behind(self, |a| a.new_tab(l));
                }
            }
            h @ (Hit::Back | Hit::Fwd) => crate::tabs::step_behind(self, h == Hit::Back),
            _ => {}
        }
    }

    /// The mouse's Back and Forward act on what is under the pointer, as in Windows: in the other pane
    /// they make that one the one in use.
    pub fn side_button(&mut self, x: f32, y: f32, back: bool) {
        // A live left press or drag owns the list: Back/Forward would swap its rows.
        // Under a sheet nothing moves.
        if !matches!(self.drag, Drag::None) || self.sheet_open() || !panes::press(self, x, y) {
            return;
        }
        if back { self.back() } else { self.forward() }
    }

    pub fn right_click(&mut self, x: f32, y: f32, screen: POINT) {
        let mut h = self.hit(x, y);
        if matches!(h, Hit::Progress | Hit::ProgressBtn(..) | Hit::ProgressCard) {
            return;
        }
        if !matches!(h, Hit::Sieve(_)) && self.sieve.is_some() {
            self.kb = false;
            crate::sieve::close(self);
        }
        if self.lay.header.is_some_and(|r| r.contains(x, y)) {
            let over = match h {
                Hit::Header(c) | Hit::HeaderEdge(c) | Hit::HeaderMenu(c) => Some(c),
                _ => None,
            };
            return crate::columns::menu(self, over, screen);
        }
        // Another column becomes the active one first, with the item (or nothing) selected in it.
        match h {
            Hit::ColRow(k, r) => {
                crate::views::column_click(self, k, Some(r));
                h = Hit::Row(r);
            }
            Hit::ColEmpty(k) => {
                crate::views::column_click(self, k, None);
                h = Hit::Empty;
            }
            _ => {}
        }
        match h {
            Hit::Row(i) => {
                if !self.tab().sel.is(i) {
                    self.tab_mut().sel.select_only(i);
                }
                self.invalidate();
                crate::shell::item_menu(self, screen);
            }
            Hit::Empty | Hit::Group(_) | Hit::GroupFold(_) => {
                self.tab_mut().sel.clear();
                self.invalidate();
                crate::shell::background_menu(self, screen);
            }
            Hit::SideRow(i) => crate::shell::sidebar_menu(self, i, screen),
            Hit::Shelf(_) => crate::shell::shelf_menu(self, screen),
            Hit::Tab(i) | Hit::TabClose(i) => crate::tabs::menu(self, Some(i), screen),
            Hit::NewTab | Hit::TabList => crate::tabs::menu(self, None, screen),
            h @ (Hit::Back | Hit::Fwd) => crate::tabs::history_menu(self, h == Hit::Back),
            Hit::Crumb(k) => crate::shell::path_menu(self, Some(k), screen),
            Hit::CrumbMenu(_) | Hit::PathMore | Hit::PathBar => crate::shell::path_menu(self, None, screen),
            _ => {}
        }
    }

    pub fn wheel(&mut self, x: f32, y: f32, delta: f32, ctrl: bool) {
        if self.palette.is_some() {
            if !matches!(crate::palette::hit(self, x, y), Hit::None) {
                crate::palette::scroll(self, if delta > 0.0 { -3 } else { 3 });
            }
            return;
        }
        if self.settings.is_some() {
            crate::settings::wheel(self, delta);
            return;
        }
        if self.merge.is_some() {
            return crate::actions::merge::wheel(self, delta);
        }
        if self.batch.is_some() || self.resize.is_some() || matches!(self.hit(x, y), Hit::ProgressBtn(..) | Hit::ProgressCard) {
            return;
        }
        if matches!(self.hit(x, y), Hit::Sieve(_)) {
            return crate::sieve::wheel(self, delta);
        }
        if ctrl {
            if matches!(self.hit(x, y), Hit::Preview(_)) && self.pane.wheel_zoom(x, y, delta / 120.0) {
                return self.invalidate();
            }
            return self.zoom(x, y, delta);
        }
        if crate::tabs::wheel(self, x, y, delta) {
            return;
        }
        self.wheel_at(x, y, delta, false);
    }

    // ---- keyboard -----------------------------------------------------------------------------

    pub fn key(&mut self, vk: VIRTUAL_KEY, ctrl: bool, shift: bool, alt: bool) -> bool {
        // A row press may become a drag of the focused item: keys must not move the focus
        // (Explorer swallows them too). Ctrl and Shift still pick copy or move.
        if matches!(self.drag, Drag::Pending { .. }) {
            return true;
        }
        if matches!(self.drag, Drag::Tab { .. }) {
            if vk == VK_ESCAPE {
                crate::tabs::cancel(self);
            }
            return true;
        }
        // Esc ends a rubber band and nothing else: it goes by row numbers, so the filter has to stay.
        if vk == VK_ESCAPE
            && let Drag::Band { keep, .. } = &mut self.drag
        {
            let keep = std::mem::take(keep);
            self.tab_mut().sel.set_many([], &keep);
            (self.drag, self.pressed) = (Drag::None, Hit::None);
            self.flush_deferred();
            self.invalidate();
            return true;
        }
        // Alt+F4 and Alt+Space are the window's, also under a sheet.
        if alt && !ctrl && self.sheet_open() {
            return false;
        }
        if self.palette.is_some() {
            crate::palette::key(self, vk);
            return true;
        }
        if self.settings.is_some() {
            crate::settings::key(self, vk, ctrl, shift);
            return true;
        }
        if self.batch.is_some() {
            crate::batch::key(self, vk, shift);
            return true;
        }
        if self.resize.is_some() {
            crate::resize::key(self, vk, shift);
            return true;
        }
        if self.merge.is_some() {
            crate::actions::merge::key(self, vk, ctrl, shift);
            return true;
        }
        self.kb = true;
        crate::win::slow_off();
        if vk == VK_ESCAPE && (crate::progress::view::close(self) || self.status_note.take_if(|n| n.kept).is_some()) {
            self.invalidate();
            return true;
        }
        if crate::sieve::key(self, vk, ctrl, alt) || crate::focus::key(self, vk, ctrl, shift, alt) {
            return true;
        }
        let n = self.tab().entries.len();
        let view = self.tab().view;
        let cols = if view.is_grid() { self.grid().cols as isize } else { 1 };
        let mv = |app: &mut App, d: isize| {
            // From nothing the first step lands on the first item, or the last one going up.
            let from = app.tab().sel.focus.map_or(if d < 0 { n as isize } else { -1 }, |f| f as isize);
            let to = from.saturating_add(d).clamp(0, (n as isize - 1).max(0)) as usize;
            // Past the last open group (or before the first) stays in it.
            let Some(to) = app.geo().open_item(to, d > 0).or_else(|| app.geo().open_item(to, d <= 0)) else { return };
            let d = to as isize - from;
            app.tab_mut().sel.move_by(d, shift, ctrl && !shift);
            app.deselect_folded();
            app.reveal_focus();
            app.invalidate();
        };
        match (vk, ctrl, shift, alt) {
            (VK_LEFT, false, _, true) | (VK_BROWSER_BACK, ..) => self.back(),
            (VK_RIGHT, false, _, true) | (VK_BROWSER_FORWARD, ..) => self.forward(),
            (VK_HOME, false, _, true) | (VK_BROWSER_HOME, ..) => self.go(Loc::Home),
            // Finder's Ctrl+[ and Ctrl+], where the keyboard has such keys.
            (VK_OEM_4, true, false, false) if keys::types(vk, '[') => self.back(),
            (VK_OEM_6, true, false, false) if keys::types(vk, ']') => self.forward(),
            (VK_BACK, false, false, false) => self.back(),
            (VK_UP, false, _, true) | (VK_UP, true, false, false) => self.up(),
            (VK_RETURN, true, false, false) => keys::open_apart(self, false),
            (VK_RETURN, false, true, false) => keys::open_apart(self, true),
            (VK_RETURN, true, true, false) => keys::open_as_admin(self),
            (VK_DOWN, true, false, false) | (VK_RETURN, false, false, false) => {
                self.open_selection()
            }
            (VK_RETURN, false, false, true) | (VK_I, true, false, false) => {
                crate::shell::properties(self)
            }
            (VK_UP, _, _, false) | (VK_DOWN, _, _, false) => {
                let down = vk == VK_DOWN;
                // A grouped grid starts each group on a new row: keep the column across headers.
                let d = match self.tab().sel.focus {
                    Some(f) if view.is_grid() && !self.shown_groups().is_empty() => {
                        self.geo().vertical(f, down) as isize - f as isize
                    }
                    _ if down => cols,
                    _ => -cols,
                };
                mv(self, d)
            }
            (VK_LEFT, _, _, false) | (VK_RIGHT, _, _, false) | (VK_PRIOR, ..) | (VK_NEXT, ..) if view == View::Names => {
                // Without a focus the first step is the usual one.
                let on = matches!(vk, VK_RIGHT | VK_NEXT);
                let page = matches!(vk, VK_PRIOR | VK_NEXT);
                let d = self.tab().sel.focus.map_or(if on { 1 } else { -1 }, |f| crate::names::beside(self, f, on, page) as isize - f as isize);
                mv(self, d)
            }
            (VK_LEFT, _, _, false) if cols > 1 || view == View::Gallery => mv(self, -1),
            (VK_RIGHT, _, _, false) if cols > 1 || view == View::Gallery => mv(self, 1),
            (VK_LEFT, false, false, false) if view == View::Columns => {
                crate::views::column_left(self);
                self.invalidate();
            }
            (VK_RIGHT, false, false, false) if view == View::Columns => {
                crate::views::column_right(self, true);
                self.invalidate();
            }
            (VK_HOME, ..) => mv(self, -(n as isize)),
            (VK_END, ..) => mv(self, n as isize),
            (VK_PRIOR, ..) | (VK_NEXT, ..) => {
                let down = vk == VK_NEXT;
                let d = match self.tab().sel.focus {
                    // Grouped: a screenful down the layout, in the same column.
                    Some(f) if !self.shown_groups().is_empty() => {
                        let geo = self.geo();
                        let page = (self.lay.body.h - geo.header_h - geo.item_h).max(geo.item_h);
                        let y0 = geo.pos(f).0;
                        let mut j = geo.vertical(f, down);
                        loop {
                            let k = geo.vertical(j, down);
                            if k == j || (geo.pos(k).0 - y0).abs() > page {
                                break;
                            }
                            j = k;
                        }
                        j as isize - f as isize
                    }
                    _ if down => self.page_rows(),
                    _ => -self.page_rows(),
                };
                mv(self, d)
            }
            (VK_SPACE, true, false, false) => {
                if let Some(f) = self.tab().sel.focus {
                    self.tab_mut().sel.toggle(f);
                    self.invalidate();
                }
            }
            // With check boxes Space ticks what is not selected yet, as in Explorer; of a ticked item
            // it stays fm's quick look.
            (VK_SPACE, false, false, false) if crate::boxes::on(self) && self.tab().sel.focus.is_some_and(|f| f < n && !self.tab().sel.is(f)) => {
                let f = self.tab().sel.focus.unwrap_or_default();
                crate::boxes::toggle(self, f)
            }
            (VK_SPACE, false, false, false) => crate::quicklook::toggle(self),
            (VK_A, true, false, false) => {
                self.tab_mut().sel.select_all();
                self.deselect_folded();
                self.invalidate();
            }
            (VK_C | VK_INSERT, true, false, false) => crate::shell::verb_on_selection(self, "copy"),
            (VK_X, true, false, false) => crate::shell::verb_on_selection(self, "cut"),
            (VK_V, true, false, false) | (VK_INSERT, false, true, false) => crate::shell::paste(self),
            (VK_C, true, true, false) => crate::shell::copy_path(self),
            (VK_Z, true, false, false) => crate::undo::undo(self),
            (VK_Y, true, false, false) | (VK_Z, true, true, false) => crate::undo::redo(self),
            (VK_D, true, false, false) => crate::shell::duplicate(self),
            (VK_D, true, true, false) => panes::toggle(self),
            (VK_DELETE, false, s, false) => crate::shell::delete(self, s),
            (VK_INSERT, false, false, false) if matches!(self.tab().loc, Loc::Duplicates(_)) => crate::dups::insert(self),
            (VK_F2, false, false, false) => crate::win::begin_rename(self),
            (VK_F2, false, true, false) => crate::compare::toggle(self),
            (VK_K, true, false, false) => crate::palette::open(self),
            (VK_K, true, true, false) => panes::send(self, false),
            (VK_M, true, true, false) => panes::send(self, true),
            (VK_O, true, true, false) => crate::shelf::add_selection(self),
            (VK_V, true, true, false) => crate::shelf::put_here(self, false),
            (VK_OEM_COMMA, true, false, false) => crate::settings::open(self),
            (VK_F5, false, false, false) | (VK_R, true, false, false) => {
                self.ask_again();
                sidebar::rebuild(self);
                self.reload(None);
                self.invalidate();
            }
            (VK_N, true, true, false) => crate::shell::new_folder(self),
            (VK_N, true, false, false) => crate::win::new_window(self),
            (VK_T, true, false, false) => {
                let loc = self.tab().loc.clone();
                self.new_tab(loc);
            }
            (VK_T, true, true, false) => crate::tabs::reopen(self),
            (VK_F4, false, false, false) => keys::address_list(self),
            (VK_F11, false, false, false) => crate::win::toggle_full(self),
            (VK_W, true, false, false) | (VK_F4, true, false, false) => self.close_tab(self.cur),
            (VK_TAB, true, s, false) => {
                let (n, k) = (panes::count(&self.tabs), panes::slot(&self.tabs, self.cur));
                let k = if s { (k + n - 1) % n } else { (k + 1) % n };
                self.switch_tab(panes::nth(&self.tabs, k));
            }
            (VIRTUAL_KEY(0x31..=0x38), true, true, false) => keys::explorer_view(self, vk.0 - 0x30),
            (VK_1, true, false, false) => self.set_view(View::Icons),
            (VK_2, true, false, false) => self.set_view(View::List),
            (VK_3, true, false, false) => self.set_view(View::Columns),
            (VK_4, true, false, false) => self.set_view(View::Gallery),
            (VK_5, true, false, false) => self.set_view(View::Tiles),
            (VK_6, true, false, false) => self.set_view(View::Names),
            (VK_OEM_PERIOD, true, true, false) => self.toggle_hidden(),
            (VK_E, true, true, false) => crate::tree::show_open(self),
            (VK_F, true, true, false) => keys::search_other(self),
            (VK_F, true, false, false)
            | (VK_E, true, false, false)
            | (VK_F3, false, false, false) => crate::win::focus_search(self),
            (VK_L, true, false, false) | (VK_D, false, false, true) | (VK_G, true, true, false) => {
                crate::win::go_to_folder(self)
            }
            (VK_P, true, true, false) | (VK_P, false, false, true) => {
                self.preview_on = !self.preview_on;
                self.relayout();
                self.invalidate();
            }
            (VK_S, true, true, false) | (VK_OEM_2, true, false, false) if vk == VK_S || keys::types(vk, '/') => {
                self.toggle_sidebar();
            }
            (_, true, _, false) if keys::zoom(vk).is_some() => {
                self.wheel(0.0, 0.0, 120.0 * keys::zoom(vk).unwrap_or(0.0), true)
            }
            (VK_ESCAPE, ..) => {
                // The filter first: its button, menu and empty list say so.
                if crate::sieve::on(self.tab()) {
                    crate::sieve::clear(self);
                } else if crate::search::on(self.tab()) {
                    crate::win::clear_search(self);
                } else if self.pick.is_some() {
                    crate::pick::cancel(self);
                } else if crate::shell::cancel_cut(self) {
                    // Only that.
                } else if self.full.is_some() {
                    crate::win::toggle_full(self);
                } else {
                    self.tab_mut().sel.clear();
                    self.invalidate();
                }
            }
            (VK_APPS, ..) | (VK_F10, false, true, false) => {
                let pt = crate::paint::menu_point_for_focus(self);
                if self.tab().sel.count() > 0 {
                    crate::shell::item_menu(self, pt);
                } else {
                    crate::shell::background_menu(self, pt);
                }
            }
            _ => return false,
        }
        crate::pick::clamp(self);
        crate::views::sync_columns(self);
        true
    }

    /// Printable character: type-to-select.
    pub fn char_typed(&mut self, ch: char) {
        if self.sheet_open() || matches!(self.drag, Drag::Pending { .. }) {
            return;
        }
        if !ch.is_control() && crate::sieve::menu(self).is_some() {
            return crate::sieve::letter(self, ch);
        }
        if ch.is_control() || (ch == ' ' && !self.tsel.active(Instant::now())) {
            return;
        }
        // Keys of the tree (tree::keys), not the start of a name.
        if self.prefs.side_tree && matches!(self.focus, Focus::Bar(Hit::SideRow(_))) && "+-*".contains(ch) {
            return;
        }
        let prefix = self.tsel.push(ch, Instant::now());
        let t = self.tab();
        let names: Vec<&str> = t.entries.iter().map(|e| e.label.as_ref().unwrap_or(&e.name).as_str()).collect();
        if let Some(i) = TypeSelect::find(&prefix, &names, t.sel.focus) {
            self.tab_mut().sel.select_only(i);
            self.reveal_focus();
            crate::views::sync_columns(self);
            self.invalidate();
        }
    }
}
