//! Embeds the icon in folio.exe, using windres from the MinGW tools.
use std::{env, path::Path, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=assets/folio.ico");
    println!("cargo:rerun-if-env-changed=WINDRES");
    let out = env::var("OUT_DIR").unwrap();
    let out = Path::new(&out);
    // Relative names, because windres mishandles spaces in paths.
    std::fs::copy("assets/folio.ico", out.join("folio.ico")).unwrap();
    // The name and version that Windows shows for the program, as under "Open with".
    let v = env::var("CARGO_PKG_VERSION").unwrap();
    let n = v.replace('.', ",");
    let rc = format!("1 ICON \"folio.ico\"\n1 VERSIONINFO\nFILEVERSION {n},0\nPRODUCTVERSION {n},0\nBEGIN\n BLOCK \"StringFileInfo\"\n BEGIN\n  BLOCK \"040904b0\"\n  BEGIN\n   VALUE \"FileDescription\", \"Folio\"\n   VALUE \"ProductName\", \"Folio\"\n   VALUE \"FileVersion\", \"{v}\"\n   VALUE \"ProductVersion\", \"{v}\"\n   VALUE \"LegalCopyright\", \"MIT License\"\n  END\n END\n BLOCK \"VarFileInfo\"\n BEGIN\n  VALUE \"Translation\", 0x409, 1200\n END\nEND\n");
    std::fs::write(out.join("folio.rc"), rc).unwrap();
    let tool = env::var("WINDRES").unwrap_or("windres".into());
    match Command::new(tool).args(["-O", "coff", "-i", "folio.rc", "-o", "icon.o"]).current_dir(out).status() {
        Ok(s) if s.success() => println!("cargo:rustc-link-arg-bins={}", out.join("icon.o").display()),
        _ => println!("cargo:warning=windres not found, so folio.exe has no icon"),
    }
}
