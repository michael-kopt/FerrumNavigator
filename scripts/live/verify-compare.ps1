# M7: Shift+F2 marks what differs between the panels. Run with pwsh -STA.
param([string]$Exe, [string]$Root, [string]$Shots)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'compare-fixture'; $L = "$fx\left"; $R = "$fx\right"
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-compare-$PID.ini"
function Clean { Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue }
Clean
New-Item -ItemType Directory "$L\both", "$R\both", "$L\lonely", "$fx\big1", "$fx\big2" -Force | Out-Null
$t = [DateTime]::new(2024, 7, 15, 10, 30, 20)
function Put([string]$path, [string]$text, [int]$seconds = 0) { [IO.File]::WriteAllText($path, $text); [IO.File]::SetLastWriteTime($path, $t.AddSeconds($seconds)) }
Put "$L\same.txt" 'same'; Put "$R\SAME.txt" 'same' 2
Put "$L\newer.txt" 'new' 60; Put "$R\newer.txt" 'old'
Put "$L\older.txt" 'old'; Put "$R\older.txt" 'newest' 60
Put "$L\size.txt" 'a'; Put "$R\size.txt" 'ab'
Put "$L\sly.txt" 'abc'; Put "$R\sly.txt" 'abd'
Put "$L\touched.txt" 'xyz' 500; Put "$R\touched.txt" 'xyz'
Put "$L\mine.txt" 'l'; Put "$R\theirs.txt" 'r'
Put "$L\both\in.txt" 'l'; Put "$R\both\in.txt" 'longer'
foreach ($d in 'big1', 'big2') { [IO.File]::Create("$fx\$d\big.bin").Close(); & fsutil sparse setflag "$fx\$d\big.bin" | Out-Null; $s = [IO.File]::OpenWrite("$fx\$d\big.bin"); $s.SetLength(24GB); $s.Close() }
$before = (Get-ChildItem $L, $R -Recurse -File | ForEach-Object { "$($_.FullName)|$($_.Length)|$($_.LastWriteTimeUtc.Ticks)|$((Get-FileHash $_.FullName).Hash)" }) -join "`n"

function Later([int]$a) { [W]::PostMessage($script:main, 0x111, [IntPtr](3000 + $a), [IntPtr]::Zero) | Out-Null }
function Act([int]$a) { [W]::SendMessage($script:main, 0x111, [IntPtr](3000 + $a), [IntPtr]::Zero) | Out-Null }
function Status { [W]::Text($script:statusL) }
function Marked($list) { $row = -1; $names = @(); while (($row = [int][W]::SendMessage($list, 0x100C, [IntPtr]$row, [IntPtr]2)) -ge 0) { $names += [F]::Item($list, $row, 0) }; ($names | Sort-Object) -join ' ' }
function Say { $d = Dialog; if ($d -eq [IntPtr]::Zero) { return '' }; $text = [W]::Text([W]::GetDlgItem($d, 0xFFFF)); [W]::PostMessage($d, 0x111, [IntPtr]2, [IntPtr]::Zero) | Out-Null; [void](WaitFor { -not [W]::IsWindowVisible($d) }); $text }
$COMPARE = 40; $CONTENTS = 41

$ErrorActionPreference = 'Stop'
try {
Launch @("`"$L`"", "`"$R`"")
$listR = Ctl 1 1; $script:at = 0
Chord @(0x10) 0x71; $text = Say; $ml = Marked $listL; $mr = Marked $listR
Check 'Shift+F2 marks what is missing, newer or different' ($ml -eq 'lonely mine newer size touched' -and $mr -eq 'older size theirs') "left='$ml' right='$mr'"
Check 'and sums it up' ($text -match 'Left: 1 file only here, 1 folder only here, 2 files newer' -and $text -match 'Right: 1 file only here, 1 file newer' -and $text -match 'Both: 1 file different' -and $text -match '2 files the same by size and date' -and $text -match '1 folder on both sides') "text='$text'"
Write-Host "INFO $($text -replace '\s*\n\s*', ' / ')"
Chord @(0x11) 0x71; $text = Say; $ml = Marked $listL; $mr = Marked $listR
Check 'by contents finds what has the same size and date' ($ml -eq 'lonely mine newer size sly' -and $mr -eq 'older size sly theirs' -and $text -match '2 files the same by contents') "left='$ml' right='$mr' text='$text'"
# The marks work as any others do
Later 27; [void](WaitFor { Shown 101 }); $asked = [W]::Text((C 100)); Key @(0x1B) (Win); [void](Closed)
Check 'F5 takes what is marked' ($asked -match '5 items') "text='$asked'"
Act 35; Start-Sleep -Milliseconds 300; Later $COMPARE; $text = Say
Check 'a branch view in one panel only is refused' ($text -match 'both panels') "text='$text'"
Key @(9); Act 35; Start-Sleep -Milliseconds 300; Later $COMPARE; $text = Say; $ml = Marked $listL
Check 'two branch views compare the files in folders too' ($ml -eq 'in mine newer size touched') "left='$ml' text='$text'"
Check 'with their folders told apart' ($text -match 'Both: 1 file different' -and $text -match 'Right: 1 file only here, 1 file newer' -or $text -match 'different') "text='$text'"
Write-Host "INFO $($text -replace '\s*\n\s*', ' / ')"
Act 35; Key @(9) $listR; Act 35; Start-Sleep -Milliseconds 300
Quit

Launch @("`"$L`"", "`"$L`"")
Later $COMPARE; $text = Say
Check 'the same folder twice is refused' ($text -match 'same folder') "text='$text'"
Quit

# Long contents
Launch @("`"$fx\big1`"", "`"$fx\big2`""); $listR = Ctl 1 1
Later $CONTENTS
$shown = WaitFor { (Status) -match 'Comparing contents: \d+% \(Esc stops\)' }; $during = Status
$sw = [Diagnostics.Stopwatch]::StartNew(); Key @(0x24); $answer = $sw.ElapsedMilliseconds
Key @(0x1B); $stopped = WaitFor { (Status) -notmatch 'Comparing' } 1000; Start-Sleep -Milliseconds 700
Check 'long contents show how far they are, and Esc stops' ($shown -and $stopped -and (Status) -notmatch 'Comparing' -and (Marked $listL) -eq '') "status='$during' then '$(Status)'"
Check 'the panels answer meanwhile' ($answer -lt 100) "$answer ms"
Later $CONTENTS; [void](WaitFor { (Status) -match 'Comparing contents' })
[IO.File]::WriteAllText("$fx\big1\added.txt", 'x'); $text = ''
$sw.Restart(); while (-not $text -and $sw.ElapsedMilliseconds -lt 40000) { $text = Say }
Check 'a change meanwhile marks nothing and says so' ($text -match 'changed while' -and (Marked $listL) -eq '') "text='$text'"
Quit
$after = (Get-ChildItem $L, $R -Recurse -File | ForEach-Object { "$($_.FullName)|$($_.Length)|$($_.LastWriteTimeUtc.Ticks)|$((Get-FileHash $_.FullName).Hash)" }) -join "`n"
Check 'comparing changed no file' ($before -eq $after) 'changed'
Check 'the tolerance is in the settings file' ((Get-Content $env:FERRUM_SETTINGS -Raw) -match 'compare_seconds=2') 'missing'
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Clean
if ((Test-Path "$TestWork\jobs") -and -not (Get-ChildItem "$TestWork\jobs")) { Remove-Item "$TestWork\jobs" }
Write-Host "$failures failure(s)"
exit $failures
