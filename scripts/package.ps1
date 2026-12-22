# Builds the release binary and stages it as dist\fn.exe.
# Usage: .\scripts\package.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    cargo build --release --locked -p ferrum-windows --target x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }

    $dist = Join-Path $root 'dist'
    New-Item -ItemType Directory -Force $dist | Out-Null
    $exe = Join-Path $dist 'fn.exe'
    Copy-Item 'target\x86_64-pc-windows-msvc\release\ferrum-windows.exe' $exe -Force
    Copy-Item 'LICENSE-MIT', 'LICENSE-APACHE' $dist -Force -ErrorAction SilentlyContinue
    # The icon font embedded in fn.exe is MIT-licensed; its notice ships too.
    Copy-Item 'crates\ferrum-windows\assets\PHOSPHOR-LICENSE.txt' (Join-Path $dist 'THIRD-PARTY-PHOSPHOR.txt') -Force

    $hash = (Get-FileHash $exe -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  fn.exe" | Set-Content (Join-Path $dist 'SHA256SUMS') -Encoding ascii
    Write-Host "Staged $exe"
}
finally {
    Pop-Location
}
