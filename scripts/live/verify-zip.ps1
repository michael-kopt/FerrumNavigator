# M6 slice 1: ZIP archives as folders, F3 inside them. Run with pwsh -STA.
param([string]$Exe, [string]$Root, [string]$Shots)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing, System.IO.Compression
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'zip-fixture'
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-zip-$PID.ini"
function Clean { Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue }
Clean
New-Item -ItemType Directory "$fx\left", "$fx\right" -Force | Out-Null
# Archives made by .NET, not by our own code
function New-Zip([string]$path, [scriptblock]$fill) {
    $file = [IO.File]::Create($path); $script:zip = [IO.Compression.ZipArchive]::new($file, 'Create')
    & $fill; $script:zip.Dispose(); $file.Dispose()
}
function Put([string]$name, [string]$text) {
    $e = $script:zip.CreateEntry($name); $e.LastWriteTime = [DateTimeOffset]::new([DateTime]::new(2024, 7, 15, 10, 30, 0))
    if ($name -notmatch '/$') { $w = [IO.StreamWriter]::new($e.Open()); $w.Write($text); $w.Dispose() }
}
$long = (1..60000 | ForEach-Object { "line $_ of the packed file" }) -join "`r`n"
New-Zip "$fx\left\pack.zip" {
    Put 'docs/readme.txt' $long; Put 'docs/deep/more.txt' 'more'; Put 'empty/' ''; Put 'top.txt' 'top'
    Put "Gr$([char]0xFC)$([char]0xDF)e.txt" 'u'; Put '../../escape.txt' 'evil'
}
New-Zip "$fx\left\huge.zip" {
    $e = $script:zip.CreateEntry('zeros.bin', 'Fastest'); $s = $e.Open(); $block = [byte[]]::new(16MB)
    foreach ($i in 1..192) { $s.Write($block, 0, $block.Length) }; $s.Dispose()
}
New-Zip "$fx\left\many.zip" { foreach ($i in 1..30000) { [void]$script:zip.CreateEntry("d$($i % 100)/f$i.txt") } }
$bytes = [IO.File]::ReadAllBytes("$fx\left\pack.zip")
[IO.File]::WriteAllBytes("$fx\left\cut.zip", $bytes[0..($bytes.Length - 100)])
$bytes[2000] = $bytes[2000] -bxor 0x55; [IO.File]::WriteAllBytes("$fx\left\wrong.zip", $bytes)
[IO.File]::WriteAllText("$fx\right\file.txt", 'right')
function Hashes { (Get-ChildItem $fx -Recurse -File | Sort-Object FullName | ForEach-Object { "$($_.FullName) $($_.Length) $($_.LastWriteTimeUtc.Ticks)" }) -join "`n" }

function Status { [W]::Text($script:statusL) }
function PathText { [W]::Text($script:pathL) }
function Names { @(0..((Count) - 1) | ForEach-Object { [F]::Item($listL, $_, 0) }) }
function Go([string]$path) {
    [W]::SendMessage($script:main, 0x111, [IntPtr]3013, [IntPtr]::Zero) | Out-Null
    $e = Ctl 5 0; [W]::SetText($e, 0x0C, [IntPtr]::Zero, $path) | Out-Null; Key @(0x0D) $e; Wait
}
function Enter { Key @(0x0D); Wait }
function Viewer { [V]::FindWindowW('FerrumViewer', [IntPtr]::Zero) }
function Pos { [V]::GetScrollPos([W]::GetDlgItem((Viewer), 12), 2) }
function VStatus($part) { [V]::Part([W]::GetDlgItem((Viewer), 10), $part) }
function CloseViewer { $v = Viewer; if ($v -ne [IntPtr]::Zero) { [W]::SendMessage($v, 0x100, [IntPtr]0x1B, [IntPtr]1) | Out-Null; [void](WaitFor { (Viewer) -eq [IntPtr]::Zero }) } }
function BoxText($d) { [W]::Text([W]::GetDlgItem($d, 0xFFFF)) }
function Dismiss { $d = [W]::FindWindow('#32770', 'Ferrum Navigator'); if ($d -ne [IntPtr]::Zero) { [W]::PostMessage([W]::GetDlgItem($d, 2), 0x00F5, 0, 0) | Out-Null }; [void](WaitFor { [W]::FindWindow('#32770', 'Ferrum Navigator') -eq [IntPtr]::Zero }) }
function Later([int]$a) { [W]::PostMessage($script:main, 0x111, [IntPtr](3000 + $a), [IntPtr]::Zero) | Out-Null }

$ErrorActionPreference = 'Stop'
try {
$before = Hashes
Launch @("`"$fx\left`"", "`"$fx\right`"")
# Browse
Goto 'pack'; Enter
Check 'Enter opens a ZIP as a folder' ((PathText) -match 'left\\pack\.zip$' -and ((Names | Where-Object { $_ -ne '..' }) -join ',') -match 'docs,empty,Gr..e,top') "path='$(PathText)' names=$((Names) -join ',')"
Check 'a name that leads outside is not shown, and that is said' ((Status) -match '^NOT SHOWN: 1 with unsafe names' -and -not ((Names) -match 'escape')) "status='$(Status)'"
Goto 'top'
Check 'the date is the local one' (([F]::Item($listL, (Focused), 3) + [F]::Item($listL, (Focused), 2)) -match '2024' -and ([F]::Item($listL, (Focused), 3) + [F]::Item($listL, (Focused), 2)) -match '10[:.]30') "columns='$([F]::Item($listL, (Focused), 2))' '$([F]::Item($listL, (Focused), 3))'"
Goto 'docs'; Enter
Check 'and a folder in it' ((PathText) -match 'pack\.zip\\docs$' -and (Names) -contains 'readme') "path='$(PathText)'"
if ($Shots) { Assert-TestPath $Shots
    $r = New-Object F+RECT; [void][F]::GetWindowRect($main, [ref]$r)
    $b = New-Object Drawing.Bitmap ($r.R - $r.L), ($r.B - $r.T); $g = [Drawing.Graphics]::FromImage($b); $dc = $g.GetHdc()
    [void][F]::PrintWindow($main, $dc, 2); $g.ReleaseHdc($dc); $b.Save("$Shots\zip.png"); $g.Dispose(); $b.Dispose() }

# View
Goto 'readme'; Key @(0x72)
Check 'F3 shows a file in it' ((WaitFor { (Viewer) -ne [IntPtr]::Zero }) -and [V]::Title((Viewer)) -like '*pack.zip\docs\readme.txt - Viewer') "title='$([V]::Title((Viewer)))'"
$v = Viewer
[W]::SendMessage($v, 0x100, [IntPtr]0x76, [IntPtr]1) | Out-Null; $e = [W]::GetDlgItem($v, 3)
[W]::SetText($e, 0x0C, [IntPtr]::Zero, 'line 45000 of') | Out-Null; [W]::SendMessage($v, 0x111, [IntPtr]1, [IntPtr]::Zero) | Out-Null
$found = WaitFor { $at = (Pos); $at -gt 7300 -and $at -lt 7700 }
Check 'and finds text in it' ($found -and (VStatus 0) -notmatch 'not found') "pos=$(Pos) status='$(VStatus 0)'"
CloseViewer
Enter
Check 'Enter on a file views it too' (WaitFor { (Viewer) -ne [IntPtr]::Zero }) 'no viewer'
CloseViewer

# Refused, with a reason
$dir = PathText
foreach ($a in @(@(28, 'Move'), @(78, 'The other editor'), @(29, 'New folder'), @(34, 'Rename'), @(37, 'Multi-rename'), @(31, 'menu'), @(32, 'Find'))) {
    Later $a[0]; $d = Dialog; $t = if ($d -ne [IntPtr]::Zero) { BoxText $d } else { '' }
    Check "$($a[1]) says why not" ($t -match 'not available here') "text='$t'"
    Dismiss
}
# Up and out
Key @(0x08); Wait
Check 'Backspace goes up, to the folder left' ([F]::Item($listL, (Focused), 0) -eq 'docs') "cursor='$([F]::Item($listL, (Focused), 0))'"
[W]::SendMessage($main, 0x111, [IntPtr]3035, [IntPtr]::Zero) | Out-Null; [void](WaitFor { (Status) -match 'All subfolders' })
Check 'the branch view works in an archive' ((Names) -contains 'more') "names=$((Names) -join ',')"
[W]::SendMessage($main, 0x111, [IntPtr]3035, [IntPtr]::Zero) | Out-Null; Wait
Key @(0x08); Wait
Check 'and out of the archive, to the file' ((PathText) -match 'left$' -and [F]::Item($listL, (Focused), 0) -eq 'pack') "path='$(PathText)' cursor='$([F]::Item($listL, (Focused), 0))'"

# Damage and typed places
Goto 'cut'; Enter
Check 'a cut archive says so' ((Status) -match 'not a ZIP archive, or its end') "status='$(Status)'"
Go "$fx\left\wrong.zip\docs"; Goto 'readme'
Check 'a typed place in an archive opens' ((PathText) -match 'wrong\.zip\\docs$') "path='$(PathText)'"
Key @(0x72); $d = Dialog; $t = if ($d -ne [IntPtr]::Zero) { BoxText $d } else { '' }
Check 'damaged contents are not shown' ($t -match 'archive is damaged' -and (Viewer) -eq [IntPtr]::Zero) "text='$t'"
Dismiss

# Large: 3 GB of zeros, 30,000 names
Go "$fx\left\huge.zip"; Goto 'zeros'
$p.Refresh(); $memory = $p.PrivateMemorySize64
Key @(0x72); $during = Status; Key @(0x1B); Start-Sleep -Milliseconds 1500
Check 'Esc stops unpacking' ($during -match 'Unpacking zeros.bin' -and (Status) -notmatch 'Unpacking' -and (Viewer) -eq [IntPtr]::Zero) "during='$during' after='$(Status)'"
$sw = [Diagnostics.Stopwatch]::StartNew(); Key @(0x72); $answer = $sw.ElapsedMilliseconds; [void](Count); $answer = [Math]::Max($answer, $sw.ElapsedMilliseconds)
$shown = WaitFor { (Viewer) -ne [IntPtr]::Zero } 30000; $took = $sw.ElapsedMilliseconds
if ($shown) { $sw.Restart(); [W]::SendMessage((Viewer), 0x100, [IntPtr]0x23, [IntPtr]1) | Out-Null; $end = $sw.ElapsedMilliseconds }
$p.Refresh(); $grown = ($p.PrivateMemorySize64 - $memory) / 1MB
Write-Host "INFO 3 GB: ready after $took ms, End $end ms, memory +$([int]$grown) MB"
Check 'a 3 GB file is shown without filling the memory' ($shown -and $grown -lt 100 -and $answer -lt 200 -and $end -lt 1000 -and (VStatus 2) -eq '100%') "shown=$shown grown=$grown answer=$answer end=$end at='$(VStatus 2)'"
CloseViewer
$sw.Restart(); Go "$fx\left\many.zip"; [void](WaitFor { (Count) -eq 101 })
Write-Host "INFO 30,000 names: $($sw.ElapsedMilliseconds) ms"
Check 'an archive with 30,000 files opens' ((Count) -eq 101) "rows=$(Count)"

# The other panel suggests it, and the place comes back
[W]::SendMessage($main, 0x111, [IntPtr]3002, [IntPtr]::Zero) | Out-Null
$listR = Ctl 1 1; [W]::SendMessage($listR, 0x100, [IntPtr]0x28, [IntPtr]1) | Out-Null
Later 27; [void](WaitFor { Shown 101 }); $to = [W]::Text((C 101))
Check 'a copy suggests the archive' ($to -eq "$fx\left\many.zip\") "to='$to'"
[W]::PostMessage((Win), 0x10, 0, 0) | Out-Null; [void](Closed)
Dismiss
Quit; Launch @()
Check 'the archive is open again after a restart' ((PathText) -match 'many\.zip$' -and (Count) -eq 101) "path='$(PathText)' rows=$(Count)"
Quit
Check 'nothing was changed or unpacked anywhere' ((Hashes) -eq $before) 'files differ'
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Clean
Write-Host "$failures failure(s)"
exit $failures
