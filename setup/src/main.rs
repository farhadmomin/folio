//! Folio's setup. Installs for the current user, so it needs no administrator.
//!   folio-setup.exe                  asks for the folder and the icons, then installs
//!   folio-setup.exe /silent          installs without asking: where Folio already is, or in the usual folder
//!       /dir=FOLDER                  another folder
//!       /desktop  /nodesktop         with or without an icon on the desktop
//!       /menu  /nomenu               with or without an icon in the Start menu
//!   folio-setup.exe /extract FILE    only unpacks the program; the Update button uses this
#![windows_subsystem = "windows"]
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::Compression::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR};

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The same name as in the program. See `ID` there.
const ID: &str = match option_env!("FOLIO_ID") { Some(id) => id, None => "Folio" };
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

fn name() -> String {
    format!("{}.exe", ID.to_lowercase())
}

/// Where Folio is installed now, if it is.
fn now() -> Option<PathBuf> {
    let key = format!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{ID}");
    let mut b = vec![0u16; 2048];
    let mut n = (b.len() * 2) as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from("InstallLocation"), RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as _), Some(&mut n)) };
    let dir = PathBuf::from(String::from_utf16_lossy(&b[..(n as usize / 2).saturating_sub(1)]));
    (r == ERROR_SUCCESS && dir.join(name()).exists()).then_some(dir)
}

fn usual() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default().join("Programs").join(ID)
}

fn same(a: &Path, b: &Path) -> bool {
    let tidy = |p: &Path| p.to_string_lossy().trim_end_matches(['\\', '/']).replace('/', "\\").to_lowercase();
    tidy(a) == tidy(b)
}

/// The folder that Folio goes into. Inside a folder that holds other things, such as `D:\` or `D:\Programs`, it gets
/// a folder of its own, so that removing Folio later can never touch them.
fn folder(chosen: &Path) -> PathBuf {
    let own = chosen.file_name().is_some_and(|n| n.eq_ignore_ascii_case(ID));
    let filled = std::fs::read_dir(chosen).is_ok_and(|mut d| d.next().is_some());
    if own || chosen.join(name()).exists() || !filled { chosen.to_path_buf() } else { chosen.join(ID) }
}

struct Choice {
    dir: PathBuf,
    /// An icon on the desktop and in the Start menu. `None` leaves it as it is.
    desktop: Option<bool>,
    menu: Option<bool>,
}

fn install(c: &Choice) -> Res<PathBuf> {
    use std::os::windows::process::CommandExt;
    if !c.dir.is_absolute() {
        return Err("Give the whole name of the folder, with its drive, such as D:\\Programs\\Folio.".into());
    }
    let new = unpack()?;
    let before = now();
    let dir = folder(&c.dir);
    let hint = "Choose another folder, or one that does not need an administrator.";
    std::fs::create_dir_all(&dir).map_err(|e| format!("The folder {} could not be made: {e}\n\n{hint}", dir.display()))?;
    let exe = dir.join(name());
    place(&exe, &new).map_err(|e| format!("Folio could not be copied to {}: {e}\n\n{hint}\nIf Folio is open, close it first.", dir.display()))?;
    // The program itself tells Windows about it, so that an update from inside Folio can do the same.
    let wish = |name: &str, w: Option<bool>| format!("{name}={}", match w { Some(true) => "yes", Some(false) => "no", None => "keep" });
    let out = std::process::Command::new(&exe)
        .args(["--register", &wish("desktop", c.desktop), &wish("menu", c.menu)])
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|e| format!("Folio was copied, but could not be started: {e}"))?;
    if !out.status.success() {
        return Err(format!("Folio was copied, but Windows could not list it as an app.\n\n{}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    // Moved to another folder: the copy in the old one goes. One that is open stays until it is closed.
    if let Some(old) = before.filter(|old| !same(old, &dir)) {
        for f in std::fs::read_dir(&old).into_iter().flatten().flatten() {
            let n = f.file_name().to_string_lossy().to_lowercase();
            if n == name() || n.starts_with(&format!("{}.old-", ID.to_lowercase())) { let _ = std::fs::remove_file(f.path()); }
        }
        let _ = std::fs::remove_dir(old);
    }
    Ok(exe)
}

fn say(s: &str, style: MESSAGEBOX_STYLE, over: Option<HWND>) -> bool {
    let r = unsafe { MessageBoxW(over, &HSTRING::from(s), &HSTRING::from("Folio setup"), style | MB_SETFOREGROUND) };
    r == IDOK || r == IDYES
}

// The window that asks. Numbers of its parts:
const DIR: i32 = 100;
const BROWSE: i32 = 101;
const DESKTOP: i32 = 102;
const MENU: i32 = 103;
const OPEN: i32 = 104;

/// A window described in the units of its font, so that Windows sizes it for any screen and text size.
fn window() -> Vec<u32> {
    // Styles: child and visible, a stop for the Tab key, the first of a group.
    const SEEN: u32 = 0x5000_0000;
    const STOP: u32 = 0x0001_0000;
    const GROUP: u32 = 0x0002_0000;
    // Classes of parts.
    const BUTTON: u16 = 0x80;
    const EDIT: u16 = 0x81;
    const LABEL: u16 = 0x82;
    let intro = format!("This installs Folio {VERSION}, a PDF viewer and editor, for your Windows account. No administrator is needed.");
    let parts: [(u16, i32, u32, [i16; 4], &str); 10] = [
        (LABEL, -1, SEEN, [10, 8, 250, 18], &intro),
        (LABEL, -1, SEEN, [10, 34, 250, 9], "Install in this &folder, on any drive:"),
        // A border, and text that scrolls sideways.
        (EDIT, DIR, SEEN | STOP | 0x0080_0000 | 0x80, [10, 46, 196, 13], ""),
        (BUTTON, BROWSE, SEEN | STOP, [210, 45, 50, 15], "&Browse..."),
        // 3 is a box that ticks itself.
        (BUTTON, DESKTOP, SEEN | STOP | GROUP | 3, [10, 68, 250, 11], "Icon on the &desktop"),
        (BUTTON, MENU, SEEN | STOP | 3, [10, 82, 250, 11], "Icon in the &Start menu"),
        (BUTTON, OPEN, SEEN | STOP | 3, [10, 96, 250, 11], "&Open Folio when it is installed"),
        (LABEL, -1, SEEN, [10, 114, 250, 27], "Folio is offered under \"Open with\" for PDFs. Your usual PDF program stays the one that opens them. To remove Folio later, use Settings > Apps."),
        // 1 is the button that Enter presses.
        (BUTTON, IDOK.0, SEEN | STOP | GROUP | 1, [154, 147, 50, 15], "&Install"),
        (BUTTON, IDCANCEL.0, SEEN | STOP, [210, 147, 50, 15], "Cancel"),
    ];
    let mut t: Vec<u16> = vec![];
    let word = |t: &mut Vec<u16>, s: &str| t.extend(s.encode_utf16().chain([0]));
    let long = |t: &mut Vec<u16>, v: u32| t.extend([v as u16, (v >> 16) as u16]);
    // A window with a title and a cross, in the middle of the screen, with a font of its own.
    long(&mut t, 0x80C8_0000 | 0x0002_0000 | 0x0800 | 0x80 | 0x40);
    long(&mut t, 0);
    t.extend([parts.len() as u16, 0, 0, 270, 170, 0, 0]);
    word(&mut t, "Folio setup");
    t.push(9);
    word(&mut t, "Segoe UI");
    for (class, id, style, at, label) in parts {
        if t.len() % 2 == 1 { t.push(0); }
        long(&mut t, style);
        long(&mut t, 0);
        t.extend(at.map(|v| v as u16));
        t.extend([id as u16, 0xFFFF, class]);
        word(&mut t, label);
        t.push(0);
    }
    if t.len() % 2 == 1 { t.push(0); }
    t.chunks(2).map(|c| c[0] as u32 | (c[1] as u32) << 16).collect()
}

/// What the window starts with, and what was done when it closes.
static ASKED: Mutex<Option<Choice>> = Mutex::new(None);
static DONE: Mutex<Option<(PathBuf, bool)>> = Mutex::new(None);

unsafe fn ticked(w: HWND, id: i32) -> bool {
    unsafe { SendDlgItemMessageW(w, id, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == 1 }
}

/// Let the user pick a folder.
unsafe fn browse(w: HWND, from: &Path) -> Option<PathBuf> {
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        d.SetOptions(d.GetOptions().ok()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        d.SetTitle(&HSTRING::from("The folder for Folio")).ok()?;
        // Start in the nearest folder that exists.
        if let Some(at) = from.ancestors().find(|p| p.is_dir())
            && let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(at), None)
        {
            let _ = d.SetFolder(&item);
        }
        d.Show(Some(w)).ok()?;
        let p = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.map(PathBuf::from)
    }
}

unsafe fn typed(w: HWND) -> PathBuf {
    let mut b = vec![0u16; 1024];
    let n = unsafe { GetDlgItemTextW(w, DIR, &mut b) } as usize;
    PathBuf::from(String::from_utf16_lossy(&b[..n]).trim().trim_matches('"'))
}

unsafe extern "system" fn asks(w: HWND, message: u32, wp: WPARAM, _: LPARAM) -> isize {
    unsafe {
        match message {
            WM_INITDIALOG => {
                if let Ok(icon) = LoadIconW(GetModuleHandleW(None).ok().map(|m| m.into()), PCWSTR(1 as _)) {
                    SendMessageW(w, WM_SETICON, Some(WPARAM(1)), Some(LPARAM(icon.0 as _)));
                    SendMessageW(w, WM_SETICON, Some(WPARAM(0)), Some(LPARAM(icon.0 as _)));
                }
                if let Some(c) = &*ASKED.lock().unwrap() {
                    let _ = SetDlgItemTextW(w, DIR, &HSTRING::from(c.dir.as_path()));
                    for (id, on) in [(DESKTOP, c.desktop), (MENU, c.menu), (OPEN, Some(true))] {
                        SendDlgItemMessageW(w, id, BM_SETCHECK, WPARAM(on.unwrap_or(false) as usize), LPARAM(0));
                    }
                }
                1
            }
            WM_COMMAND => match (wp.0 & 0xFFFF) as i32 {
                BROWSE => {
                    if let Some(dir) = browse(w, &typed(w)) {
                        let _ = SetDlgItemTextW(w, DIR, &HSTRING::from(folder(&dir).as_path()));
                    }
                    1
                }
                id if id == IDOK.0 => {
                    let c = Choice { dir: typed(w), desktop: Some(ticked(w, DESKTOP)), menu: Some(ticked(w, MENU)) };
                    let wait = SetCursor(LoadCursorW(None, IDC_WAIT).ok());
                    let r = install(&c);
                    SetCursor(Some(wait));
                    match r {
                        Ok(exe) => {
                            *DONE.lock().unwrap() = Some((exe, ticked(w, OPEN)));
                            let _ = EndDialog(w, 1);
                        }
                        Err(e) => {
                            say(&format!("Folio was not installed.\n\n{e}"), MB_OK | MB_ICONERROR, Some(w));
                        }
                    }
                    1
                }
                id if id == IDCANCEL.0 => {
                    let _ = EndDialog(w, 0);
                    1
                }
                _ => 0,
            },
            _ => 0,
        }
    }
}

/// Whether an icon of Folio is there now.
fn icon(folder: &windows::core::GUID) -> bool {
    unsafe {
        let Ok(p) = SHGetKnownFolderPath(folder, KNOWN_FOLDER_FLAG(0), None) else { return false };
        let dir = p.to_string().map(PathBuf::from);
        CoTaskMemFree(Some(p.0 as _));
        dir.is_ok_and(|d| d.join(format!("{ID}.lnk")).exists())
    }
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().to_string()).collect();
    let has = |name: &str| args.iter().any(|a| a.eq_ignore_ascii_case(name));
    let first = args.first().map(|a| a.to_lowercase()).unwrap_or_default();
    unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
    // An update by hand keeps the folder and the icons. A first install offers both icons.
    let before = now();
    let dir = before.clone().unwrap_or_else(usual);
    let done = match first.as_str() {
        "/extract" => args.get(1).ok_or("No file name.".to_string()).and_then(|f| std::fs::write(f, unpack()?).map_err(text)),
        "/silent" => {
            let given = args.iter().find_map(|a| a.to_lowercase().starts_with("/dir=").then(|| PathBuf::from(a[5..].trim_matches('"'))));
            let wish = |yes: &str, no: &str, usual: Option<bool>| if has(yes) { Some(true) } else if has(no) { Some(false) } else { usual };
            let first_time = before.is_none();
            let c = Choice { dir: given.unwrap_or(dir), desktop: wish("/desktop", "/nodesktop", None), menu: wish("/menu", "/nomenu", first_time.then_some(true)) };
            install(&c).map(|_| ())
        }
        _ => {
            let (desktop, menu) = if before.is_some() { (icon(&FOLDERID_Desktop), icon(&FOLDERID_Programs)) } else { (true, true) };
            *ASKED.lock().unwrap() = Some(Choice { dir, desktop: Some(desktop), menu: Some(menu) });
            let t = window();
            let r = unsafe { DialogBoxIndirectParamW(None, t.as_ptr() as *const DLGTEMPLATE, None, Some(asks), LPARAM(0)) };
            if r == -1 {
                say("The setup could not show its window.", MB_OK | MB_ICONERROR, None);
                return 1.into();
            }
            if let Some((exe, open)) = DONE.lock().unwrap().take() {
                if open {
                    let _ = std::process::Command::new(exe).spawn();
                } else {
                    say(&format!("Folio is installed in {}.", exe.parent().unwrap_or(&exe).display()), MB_OK | MB_ICONINFORMATION, None);
                }
            }
            Ok(())
        }
    };
    if done.is_ok() { 0.into() } else { 1.into() }
}
