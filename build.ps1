# Builds Folio with the linker bundled with Rust. Usage: ./build.ps1 [test | release]
$rust = "$env:USERPROFILE\.cargo\bin"
$sysroot = & "$rust\rustc.exe" --print sysroot
$env:PATH = "$sysroot\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained;$rust;$env:PATH"
Set-Location $PSScriptRoot
if ($args[0] -eq "test") { cargo test --release -- $args[1..9] } elseif ($args[0] -eq "release") {
    # The two files that a GitHub release needs for the Update button.
    # Without this, the program would contain the folder names of this computer, and so the user's name.
    $hide = @("$env:USERPROFILE=home", "$PSScriptRoot=folio") | ForEach-Object { "'--remap-path-prefix=$_'" }
    cargo build --release --target-dir target\ship --config "target.x86_64-pc-windows-gnu.rustflags=[$($hide -join ',')]"
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "(.+?)"').Groups[1].Value
    New-Item -ItemType Directory -Force target\dist | Out-Null
    Copy-Item target\ship\release\folio.exe target\dist\folio.exe
    $hash = (Get-FileHash target\dist\folio.exe -Algorithm SHA256).Hash.ToLower()
    [IO.File]::WriteAllText("$PSScriptRoot\target\dist\version.txt", "$version $((Get-Item target\dist\folio.exe).Length) $hash`n")
    $text = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes("$PSScriptRoot\target\dist\folio.exe"))
    if ($text.Contains($env:USERNAME)) { Remove-Item target\dist\*; throw "The program still contains the user name, so it was not packed." }
    "Folio $version is in target\dist"
} else { cargo build --release }
