//! Programs typed into the address field (`cmd`, `code .`, `"C:\Tools\x.exe" /s`), started in the
//! shown folder as in Explorer. A bare name is looked for where Windows keeps programs, never in
//! the shown folder: a downloaded `cmd.exe` lying there must not answer to `cmd`.
use crate::fsys::wide;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::UI::Shell::{SEE_MASK_ASYNCOK, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

#[derive(Debug, PartialEq, Clone)]
pub struct Command {
    pub exe: PathBuf,
    pub args: String,
}

const EXTS: [&str; 4] = ["com", "exe", "bat", "cmd"];

/// A file name Windows runs as a program.
pub fn is_program(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, e)| EXTS.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// `line` as a program and its arguments; None when its first word names none. Asks the disk and
/// the registry: call it off the UI thread.
pub fn find(line: &str, cwd: Option<&Path>) -> Option<Command> {
    find_in(line, cwd, &search_dirs())
}

fn find_in(line: &str, cwd: Option<&Path>, dirs: &[PathBuf]) -> Option<Command> {
    let line = line.trim();
    if let Some(rest) = line.strip_prefix('"') {
        let (name, args) = rest.split_once('"')?;
        return Some(Command { exe: program(name, cwd, dirs)?, args: args.trim().into() });
    }
    let end = |i: usize| (&line[..i], line[i..].trim());
    // An unquoted full path may hold spaces: the shortest beginning that is a program.
    let ends = line.char_indices().filter(|(_, c)| c.is_whitespace()).map(|(i, _)| i).chain([line.len()]);
    for i in ends {
        let (name, args) = end(i);
        if let Some(exe) = program(name, cwd, dirs) {
            return Some(Command { exe, args: args.into() });
        }
        if !name.contains(['\\', '/']) {
            return None;
        }
    }
    None
}

fn program(name: &str, cwd: Option<&Path>, dirs: &[PathBuf]) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let names: Vec<String> = if is_program(name) { vec![name.into()] } else { EXTS.iter().map(|e| format!("{name}.{e}")).collect() };
    // wt.exe and other Store programs are links with no readable target: they count as they are.
    let file = |p: PathBuf| std::fs::symlink_metadata(&p).is_ok_and(|m| !m.is_dir()).then_some(p);
    if name.contains(['\\', '/', ':']) {
        let base = cwd.map(Path::to_path_buf).unwrap_or_default();
        return names.iter().map(|n| base.join(n)).filter(|p| p.is_absolute()).find_map(file);
    }
    dirs.iter().flat_map(|d| names.iter().map(move |n| d.join(n))).find_map(file).or_else(|| names.iter().find_map(|n| app_path(n)))
}

/// Where Windows looks for a program by name: its own folders, PATH, Store programs.
fn search_dirs() -> Vec<PathBuf> {
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let windir = env("SystemRoot").unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let mut v = vec![windir.join("System32"), windir];
    v.extend(std::env::var_os("PATH").iter().flat_map(std::env::split_paths).filter(|p| p.is_absolute()));
    v.extend(env("LOCALAPPDATA").map(|p| p.join(r"Microsoft\WindowsApps")));
    v
}

/// Programs that registered their name (`chrome`, `winword`) under App Paths.
fn app_path(name: &str) -> Option<PathBuf> {
    let key = wide(&format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{name}"));
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let mut buf = [0u16; 1024];
        let mut n = std::mem::size_of_val(&buf) as u32;
        let r = unsafe { RegGetValueW(root, PCWSTR(key.as_ptr()), PCWSTR::null(), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut n)) };
        if r.is_ok() {
            let s = String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]);
            let p = PathBuf::from(s.trim_matches('"'));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Starts a program, or opens an address or a file with what handles it, on a thread of its own:
/// a consent prompt keeps the call waiting. Windows shows its own message when it fails.
pub fn start(hwnd: HWND, file: &str, args: &str, dir: Option<&Path>, admin: bool) {
    let (file, args) = (wide(file), wide(args));
    let dir = dir.map(|d| wide(&d.to_string_lossy()));
    let (owner, op) = (hwnd.0 as isize, crate::win::Launch::new());
    std::thread::spawn(move || unsafe {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let verb = wide("runas");
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_ASYNCOK,
            hwnd: HWND(owner as *mut _),
            lpVerb: if admin { PCWSTR(verb.as_ptr()) } else { PCWSTR::null() },
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = op.call(|| ShellExecuteExW(&mut info));
        if com {
            CoUninitialize();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_programs_where_windows_keeps_them_and_never_in_the_folder() {
        let d = std::env::temp_dir().join(format!("fm-cmd-{}", std::process::id()));
        let (bin, here) = (d.join("bin dir"), d.join("here"));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(here.join("sub")).unwrap();
        std::fs::write(bin.join("tool.cmd"), b"").unwrap();
        std::fs::write(bin.join("notes.txt"), b"").unwrap();
        std::fs::write(here.join("evil.exe"), b"").unwrap();
        std::fs::write(here.join(r"sub\near.bat"), b"").unwrap();
        let dirs = [bin.clone()];
        let find = |s: &str| find_in(s, Some(&here), &dirs);
        let cmd = |exe: PathBuf, args: &str| Some(Command { exe, args: args.into() });

        assert_eq!(find("tool"), cmd(bin.join("tool.cmd"), ""));
        assert_eq!(find("tool.cmd . --x \"a b\""), cmd(bin.join("tool.cmd"), ". --x \"a b\""));
        // Only programs, and nothing from the shown folder by its bare name.
        assert_eq!(find("notes.txt"), None);
        assert_eq!(find("evil"), None);
        assert_eq!(find("evil.exe"), None);
        assert_eq!(find(r".\evil.exe"), cmd(here.join(r".\evil.exe"), ""));
        assert_eq!(find(r"sub\near 1"), cmd(here.join(r"sub\near.bat"), "1"));
        // Full paths with spaces, quoted and not.
        let full = bin.join("tool.cmd");
        assert_eq!(find(&format!("\"{}\" /s", full.display())), cmd(full.clone(), "/s"));
        assert_eq!(find(&format!("{} /s", full.display())), cmd(full.clone(), "/s"));
        assert_eq!(find("faktury 2024"), None);
        assert_eq!(find(""), None);
        assert_eq!(find_in(r"sub\near", None, &dirs), None);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn finds_windows_own_programs() {
        for name in ["cmd", "powershell", "notepad"] {
            let c = find(name, None).unwrap_or_else(|| panic!("{name}"));
            assert!(is_program(&c.exe.to_string_lossy()), "{c:?}");
        }
    }
}
