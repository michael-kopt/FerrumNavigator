# Copy fidelity in the real window: the options for permissions, sparse and
# compressed files and hard links; and FAT32 and exFAT, when fat-disks.ps1
# has made the two test disks.
param([string]$Exe, [string]$Root, [string]$Shots)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'keep-fixture'
if (Test-Path $fx) { Remove-Item $fx -Recurse -Force }
$L = "$fx\left"; $R = "$fx\right"
New-Item -ItemType Directory "$L\tree\packed", $R -Force | Out-Null
$then = [datetime]'2021-03-04T05:06:08'
Set-Content "$L\tree\own.txt" 'own' -NoNewline
icacls "$L\tree\own.txt" /grant '*S-1-5-32-546:(R)' | Out-Null
compact /c "$L\tree\packed" | Out-Null; Set-Content "$L\tree\packed\text.txt" ('compress me ' * 9000) -NoNewline
Set-Content "$L\tree\holes.bin" 'start' -NoNewline; fsutil sparse setflag "$L\tree\holes.bin"
$f = [IO.File]::OpenWrite("$L\tree\holes.bin"); $f.SetLength(32MB); $f.Dispose()
Set-Content "$L\tree\one.txt" 'one' -NoNewline; New-Item -ItemType HardLink "$L\tree\two.txt" -Target "$L\tree\one.txt" | Out-Null
Set-Content "$L\plain.txt" 'plain' -NoNewline; Set-Content "$L\noted.txt" 'noted' -NoNewline; Set-Content "$L\noted.txt" 'more' -Stream extra -NoNewline
Set-Content "$L\private.txt" 'private' -NoNewline; icacls "$L\private.txt" /inheritance:d /grant '*S-1-5-32-546:(R)' | Out-Null
New-Item -ItemType Directory "$L\dated" | Out-Null; Set-Content "$L\dated\in.txt" 'in' -NoNewline
foreach ($i in 'plain.txt', 'noted.txt', 'dated\in.txt', 'dated') { (Get-Item "$L\$i").LastWriteTime = $then; (Get-Item "$L\$i").CreationTime = $then.AddDays(-1) }
(Get-Item "$L\plain.txt").Attributes = 'ReadOnly, Hidden'; (Get-Item "$L\dated").Attributes = 'Directory, Hidden, NotContentIndexed'
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-keep-$PID.ini"
function Guests([string]$p) { @((Get-Acl $p).Access | Where-Object { -not $_.IsInherited -and $_.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value -eq 'S-1-5-32-546' }).Count }
function Is([string]$p, [string]$flag) { ([IO.File]::GetAttributes($p) -band [IO.FileAttributes]$flag) -ne 0 }
function To([string]$path, [int[]]$boxes = @()) { [W]::SetText((C 101), 0x0C, [IntPtr]::Zero, $path) | Out-Null; if ((@($boxes) -ge 106).Count -and -not (Shown 106)) { Click 157 }; foreach ($b in $boxes) { Click $b }; Start-Sleep -Milliseconds 150; Shot "options"; Click 1 }
function EndReport { if (WaitFor { Shown 122 } 8000) { $t = [W]::Text((C 122)); Click 1; [void](Closed); $t } else { '' } }
function Near([datetime]$a, [datetime]$b) { [Math]::Abs(($a - $b).TotalSeconds) -le 2 }

$ErrorActionPreference = 'Stop'
try {
Launch @("`"$L`"", "`"$R`""); $listL = $script:listL; $main = $script:main
New-Item -ItemType Directory "$R\off", "$R\on" | Out-Null
Open 'tree' 0x74; To "$R\off\"; [void](Closed)
$t = "$R\off\tree"
Check 'without options: permissions of the new folder' ((Test-Path "$t\two.txt") -and (Guests "$t\own.txt") -eq 0) 'kept'
Check 'without options: ordinary, separate files' (-not (Is "$t\holes.bin" SparseFile) -and -not (Is "$t\packed\text.txt" Compressed) -and @(fsutil hardlink list "$t\one.txt").Count -eq 1) 'kept'
Open 'tree' 0x74; To "$R\on\" @(105, 106, 107); [void](Closed)
$t = "$R\on\tree"
Check 'with them: permissions are kept' ((Guests "$t\own.txt") -eq 1) 'lost'
Check 'sparse and compressed files stay so' ((Is "$t\holes.bin" SparseFile) -and (Is "$t\packed\text.txt" Compressed) -and (Is "$t\packed" Compressed)) 'ordinary'
Check 'hard links stay together' (@(fsutil hardlink list "$t\one.txt").Count -eq 2) 'separate'
$same = $true; foreach ($f in Get-ChildItem "$L\tree" -Recurse -File) { $same = $same -and (Get-FileHash $f.FullName).Hash -eq (Get-FileHash $f.FullName.Replace("$L\tree", $t)).Hash }
Check 'and all contents match' $same 'differ'

foreach ($fs in 'FAT32', 'exFAT') {
    $disk = "${TestRoot}disk-$fs"
    if (-not (Test-Path "$disk\ferrum-test-disk")) { Write-Host "SKIP $fs`: no test disk (see fat-disks.ps1)"; continue }
    $to = "$disk\to"; if (Test-Path $to) { Remove-Item $to -Recurse -Force }; New-Item -ItemType Directory $to | Out-Null
    Open 'plain' 0x74; To "$to\"; [void](Closed); $i = Get-Item "$to\plain.txt" -Force
    Check "$fs`: a plain file copies without a report" ((Read-Text $i.FullName) -eq 'plain') 'missing'
    Check "$fs`: with times and attributes" ((Near $i.LastWriteTime $then) -and (Near $i.CreationTime $then.AddDays(-1)) -and (Is $i.FullName ReadOnly) -and (Is $i.FullName Hidden)) "$($i.LastWriteTime) $($i.CreationTime) $($i.Attributes)"
    Open 'dated' 0x74; To "$to\"; [void](Closed 5000); $i = Get-Item "$to\dated" -Force
    Check "$fs`: a folder too" ((Win) -eq [IntPtr]::Zero -and (Near $i.LastWriteTime $then) -and (Is $i.FullName Hidden) -and (Test-Path "$to\dated\in.txt")) "$($i.LastWriteTime) $($i.Attributes) report='$(if (Shown 122) { [W]::Text((C 122)) })'"
    if ((Win) -ne [IntPtr]::Zero) { Click 1; [void](Closed) }
    Open 'noted' 0x75; To "$to\"; $r = EndReport
    Check "$fs`: a lost stream is named and the source stays" ($r -match 'data stream :extra' -and (Test-Path "$L\noted.txt") -and (Read-Text "$to\noted.txt") -eq 'noted') "report='$r'"
    Open 'private' 0x75; To "$to\" @(105); $r = EndReport
    Check "$fs`: so are lost permissions" ($r -match 'permissions' -and (Test-Path "$L\private.txt")) "report='$r'"
    Open 'tree' 0x74; To "$to\" @(106, 107); $r = EndReport
    Check "$fs`: and holes, compression and hard links" ($r -match 'sparse' -and $r -match 'compression' -and $r -match 'hard link' -and (Read-Text "$to\tree\two.txt") -eq 'one') "report='$r'"
    Check "$fs`: contents match" ((Get-FileHash "$to\tree\holes.bin").Hash -eq (Get-FileHash "$L\tree\holes.bin").Hash -and (Temps) -eq 0 -and @(Get-ChildItem $to -Recurse -Force -Filter '~fn-*').Count -eq 0) 'differ'
    Remove-Item $to -Recurse -Force
}
Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
if ((Test-Path "$TestWork\jobs") -and -not (Get-ChildItem "$TestWork\jobs")) { Remove-Item "$TestWork\jobs" }
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
Write-Host "$failures failure(s)"
exit $failures
