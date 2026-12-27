# M7: archives in the comparison of panels and of folder trees. Run with pwsh -STA.
param([string]$Exe, [string]$Root, [string]$Shots, [string]$WinRar = '')
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing, System.IO.Compression.FileSystem
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'syncarchive-fixture'; $dirL = "$fx\left"; $dirR = "$fx\right"
. (Join-Path $PSScriptRoot 'common-sync.ps1')
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-syncarchive-$PID.ini"
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
Clean-Memory
$tar = "$env:SystemRoot\System32\tar.exe"
Put "$dirL\docs\same.txt" 'same'; Put "$dirL\docs\sly.txt" 'abc'; Put "$dirL\docs\deep\old.txt" 'old'
Put "$dirL\packed.txt" 'only in the archive'; Put "$dirL\top.txt" 'top'
foreach ($i in 1..2000) { Put "$dirL\many\f$i.txt" "file $i" }
[void][IO.Directory]::CreateDirectory($dirR)
[IO.Compression.ZipFile]::CreateFromDirectory($dirL, "$dirR\a.zip")
$names = 'docs', 'many', 'packed.txt', 'top.txt'
& $tar -a -cf "$dirR\a.tar" -C $dirL @names; & $tar -a -cf "$dirR\a.tar.gz" -C $dirL @names
& $tar -a --format 7zip -cf "$dirR\a.7z" -C $dirL @names
$kinds = @('zip', 'tar', 'tar.gz', '7z')
$rar = Join-Path $WinRar 'Rar.exe'
if (Test-Path $rar) { Push-Location $dirL; & $rar a -r -idq "$dirR\a.rar" @names; Pop-Location; $kinds += 'rar' } else { Write-Host 'INFO no WinRAR, RAR not checked' }
[IO.File]::WriteAllText("$dirR\bad.zip", 'nothing')
# The folder after packing: one missing, one new, one newer, one changed in secret
Remove-Item "$dirL\packed.txt"; Put "$dirL\added.txt" 'added'; Put "$dirL\docs\deep\old.txt" 'newer' 90; Put "$dirL\docs\sly.txt" 'abd'
$big = [byte[]]::new(400MB); [void][IO.Directory]::CreateDirectory("$fx\big"); [IO.File]::WriteAllBytes("$fx\big\big.bin", $big); $big = $null
& $tar -a -cf "$dirR\big.tar.gz" -C "$fx\big" big.bin
function Prints { (Get-ChildItem $dirL, $dirR -Recurse -File | ForEach-Object { "$($_.FullName)|$($_.LastWriteTimeUtc.Ticks)|$((Get-FileHash $_.FullName).Hash)" }) -join "`n" }
$before = Prints
function Later([int]$a) { [W]::PostMessage($script:main, 0x111, [IntPtr](3000 + $a), [IntPtr]::Zero) | Out-Null }
function Say { $d = Dialog; if ($d -eq [IntPtr]::Zero) { return '' }; $text = [W]::Text([W]::GetDlgItem($d, 0xFFFF)); [W]::PostMessage($d, 0x111, [IntPtr]2, [IntPtr]::Zero) | Out-Null; [void](WaitFor { -not [W]::IsWindowVisible($d) }); $text }
function Marked($list) { $row = -1; $names = @(); while (($row = [int][W]::SendMessage($list, 0x100C, [IntPtr]$row, [IntPtr]2)) -ge 0) { $names += [F]::Item($list, $row, 0) }; ($names | Sort-Object) -join ' ' }
function Reasons { if ((Rows2) -gt 0) { @(0..((Rows2) - 1) | ForEach-Object { $n = [F]::Item((At 130), $_, 0); if (-not $n) { $n = [F]::Item((At 130), $_, 6) }; ("${n}: $([F]::Item((At 130), $_, 7))" -replace '[^\x20-\x7E]', '' -replace '\s+', ' ').Trim() }) } }
function Compare-Now { $script:sw = [Diagnostics.Stopwatch]::StartNew(); Cmd 1; [void](WaitFor { (SStatus) -match 'never changed|Proposed|Nothing was' } 20000); $script:took = $sw.ElapsedMilliseconds; Start-Sleep -Milliseconds 100; Reasons }
function Viewer { [V]::FindWindowW('FerrumViewer', [IntPtr]::Zero) }
function CloseViewer { $v = Viewer; if ($v -ne [IntPtr]::Zero) { [W]::SendMessage($v, 0x100, [IntPtr]0x1B, [IntPtr]1) | Out-Null; [void](WaitFor { (Viewer) -eq [IntPtr]::Zero }) } }
$CONTENTS = 41

$ErrorActionPreference = 'Stop'
try {
# The panels
Launch @("`"$dirL\docs`"", "`"$dirR\a.zip\docs`""); $listR = Ctl 1 1
Later $CONTENTS; $text = Say; $ml = Marked $listL; $mr = Marked $listR
Check 'Ctrl+F2 compares contents with an archive' ($ml -eq 'sly' -and $mr -eq 'sly' -and $text -match '1 file the same by contents') "left='$ml' right='$mr' text='$text'"
Quit

# The trees
Launch @("`"$dirL`"", "`"$dirR\a.zip`""); Chord @(0x11, 0x10) 0x53; [void](WaitFor { (SW) -ne [IntPtr]::Zero }); Hide-Same
Check 'the window takes the archive from the panel' ([W]::Text((At 102)) -eq "$dirR\a.zip") "right='$([W]::Text((At 102)))'"
$quick = 'added.txt: Only on the left', 'packed.txt: Only on the right', 'docs\deep\old.txt: Newer on the left'
$full = $quick + 'docs\sly.txt: Different, neither is newer'
$lines = Compare-Now
Check 'a folder is compared with a ZIP' ((Has $lines $quick) -and $lines.Count -eq 3) "lines=$($lines -join ', ')"
Check 'the status says that it only compares' ((SStatus) -match '^Archives are only compared, never changed: 1 only on the left, 1 only on the right, 1 newer on the left, 2.?003 the same\.') "status='$(SStatus)'"
Check 'nothing can be done' (-not (@(121, 122, 123, 124, 125, 126, 106) | Where-Object { Enabled $_ }) -and (Enabled 1)) 'a button is enabled'
Select-Row 'added.txt'; Key @(0x2E) (At 130); Cmd 121; Start-Sleep -Milliseconds 300
Check 'Del and Synchronize do nothing' ([W]::FindWindow('#32770', 'Synchronize folders') -eq [IntPtr]::Zero -and -not ((Lines) -match 'Delete')) "lines=$((Lines) -join ', ')"
[void](Compare-Now); Start-Sleep -Milliseconds 600; SyncShot 'archive'
Tick 105 $true
foreach ($kind in $kinds) {
    SetF 102 "$dirR\a.$kind"; $lines = Compare-Now
    Check "by contents: $kind" ((Has $lines $full) -and $lines.Count -eq 4 -and (SStatus) -match '2.?002 the same') "lines=$($lines -join ', ') status='$(SStatus)'"
    Write-Host "INFO $kind $took ms"
}
SetF 101 "$dirR\a.7z"; SetF 102 "$dirR\a.tar.gz"; $lines = Compare-Now
Check 'two archives of different kinds' ((Rows2) -eq 0 -and (SStatus) -match 'no differences, 2.?005 the same') "lines=$($lines -join ', ') status='$(SStatus)'"
SetF 101 "$dirL\docs"; SetF 102 "$dirR\a.zip\docs"; $lines = Compare-Now
Check 'a folder in an archive' ((Has $lines @('sly.txt: Different, neither is newer', 'deep\old.txt: Newer on the left')) -and $lines.Count -eq 2) "lines=$($lines -join ', ')"
Select-Row 'deep\old.txt'; Chord @(0x10) 0x72 (SW)
Check 'Shift+F3 views the file in the archive' ((WaitFor { (Viewer) -ne [IntPtr]::Zero }) -and [V]::Title((Viewer)) -like '*a.zip\docs\deep\old.txt - Viewer') "title='$([V]::Title((Viewer)))'"
CloseViewer
SetF 102 "$dirR\bad.zip"; Cmd 1; $text = Ask; Answer 2
Check 'a damaged archive says so' ($text -match 'cannot be read' -and (SStatus) -match 'Nothing was compared') "text='$text' status='$(SStatus)'"

# A long unpacking
SetF 101 "$fx\big"; SetF 102 "$dirR\big.tar.gz"; Cmd 1; $seen = WaitFor { (SStatus) -match 'Esc stops' } 3000; Cmd 2
Check 'Esc stops, and it says that it is incomplete' ($seen -and (WaitFor { (SStatus) -match 'INCOMPLETE|Nothing was' } 3000)) "status='$(SStatus)'"
$d = [W]::FindWindow('#32770', 'Synchronize folders'); if ($d -ne [IntPtr]::Zero) { Write-Host "INFO dialog after Esc: $([W]::Text([W]::GetDlgItem($d, 0xFFFF)))"; $script:d = $d; Answer 2 }

# Back to folders
Tick 105 $false; SetF 101 $dirL; SetF 102 "$fx\big"; [void](Compare-Now)
Check 'folders can be synchronized again' ((SStatus) -match 'Proposed' -and (Enabled 121) -and (Enabled 106)) "status='$(SStatus)'"
Check 'nothing was remembered' (-not (Test-Path "$TestWork\sync")) 'a record'
Check 'no file was changed' ($before -eq (Prints)) 'changed'
Cmd 2; Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
Clean-Memory
if ((Test-Path "$TestWork\jobs") -and -not (Get-ChildItem "$TestWork\jobs")) { Remove-Item "$TestWork\jobs" }
Write-Host "$failures failure(s)"
exit $failures
