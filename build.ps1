# Builds Folio with the linker bundled with Rust. Usage: ./build.ps1 [test | release]
$rust = "$env:USERPROFILE\.cargo\bin"
$sysroot = & "$rust\rustc.exe" --print sysroot
$env:PATH = "$sysroot\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained;$rust;$env:PATH"
Set-Location $PSScriptRoot
if ($args[0] -eq "test") { cargo test --release -- $args[1..9] } elseif ($args[0] -eq "release") {
    # The two files that a GitHub release needs: the setup, and version.txt for the Update button. Takes some minutes.
    # Without this, the program would contain the folder names of this computer, and so the user's name.
    $hide = @("$env:USERPROFILE=home", "$PSScriptRoot=folio") | ForEach-Object { "'--remap-path-prefix=$_'" }
    # Slower to build than usual, but the program is almost half the size.
    $small = @("--release", "--target-dir", "target\ship", "--config", "profile.release.lto='fat'", "--config", "profile.release.codegen-units=1",
        "--config", "profile.release.incremental=false", "--config", "target.x86_64-pc-windows-gnu.rustflags=[$($hide -join ',')]")
    $version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "(.+?)"').Groups[1].Value
    if ((Get-Content setup\Cargo.toml -Raw) -notmatch "(?m)^version = `"$([regex]::Escape($version))`"") { throw "Cargo.toml and setup\Cargo.toml have different versions." }
    cargo build @small -p folio
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $env:FOLIO_EXE = "$PSScriptRoot\target\ship\release\folio.exe"
    cargo build @small -p folio-setup
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    foreach ($f in "folio.exe", "folio-setup.exe") {
        $text = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes("$PSScriptRoot\target\ship\release\$f"))
        if ($text.Contains($env:USERNAME)) { throw "$f still contains the user name, so it was not packed." }
    }
    New-Item -ItemType Directory -Force target\dist | Out-Null
    $setup = "$PSScriptRoot\target\dist\folio-setup.exe"
    Copy-Item target\ship\release\folio-setup.exe $setup
    $hash = (Get-FileHash $setup -Algorithm SHA256).Hash.ToLower()
    [IO.File]::WriteAllText("$PSScriptRoot\target\dist\version.txt", "$version $((Get-Item $setup).Length) $hash`n")
    "Folio $version is in target\dist"
} else { cargo build --release }
