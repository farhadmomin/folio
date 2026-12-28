//! Updates: ask GitHub for the newest released version, and put it in place of this one.
//! Nothing is sent or fetched unless the user presses the button.
use std::path::{Path, PathBuf};

/// Where releases are, such as https://github.com/NAME/folio-releases. Empty until it is set up.
const HOME: &str = include_str!("../assets/updates.txt");
const SETUP: &str = "folio-setup.exe";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The contents of `version.txt` in a release: version, then size in bytes and SHA-256 of the setup.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub size: usize,
    pub sha: String,
}

pub enum State {
    Asking,
    Newest,
    Found(Release),
    Fetching(Release),
    Installed(String),
    Failed(String),
}

fn numbers(v: &str) -> Option<[u32; 3]> {
    let v: Vec<u32> = v.trim().split('.').map(|n| n.parse().ok()).collect::<Option<_>>()?;
    v.try_into().ok()
}

pub fn newer(there: &str, here: &str) -> bool {
    matches!((numbers(there), numbers(here)), (Some(a), Some(b)) if a > b)
}

pub fn parse(s: &str) -> Option<Release> {
    let v: Vec<&str> = s.split_whitespace().collect();
    let &[version, size, sha] = &v[..] else { return None };
    numbers(version)?;
    (sha.len() == 64 && sha.bytes().all(|c| c.is_ascii_hexdigit())).then_some(())?;
    Some(Release { version: version.into(), size: size.parse().ok()?, sha: sha.to_lowercase() })
}

/// Fetch a file of the newest release with the curl that comes with Windows.
fn fetch(home: &str, name: &str, to: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let curl = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into())).join("System32\\curl.exe");
    let out = std::process::Command::new(curl)
        .args(["-fsSL", "--proto", "=https", "--connect-timeout", "15", "--max-time", "600", "-o"])
        .arg(to)
        .arg(format!("{home}/releases/latest/download/{name}"))
        .creation_flags(0x0800_0000) // no console window
        .output()
        .map_err(|e| format!("Could not start the download: {e}"))?;
    match out.status.code() {
        Some(0) => Ok(()),
        Some(6 | 7 | 28 | 35) => Err("GitHub could not be reached. Check the internet connection.".into()),
        Some(22) => Err("No update was found on GitHub.".into()),
        c => Err(format!("The download failed (code {}).", c.unwrap_or(-1))),
    }
}

pub fn ask(dir: &Path) -> State {
    let home = HOME.trim().trim_end_matches('/');
    if home.is_empty() {
        return State::Failed("Updates are not set up in this version of Folio yet.".into());
    }
    let f = dir.join(format!("update-{}.txt", std::process::id()));
    let _ = std::fs::create_dir_all(dir);
    let r = fetch(home, "version.txt", &f).and_then(|_| {
        let s = std::fs::read_to_string(&f).unwrap_or_default();
        parse(&s).ok_or("The answer from GitHub could not be read.".to_string())
    });
    let _ = std::fs::remove_file(&f);
    match r {
        Ok(r) if newer(&r.version, VERSION) => State::Found(r),
        Ok(_) => State::Newest,
        Err(e) => State::Failed(e),
    }
}

pub fn sha(b: &[u8]) -> String {
    use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
    let mut out = [0u8; 32];
    let ok = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, b, &mut out) };
    if ok.is_err() { String::new() } else { out.iter().map(|b| format!("{b:02x}")).collect() }
}

pub fn install(dir: &Path, r: &Release) -> State {
    let f = dir.join(format!("update-{}.exe", std::process::id()));
    let done = fetch(HOME.trim().trim_end_matches('/'), SETUP, &f).and_then(|_| {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        replace(&exe, &unpack(&f, r)?)?;
        crate::uninstall::note_version(&exe, &r.version);
        Ok(())
    });
    let _ = std::fs::remove_file(&f);
    match done {
        Ok(()) => State::Installed(r.version.clone()),
        Err(e) => State::Failed(e),
    }
}

/// Check the downloaded setup, and let it unpack the new program.
pub fn unpack(setup: &Path, r: &Release) -> Result<Vec<u8>, String> {
    let bad = || "The download is damaged, so nothing was changed. Please try again.".to_string();
    let b = std::fs::read(setup).map_err(|e| e.to_string())?;
    if b.len() != r.size || sha(&b) != r.sha {
        return Err(bad());
    }
    let to = setup.with_extension("program");
    let ok = std::process::Command::new(setup).arg("/extract").arg(&to).status().is_ok_and(|s| s.success());
    let new = std::fs::read(&to);
    let _ = std::fs::remove_file(&to);
    new.ok().filter(|_| ok).ok_or_else(bad)
}

/// Put a new program in place of `exe`. Windows lets a running program be renamed, but not overwritten.
pub fn replace(exe: &Path, new: &[u8]) -> Result<(), String> {
    if !new.starts_with(b"MZ") {
        return Err("The download is damaged, so nothing was changed. Please try again.".into());
    }
    let fail = |e: std::io::Error| format!("Folio could not replace itself, so nothing was changed: {e}");
    let (next, old) = (exe.with_extension("new"), exe.with_extension(format!("old-{}", std::process::id())));
    std::fs::write(&next, new).map_err(fail)?;
    if let Err(e) = std::fs::rename(exe, &old) {
        let _ = std::fs::remove_file(&next);
        return Err(fail(e));
    }
    std::fs::rename(&next, exe).map_err(|e| {
        let _ = std::fs::rename(&old, exe);
        fail(e)
    })
}

/// Remove programs replaced by earlier updates. One that is still open stays until next time.
pub fn tidy(exe: &Path) {
    let (Some(dir), Some(stem)) = (exe.parent(), exe.file_stem()) else { return };
    let start = format!("{}.old-", stem.to_string_lossy());
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if f.file_name().to_string_lossy().starts_with(&start) {
            let _ = std::fs::remove_file(f.path());
        }
    }
}
