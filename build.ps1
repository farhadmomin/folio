# Builds Folio with the linker bundled with Rust. Usage: ./build.ps1 [test | release]
$rust = "$env:USERPROFILE\.cargo\bin"
$sysroot = & "$rust\rustc.exe" --print sysroot
$env:PATH = "$sysroot\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained;$rust;$env:PATH"
Set-Location $PSScriptRoot
if ($args[0] -eq "test") { cargo test --release -- $args[1..9] } elseif ($args[0] -eq "release") {
    # The two files that a GitHub release needs for the Update button.
    cargo build --release
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "(.+?)"').Groups[1].Value
    New-Item -ItemType Directory -Force target\dist | Out-Null
    Copy-Item target\release\folio.exe target\dist\folio.exe
    $hash = (Get-FileHash target\dist\folio.exe -Algorithm SHA256).Hash.ToLower()
    [IO.File]::WriteAllText("$PSScriptRoot\target\dist\version.txt", "$version $((Get-Item target\dist\folio.exe).Length) $hash`n")
    "Folio $version is in target\dist"
} else { cargo build --release }
