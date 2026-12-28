# M3 slice 1: F7 new folder, F8 recycle, Shift+F8 delete permanently.
# Recycling necessarily passes through the Recycle Bin; every item this
# script recycles is restored to the work folder and removed there.
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
$fx = Join-Path $Root 'ops-fixture'
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory $fx -Force | Out-Null
foreach ($n in 'alpha.txt', 'doomed.txt', 'keep.txt', 'one.txt', 'two.txt', 'victim.txt') { Set-Content "$fx\$n" $n -NoNewline }
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-ops-$PID.ini"
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue

function Dialog { $sw = [Diagnostics.Stopwatch]::StartNew()
    do { $d = [W]::FindWindow('#32770', 'Ferrum Navigator'); if ($d -ne [IntPtr]::Zero -and (Visible $d)) { return $d }; Start-Sleep -Milliseconds 100 } while ($sw.ElapsedMilliseconds -lt 3000)
    [IntPtr]::Zero }
function DialogText($d) { [W]::Text([W]::GetDlgItem($d, 0xFFFF)) }
function Answer($d, [int]$id) { [W]::PostMessage([W]::GetDlgItem($d, $id), 0x00F5, 0, 0) | Out-Null; Start-Sleep -Milliseconds 300 }
function PressEnter($d) { [W]::PostMessage($d, 0x100, [IntPtr]0x0D, [IntPtr]1) | Out-Null; [W]::PostMessage($d, 0x101, [IntPtr]0x0D, [IntPtr]0xC0000001) | Out-Null; Start-Sleep -Milliseconds 300 }
function Goto($name) { Key @(0x24); Char $name; Start-Sleep -Milliseconds 150 }
function CursorText { [F]::Item($script:listL, (Focused), 0) }
function WaitFor([scriptblock]$cond) { $sw = [Diagnostics.Stopwatch]::StartNew(); while (-not (& $cond) -and $sw.ElapsedMilliseconds -lt 5000) { Start-Sleep -Milliseconds 100 }; & $cond }
function Folder { [W]::FindWindow('#32770', 'New folder') }
function Name { [W]::GetDlgItem((Folder), 101) }
function OpenFolder { Chord @() 0x76; [void](WaitFor { (Folder) -ne [IntPtr]::Zero }) }
function TypeFolder([string]$name) { [W]::SetText((Name), 0x0C, [IntPtr]::Zero, $name) | Out-Null; Answer (Folder) 1 }
function NewFolder([string]$name) { OpenFolder; TypeFolder $name; Start-Sleep -Milliseconds 200 }
$shell = New-Object -ComObject Shell.Application
function Recycled([string]$name) { @($shell.Namespace(10).Items() | Where-Object { ($_.Name -eq $name -or $_.Name -eq [IO.Path]::GetFileNameWithoutExtension($name)) -and $_.ExtendedProperty('System.Recycle.DeletedFrom') -eq $fx }) }

$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx`"")
$listL = $script:listL

# F7
Goto 'keep'
OpenFolder
Check 'F7 opens a window with the cursor name' ([W]::Text((Name)) -eq 'keep.txt' -and [W]::Text([W]::GetDlgItem((Folder), 100)) -match 'New folder') "text='$([W]::Text((Name)))'"
[W]::SetText((Name), 0x0C, [IntPtr]::Zero, 'made') | Out-Null; Chord @() 0x0D (Folder); Start-Sleep -Milliseconds 200; Wait
Check 'Enter makes the folder' (Test-Path "$fx\made" -PathType Container) 'missing'
Check 'and puts the cursor on it' (WaitFor { (CursorText) -eq 'made' }) "cursor='$(CursorText)'"
Check 'the window is gone' ((Folder) -eq [IntPtr]::Zero) 'still there'
NewFolder 'a\b\c'; Wait
Check 'a nested path makes every level' (Test-Path "$fx\a\b\c" -PathType Container) 'missing'
Check 'with the cursor on the first' (WaitFor { (CursorText) -eq 'a' }) "cursor='$(CursorText)'"
NewFolder 'bad*name'
$d = Dialog
Check 'a bad name is explained' ($d -ne [IntPtr]::Zero -and (DialogText $d) -match "cannot contain '\*'") "text='$(if ($d -ne [IntPtr]::Zero) { DialogText $d })'"
if ($d -ne [IntPtr]::Zero) { PressEnter $d }
Check 'and the window stays open to fix it' ((Folder) -ne [IntPtr]::Zero -and [W]::Text((Name)) -eq 'bad*name') 'closed'
TypeFolder 'made'
$d = Dialog
Check 'an existing name is refused' ($d -ne [IntPtr]::Zero -and (DialogText $d) -match 'already exists') "text='$(if ($d -ne [IntPtr]::Zero) { DialogText $d })'"
if ($d -ne [IntPtr]::Zero) { PressEnter $d }
Chord @() 0x1B (Folder)
Check 'Esc closes the window, nothing made' ((Folder) -eq [IntPtr]::Zero -and @(Get-ChildItem $fx -Directory).Count -eq 2) "dirs=$(@(Get-ChildItem $fx -Directory).Name -join ',')"

# F8
Goto 'victim'
Chord @() 0x77; $d = Dialog
Check 'F8 asks first, naming the file' ($d -ne [IntPtr]::Zero -and (DialogText $d) -match 'Recycle Bin' -and (DialogText $d) -match 'victim.txt') "text='$(if ($d -ne [IntPtr]::Zero) { DialogText $d })'"
if ($d -ne [IntPtr]::Zero) { Answer $d 7 }
Check 'No keeps it' (Test-Path "$fx\victim.txt") 'gone'
Chord @() 0x77; $d = Dialog
if ($d -ne [IntPtr]::Zero) { PressEnter $d }
Check 'Yes (the default) recycles it' (WaitFor { -not (Test-Path "$fx\victim.txt") }) 'still there'
Check 'it is in the Recycle Bin' ((Recycled 'victim.txt').Count -eq 1) "found=$((Recycled 'victim.txt').Count)"
Check 'the panel drops it' (WaitFor { (Count) -eq 8 }) "rows=$(Count)"
Goto 'one'; Key @(0x2D); Key @(0x2D)   # Insert marks and moves down
Chord @() 0x2E; $d = Dialog
Check 'Del with marks names all of them' ($d -ne [IntPtr]::Zero -and (DialogText $d) -match '2 items' -and (DialogText $d) -match 'one.txt' -and (DialogText $d) -match 'two.txt') "text='$(if ($d -ne [IntPtr]::Zero) { DialogText $d })'"
if ($d -ne [IntPtr]::Zero) { PressEnter $d }
Check 'both are recycled' (WaitFor { -not (Test-Path "$fx\one.txt") -and -not (Test-Path "$fx\two.txt") }) 'still there'
Goto 'made'
Chord @() 0x77; $d = Dialog
if ($d -ne [IntPtr]::Zero) { PressEnter $d }
Check 'a folder is recycled too' (WaitFor { -not (Test-Path "$fx\made") }) 'still there'

# Shift+F8
Goto 'doomed'
Chord @(0x10) 0x77; $d = Dialog
Check 'Shift+F8 warns that it cannot be undone' ($d -ne [IntPtr]::Zero -and (DialogText $d) -match 'permanently' -and (DialogText $d) -match 'doomed.txt') "text='$(if ($d -ne [IntPtr]::Zero) { DialogText $d })'"
if ($d -ne [IntPtr]::Zero) { PressEnter $d }
Check 'Enter there means No' (Test-Path "$fx\doomed.txt") 'gone'
Chord @(0x10) 0x77; $d = Dialog
if ($d -ne [IntPtr]::Zero) { Answer $d 6 }
Check 'Yes deletes it' (WaitFor { -not (Test-Path "$fx\doomed.txt") }) 'still there'
Check 'without the Recycle Bin' ((Recycled 'doomed.txt').Count -eq 0) 'found in the bin'

# Many files: the progress is in the status line, and Esc stops it.
foreach ($i in 1..60) { [void][IO.Directory]::CreateDirectory("$fx\crowd\d$i"); foreach ($j in 1..400) { [IO.File]::Create("$fx\crowd\d$i\f$j").Dispose() } }
[void](WaitFor { Goto 'crowd'; (CursorText) -eq 'crowd' })
Chord @(0x10) 0x77; $d = Dialog; if ($d -ne [IntPtr]::Zero) { [void][W]::PostMessage([W]::GetDlgItem($d, 6), 0x00F5, 0, 0) }
$said = ''; $sw = [Diagnostics.Stopwatch]::StartNew()
while ($said -notmatch 'Deleting' -and $sw.ElapsedMilliseconds -lt 20000) { $said = [W]::Text($statusL); Start-Sleep -Milliseconds 5 }
Key @(0x1B); Start-Sleep -Milliseconds 1500
$left = if (Test-Path "$fx\crowd") { [IO.Directory]::GetFiles("$fx\crowd", '*', 'AllDirectories').Count } else { 0 }
Check 'the status line shows how much is deleted' ($said -match 'Deleting.* \d+%') $said
Start-Sleep -Milliseconds 700; $later = if (Test-Path "$fx\crowd") { [IO.Directory]::GetFiles("$fx\crowd", '*', 'AllDirectories').Count } else { 0 }
$d = [W]::FindWindow('#32770', 'Ferrum Navigator'); Check 'without a message' ($d -eq [IntPtr]::Zero -or -not (Visible $d)) "$(DialogText $d)"
Check 'Esc stops it' ($left -gt 0 -and $left -eq $later) "left $left, then $later"
Check 'and the status line is back' ([W]::Text($statusL) -notmatch 'Deleting') ([W]::Text($statusL))

Key @(0x24); Chord @() 0x77
$d = [W]::FindWindow('#32770', 'Ferrum Navigator')
Check 'F8 on ".." does nothing' ($d -eq [IntPtr]::Zero -or -not (Visible $d)) "a dialog opened: $(DialogText $d)"
Check 'the app is still responsive' ($p.Responding -and -not $p.HasExited) 'not responding'
} finally {
    if ($p -and -not $p.HasExited) { $p.Kill() }
    # Put back what went to the bin, then remove it from the work folder.
    foreach ($name in 'victim.txt', 'one.txt', 'two.txt', 'made') {
        foreach ($item in (Recycled $name)) { $item.InvokeVerb('undelete') }
    }
    Start-Sleep -Milliseconds 500
}
$ErrorActionPreference = 'Continue'
Check 'every recycled test item was restored from the bin' ((@('victim.txt', 'one.txt', 'two.txt', 'made') | ForEach-Object { (Recycled $_).Count } | Measure-Object -Sum).Sum -eq 0) 'left in the bin'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
Write-Host "$failures failure(s)"
exit $failures
