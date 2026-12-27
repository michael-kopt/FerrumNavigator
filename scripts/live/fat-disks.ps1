# Makes two small virtual disks, FAT32 and exFAT, for verify-keep.ps1, or
# takes them away with -Remove. Needs an administrator. Both disks are files
# in the test folder and appear as folders there; no drive letters are
# used and no other disk is touched.
param([switch]$Remove)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'guard.ps1')
$root = $TestRoot.TrimEnd('\')
foreach ($fs in 'FAT32', 'exFAT') {
    $file = "$root\disk-$fs.vhdx"; $folder = "$root\disk-$fs"
    if ($Remove) {
        if (Test-Path $file) { "select vdisk file=`"$file`"`ndetach vdisk" | diskpart; Remove-Item $file }
        # Only when empty: never through a disk that is still attached.
        if (Test-Path $folder) { [IO.Directory]::Delete($folder) }
        continue
    }
    if (Test-Path $file) { "select vdisk file=`"$file`"`nattach vdisk" | diskpart; continue }
    New-Item -ItemType Directory $folder -Force | Out-Null
    @"
create vdisk file="$file" maximum=128 type=expandable
select vdisk file="$file"
attach vdisk
create partition primary
format fs=$fs quick label=FERRUMTEST
assign mount="$folder"
"@ | diskpart
    if ($LASTEXITCODE -ne 0) { throw "diskpart failed for $fs" }
    Set-Content "$folder\ferrum-test-disk" 'made by fat-disks.ps1'
}
if (-not $Remove) { 'FAT32', 'exFAT' | ForEach-Object { "$_ ready: $(Test-Path "$root\disk-$_\ferrum-test-disk")" } }
Read-Host 'Done. Press Enter to close'
