//! Debug builds: menus in `--dev-keys` scripts. A menu armed here writes down what it shows,
//! closes by itself after a while and may answer with one of its entries.
use super::*;

struct Armed {
    ms: u32,
    pick: Option<String>,
    menu: isize,
    id: u32,
    since: std::time::Instant,
}

thread_local! {
    static ARMED: RefCell<Option<Armed>> = const { RefCell::new(None) };
    static LOG: RefCell<String> = const { RefCell::new(String::new()) };
}

/// `rest` = "MS" or "MS:part of the entry to choose".
pub(crate) fn arm(rest: &str) {
    let (ms, pick) = rest.split_once(':').map_or((rest, None), |(a, b)| (a, Some(b.to_string())));
    ARMED.with(|a| *a.borrow_mut() = Some(Armed { ms: ms.parse().unwrap_or(1000), pick, menu: 0, id: 0, since: std::time::Instant::now() }));
}

pub(crate) fn log() -> String {
    LOG.with(|l| std::mem::take(&mut *l.borrow_mut()))
}

pub(super) fn before(m: HMENU) {
    ARMED.with(|a| {
        if let Some(a) = a.borrow_mut().as_mut() {
            a.menu = m.0 as isize;
            LOG.with(|l| *l.borrow_mut() += &format!("opened after {} ms\n", a.since.elapsed().as_millis()));
            unsafe { SetTimer(None, 0, a.ms, Some(shot)) };
        }
    });
}

#[cfg(test)]
thread_local! {
    /// What happens while the next menu of a test is open, and what is chosen in it then.
    pub(crate) static MEANWHILE: RefCell<Option<Box<dyn FnOnce() -> u32>>> = const { RefCell::new(None) };
}

/// Tests open no menu: it is only written down.
#[cfg(test)]
pub(super) fn written(m: HMENU) -> bool {
    LOG.with(|l| dump(m, 0, None, &mut 0, &mut l.borrow_mut()));
    true
}

/// What the menu answered: `r`, or the entry the script chose.
pub(super) fn after(r: u32) -> u32 {
    ARMED.with(|a| a.borrow_mut().take()).map_or(r, |a| a.id)
}

unsafe extern "system" fn shot(_: HWND, _: u32, timer: usize, _: u32) {
    unsafe {
        let _ = KillTimer(None, timer);
        let Some((m, pick)) = ARMED.with(|a| a.borrow().as_ref().map(|a| (a.menu, a.pick.clone()))) else { return };
        let mut id = 0;
        if let Some((_, r)) = menus::popup_of(HMENU(m as *mut c_void)) {
            LOG.with(|l| *l.borrow_mut() += &format!("popup {}..{} of {}\n", r.top, r.bottom, GetSystemMetrics(SM_CYSCREEN)));
        }
        let mut out = String::new();
        dump(HMENU(m as *mut c_void), 0, pick.as_deref(), &mut id, &mut out);
        out += &format!("chosen: {id:#x}\n");
        LOG.with(|l| l.borrow_mut().push_str(&out));
        ARMED.with(|a| {
            if let Some(a) = a.borrow_mut().as_mut() {
                a.id = id;
            }
        });
        let _ = EndMenu();
    }
}

fn dump(m: HMENU, depth: usize, pick: Option<&str>, id: &mut u32, out: &mut String) {
    unsafe {
        for k in 0..GetMenuItemCount(Some(m)).max(0) {
            let mut buf = [0u16; 256];
            let mut i = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_ID | MIIM_SUBMENU | MIIM_STRING | MIIM_STATE | MIIM_FTYPE | MIIM_BITMAP,
                dwTypeData: PWSTR(buf.as_mut_ptr()),
                cch: 256,
                ..Default::default()
            };
            if GetMenuItemInfoW(m, k as u32, true, &mut i).is_err() {
                *out += "??\n";
                continue;
            }
            let text = String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]);
            if i.fType.0 & MFT_SEPARATOR.0 != 0 {
                *out += &format!("{}---\n", "  ".repeat(depth));
                continue;
            }
            let sub = !i.hSubMenu.is_invalid();
            *out += &format!(
                "{}{} [{:#x}{}{}{}{}] {}\n",
                "  ".repeat(depth),
                text.replace('\t', " | "),
                i.wID,
                if i.fState.0 & MFS_DISABLED.0 != 0 { " šedá" } else { "" },
                if i.fState.0 & MFS_CHECKED.0 != 0 { " zatržená" } else { "" },
                if i.fState.0 & MFS_DEFAULT.0 != 0 { " tučná" } else { "" },
                if i.fType.0 & MFT_OWNERDRAW.0 != 0 { " kreslená" } else if !i.hbmpItem.is_invalid() { " ikona" } else { "" },
                menus::shown_verb(i.wID)
            );
            if !sub && *id == 0 && pick.is_some_and(|p| text.replace('&', "").contains(p)) {
                *id = i.wID;
            }
            if sub && depth < 3 {
                let _ = menus::menu_message(HWND::default(), WM_INITMENUPOPUP, WPARAM(i.hSubMenu.0 as usize), LPARAM(k as isize));
                dump(i.hSubMenu, depth + 1, pick, id, out);
            }
        }
    }
}
