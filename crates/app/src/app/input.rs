//! Mouse and keyboard: what lies under a point, and what a click, a drag or a key does.
use super::*;

impl App {
    pub fn hit(&self, x: f32, y: f32) -> Hit {
        let l = &self.lay;
        if self.palette.is_some() {
            return crate::palette::hit(self, x, y);
        }
        if self.settings.is_some() {
            let h = crate::settings::hit(self, x, y);
            return if h == Hit::None && l.toolbar.contains(x, y) { Hit::Drag } else { h };
        }
        if self.batch.is_some() {
            // The sheet is modal for the window, as in Finder; the title bar still moves it.
            let h = crate::batch::hit(self, x, y);
            if h != Hit::None {
                return h;
            }
            return if l.toolbar.contains(x, y) { Hit::Drag } else { Hit::None };
        }
        if let Some(h) = crate::suggest::hit(self, x, y) {
            return h;
        }
        if l.pick.is_some_and(|b| b.contains(x, y)) {
            return crate::pick::hit(self, x, y);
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
            for (k, v) in l.views.iter().enumerate() {
                if v.contains(x, y) {
                    return Hit::View(k);
                }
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
                return crate::paint::header_hit(self, x)
                    .map(Hit::Header)
                    .unwrap_or(Hit::Empty);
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
                return Hit::Group(g);
            }
            return self.item_at(x, y).map(Hit::Row).unwrap_or(Hit::Empty);
        }
        Hit::None
    }

    // ---- mouse --------------------------------------------------------------------------------

    pub fn mouse_move(&mut self, x: f32, y: f32) {
        match &mut self.drag {
            Drag::Sidebar { start_x, start_w } => {
                let w = (*start_w + x - *start_x).clamp(layout::SIDEBAR_MIN, layout::SIDEBAR_MAX);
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
                self.autoscroll(y);
                self.invalidate();
                return;
            }
            Drag::Pending { at } => {
                let (dx, dy) = (x - at.0, y - at.1);
                if dx * dx + dy * dy > 16.0 {
                    self.drag = Drag::None;
                    let Some(i) = self.tab().sel.focus else { return };
                    crate::shell::drag_out(self, i);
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
    }

    pub(super) fn update_band(&mut self) {
        if let Drag::Band { .. } = &self.drag {
            let band = self.band_rect().unwrap();
            let Drag::Band { keep, .. } = &self.drag else {
                return;
            };
            let keep = keep.clone();
            let items = self.items_in(&band);
            self.tab_mut().sel.set_many(items, &keep);
            crate::pick::clamp(self);
        }
    }

    /// Rubber band in window coordinates.
    pub fn band_rect(&self) -> Option<Rect> {
        match &self.drag {
            Drag::Band { origin, now, .. } => Some(Rect::from_points(
                (origin.0, origin.1 - self.tab().scroll),
                *now,
            )),
            _ => None,
        }
    }

    pub(super) fn autoscroll(&mut self, y: f32) {
        let b = self.lay.body;
        let d = if y < b.y {
            y - b.y
        } else if y > b.b() {
            y - b.b()
        } else {
            0.0
        };
        if d != 0.0 {
            self.tab_mut().scroll += d.clamp(-40.0, 40.0);
            self.clamp_scroll();
        }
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
        if matches!(self.focus, Focus::Bar(_)) {
            self.focus = Focus::Content;
        }
        match h {
            Hit::SideResize => {
                self.drag = Drag::Sidebar {
                    start_x: x,
                    start_w: self.sidebar_w,
                }
            }
            Hit::Row(i) => {
                if !ctrl && !shift {
                    crate::win::slow_press(self, i, x, y);
                }
                self.focus = Focus::Content;
                let t = self.tab_mut();
                if shift {
                    t.sel.extend_to(i, ctrl);
                } else if ctrl {
                    t.sel.toggle(i);
                } else if !t.sel.is(i) {
                    t.sel.select_only(i);
                } else {
                    t.sel.focus = Some(i);
                }
                if !shift && !ctrl {
                    self.drag = Drag::Pending { at: (x, y) };
                }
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
                // The origin is kept in content space so it scrolls with the items.
                let sy = self.tab().scroll;
                self.drag = Drag::Band {
                    origin: (x, y + sy),
                    now: (x, y),
                    keep,
                };
            }
            Hit::Group(g) => {
                // Explorer: a header click selects its group (Ctrl adds it).
                self.focus = Focus::Content;
                if let Some(gr) = self.shown_groups().get(g).cloned() {
                    let t = self.tab_mut();
                    if !ctrl {
                        t.sel.clear();
                    }
                    t.sel.anchor = Some(gr.start);
                    t.sel.extend_to(gr.start + gr.len - 1, true);
                    t.sel.focus = Some(gr.start);
                }
            }
            Hit::ColRow(k, r) => crate::views::column_click(self, k, Some(r)),
            Hit::ColEmpty(k) => crate::views::column_click(self, k, None),
            Hit::IconSlider => {
                self.drag = Drag::Slider;
                crate::paint::slider_set(self, x);
            }
            Hit::Search => crate::win::focus_search(self),
            Hit::Tab(i) => crate::tabs::press(self, i, x, y),
            Hit::Back | Hit::Fwd => crate::tabs::hold(self),
            _ => {}
        }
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
        if let (Drag::Pending { .. }, Some(f)) = (was, self.tab().sel.focus) {
            // Plain click on an already selected item collapses the selection to it.
            if !ctrl && !shift {
                self.tab_mut().sel.select_only(f);
            }
        }
        if h != pressed {
            self.invalidate();
        } else if let Some(root) = crate::paint::eject_at(self, h, x) {
            crate::removal::eject(self, &root);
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

    /// A sheet over the window (palette, batch rename, settings) has the mouse and the keyboard.
    pub fn sheet_open(&self) -> bool {
        self.palette.is_some() || self.batch.is_some() || self.settings.is_some()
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
        crate::bg::flush(self);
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
            Hit::SidebarBtn => {
                self.sidebar_on = !self.sidebar_on;
                self.relayout();
            }
            Hit::Back => self.back(),
            Hit::Fwd => self.forward(),
            Hit::View(k) => {
                self.set_view([View::Icons, View::List, View::Columns, View::Gallery][k])
            }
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
            Hit::NewTab => {
                let loc = self.tab().loc.clone();
                self.new_tab(loc);
            }
            Hit::TabList => crate::tabs::list_menu(self),
            Hit::Header(c) => match c {
                Col::Name => self.set_sort(SortKey::Name),
                Col::Modified => self.set_sort(SortKey::Modified),
                Col::Size => self.set_sort(SortKey::Size),
                Col::Kind => self.set_sort(SortKey::Kind),
                Col::Location => {}
            },
            Hit::Batch(code) => {
                self.eat_dblclk = true;
                crate::batch::click(self, code)
            }
            Hit::Settings(code) => crate::settings::click(self, code),
            Hit::Palette(k) => {
                self.eat_dblclk = true;
                crate::palette::run(self, Some(k))
            }
            Hit::Scope(k) if crate::search::on(self.tab()) => crate::search::pick_pill(self, k),
            Hit::Scope(k) => crate::placebar::click(self, k),
            Hit::Crumb(k) => {
                if let Some(p) = crate::paint::crumb_path(self, k) {
                    self.go(p);
                }
            }
            Hit::CrumbMenu(k) => crate::shell::crumb_menu(self, k),
            Hit::PathBar => crate::win::go_to_folder(self),
            Hit::Suggest(k) => crate::suggest::pick(self, k),
            Hit::Pick(k) => crate::pick::click(self, k),
            _ => {}
        }
        self.invalidate();
    }

    pub fn double_click(&mut self, x: f32, y: f32) {
        match self.hit(x, y) {
            Hit::Row(i) if self.tab().view == View::Columns && self.tab().entries[i].is_dir => {
                crate::views::column_right(self, true);
                self.invalidate();
            }
            // With Ctrl in a new tab, as Explorer.
            Hit::Row(i) => self.open(i, !self.offscreen && crate::win::mods().0),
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

    pub fn right_click(&mut self, x: f32, y: f32, screen: POINT) {
        match self.hit(x, y) {
            Hit::Row(i) => {
                if !self.tab().sel.is(i) {
                    self.tab_mut().sel.select_only(i);
                }
                self.invalidate();
                crate::shell::item_menu(self, screen);
            }
            Hit::Empty | Hit::Group(_) => {
                self.tab_mut().sel.clear();
                self.invalidate();
                crate::shell::background_menu(self, screen);
            }
            Hit::SideRow(i) => crate::shell::sidebar_menu(self, i, screen),
            Hit::Tab(i) | Hit::TabClose(i) => crate::tabs::menu(self, Some(i), screen),
            Hit::NewTab | Hit::TabList => crate::tabs::menu(self, None, screen),
            h @ (Hit::Back | Hit::Fwd) => crate::tabs::history_menu(self, h == Hit::Back),
            Hit::Crumb(k) => crate::shell::path_menu(self, Some(k), screen),
            Hit::CrumbMenu(_) | Hit::PathBar => crate::shell::path_menu(self, None, screen),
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
        if self.batch.is_some() {
            return;
        }
        if ctrl && self.tab().view == View::Icons {
            self.prefs.icon_size =
                (self.prefs.icon_size + delta.signum() * 16.0).clamp(32.0, 256.0);
            self.relayout();
            self.invalidate();
            return;
        }
        if crate::tabs::wheel(self, x, y, delta) {
            return;
        }
        let lines = crate::win::wheel_lines() as f32;
        let step = delta / 120.0 * lines * layout::ROW_H;
        if self.sidebar_on && self.lay.sidebar.contains(x, y) {
            let max = (crate::paint::sidebar_height(self) - self.lay.sidebar.h).max(0.0);
            self.side_scroll = (self.side_scroll - step).clamp(0.0, max);
        } else {
            match self.tab().view {
                View::Columns => {
                    crate::views::column_wheel(self, x, step);
                    self.invalidate();
                    return;
                }
                _ => self.tab_mut().scroll -= step,
            }
            self.clamp_scroll();
            if matches!(self.drag, Drag::Band { .. }) {
                self.update_band();
            }
        }
        self.invalidate();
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
        self.kb = true;
        crate::win::slow_off();
        if crate::focus::key(self, vk, ctrl, shift, alt) {
            return true;
        }
        let n = self.tab().entries.len();
        let view = self.tab().view;
        let cols = if view.is_grid() { self.grid().cols as isize } else { 1 };
        let mv = |app: &mut App, d: isize| {
            app.tab_mut().sel.move_by(d, shift, ctrl && !shift);
            app.reveal_focus();
            app.invalidate();
        };
        match (vk, ctrl, shift, alt) {
            (VK_LEFT, false, _, true) | (VK_BROWSER_BACK, ..) => self.back(),
            (VK_RIGHT, false, _, true) | (VK_BROWSER_FORWARD, ..) => self.forward(),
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
            (VK_SPACE, false, false, false) => crate::quicklook::toggle(self),
            (VK_A, true, false, false) => {
                self.tab_mut().sel.select_all();
                self.invalidate();
            }
            (VK_C, true, false, false) => crate::shell::verb_on_selection(self, "copy"),
            (VK_X, true, false, false) => crate::shell::verb_on_selection(self, "cut"),
            (VK_V, true, false, false) => crate::shell::paste(self),
            (VK_C, true, true, false) => crate::shell::copy_path(self),
            (VK_Z, true, false, false) => crate::undo::undo(self),
            (VK_Y, true, false, false) | (VK_Z, true, true, false) => crate::undo::redo(self),
            (VK_D, true, false, false) => crate::shell::duplicate(self),
            (VK_DELETE, false, s, false) => crate::shell::delete(self, s),
            (VK_F2, false, false, false) => crate::win::begin_rename(self),
            (VK_K, true, false, false) => crate::palette::open(self),
            (VK_OEM_COMMA, true, false, false) => crate::settings::open(self),
            (VK_F5, false, false, false) | (VK_R, true, false, false) => {
                self.ask_again();
                self.side_rows = sidebar::build(&self.prefs);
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
                let n = self.tabs.len();
                let i = if s {
                    (self.cur + n - 1) % n
                } else {
                    (self.cur + 1) % n
                };
                self.switch_tab(i);
            }
            (VIRTUAL_KEY(0x31..=0x38), true, true, false) => keys::explorer_view(self, vk.0 - 0x30),
            (VK_1, true, false, false) => self.set_view(View::Icons),
            (VK_2, true, false, false) => self.set_view(View::List),
            (VK_3, true, false, false) => self.set_view(View::Columns),
            (VK_4, true, false, false) => self.set_view(View::Gallery),
            (VK_5, true, false, false) => self.set_view(View::Tiles),
            (VK_OEM_PERIOD, true, true, false) => self.toggle_hidden(),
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
                self.sidebar_on = !self.sidebar_on;
                self.relayout();
                self.invalidate();
            }
            (_, true, _, false) if keys::zoom(vk).is_some() => {
                self.wheel(0.0, 0.0, 120.0 * keys::zoom(vk).unwrap_or(0.0), true)
            }
            (VK_ESCAPE, ..) => {
                if crate::search::on(self.tab()) {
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
        if ch.is_control() || (ch == ' ' && !self.tsel.active(Instant::now())) {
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
