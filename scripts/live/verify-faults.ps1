# M3 exit check: real faults during copies, moves and deletes.
# Everything stays in the test folder. The "network share" is the same
# folder through \\localhost; the "drive that vanishes" is a temporary
# SUBST letter; the full disk and the full bin come from one sparse file
# that is larger than the drive but occupies nothing.
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type @"
using System; using System.Collections.Generic; using System.Runtime.InteropServices; using System.Text;
public static class E {
    delegate bool Each(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumWindows(Each e, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    // Visible windows of a process other than its main window.
    public static IntPtr Other(uint pid, IntPtr main) { IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); if (p == pid && h != main && IsWindowVisible(h)) { found = h; return false; } return true; }, IntPtr.Zero); return found; }
}
"@
$fx = Join-Path $Root 'fault-fixture'
if (Test-Path $fx) { icacls $fx /reset /T /C /Q | Out-Null; Remove-Item $fx -Recurse -Force }
$L = "$fx\left"; $R = "$fx\right"; $gone = "$fx\gone"
$share = To-Share $R
$shareL = To-Share $L
New-Item -ItemType Directory "$L\tree\sub", "$L\work", "$R\closed", $gone -Force | Out-Null
foreach ($n in 'denied.txt', 'edited.txt', 'pinned.txt', 'small.txt') { Set-Content "$L\$n" "left $n" -NoNewline }
Set-Content "$R\edited.txt" 'old' -NoNewline
Set-Content "$L\tree\sub\deep.txt" 'deep' -NoNewline; Set-Content "$L\tree\sub\deep.txt" 'more' -Stream extra -NoNewline
$then = [datetime]'2020-02-03T04:05:06'
(Get-Item "$L\tree\sub\deep.txt").LastWriteTime = $then; (Get-Item "$L\tree\sub\deep.txt").CreationTime = $then.AddDays(-1); (Get-Item "$L\tree\sub\deep.txt").IsReadOnly = $true
(Get-Item "$L\tree\sub").LastWriteTime = $then
$big = [IO.File]::Create("$L\big.bin"); $block = New-Object byte[] (16MB); (New-Object Random 2).NextBytes($block)
for ($i = 0; $i -lt 128; $i++) { $big.Write($block, 0, $block.Length) }; $big.Dispose()
$bigHash = (Get-FileHash "$L\big.bin").Hash
[IO.File]::Create("$L\vast.bin").Dispose(); fsutil sparse setflag "$L\vast.bin" | Out-Null
$f = [IO.File]::OpenWrite("$L\vast.bin"); $f.SetLength(700GB); $f.Dispose()
$ini = Join-Path $TestWork "ferrum-faults-$PID.ini"; $env:FERRUM_SETTINGS = $ini
$jobs = Join-Path $TestWork 'jobs'
function Free { (New-Object IO.DriveInfo $TestRoot.Substring(0, 1)).AvailableFreeSpace }
function To([string]$path) { [W]::SetText((C 101), 0x0C, [IntPtr]::Zero, $path) | Out-Null; Click 1 }
function Question([int]$ms = 8000) { [void](WaitFor { (Shown 130) -or (Shown 122) } $ms); if (Shown 130) { [W]::Text((C 100)) } else { '' } }
function EndReport { if (WaitFor { Shown 122 }) { $t = [W]::Text((C 122)); Click 1; [void](Closed); $t } else { '' } }
function Journals { @(Get-ChildItem $jobs -Filter *.job -ErrorAction Ignore).Count }
function ShellAsks { [void](WaitFor { [E]::Other($p.Id, $script:main) -ne [IntPtr]::Zero } 8000); [E]::Other($p.Id, $script:main) }
$shell = New-Object -ComObject Shell.Application
function InBin([string]$name) { @($shell.Namespace(10).Items() | Where-Object { $_.Name -like "$name*" -and $_.ExtendedProperty('System.Recycle.DeletedFrom') -like '*fault-fixture*' }).Count }
$letter = @('W', 'V', 'R', 'Q', 'P') | Where-Object { -not (Test-Path "$($_):\") -and @(@(subst) -match "^$($_):").Count -eq 0 } | Select-Object -First 1
$mapped = $false

$ErrorActionPreference = 'Stop'
try {
Launch @("`"$L`"", "`"$R`"")
$listL = $script:listL; $main = $script:main

# Access denied
icacls "$L\denied.txt" /deny "$($env:USERNAME):(R)" | Out-Null
Open 'denied' 0x74; To "$R\"
$q = Question
Check 'an unreadable file stops with a question' ($q -match 'denied') "text='$q'"
Click 131; $t = EndReport
Check 'and is reported when skipped' ($t -match 'denied.txt') "report='$t'"
icacls "$L\denied.txt" /remove:d $env:USERNAME | Out-Null
icacls "$R\closed" /deny "$($env:USERNAME):(WD,AD)" | Out-Null
Open 'small' 0x75; To "$share\closed\"
$q = Question
Check 'a folder that takes no files stops a move' ($q -match 'denied') "text='$q'"
Click 131; [void](EndReport)
Check 'and the source stays' ((Read-Text "$L\small.txt") -eq 'left small.txt') 'lost'
icacls "$R\closed" /remove:d $env:USERNAME | Out-Null

# The target changes after "overwrite" was chosen
Open 'edited' 0x74; To "$R\"; [void](WaitFor { Shown 104 }); Click 110
Set-Content "$R\edited.txt" 'edited meanwhile' -NoNewline; Click 1
$q = Question
Check 'a target changed after approval is not replaced' ($q -match 'changed after you approved' -and (Read-Text "$R\edited.txt") -eq 'edited meanwhile') "text='$q'"
Click 131; [void](EndReport)

# A move to a share, copied and verified, with nothing lost
Open 'tree' 0x75; To "$share\"
Check 'a move to a share completes' ((Closed) -and (WaitFor { -not (Test-Path "$L\tree") })) 'source still there'
$d = Get-Item "$R\tree\sub\deep.txt"
Check 'with contents and stream' ((Read-Text $d.FullName) -eq 'deep' -and (Get-Content $d.FullName -Stream extra) -eq 'more') 'differs'
Check 'with times and attributes' ($d.LastWriteTime -eq $then -and $d.CreationTime -eq $then.AddDays(-1) -and $d.IsReadOnly -and (Get-Item "$R\tree\sub").LastWriteTime -eq $then) "file=$($d.LastWriteTime) made=$($d.CreationTime) ro=$($d.IsReadOnly) folder=$((Get-Item "$R\tree\sub").LastWriteTime)"
$pin = [IO.File]::Open("$L\pinned.txt", 'Open', 'Read', 'Read')
Open 'pinned' 0x75; To "$share\"; $t = EndReport; $pin.Dispose()
Check 'a source that cannot be deleted is reported' ($t -match 'original is still there' -and (Test-Path "$L\pinned.txt") -and (Read-Text "$R\pinned.txt") -eq 'left pinned.txt') "report='$t'"

# Disk full. If the space ever started to go, the app is stopped at once.
$free = Free
Open 'vast' 0x74; To "$R\"
$sw = [Diagnostics.Stopwatch]::StartNew()
while (-not (Shown 130) -and $sw.ElapsedMilliseconds -lt 8000) { if ((Free) -lt $free - 3GB) { $p.Kill(); throw 'the disk was filling up: stopped' }; Start-Sleep -Milliseconds 20 }
$q = [W]::Text((C 100))
Check 'a full disk stops with a question' ((Shown 130) -and $q -match 'space') "text='$q'"
Click 131; [void](EndReport)
Check 'and leaves nothing behind' ((Temps) -eq 0 -and -not (Test-Path "$R\vast.bin") -and [Math]::Abs((Free) - $free) -lt 1GB) "temps=$(Temps)"

# A drive that vanishes during a move
if (-not $letter) { throw 'no free drive letter' }
subst "$($letter):" (To-Share $gone); $mapped = $true
Open 'big' 0x75; To "$($letter):\"
$seen = WaitFor { Shown 120 } 5000
subst "$($letter):" /D; $mapped = $false
$q = Question 60000
Check 'a drive that vanishes stops the move' ($seen -and $q -ne '') "progress=$seen text='$q'"
if (Shown 130) { Click 2 }; $t = EndReport
Check 'the source is whole' ((Get-FileHash "$L\big.bin").Hash -eq $bigHash) 'changed or lost'
Check 'what was left on the drive is named' ((Temps) -eq 0 -or $t -match '~fn-') "temps=$(Temps) report='$t'"
Get-ChildItem $gone -Force | ForEach-Object { Remove-Item $_.FullName -Force }

# The program is killed during a move
Open 'big' 0x75; To "$share\"
$seen = WaitFor { Shown 120 } 5000
$p.Kill(); $p.WaitForExit()
Check 'a killed move leaves its record and a partial copy' ($seen -and (Journals) -eq 1 -and (Temps) -eq 1) "progress=$seen records=$(Journals) temps=$(Temps)"
Check 'the source is whole after it' ((Get-FileHash "$L\big.bin").Hash -eq $bigHash) 'changed or lost'
Launch @("`"$L`"", "`"$R`""); $listL = $script:listL; $main = $script:main
$d = Dialog; $t = if ($d -ne [IntPtr]::Zero) { [W]::Text([W]::GetDlgItem($d, 0xFFFF)) } else { '' }
Check 'the next start explains it' ($t -match 'Moving was interrupted' -and $t -match 'big.bin' -and $t -match 'original is still there' -and $t -match '~fn-') "text='$t'"
Check 'nothing is done before the answer' ((Temps) -eq 1 -and -not (Test-Path "$R\big.bin")) "temps=$(Temps)"
if ($d -ne [IntPtr]::Zero) { [W]::PostMessage([W]::GetDlgItem($d, 6), 0x00F5, 0, 0) | Out-Null }
Check 'Yes deletes the partial copy and the record' (WaitFor { (Temps) -eq 0 -and (Journals) -eq 0 }) "temps=$(Temps) records=$(Journals)"
Check 'and nothing is repeated' (-not (Test-Path "$R\big.bin") -and (Test-Path "$L\big.bin")) 'moved'

# Recycling what the bin cannot take. The answer is always no.
function RecycleStops([string]$name, [string]$file, [string]$why) {
    Goto $name; Chord @() 0x77; $d = Dialog
    if ($d -ne [IntPtr]::Zero) { [W]::PostMessage([W]::GetDlgItem($d, 6), 0x00F5, 0, 0) | Out-Null; [void](WaitFor { -not (Visible $d) }) }
    $ask = ShellAsks
    Check "$why stops for a decision" ($ask -ne [IntPtr]::Zero -and (Test-Path $file)) "window=$ask file=$(Test-Path $file)"
    Write-Host "     the shell asks: '$([V]::Title($ask))'"
    if ($ask -ne [IntPtr]::Zero) { [W]::PostMessage($ask, 0x10, 0, 0) | Out-Null }
    [void](WaitFor { [E]::Other($p.Id, $script:main) -eq [IntPtr]::Zero }); Start-Sleep -Milliseconds 300
    Check 'and declining keeps the file' ((Test-Path $file) -and (InBin $name) -eq 0) "file=$(Test-Path $file) bin=$(InBin $name)"
}
RecycleStops 'vast' "$L\vast.bin" 'a file too big for the bin'
Quit
Launch @("`"$shareL`"", "`"$R`""); $listL = $script:listL; $main = $script:main
RecycleStops 'small' "$L\small.txt" 'a file on a network share'
Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally {
    if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }
    if ($mapped) { subst "$($letter):" /D }
    icacls $fx /reset /T /C /Q | Out-Null
}
$ErrorActionPreference = 'Continue'
Remove-Item "$($ini -replace '\.ini$')*" -ErrorAction SilentlyContinue
if ((Journals) -eq 0) { Remove-Item $jobs -Force -Recurse -ErrorAction SilentlyContinue }
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
Write-Host "$failures failure(s)"
exit $failures
