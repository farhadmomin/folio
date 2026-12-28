//! Removes a Folio that the setup installed. Settings > Apps runs `folio.exe --uninstall`.
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::HSTRING;

const APP: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Folio";

fn home() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Programs\\Folio"))
}

/// Whether `exe` is the copy that the setup installed, and not one that was only downloaded or built.
fn installed(exe: &Path) -> bool {
    home().is_some_and(|h| exe.parent().is_some_and(|p| p.as_os_str().eq_ignore_ascii_case(h.as_os_str())))
}

/// After an update, let Settings > Apps show the new version.
pub fn note_version(exe: &Path, version: &str) {
    if installed(exe) {
        let v: Vec<u16> = version.encode_utf16().chain([0]).collect();
        let _ = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(APP), &HSTRING::from("DisplayVersion"), REG_SZ.0, Some(v.as_ptr() as _), v.len() as u32 * 2) };
    }
}

fn say(s: &str, style: MESSAGEBOX_STYLE) -> bool {
    unsafe { MessageBoxW(None, &HSTRING::from(s), &HSTRING::from("Folio"), style | MB_SETFOREGROUND) == IDYES }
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
    let menu = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("Microsoft\\Windows\\Start Menu\\Programs\\Folio.lnk");
    let _ = std::fs::remove_file(menu);
    let mut ok = true;
    for k in [APP, "Software\\Classes\\Applications\\folio.exe"] {
        ok &= unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(k)) } == ERROR_SUCCESS;
    }
    crate::update::tidy(&exe);
    if !quiet { say(if ok { "Folio was removed." } else { "Folio was removed, but Windows kept a part of its entry in the list of apps." }, MB_OK | MB_ICONINFORMATION); }
    // A program cannot delete itself while it runs, so a hidden command does it a moment later.
    // The folder is passed as the working folder, so that no character in its name needs care.
    let dir = exe.parent().unwrap_or(&exe);
    let _ = std::process::Command::new("cmd.exe")
        .raw_arg("/d /c \"ping -n 3 127.0.0.1 >nul & del /q folio.exe & cd .. & rmdir Folio\"")
        .current_dir(dir)
        .creation_flags(0x0800_0000)
        .spawn();
}
