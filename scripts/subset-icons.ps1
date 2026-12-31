# Cuts the Phosphor Fill icon font down to the glyphs fn.exe uses.
#
# The code points are read from crates/ferrum-windows/src/ui/glyphs.rs, the
# single source of truth. Run this after changing that table:
#
#   pwsh scripts/subset-icons.ps1
#
# Needs network access (npm registry) and uv (runs fonttools' pyftsubset
# without installing it). The result is committed, so builds need neither.
param([string]$Version = '2.1.2')
$ErrorActionPreference = 'Stop'

$root = Split-Path $PSScriptRoot -Parent
$table = Join-Path $root 'crates\ferrum-windows\src\ui\glyphs.rs'
$assets = Join-Path $root 'crates\ferrum-windows\assets'

$codes = [regex]::Matches((Get-Content $table -Raw), "'\\u\{([0-9a-fA-F]{4,5})\}'") |
    ForEach-Object { "U+$($_.Groups[1].Value.ToUpper())" } | Sort-Object -Unique
if (-not $codes) { throw "no code points found in $table" }
Write-Host "$($codes.Count) glyphs: $($codes -join ',')"

# Download into a fresh folder of its own.
$work = Join-Path ([IO.Path]::GetTempPath()) "ferrum-phosphor-$PID"
New-Item -ItemType Directory $work | Out-Null
try {
    Push-Location $work
    npm pack "@phosphor-icons/web@$Version" --silent | Out-Null
    tar -xzf (Get-ChildItem *.tgz | Select-Object -First 1).Name
    Pop-Location
    $source = Join-Path $work 'package\src\fill\Phosphor-Fill.ttf'

    New-Item -ItemType Directory -Force $assets | Out-Null
    $out = Join-Path $assets 'phosphor-fill-subset.ttf'
    uvx --from fonttools pyftsubset $source "--unicodes=$($codes -join ',')" `
        "--output-file=$out" --layout-features= --no-hinting --name-IDs=0,1,2,3,4,5,6
    if ($LASTEXITCODE -ne 0) { throw "pyftsubset failed ($LASTEXITCODE)" }
    Copy-Item (Join-Path $work 'package\LICENSE') (Join-Path $assets 'PHOSPHOR-LICENSE.txt')
    Write-Host "Wrote $out ($((Get-Item $out).Length) bytes) from @phosphor-icons/web $Version"
} finally {
    Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
}
