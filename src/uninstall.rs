//! What Windows knows about an installed Folio: the entry in Settings > Apps, "Open with" for PDFs, and the icons
//! on the desktop and in the Start menu. The setup copies the program and runs `folio.exe --register`;
//! Settings > Apps runs `folio.exe --uninstall`.
use crate::ID;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{GUID, HSTRING, Interface};

type Res<T> = Result<T, String>;

/// The entry in Settings > Apps.
fn app() -> String {
    format!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{ID}")
}

/// The kind of file that Folio offers to open. ".pdf" points to it under "Open with".
fn kind() -> String {
    format!("{ID}.pdf")
}

fn get(key: &str, name: &str) -> Option<String> {
    let mut b = vec![0u16; 2048];
    let mut n = (b.len() * 2) as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as _), Some(&mut n)) };
    (r == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&b[..(n as usize / 2).saturating_sub(1)]))
}

fn put(key: &str, name: &str, value: &str) -> Res<()> {
    let v: Vec<u16> = value.encode_utf16().chain([0]).collect();
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), REG_SZ.0, Some(v.as_ptr() as _), v.len() as u32 * 2).ok() }.map_err(|e| format!("Windows did not take the entry {key}: {}", e.message()))
}

fn number(key: &str, name: &str, value: u32) -> Res<()> {
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), REG_DWORD.0, Some(&value as *const u32 as _), 4).ok() }.map_err(|e| e.message())
}

fn same(a: &Path, b: &Path) -> bool {
    let tidy = |p: &Path| p.to_string_lossy().trim_end_matches(['\\', '/']).replace('/', "\\").to_lowercase();
    tidy(a) == tidy(b)
}

/// Whether `exe` is the copy that the setup installed, and not one that was only downloaded or built.
fn installed(exe: &Path) -> bool {
    match (get(&app(), "InstallLocation"), exe.parent()) {
        (Some(at), Some(dir)) => same(Path::new(&at), dir),
        _ => false,
    }
}

/// After an update, let Settings > Apps show the new version.
pub fn note_version(exe: &Path, version: &str) {
    if installed(exe) {
        let _ = put(&app(), "DisplayVersion", version);
    }
}

fn known(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.map(PathBuf::from)
    }
}

/// The icons on the desktop and in the Start menu. The desktop may be kept in OneDrive, so Windows is asked.
fn links() -> [Option<PathBuf>; 2] {
    [&FOLDERID_Desktop, &FOLDERID_Programs].map(|f| known(f).map(|d| d.join(format!("{ID}.lnk"))))
}

fn shortcut(exe: &Path, at: &Path) -> Res<()> {
    let made = unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        (|| -> windows::core::Result<()> {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(&HSTRING::from(exe))?;
            if let Some(dir) = exe.parent() { link.SetWorkingDirectory(&HSTRING::from(dir))?; }
            link.SetDescription(&HSTRING::from("PDF viewer and editor"))?;
            link.cast::<IPersistFile>()?.Save(&HSTRING::from(at), true)
        })()
    };
    made.map_err(|e| format!("The icon {} could not be made: {}", at.display(), e.message()))
}

/// Tell Windows that the programs for a kind of file changed, so that "Open with" shows it at once.
fn changed() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

/// List `exe` as the installed Folio. `desktop` and `menu` say whether an icon is wanted there; `None` leaves it as
/// it is, and only points an icon that is there to the program.
pub fn register(exe: &Path, desktop: Option<bool>, menu: Option<bool>) -> Res<()> {
    let path = exe.display().to_string();
    let file = exe.file_name().unwrap_or_default().to_string_lossy().to_string();
    let open = format!("\"{path}\" \"%1\"");
    let icon = format!("\"{path}\",0");
    let k = app();
    put(&k, "DisplayName", ID)?;
    put(&k, "DisplayVersion", crate::update::VERSION)?;
    put(&k, "Publisher", ID)?;
    put(&k, "DisplayIcon", &path)?;
    put(&k, "InstallLocation", &exe.parent().unwrap_or(exe).display().to_string())?;
    put(&k, "UninstallString", &format!("\"{path}\" --uninstall"))?;
    number(&k, "EstimatedSize", (std::fs::metadata(exe).map_or(0, |m| m.len()) / 1024) as u32)?;
    number(&k, "NoModify", 1)?;
    number(&k, "NoRepair", 1)?;

    // "Open with" for PDFs, and the list in Settings > Default apps. The default PDF program stays as it is.
    let k = format!("Software\\Classes\\{}", kind());
    put(&k, "", "PDF document")?;
    put(&format!("{k}\\DefaultIcon"), "", &icon)?;
    put(&format!("{k}\\shell\\open\\command"), "", &open)?;
    put(&format!("{k}\\Application"), "ApplicationName", ID)?;
    put(&format!("{k}\\Application"), "ApplicationDescription", "PDF viewer and editor")?;
    put(&format!("{k}\\Application"), "ApplicationIcon", &icon)?;
    put("Software\\Classes\\.pdf\\OpenWithProgids", &kind(), "")?;
    let k = format!("Software\\Classes\\Applications\\{file}");
    put(&k, "FriendlyAppName", ID)?;
    put(&format!("{k}\\DefaultIcon"), "", &icon)?;
    put(&format!("{k}\\shell\\open\\command"), "", &open)?;
    put(&format!("{k}\\SupportedTypes"), ".pdf", "")?;
    let k = format!("Software\\{ID}\\Capabilities");
    put(&k, "ApplicationName", ID)?;
    put(&k, "ApplicationDescription", "A small, fast PDF viewer and editor")?;
    put(&format!("{k}\\FileAssociations"), ".pdf", &kind())?;
    put("Software\\RegisteredApplications", ID, &k)?;

    for (at, wanted) in links().into_iter().zip([desktop, menu]) {
        let Some(at) = at else { continue };
        match wanted {
            Some(false) => { let _ = std::fs::remove_file(&at); }
            None if !at.exists() => {}
            _ => shortcut(exe, &at)?,
        }
    }
    // Last: it says that everything above is there for this version.
    put(&app(), "Registered", crate::update::VERSION)?;
    changed();
    Ok(())
}

/// After an update from inside Folio, which only replaces the program, bring the entries up to date.
pub fn refresh(exe: &Path) {
    if installed(exe) && get(&app(), "Registered").as_deref() != Some(crate::update::VERSION) {
        let _ = register(exe, None, None);
    }
}

/// `folio.exe --register desktop=yes menu=no`, run by the setup. "keep" or nothing leaves an icon as it is.
pub fn register_from(args: &[String]) -> Res<()> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let wish = |name: &str| args.iter().find_map(|a| a.strip_prefix(name)?.strip_prefix('=').map(str::to_string)).and_then(|v| match v.as_str() {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    });
    register(&exe, wish("desktop"), wish("menu"))
}

fn say(s: &str, style: MESSAGEBOX_STYLE) -> bool {
    unsafe { MessageBoxW(None, &HSTRING::from(s), &HSTRING::from(ID), style | MB_SETFOREGROUND) == IDYES }
}

/// Take away everything that `register` made. False if Windows kept a part.
fn forget(exe: &Path) -> bool {
    for at in links().into_iter().flatten() {
        let _ = std::fs::remove_file(at);
    }
    let file = exe.file_name().unwrap_or_default().to_string_lossy().to_string();
    let mut ok = true;
    let gone = |r| r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND;
    for k in [app(), format!("Software\\Classes\\{}", kind()), format!("Software\\Classes\\Applications\\{file}"), format!("Software\\{ID}")] {
        ok &= gone(unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(k.as_str())) });
        ok &= gone(unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, &HSTRING::from(k.as_str())) });
    }
    for (k, name) in [("Software\\Classes\\.pdf\\OpenWithProgids", kind()), ("Software\\RegisteredApplications", ID.to_string())] {
        ok &= gone(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(k), &HSTRING::from(name)) });
    }
    changed();
    ok
}

/// `quiet` is for a script or a test: no questions.
pub fn run(quiet: bool) {
    use std::os::windows::process::CommandExt;
    let Some(exe) = std::env::current_exe().ok().filter(|e| installed(e)) else {
        if !quiet { say("This copy of Folio was not installed by the setup. To remove it, delete its file.", MB_OK | MB_ICONINFORMATION); }
        return;
    };
    if !quiet && !say("Remove Folio from this computer?\n\nClose its other windows first. Your PDFs are not touched, but the list of places where you left them is deleted.", MB_YESNO | MB_ICONQUESTION) {
        return;
    }
    crate::store::clear(&crate::store::folder());
    let _ = std::fs::remove_dir_all(crate::store::folder());
    let ok = forget(&exe);
    crate::update::tidy(&exe);
    if !quiet { say(if ok { "Folio was removed." } else { "Folio was removed, but Windows kept a part of its entry in the list of apps." }, MB_OK | MB_ICONINFORMATION); }
    // A program cannot delete itself while it runs, so a hidden command does it a moment later. The names are
    // passed apart from the command, so that no character in them needs care. A folder with other files in it stays.
    let dir = exe.parent().unwrap_or(&exe);
    let _ = std::process::Command::new("cmd.exe")
        .raw_arg("/d /c \"ping -n 3 127.0.0.1 >nul & del /q \"%FOLIO_GONE%\" & cd .. & rmdir \"%FOLIO_WAS%\"\"")
        .env("FOLIO_GONE", exe.file_name().unwrap_or_default())
        .env("FOLIO_WAS", dir)
        .current_dir(dir)
        .creation_flags(0x0800_0000)
        .spawn();
}
