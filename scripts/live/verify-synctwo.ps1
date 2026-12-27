# M7: two-way synchronization that remembers the last one. Run with pwsh -STA.
# Deleted items pass through the Recycle Bin and are restored at the end.
param([string]$Exe, [string]$Root, [string]$Shots)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'synctwo-fixture'; $dirL = "$fx\left"; $dirR = "$fx\right"
. (Join-Path $PSScriptRoot 'common-sync.ps1')
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-synctwo-$PID.ini"
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
Clean-Memory
foreach ($n in 'a', 'b', 'c') { Put "$dirL\$n.txt" "left $n" }
foreach ($n in 'd', 'e', 'f') { Put "$dirR\$n.txt" "right $n" }
Put "$dirL\dir\deep\x.txt" 'x'; Put "$dirR\dir\y.txt" 'y'
Put "$dirL\old.txt" 'old'; Put "$dirR\old.txt" 'newer' 60
function Open-Sync { Chord @(0x11, 0x10) 0x53; if (-not (WaitFor { (SW) -ne [IntPtr]::Zero })) { throw 'no window' }; Hide-Same }
function Compare-Now { Cmd 1; [void](Done-Scan); Start-Sleep -Milliseconds 200; Lines }
function Records { @(Get-ChildItem "$TestWork\sync" -Filter '*.sync' -ErrorAction SilentlyContinue).Count }
function Go { Cmd 121; $script:asked = Ask; Answer $YES; WaitFor { (SStatus) -match '^Synchronized\.' } 20000 }

$ErrorActionPreference = 'Stop'
try {
Launch @("`"$dirL`"", "`"$dirR`""); Open-Sync
$lines = Compare-Now
Check 'the first time nothing counts as deleted, and it says so' ((SStatus) -match 'First time' -and -not ($lines -match 'Delete|Conflict') -and (Enabled 121)) "status='$(SStatus)' lines=$($lines -join ', ')"
Check 'comparing alone remembers nothing' ((Records) -eq 0) 'a record'
Check 'both sides get what they miss' ((Go) -and (Differ).Count -eq 0 -and (Read-Text "$dirL\old.txt") -eq 'newer') "status='$(SStatus)' differ=$((Differ) -join ', ')"
Check 'that is remembered' (WaitFor { (Records) -eq 1 }) "records=$(Records)"

# Changes on both sides while the program is closed
Cmd 2; Quit
Put "$dirL\a.txt" 'changed left' 100; Put "$dirR\d.txt" 'changed right' -500
Remove-Item "$dirL\b.txt"; Remove-Item "$dirR\dir" -Recurse; Put "$dirL\new.txt" 'new'
Put "$dirL\c.txt" 'mine' 100; Put "$dirR\c.txt" 'theirs' 200
Remove-Item "$dirL\e.txt"; Put "$dirR\e.txt" 'still in use' 100
Launch @("`"$dirR`"", "`"$dirL`""); Open-Sync   # sides exchanged
$lines = Compare-Now
$want = 'a.txt: Copy left', 'd.txt: Copy right', 'b.txt: Delete left', 'new.txt: Copy left', 'dir: Delete right', 'dir\deep\x.txt: Delete right', 'c.txt: Conflict', 'e.txt: Conflict'
Check 'after a restart, with the sides exchanged, it knows what happened' (Has $lines $want) "lines=$($lines -join ', ')"
SyncShot 'two-way-early'; Start-Sleep -Milliseconds 600; Write-Host "INFO bar='$(SStatus)'"; SyncShot 'two-way'
Check 'it goes through' (Go) "status='$(SStatus)'"
Check 'the question counts deletions on each side' ($asked -match 'from the right to the Recycle Bin: 4 items' -and $asked -match 'from the left to the Recycle Bin: 1 item' -and $asked -match '2 of them in conflict') "asked='$asked'"
$rest = Differ
Check 'hashes agree but for the conflicts' (-not (Compare-Object $rest @('c.txt', 'e.txt'))) "differ=$($rest -join ', ')"
Check 'the conflicts were left alone' ((Read-Text "$dirL\c.txt") -eq 'mine' -and (Read-Text "$dirR\c.txt") -eq 'theirs' -and (Read-Text "$dirR\e.txt") -eq 'still in use') 'changed'
$bin = @(Recycled | ForEach-Object Name)
Check 'deletions went to the Recycle Bin, the folder in one piece' ($bin.Count -eq 2 -and $bin -contains 'dir') "bin=$($bin -join ', ')"
$lines = Compare-Now
Check 'and stay conflicts the next time' (Has $lines @('c.txt: Conflict', 'e.txt: Conflict')) "lines=$($lines -join ', ')"
Select-Row 'c.txt'; Cmd 123; Select-Row 'e.txt'; Cmd 122
Check 'the user can decide them' ((Go) -and (Differ).Count -eq 0 -and (Read-Text "$dirR\c.txt") -eq 'mine') "status='$(SStatus)' differ=$((Differ) -join ', ')"

# A side that is suddenly empty, as with another disk
Rename-Item $dirL 'aside'; [void][IO.Directory]::CreateDirectory($dirL)
$lines = Compare-Now
Check 'an empty side deletes nothing' (@($lines | Where-Object { $_ -notmatch 'Conflict$' }).Count -eq 0 -and -not (Enabled 121)) "lines=$($lines -join ', ')"
Remove-Item $dirL; Rename-Item "$fx\aside" 'left'
Check 'and all is well when it is back' ((Compare-Now).Count -eq 0) "lines=$((Lines) -join ', ')"
Cmd 2; Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally {
    if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }
    foreach ($item in Recycled) { $item.InvokeVerb('undelete') }
    [void](WaitFor { @(Recycled).Count -eq 0 } 10000)
}
$ErrorActionPreference = 'Continue'
Check 'every recycled test item was restored from the bin' (@(Recycled).Count -eq 0) 'left in the bin'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
Clean-Memory
if ((Test-Path "$TestWork\jobs") -and -not (Get-ChildItem "$TestWork\jobs")) { Remove-Item "$TestWork\jobs" }
Write-Host "$failures failure(s)"
exit $failures
