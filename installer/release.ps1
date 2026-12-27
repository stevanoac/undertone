# Builds the app and its installer: target\installer\Undertone-Setup-<version>.exe
# Needs Rust and Inno Setup 6. Always release with this: a plain `cargo build` leaves the
# name of your user folder in the app.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
Set-Location $root

# These replace the ones in .cargo\config.toml, so its flag is here too.
$flags = '-C', 'target-feature=+crt-static',
    "--remap-path-prefix=$env:USERPROFILE=~",
    "--remap-path-prefix=$root=undertone"
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
try { cargo build --release --locked } finally { $env:CARGO_ENCODED_RUSTFLAGS = $null }
if ($LASTEXITCODE) { throw 'The build failed.' }

$bytes = [IO.File]::ReadAllBytes("$root\target\release\undertone.exe")
foreach ($encoding in 'iso-8859-1', 'utf-16') {
    $text = [Text.Encoding]::GetEncoding($encoding).GetString($bytes).Replace('/', '\')
    foreach ($folder in $env:USERPROFILE, $root) {
        if ($text.IndexOf($folder, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            throw "The app contains the folder $folder. Do not share it."
        }
    }
}

$inno = "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe" |
    Where-Object { Test-Path $_ } | Select-Object -First 1
if (!$inno) { throw 'Inno Setup 6 is missing.' }
& $inno /Q installer\undertone.iss
if ($LASTEXITCODE) { throw 'The installer failed.' }
Get-ChildItem target\installer | Sort-Object LastWriteTime | Select-Object -Last 1 -ExpandProperty FullName
