//! Packs the program named by FOLIO_EXE into the setup, with the compression built into Windows.
use std::{env, path::Path, process::Command};
use windows::Win32::Storage::Compression::*;

fn pack(b: &[u8]) -> Vec<u8> {
    unsafe {
        let mut h = COMPRESSOR_HANDLE::default();
        CreateCompressor(COMPRESS_ALGORITHM_LZMS, None, &mut h).unwrap();
        // One block for all of it, instead of many small ones, makes the setup a third smaller.
        let block = (b.len() as u32 + 1).next_multiple_of(1 << 20).min(64 << 20);
        SetCompressorInformation(h, COMPRESS_INFORMATION_CLASS_BLOCK_SIZE, &block as *const u32 as _, 4).unwrap();
        let mut out = vec![0u8; b.len() + 65536];
        let mut n = 0;
        Compress(h, Some(b.as_ptr() as _), b.len(), Some(out.as_mut_ptr() as _), out.len(), &mut n).unwrap();
        let _ = CloseCompressor(h);
        out.truncate(n);
        out
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=FOLIO_EXE");
    println!("cargo:rerun-if-env-changed=WINDRES");
    println!("cargo:rerun-if-changed=../assets/folio.ico");
    let out = env::var("OUT_DIR").unwrap();
    let out = Path::new(&out);
    // Without a program, as in a plain `cargo build`, the setup is empty and says so when it runs.
    let exe = env::var("FOLIO_EXE").map(|f| {
        println!("cargo:rerun-if-changed={f}");
        std::fs::read(f).unwrap()
    });
    std::fs::write(out.join("folio.pack"), exe.map_or(vec![], |b| pack(&b))).unwrap();

    std::fs::copy("../assets/folio.ico", out.join("folio.ico")).unwrap();
    std::fs::write(out.join("setup.manifest"), r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
<dependency><dependentAssembly><assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/></dependentAssembly></dependency>
<trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges><requestedExecutionLevel level="asInvoker" uiAccess="false"/></requestedPrivileges></security></trustInfo>
<application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings><dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness></windowsSettings></application>
</assembly>"#).unwrap();
    std::fs::write(out.join("setup.rc"), "1 ICON \"folio.ico\"\n1 24 \"setup.manifest\"\n").unwrap();
    let tool = env::var("WINDRES").unwrap_or("windres".into());
    match Command::new(tool).args(["-O", "coff", "-i", "setup.rc", "-o", "setup.o"]).current_dir(out).status() {
        Ok(s) if s.success() => println!("cargo:rustc-link-arg-bins={}", out.join("setup.o").display()),
        _ => println!("cargo:warning=windres not found, so the setup has no icon"),
    }
}
