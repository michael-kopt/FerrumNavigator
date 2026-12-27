# TAR (plain, gz, bz2, xz, zst) and 7z archives, made by Windows' own tar. Run with pwsh -STA.
param([string]$Exe, [string]$Root, [string]$Shots)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'tar-fixture'
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-tar-$PID.ini"
function Clean { Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue }
Clean
New-Item -ItemType Directory "$fx\left", "$fx\right", "$fx\src\docs\none", "$fx\src\many", "$fx\big" -Force | Out-Null
$tar = "$env:SystemRoot\System32\tar.exe"
$long = (1..60000 | ForEach-Object { "line $_ of the packed file" }) -join "`r`n"
[IO.File]::WriteAllText("$fx\src\docs\readme.txt", $long); [IO.File]::WriteAllText("$fx\src\top.txt", 'top')
foreach ($i in 1..400) { [IO.File]::WriteAllText("$fx\src\many\f$i.txt", "file $i") }
[IO.File]::SetLastWriteTime("$fx\src\top.txt", [DateTime]::new(2024, 7, 15, 10, 30, 20))
$kinds = 'tar', 'tar.gz', 'tar.bz2', 'tar.xz', 'tar.zst', '7z'
foreach ($k in $kinds) { $format = $k -eq '7z' ? @('--format', '7zip') : @(); & $tar -a @format -cf "$fx\left\$($k.Replace('.', '')).$k" -C "$fx\src" docs many top.txt }
# A long one: text that takes bzip2 some seconds
$random = [Random]::new(3); $line = [Text.StringBuilder]::new(); foreach ($i in 1..200000) { [void]$line.Append($random.Next()).Append(" word`n") }
$text = [Text.Encoding]::ASCII.GetBytes($line.ToString()); $s = [IO.File]::Create("$fx\big\big.txt"); foreach ($i in 1..60) { $s.Write($text, 0, $text.Length) }; $s.Close()
& $tar -a -cf "$fx\left\slow.tar.bz2" -C "$fx\big" big.txt
$bytes = [IO.File]::ReadAllBytes("$fx\left\tarxz.tar.xz"); [IO.File]::WriteAllBytes("$fx\left\cut.tar.xz", $bytes[0..($bytes.Length - 100)])
$hashes = (Get-ChildItem "$fx\left" -File | Get-FileHash).Hash -join ','

function PathText { [W]::Text($script:pathL) }
function Status { [W]::Text($script:statusL) }
function Names { @(0..((Count) - 1) | ForEach-Object { [F]::Item($listL, $_, 0) }) }
function Enter { Key @(0x0D); Wait }
function Up { Key @(0x08); Wait }
function Later([int]$a) { [W]::PostMessage($script:main, 0x111, [IntPtr](3000 + $a), [IntPtr]::Zero) | Out-Null }
function BoxText($d) { if ($d -ne [IntPtr]::Zero) { [W]::Text([W]::GetDlgItem($d, 0xFFFF)) } }
function Dismiss { $d = [W]::FindWindow('#32770', 'Ferrum Navigator'); if ($d -ne [IntPtr]::Zero) { [W]::PostMessage([W]::GetDlgItem($d, 2), 0x00F5, 0, 0) | Out-Null }; [void](WaitFor { [W]::FindWindow('#32770', 'Ferrum Navigator') -eq [IntPtr]::Zero }) }
function Viewer { [V]::FindWindowW('FerrumViewer', [IntPtr]::Zero) }
function CloseViewer { $v = Viewer; if ($v -ne [IntPtr]::Zero) { [W]::SendMessage($v, 0x100, [IntPtr]0x1B, [IntPtr]1) | Out-Null; [void](WaitFor { (Viewer) -eq [IntPtr]::Zero }) } }
function Ask([int]$a) { Later $a; [void](WaitFor { Shown 101 }) }
function To { [W]::Text((C 101)) }
function SetTo([string]$path) { [W]::SetText((C 101), 0x0C, [IntPtr]::Zero, $path) | Out-Null }
$COPY = 27; $UNPACK = 38

$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx\left`"", "`"$fx\right`"")
foreach ($k in $kinds) {
    $file = "$($k.Replace('.', '')).$k"; $base = $k.Replace('.', '')
    Goto $base; Enter
    $in = (PathText) -like "*\$file" -and (Names) -contains 'docs' -and (Names) -contains 'top'
    Goto 'docs'; Enter; Goto 'readme'; Key @(0x72)
    $viewed = (WaitFor { (Viewer) -ne [IntPtr]::Zero }) -and [V]::Title((Viewer)) -like "*$file\docs\readme.txt - Viewer"
    CloseViewer; Up; Up
    Check "$k opens as a folder and F3 shows a file" ($in -and $viewed) "in=$in viewed=$viewed path='$(PathText)'"
    # Alt+F9, each archive to a folder of its own
    Goto $base; Ask $UNPACK; SetTo "$fx\right\$base\"; if (([W]::SendMessage((C 109), 0xF0, 0, 0)) -eq 1) { Click 109 }
    $sw = [Diagnostics.Stopwatch]::StartNew(); Click 1; [void](Closed); $took = $sw.ElapsedMilliseconds
    $to = "$fx\right\$base"
    $right = (Read-Text "$to\docs\readme.txt") -eq $long -and @(Get-ChildItem "$to\many").Count -eq 400 -and (Read-Text "$to\many\f77.txt") -eq 'file 77' -and (Test-Path "$to\docs\none") -and (Get-Item "$to\top.txt").LastWriteTime -eq [DateTime]::new(2024, 7, 15, 10, 30, 20)
    Check "$k unpacks whole" $right "files=$(@(Get-ChildItem $to -Recurse -File -ErrorAction SilentlyContinue).Count)"
    Write-Host "INFO $k`: $took ms"
}
# One folder out of a compressed one, with F5
Goto 'targz'; Enter; Goto 'many'; Later 30; $t = BoxText (Dialog); Dismiss
Check 'deleting in it is refused, with the reason' ($t -match 'only be deleted from ZIP and RAR') "text='$t'"
Ask $COPY; $to = To; Click 1; [void](Closed)
Check 'F5 copies a folder out of it' ($to -eq "$fx\right\" -and (WaitFor { @(Get-ChildItem "$fx\right\many" -ErrorAction SilentlyContinue).Count -eq 400 })) "to='$to'"
Up
# The folder is named without either ending
Goto 'targz'; Ask $UNPACK; SetTo "$fx\right\own\"; if (([W]::SendMessage((C 109), 0xF0, 0, 0)) -eq 0) { Click 109 }; Click 1; [void](Closed)
Check 'its own folder has the name without .tar.gz' (Test-Path "$fx\right\own\targz\top.txt") "$((Get-ChildItem "$fx\right\own").Name)"
# A long listing
Goto 'slow'; Key @(0x0D)
$shown = WaitFor { (Status) -match 'Reading the archive: \d+% \(Esc stops\)' }; $status = Status
Key @(0x1B); $stopped = WaitFor { (Status) -notmatch 'Reading' } 1000
Check 'a long listing shows how far it is, and Esc goes back' ($shown -and $stopped -and (WaitFor { (PathText) -like '*\left' -and [F]::Item($listL, (Focused), 0) -like 'slow*' })) "status='$status' then '$(Status)' path='$(PathText)'"
[W]::SendMessage($main, 0x111, [IntPtr]3013, [IntPtr]::Zero) | Out-Null; $e = Ctl 5 0; [W]::SetText($e, 0x0C, [IntPtr]::Zero, "$fx\left\slow.tar.bz2") | Out-Null
$sw = [Diagnostics.Stopwatch]::StartNew(); Key @(0x0D) $e; $there = WaitFor { (Names) -contains 'big' } 30000
Check 'and it opens when it is left alone' $there "status='$(Status)'"
Write-Host "INFO $([int]((Get-Item "$fx\big\big.txt").Length / 1MB)) MB in bz2 listed in $($sw.ElapsedMilliseconds) ms"
Up
Goto 'cut'; Enter; $shown = "$(Status) $((Names) -join ' ')"
Check 'a damaged one says so' ($shown -match 'damaged') "shown='$shown'"
Check 'nothing changed the archives' (((Get-ChildItem "$fx\left" -File | Get-FileHash).Hash -join ',') -eq $hashes -and (Temps) -eq 0) 'changed'
Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Clean
if ((Test-Path "$TestWork\jobs") -and -not (Get-ChildItem "$TestWork\jobs")) { Remove-Item "$TestWork\jobs" }
Write-Host "$failures failure(s)"
exit $failures
