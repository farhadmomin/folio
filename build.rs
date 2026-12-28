//! Embeds the icon in folio.exe, using windres from the MinGW tools.
use std::{env, path::Path, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=assets/folio.ico");
    println!("cargo:rerun-if-env-changed=WINDRES");
    let out = env::var("OUT_DIR").unwrap();
    let out = Path::new(&out);
    // Relative names, because windres mishandles spaces in paths.
    std::fs::copy("assets/folio.ico", out.join("folio.ico")).unwrap();
    std::fs::write(out.join("folio.rc"), "1 ICON \"folio.ico\"\n").unwrap();
    let tool = env::var("WINDRES").unwrap_or("windres".into());
    match Command::new(tool).args(["-O", "coff", "-i", "folio.rc", "-o", "icon.o"]).current_dir(out).status() {
        Ok(s) if s.success() => println!("cargo:rustc-link-arg-bins={}", out.join("icon.o").display()),
        _ => println!("cargo:warning=windres not found, so folio.exe has no icon"),
    }
}
