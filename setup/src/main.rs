//! Folio's setup. Installs for the current user, so it needs no administrator.
//!   folio-setup.exe                  asks, then installs
//!   folio-setup.exe /silent          installs without asking
//!   folio-setup.exe /extract FILE    only unpacks the program; the Update button uses this
#![windows_subsystem = "windows"]
use std::path::{Path, PathBuf};
use windows::Win32::Storage::Compression::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface};

const VERSION: &str = env!("CARGO_PKG_VERSION");
static PACK: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/folio.pack"));
type Res<T> = Result<T, String>;

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn unpack() -> Res<Vec<u8>> {
    if PACK.is_empty() {
        return Err("This setup was built without the program. Use ./build.ps1 release.".into());
    }
    unsafe {
        let mut h = DECOMPRESSOR_HANDLE::default();
        CreateDecompressor(COMPRESS_ALGORITHM_LZMS, None, &mut h).map_err(text)?;
        let mut size = 0;
        // The first call only tells the size.
        let _ = Decompress(h, Some(PACK.as_ptr() as _), PACK.len(), None, 0, Some(&mut size));
        let mut out = vec![0u8; size];
        let r = Decompress(h, Some(PACK.as_ptr() as _), PACK.len(), Some(out.as_mut_ptr() as _), out.len(), Some(&mut size));
        let _ = CloseDecompressor(h);
        r.map_err(text)?;
        out.truncate(size);
        if out.starts_with(b"MZ") { Ok(out) } else { Err("The setup file is damaged. Please download it again.".into()) }
    }
}

fn env(name: &str) -> Res<PathBuf> {
    std::env::var_os(name).map(PathBuf::from).ok_or(format!("Windows did not say where {name} is."))
}

/// Windows lets a running program be renamed, but not overwritten. Folio removes the old one when it next starts.
fn place(exe: &Path, new: &[u8]) -> std::io::Result<()> {
    let (next, old) = (exe.with_extension("new"), exe.with_extension(format!("old-{}", std::process::id())));
    std::fs::write(&next, new)?;
    if exe.exists() {
        std::fs::rename(exe, &old)?;
    }
    if let Err(e) = std::fs::rename(&next, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(e);
    }
    let _ = std::fs::remove_file(old);
    Ok(())
}

fn shortcut(exe: &Path) -> windows::core::Result<()> {
    let menu = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("Microsoft\\Windows\\Start Menu\\Programs");
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe))?;
        link.SetDescription(&HSTRING::from("PDF viewer and editor"))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(menu.join("Folio.lnk").as_path()), true)
    }
}

fn put(key: &str, name: &str, value: &str) -> windows::core::Result<()> {
    let v: Vec<u16> = value.encode_utf16().chain([0]).collect();
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), REG_SZ.0, Some(v.as_ptr() as _), v.len() as u32 * 2).ok() }
}

fn number(key: &str, name: &str, value: u32) -> windows::core::Result<()> {
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), REG_DWORD.0, Some(&value as *const u32 as _), 4).ok() }
}

fn register(exe: &Path, size: usize) -> windows::core::Result<()> {
    let path = exe.display().to_string();
    // The entry in Settings > Apps.
    let k = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Folio";
    put(k, "DisplayName", "Folio")?;
    put(k, "DisplayVersion", VERSION)?;
    put(k, "Publisher", "Folio")?;
    put(k, "DisplayIcon", &path)?;
    put(k, "InstallLocation", &exe.parent().unwrap_or(exe).display().to_string())?;
    put(k, "UninstallString", &format!("\"{path}\" --uninstall"))?;
    number(k, "EstimatedSize", (size / 1024) as u32)?;
    number(k, "NoModify", 1)?;
    number(k, "NoRepair", 1)?;
    // Offers Folio under "Open with" for PDFs. The default PDF program stays as it is.
    let k = "Software\\Classes\\Applications\\folio.exe";
    put(k, "FriendlyAppName", "Folio")?;
    put(&format!("{k}\\shell\\open\\command"), "", &format!("\"{path}\" \"%1\""))?;
    put(&format!("{k}\\SupportedTypes"), ".pdf", "")
}

fn install() -> Res<PathBuf> {
    let new = unpack()?;
    let dir = env("LOCALAPPDATA")?.join("Programs\\Folio");
    std::fs::create_dir_all(&dir).map_err(text)?;
    let exe = dir.join("folio.exe");
    place(&exe, &new).map_err(|e| format!("Folio could not be copied: {e}"))?;
    shortcut(&exe).map_err(|e| format!("The Start menu shortcut could not be made: {}", e.message()))?;
    register(&exe, new.len()).map_err(|e| format!("Windows could not list Folio as an app: {}", e.message()))?;
    Ok(exe)
}

fn say(s: &str, style: MESSAGEBOX_STYLE) -> bool {
    let r = unsafe { MessageBoxW(None, &HSTRING::from(s), &HSTRING::from("Folio setup"), style | MB_SETFOREGROUND) };
    r == IDOK || r == IDYES
}

fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let first = args.first().map(|a| a.to_string_lossy().to_lowercase()).unwrap_or_default();
    let done = match first.as_str() {
        "/extract" => args.get(1).ok_or("No file name.".to_string()).and_then(|f| std::fs::write(f, unpack()?).map_err(text)),
        "/silent" => install().map(|_| ()),
        _ => {
            if !say(&format!("Install Folio {VERSION}, a PDF viewer and editor, for your Windows account?\n\nIt adds a Start menu shortcut. You can remove it later in Settings > Apps."), MB_OKCANCEL | MB_ICONINFORMATION) {
                return 0.into();
            }
            match install() {
                Ok(exe) => {
                    if say("Folio is installed. Open it now?", MB_YESNO | MB_ICONINFORMATION) {
                        let _ = std::process::Command::new(exe).spawn();
                    }
                }
                Err(e) => {
                    say(&format!("Folio was not installed.\n\n{e}"), MB_OK | MB_ICONERROR);
                    return 1.into();
                }
            }
            Ok(())
        }
    };
    if done.is_ok() { 0.into() } else { 1.into() }
}
