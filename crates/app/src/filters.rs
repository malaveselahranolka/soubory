//! The search field's text as words and filters: the scope bar's filter menu and its „Obsah
//! souborů“ pill write what they do into the field (`druh:obrázek`, `obsah:…`), so a search
//! reads, is saved and is typed the same way.
use crate::app::App;
use fm_index::filter::{Key, key, one_key};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::{AppendMenuW, CreatePopupMenu, DestroyMenu, HMENU, MF_POPUP, MF_SEPARATOR};
use windows::core::PCWSTR;

const KINDS: &[(&str, &str)] = &[
    ("Obrázky", "druh:obrázek"),
    ("Videa", "druh:video"),
    ("Hudba", "druh:hudba"),
    ("Dokumenty", "druh:dokument"),
    ("Archivy", "druh:archiv"),
    ("Programy", "druh:program"),
    ("Složky", "druh:složka"),
];
pub const DATES: &[(&str, &str)] = &[
    ("Dnes", "datum:dnes"),
    ("Včera", "datum:včera"),
    ("Tento týden", "datum:\"tento týden\""),
    ("Minulý týden", "datum:\"minulý týden\""),
    ("Tento měsíc", "datum:\"tento měsíc\""),
    ("Letos", "datum:letos"),
    ("Loni", "datum:loni"),
];
pub const SIZES: &[(&str, &str)] = &[
    ("Prázdné", "velikost:prázdné"),
    ("Do 1 MB", "velikost:<1MB"),
    ("1 až 100 MB", "velikost:1MB..100MB"),
    ("100 MB až 1 GB", "velikost:100MB..1GB"),
    ("Nad 1 GB", "velikost:>1GB"),
];

/// Words and quoted parts, as typed.
fn tokens(text: &str) -> Vec<String> {
    let (mut v, mut cur, mut quoted) = (Vec::new(), String::new(), false);
    for c in text.chars() {
        if c == '"' {
            quoted = !quoted;
        }
        if c.is_whitespace() && !quoted {
            put(&mut v, std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    put(&mut v, cur);
    v
}

/// NOT belongs to what it negates, and "datum změny:dnes" is one filter.
fn put(v: &mut Vec<String>, word: String) {
    match v.last_mut() {
        _ if word.is_empty() => {}
        Some(last) if last == "NOT" || one_key(last, &word) => *last = format!("{last} {word}"),
        _ => v.push(word),
    }
}

fn key_of(token: &str) -> Option<Key> {
    token.trim_start_matches("NOT ").trim_start_matches('-').split_once(':').and_then(|(k, _)| key(k))
}

/// `obsah:` is in the text, also with nothing after it yet.
pub fn has_contents(text: &str) -> bool {
    tokens(text).iter().any(|t| key_of(t) == Some(Key::Content))
}

pub fn has_filters(text: &str) -> bool {
    tokens(text).iter().any(|t| matches!(key_of(t), Some(Key::Kind | Key::Date | Key::Size)))
}

/// The words looked for in names, now looked for in contents (as one phrase).
pub fn to_contents(text: &str) -> String {
    if has_contents(text) {
        return text.to_string();
    }
    let (rest, words): (Vec<String>, Vec<String>) = tokens(text).into_iter().partition(|t| key_of(t).is_some() || t.contains(['*', '?']));
    let words = words.join(" ").replace('"', "");
    let words = if words.contains(' ') { format!("obsah:\"{words}\"") } else { format!("obsah:{words}") };
    rest.into_iter().chain([words]).collect::<Vec<_>>().join(" ")
}

/// And back.
pub fn to_names(text: &str) -> String {
    if !has_contents(text) {
        return text.to_string();
    }
    let word = |t: String| if key_of(&t) == Some(Key::Content) { t.split_once(':').map_or(String::new(), |(_, r)| r.replace('"', "")) } else { t };
    tokens(text).into_iter().map(word).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ")
}

/// `text` with the filter `new` in place of the one of its kind; without it when it is there.
fn toggled(text: &str, new: &str) -> String {
    let all = tokens(text);
    let had = all.iter().any(|t| same(t, new));
    let rest = all.into_iter().filter(|t| key_of(t) != key_of(new));
    rest.chain((!had).then(|| new.to_string())).collect::<Vec<_>>().join(" ")
}

fn same(a: &str, b: &str) -> bool {
    fm_fs::fold(a) == fm_fs::fold(b)
}

pub fn menu(app: &mut App, pt: POINT) {
    let text = crate::search::text_of(app.tab()).to_string();
    let have = tokens(&text);
    let groups = [("Druh", KINDS), ("Změněno", DATES), ("Velikost", SIZES)];
    let all: Vec<&str> = groups.iter().flat_map(|g| g.1.iter().map(|i| i.1)).collect();
    let k = unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let mut id = 0;
        for (label, items) in groups {
            let Ok(sub) = CreatePopupMenu() else { continue };
            for (name, token) in items {
                id += 1;
                crate::shell::append(sub, id, name, have.iter().any(|t| same(t, token)), true);
            }
            popup(m, sub, label);
        }
        if has_filters(&text) {
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
            crate::shell::append(m, 100, "Zrušit filtry", false, true);
        }
        let k = crate::shell::track(app, m, pt) as usize;
        let _ = DestroyMenu(m);
        k
    };
    let new = match k {
        0 => return,
        100 => tokens(&text).into_iter().filter(|t| !has_filters(t)).collect::<Vec<_>>().join(" "),
        _ => toggled(&text, all[k - 1]),
    };
    crate::search::retype(app, new);
}

fn popup(m: HMENU, sub: HMENU, label: &str) {
    let w = crate::fsys::wide(label);
    unsafe {
        let _ = AppendMenuW(m, MF_POPUP, sub.0 as usize, PCWSTR(w.as_ptr()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_writes_filters_into_the_text() {
        assert_eq!(toggled("faktura", "druh:dokument"), "faktura druh:dokument");
        // One of a kind; the same again takes it away.
        assert_eq!(toggled("faktura druh:dokument datum:dnes", "druh:video"), "faktura datum:dnes druh:video");
        assert_eq!(toggled("faktura datum:\"tento týden\"", "datum:\"tento týden\""), "faktura");
        assert_eq!(toggled("kind:picture x", "druh:video"), "x druh:video");
        assert_eq!(toggled("img datum změny:dnes", "datum:včera"), "img datum:včera");
        assert_eq!(toggled("img NOT druh:video", "druh:hudba"), "img druh:hudba");
        assert_eq!(toggled("a OR b", "druh:hudba"), "a OR b druh:hudba");
        assert!(has_filters("typ:jpg") && has_filters("-druh:video"));
        // Every choice means something to the search.
        for (_, t) in [KINDS, DATES, SIZES].concat() {
            let q = fm_index::parse_query(t);
            assert!(!q.is_empty() && q != fm_index::parse_query(&format!("{t}x")), "{t}");
            assert!(has_filters(t));
        }
        assert!(!has_filters("faktura obsah:x ext:pdf"));
    }

    #[test]
    fn between_names_and_contents() {
        assert_eq!(to_contents("faktura"), "obsah:faktura");
        assert_eq!(to_contents("faktura 2026 druh:dokument *.pdf"), "druh:dokument *.pdf obsah:\"faktura 2026\"");
        assert_eq!(to_names("druh:dokument obsah:\"faktura 2026\""), "druh:dokument faktura 2026");
        assert_eq!(to_contents("obsah:x"), "obsah:x");
        assert_eq!(to_names("x y"), "x y");
        assert_eq!(to_contents("druh:video"), "druh:video obsah:");
        assert!(has_contents("druh:video obsah:"));
    }
}
