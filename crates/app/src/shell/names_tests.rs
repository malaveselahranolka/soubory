//! EXPERIMENT
use super::*;
use std::os::windows::ffi::OsStringExt;
fn full(p: &Path) -> String {
    let w = fsys::wide_os(p);
    let mut b = [0u16; 1024];
    let n = unsafe { windows::Win32::Storage::FileSystem::GetFullPathNameW(PCWSTR(w.as_ptr()), Some(&mut b), None) } as usize;
    String::from_utf16_lossy(&b[..n])
}
fn disp(i: &IShellItem) -> String {
    unsafe { i.GetDisplayName(SIGDN_FILESYSPATH).map(|p| { let s = p.to_string().unwrap_or("?".into()); s }).unwrap_or_else(|e| format!("ERR {e}")) }
}
fn tree(d: &Path) -> String {
    fn go(d: &Path, pre: &str, out: &mut Vec<String>) {
        let mut v: Vec<_> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap()).collect();
        v.sort_by_key(|e| e.file_name());
        for e in v {
            let p = d.join(e.file_name());
            if p.is_dir() { out.push(format!("{pre}{:?}/", e.file_name())); go(&p, &format!("{pre}{}/", e.file_name().to_string_lossy()), out) }
            else { out.push(format!("{pre}{:?}={}", e.file_name(), std::fs::read_to_string(&p).unwrap_or("?".into()))) }
        }
    }
    let mut o = Vec::new();
    go(d, "", &mut o);
    o.join("  ")
}
#[test]
#[ignore]
fn experiment2() {
    let _ = unsafe { OleInitialize(None) };
    let root = std::env::temp_dir().join(format!("fm-names-exp-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let root = long_form(&root);
    let v = PathBuf::from(format!(r"\\?\{}", root.display()));
    let dirs = ["D", "D.", "E", "E ", "S.", "T "];
    let make = || {
        let _ = std::fs::remove_dir_all(&v);
        std::fs::create_dir_all(v.join("cil")).unwrap();
        for n in dirs { std::fs::create_dir(v.join(n)).unwrap(); std::fs::write(v.join(n).join("a.txt"), format!("in <{n}>")).unwrap(); }
    };
    make();
    println!("START {}", tree(&v));
    let diff = |before: &str, after: &str| {
        let (b, a): (Vec<&str>, Vec<&str>) = (before.split("  ").collect(), after.split("  ").collect());
        format!("gone {:?} new {:?}", b.iter().filter(|x| !a.contains(x)).collect::<Vec<_>>(), a.iter().filter(|x| !b.contains(x)).collect::<Vec<_>>())
    };
    for n in ["D.", "E ", "S.", "T "] {
        for item in [root.join(n), root.join(n).join("a.txt")] {
            println!("--- {item:?} full={:?} plain reads {:?} attrs {:?}", full(&item), std::fs::read_to_string(&item), ops::attrs(&item));
            let list = fsys::list_dir(&item, true).map(|v| v.iter().map(|e| std::fs::read_to_string(item.join(&e.name)).unwrap_or("-".into())).collect::<Vec<_>>());
            println!("   list {list:?}");
            println!("   Items: {:?}", Items::default().get(&item).map(|i| disp(&i)));
            for kind in [ops::Kind::Move, ops::Kind::Copy, ops::Kind::Rename, ops::Kind::Delete, ops::Kind::Recycle] {
                make();
                let before = tree(&v);
                let it = match kind {
                    ops::Kind::Move | ops::Kind::Copy => ops::Item::into(&item, &root.join("cil")),
                    ops::Kind::Rename => ops::Item { src: item.clone(), name: Some("novy".into()), dir: None },
                    _ => ops::Item::new(&item),
                };
                let r = ops::silent(kind, &[it], FOF_NOCONFIRMATION.0 as u32);
                println!("   {kind:?}: {} | facts {} failed {:?} nuked {} unsure {}", diff(&before, &tree(&v)), r.facts.len(), r.failed.iter().map(|f| format!("{:x}", f.hr)).collect::<Vec<_>>(), r.nuked.len(), r.unsure);
            }
        }
        make();
        let before = tree(&v);
        let r = ops::silent(ops::Kind::Copy, &[ops::Item::into(root.join("cil"), &root.join(n))], FOF_NOCONFIRMATION.0 as u32);
        println!("   copy INTO {n:?}: {} | {:?}", diff(&before, &tree(&v)), r.failed);
    }
    println!("=== nested without a twin");
    for n in ["sam.", "sp ", "D."] {
        for kind in [ops::Kind::Copy, ops::Kind::Delete] {
            make();
            let f = v.join("F");
            std::fs::create_dir_all(&f).unwrap();
            if n == "D." { std::fs::create_dir(f.join(n)).unwrap(); std::fs::write(f.join(n).join("b"), "INNER").unwrap() } else { std::fs::write(f.join(n), "INNER").unwrap(); }
            std::fs::write(f.join("z"), "Z").unwrap();
            let it = if kind == ops::Kind::Copy { ops::Item::into(root.join("F"), &root.join("cil")) } else { ops::Item::new(root.join("F")) };
            let r = ops::silent(kind, &[it], FOF_NOCONFIRMATION.0 as u32);
            println!("   {kind:?} {n:?}: {:?} | facts {} failed {:?} nuked {}", tree(&v).split("  ").filter(|x| x.contains("F/")).collect::<Vec<_>>(), r.facts.len(), r.failed, r.nuked.len());
        }
    }
    make();
    let info = |s: &str| unsafe { let mut i = SHFILEINFOW::default(); let w = wide(s); SHGetFileInfoW(PCWSTR(w.as_ptr()), Default::default(), Some(&mut i), size_of::<SHFILEINFOW>() as u32, SHGFI_DISPLAYNAME | SHGFI_SYSICONINDEX) };
    println!("info verbatim odd {} verbatim plain {} plain {}", info(&v.join("D.").to_string_lossy()), info(&v.join("D").to_string_lossy()), info(&root.join("D").to_string_lossy()));
    println!("ILCreateFromPath verbatim null {}", unsafe { ILCreateFromPathW(PCWSTR(wide(&v.join("D").to_string_lossy()).as_ptr())).is_null() });
    crate::undo::empty_bin_of(&root);
    std::fs::remove_dir_all(&v).unwrap();
}
