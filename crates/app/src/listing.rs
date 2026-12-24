//! What is in a folder or an archive, for the preview: rows to look at, nothing to open or unfold.
use crate::fileicons::{Own, category, own_at};
use crate::flow::{Doc, Line, Look, Para, Piece};
use crate::fsys::{self, Entry};
use crate::preview::{Content, Job, Made, cannot};
use crate::search::thousands;
use std::path::Path;

/// Rows of a folder; more are only counted.
const ROWS: usize = 500;

pub fn folder(j: &Job) -> Made {
    inside(&j.path, j.hidden, j.in_pane())
}

/// The pane has room for the counts only, and what is wrong with a folder is said when it opens.
fn inside(dir: &Path, hidden: bool, pane: bool) -> Made {
    let mut list = match fsys::list_guarded(dir, hidden) {
        Ok(v) => v,
        Err(_) if pane => return Content::Icon.into(),
        Err(e) => return cannot(crate::app::describe_io(&e)),
    };
    let folders = list.iter().filter(|e| e.is_dir).count();
    let note = if list.is_empty() { fsys::format_count(0) } else { counts(folders, list.len() - folders) };
    if pane {
        return Made { content: Content::Icon, note };
    }
    if list.is_empty() {
        return cannot("Složka je prázdná.");
    }
    fsys::sort(&mut list, fsys::SortKey::Name, true, true);
    let mut pieces: Vec<Piece> = list.iter().take(ROWS).map(|e| Piece::File(line(e, dir))).collect();
    if list.len() > ROWS {
        pieces.push(Piece::Text(Para::new(Look::Note, others(list.len() - ROWS))));
    }
    Made { content: Content::Flow(Doc { pieces, ..Default::default() }), note }
}

fn line(e: &Entry, dir: &Path) -> Line {
    // Icons of the shell belong to the window's thread: a program has the one of its kind here.
    let icon = own_at(e, dir, false).unwrap_or_else(|| if e.is_dir { Own::Folder(None) } else { Own::File(category(&e.ext().to_ascii_lowercase(), &e.name)) });
    let size = if e.is_dir { String::new() } else { fsys::format_size(e.size) };
    Line { icon, name: e.shown(true).to_string(), size, level: 0 }
}

/// „1 složka“, „3 složky“, „1 234 složek“.
fn count(n: usize, forms: [&str; 3]) -> String {
    format!("{} {}", thousands(n), forms[match n { 1 => 0, 2..=4 => 1, _ => 2 }])
}

/// „3 složky, 9 souborů“, without what there is none of.
fn counts(folders: usize, files: usize) -> String {
    let parts = [(folders, ["složka", "složky", "složek"]), (files, ["soubor", "soubory", "souborů"])];
    parts.into_iter().filter(|p| p.0 > 0).map(|p| count(p.0, p.1)).collect::<Vec<_>>().join(", ")
}

fn others(n: usize) -> String {
    let more = ["ještě", "další", "dalších"][match n { 1 => 0, 2..=4 => 1, _ => 2 }];
    format!("a {more} {}", count(n, ["položka", "položky", "položek"]))
}

pub fn archive(_: &Job) -> Made {
    Content::Icon.into()
}

/// `fm --list-archive`.
pub fn serve() -> i32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn dir(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("fm-listing-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        Dir(d)
    }

    /// The rows as „name|size“, the last line, and the note; or the reason.
    fn rows(m: Made) -> (Vec<String>, String, String) {
        match m.content {
            Content::Flow(d) => {
                let (mut v, mut last) = (Vec::new(), String::new());
                for p in d.pieces {
                    match p {
                        Piece::File(l) => v.push(format!("{}{}|{}", "  ".repeat(l.level as usize), l.name, l.size)),
                        Piece::Text(p) => last = p.text,
                        p => panic!("{p:?}"),
                    }
                }
                (v, last, m.note)
            }
            Content::Cannot(why) => (Vec::new(), why, m.note),
            _ => (Vec::new(), String::new(), m.note),
        }
    }

    #[test]
    fn counts_have_their_forms() {
        let cases = [(1, 0, "1 složka"), (2, 1, "2 složky, 1 soubor"), (0, 4, "4 soubory"), (5, 22, "5 složek, 22 souborů"), (0, 1234, "1\u{a0}234 souborů")];
        for (d, f, want) in cases {
            assert_eq!(counts(d, f), want);
        }
        assert_eq!([1, 3, 5, 1234].map(others), ["a ještě 1 položka", "a další 3 položky", "a dalších 5 položek", "a dalších 1\u{a0}234 položek"]);
    }

    #[test]
    fn a_folder_lists_its_items_in_the_order_of_a_list() {
        let d = dir("order");
        for n in ["b", "Á"] {
            fs::create_dir(d.0.join(n)).unwrap();
        }
        for (n, len) in [("10.txt", 3), ("9.txt", 2000), ("a.LNK", 0)] {
            fs::write(d.0.join(n), vec![b'x'; len]).unwrap();
        }
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new().write(true).create_new(true).attributes(2).open(d.0.join("skrytý.txt")).unwrap();
        let (v, last, note) = rows(inside(&d.0, false, false));
        assert_eq!((v, last.as_str(), note.as_str()), (["Á|", "b|", &format!("9.txt|{}", fsys::format_size(2000)), "10.txt|3 bajty", "a|0 bajtů"].map(String::from).to_vec(), "", "2 složky, 3 soubory"));
        assert_eq!(rows(inside(&d.0, true, false)).2, "2 složky, 4 soubory");
        // The pane has the counts only.
        let m = inside(&d.0, false, true);
        assert!(matches!(m.content, Content::Icon));
        assert_eq!(m.note, "2 složky, 3 soubory");
    }

    #[test]
    fn five_hundred_rows_and_a_count_of_the_rest() {
        let d = dir("many");
        for n in 0..501 {
            fs::write(d.0.join(format!("{n}")), "").unwrap();
        }
        let (v, last, note) = rows(inside(&d.0, false, false));
        assert_eq!((v.len(), v[499].as_str(), last.as_str(), note.as_str()), (500, "499|0 bajtů", "a ještě 1 položka", "501 souborů"));
    }

    #[test]
    fn a_folder_without_rows_says_why() {
        let d = dir("why");
        assert_eq!(rows(inside(&d.0, false, false)).1, "Složka je prázdná.");
        assert_eq!(rows(inside(&d.0, false, true)).2, "0 položek");
        let gone = d.0.join("není");
        assert_eq!(rows(inside(&gone, false, false)).1, "Složka neexistuje nebo byla přesunuta.");
        assert_eq!(rows(inside(&gone, false, true)), Default::default());
        let locked = d.0.join("zamčená");
        fs::create_dir(&locked).unwrap();
        let icacls = |args: &[&str]| assert!(std::process::Command::new("icacls").arg(&locked).args(args).output().unwrap().status.success());
        icacls(&["/deny", "*S-1-1-0:(RD)"]);
        let said = rows(inside(&locked, false, false)).1;
        icacls(&["/remove:d", "*S-1-1-0"]);
        assert_eq!(said, "K této složce nemáte přístup.");
    }

    /// A junction is one folder more, whatever it leads to: also to the folder it is in.
    #[test]
    fn a_junction_is_listed_and_not_entered() {
        let d = dir("junction");
        assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(d.0.join("sem")).arg(&d.0).output().unwrap().status.success());
        let (v, _, note) = rows(inside(&d.0, false, false));
        assert_eq!((v, note.as_str()), (vec!["sem|".to_string()], "1 složka"));
        fs::remove_dir(d.0.join("sem")).unwrap();
    }
}
