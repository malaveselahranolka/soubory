//! The "view" a background menu belongs to. Commands other programs add to a folder's background
//! as a submenu (`SubCommands` in the registry) ask for the folder through it; without one their
//! submenu stays empty.
use super::*;
use windows::Win32::System::{Com::{IServiceProvider, IServiceProvider_Impl}, Ole::IObjectWithSite};
use windows::core::{GUID, implement};

#[implement(IServiceProvider, IFolderView)]
struct Site {
    folder: IShellFolder,
    item: IShellItem,
}

/// Tells `cm` it is the background menu of `folder`. The menu lets go of the site with itself.
pub(crate) fn set(cm: &IContextMenu, folder: &IShellFolder) {
    unsafe {
        let Ok(id) = SHGetIDListFromObject(folder) else { return };
        let item = SHCreateItemFromIDList::<IShellItem>(id);
        CoTaskMemFree(Some(id as *const c_void));
        if let (Ok(ows), Ok(item)) = (cm.cast::<IObjectWithSite>(), item) {
            let site: IServiceProvider = Site { folder: folder.clone(), item }.into();
            let _ = ows.SetSite(&site);
        }
    }
}

impl IServiceProvider_Impl for Site_Impl {
    fn QueryService(&self, _: *const GUID, riid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        unsafe { self.to_interface::<IFolderView>().query(riid, out).ok() }
    }
}

impl IFolderView_Impl for Site_Impl {
    fn GetFolder(&self, riid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        unsafe { self.folder.query(riid, out).ok() }
    }
    /// What the command acts on: the folder itself.
    fn Items(&self, _: &_SVGIO, riid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        unsafe { SHCreateShellItemArrayFromShellItem::<_, IShellItemArray>(&self.item)?.query(riid, out).ok() }
    }
    fn ItemCount(&self, _: &_SVGIO) -> Result<i32> {
        Ok(0)
    }
    fn GetCurrentViewMode(&self) -> Result<u32> {
        Ok(FVM_DETAILS.0 as u32)
    }
    fn SetCurrentViewMode(&self, _: u32) -> Result<()> {
        Ok(())
    }
    fn Item(&self, _: i32) -> Result<*mut windows::Win32::UI::Shell::Common::ITEMIDLIST> {
        Err(E_NOTIMPL.into())
    }
    fn GetSelectionMarkedItem(&self) -> Result<i32> {
        Ok(-1)
    }
    fn GetFocusedItem(&self) -> Result<i32> {
        Ok(-1)
    }
    fn GetItemPosition(&self, _: *const windows::Win32::UI::Shell::Common::ITEMIDLIST) -> Result<POINT> {
        Err(E_NOTIMPL.into())
    }
    fn GetSpacing(&self, _: *mut POINT) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetDefaultSpacing(&self) -> Result<POINT> {
        Err(E_NOTIMPL.into())
    }
    fn GetAutoArrange(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SelectItem(&self, _: i32, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SelectAndPositionItems(&self, _: u32, _: *const *const windows::Win32::UI::Shell::Common::ITEMIDLIST, _: *const POINT, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::*;

    /// A command with a submenu, in a registry of this process alone (a hive in a temp file).
    /// Replaces HKCR for the whole process, so it runs only by itself:
    /// `cargo test -p fm-app submenus_of_static -- --ignored`.
    #[test]
    #[ignore]
    fn submenus_of_static_commands_are_filled() {
        let d = std::env::temp_dir().join(format!("fm-site-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::thread::spawn({
            let d = d.clone();
            move || unsafe {
                let _ = OleInitialize(None);
                let mut hive = HKEY::default();
                let file = wide(&d.join("hive.dat").to_string_lossy());
                RegLoadAppKeyW(PCWSTR(file.as_ptr()), &mut hive, KEY_ALL_ACCESS.0, 0, None).ok().unwrap();
                let put = |key: &str, name: &str, value: &str| {
                    let (k, n, v) = (wide(key), wide(name), wide(value));
                    RegSetKeyValueW(hive, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()), REG_SZ.0, Some(v.as_ptr().cast()), v.len() as u32 * 2).ok().unwrap();
                };
                put(r"Directory\Background\shell\FmTest", "MUIVerb", "Zkouška");
                put(r"Directory\Background\shell\FmTest", "SubCommands", "");
                put(r"Directory\Background\shell\FmTest\shell\jedna", "MUIVerb", "Jedna");
                put(r"Directory\Background\shell\FmTest\shell\jedna\command", "", "cmd.exe /c exit");
                let sub = |with_site: bool| {
                    let f = folder_shellfolder(&d).unwrap();
                    let cm: IContextMenu = f.CreateViewObject(HWND::default()).unwrap();
                    if with_site {
                        set(&cm, &f);
                    }
                    let m = CreatePopupMenu().unwrap();
                    cm.QueryContextMenu(m, 0, 1, 1000, CMF_NORMAL).ok().unwrap();
                    let mut found = None;
                    for k in 0..GetMenuItemCount(Some(m)) {
                        let mut buf = [0u16; 100];
                        let n = GetMenuStringW(m, k as u32, Some(&mut buf), MF_BYPOSITION);
                        let text = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
                        let s = GetSubMenu(m, k);
                        println!("{text} sub={}", !s.is_invalid());
                        if text == "Zkouška" {
                            if let Ok(c) = cm.cast::<IContextMenu3>() {
                                let _ = c.HandleMenuMsg2(WM_INITMENUPOPUP, WPARAM(s.0 as usize), LPARAM(k as isize), None);
                            }
                            found = Some(GetMenuItemCount(Some(s)));
                        }
                    }
                    let _ = DestroyMenu(m);
                    found
                };
                RegOverridePredefKey(HKEY_CLASSES_ROOT, Some(hive)).ok().unwrap();
                let (without, with) = (sub(false), sub(true));
                let _ = RegOverridePredefKey(HKEY_CLASSES_ROOT, None);
                let _ = RegCloseKey(hive);
                println!("without: {without:?}, with: {with:?}");
                assert_eq!(with, Some(1));
            }
        })
        .join()
        .unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}
