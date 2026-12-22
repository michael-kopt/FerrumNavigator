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

    # So do the licenses of the Rust libraries in it.
    $packages = (cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc | ConvertFrom-Json).packages
    $used = cargo tree --locked -p ferrum-windows --edges normal --target x86_64-pc-windows-msvc --prefix none --format '{p}' |
        ForEach-Object { ($_ -split ' ')[0, 1] -join ' ' } | Sort-Object -Unique
    $text = foreach ($package in $packages | Where-Object { $_.source -and "$($_.name) v$($_.version)" -in $used } | Sort-Object name) {
        "===== $($package.name) $($package.version) - $($package.license)"
        $files = Get-ChildItem (Split-Path $package.manifest_path) -File | Where-Object Name -match '^(LICEN[CS]E|COPYING|NOTICE|UNLICENSE)'
        if (-not $files) { "(No license file in the package; see $($package.repository))" }
        foreach ($file in $files) { "--- $($file.Name)"; Get-Content $file.FullName -Raw }
    }
    $text | Set-Content (Join-Path $dist 'THIRD-PARTY-RUST.txt') -Encoding utf8

    $hash = (Get-FileHash $exe -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  fn.exe" | Set-Content (Join-Path $dist 'SHA256SUMS') -Encoding ascii
    Write-Host "Staged $exe"
}
finally {
    Pop-Location
}
