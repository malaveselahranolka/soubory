//! The panes on screen. There is one yet, the active tab; once there are two, these functions reach
//! both, and what calls them needs no change.
//!
//! `f` gets the window with the pane as `app.tab()`. It only changes data and geometry: no menu,
//! dialog, file operation or COM call, because messages handled inside would act on the wrong pane.
use crate::app::{App, Loc};

/// Runs `f` for every pane on screen: something changed that any of them may show.
#[allow(dead_code)] // until something calls it
pub fn each_shown(app: &mut App, mut f: impl FnMut(&mut App)) {
    f(app);
}

/// Runs `f` for the panes that show `loc`. False: none does.
#[allow(dead_code)] // until something calls it
pub fn showing(app: &mut App, loc: &Loc, mut f: impl FnMut(&mut App)) -> bool {
    let mut any = false;
    each_shown(app, |app| {
        if app.tab().loc == *loc {
            any = true;
            f(app);
        }
    });
    any
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Tab, View};

    #[test]
    fn only_the_shown_tab_is_reached() {
        let mut app = App::new(Loc::Computer);
        app.tabs.push(Tab::new(Loc::Recents, View::List));
        let mut ids = Vec::new();
        each_shown(&mut app, |a| ids.push(a.tab().id));
        assert_eq!(ids, [app.tabs[0].id]);
        assert!(showing(&mut app, &Loc::Computer, |a| a.tab_mut().stale = true));
        assert!(!showing(&mut app, &Loc::Recents, |a| a.tab_mut().stale = true));
        assert_eq!((app.tabs[0].stale, app.tabs[1].stale), (true, false));
        assert_ne!(app.tabs[0].id, app.tabs[1].id);
    }
}
