# Release build without personal paths inside the exe. Output: dist\MR4 MK2.exe
$ErrorActionPreference = 'Stop'
$flags = @('-C', 'target-feature=+crt-static', "--remap-path-prefix=$PSScriptRoot=app", "--remap-path-prefix=$env:USERPROFILE\.cargo=cargo", "--remap-path-prefix=$env:USERPROFILE=home")
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
Set-Location $PSScriptRoot
cargo build --release
if ($LASTEXITCODE) { exit $LASTEXITCODE }
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target\release\edifier-control.exe 'dist\MR4 MK2.exe' -Force
