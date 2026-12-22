//! What was typed into the address and the search field, newest first, offered again under them.
//! Kept in `%LOCALAPPDATA%\fm\history.txt`, apart from the settings: it changes often, and the
//! user can clear it from the list itself.
use std::cell::RefCell;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Address,
    Search,
}

const CAP: usize = 20;

thread_local! {
    static LISTS: RefCell<Option<[Vec<String>; 2]>> = const { RefCell::new(None) };
}

/// Test runs neither read nor write the user's history.
fn on_disk() -> bool {
    !cfg!(test) && !crate::win::dev_run()
}

fn file() -> std::path::PathBuf {
    crate::prefs::data_dir().join("history.txt")
}

fn parse(text: &str) -> [Vec<String>; 2] {
    let all = |key: &str| text.lines().filter_map(|l| l.strip_prefix(key)).filter(|v| !v.is_empty()).take(CAP).map(str::to_string).collect();
    [all("address="), all("search=")]
}

fn with<R>(f: impl FnOnce(&mut [Vec<String>; 2]) -> R) -> R {
    LISTS.with(|l| {
        let mut l = l.borrow_mut();
        let lists = l.get_or_insert_with(|| {
            let text = if on_disk() { std::fs::read_to_string(file()).unwrap_or_default() } else { String::new() };
            parse(&text)
        });
        f(lists)
    })
}

pub fn list(kind: Kind) -> Vec<String> {
    with(|l| l[kind as usize].clone())
}

pub fn add(kind: Kind, text: &str) {
    let text = text.trim();
    if text.is_empty() || text.contains(['\r', '\n']) {
        return;
    }
    with(|l| push(&mut l[kind as usize], text));
    save();
}

fn push(list: &mut Vec<String>, text: &str) {
    let same = fm_fs::fold(text);
    list.retain(|t| fm_fs::fold(t) != same);
    list.insert(0, text.to_string());
    list.truncate(CAP);
}

pub fn clear(kind: Kind) {
    with(|l| l[kind as usize].clear());
    save();
}

fn save() {
    if !on_disk() {
        return;
    }
    let text = with(|[a, s]| {
        let lines = a.iter().map(|v| format!("address={v}\n")).chain(s.iter().map(|v| format!("search={v}\n")));
        lines.collect::<String>()
    });
    let _ = std::fs::create_dir_all(crate::prefs::data_dir());
    let tmp = file().with_extension("tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, file());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_newest_once() {
        let mut v = Vec::new();
        for i in 0..CAP + 5 {
            push(&mut v, &format!("t{i}"));
        }
        push(&mut v, "Účty");
        push(&mut v, "x");
        push(&mut v, "účty");
        assert_eq!((v.len(), v[0].as_str(), v[1].as_str()), (CAP, "účty", "x"));
        assert_eq!(parse("address=C:\\a\nsearch=faktura\nsearch=\njunk\naddress=b=c\n"), [vec!["C:\\a".to_string(), "b=c".into()], vec!["faktura".into()]]);
    }
}
