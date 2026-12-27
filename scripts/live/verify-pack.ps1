# M6 slice 3: packing (Alt+F5) and copying into ZIP archives (F5). Run with pwsh -STA.
param([string]$Exe, [string]$Root, [string]$Shots)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing, System.IO.Compression, System.IO.Compression.FileSystem
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'pack-fixture'
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-pack-$PID.ini"
function Clean { if (Test-Path "$fx\left\link") { [IO.Directory]::Delete("$fx\left\link") }; Get-ChildItem $fx -Recurse -File -ErrorAction SilentlyContinue | Where-Object IsReadOnly | ForEach-Object { $_.IsReadOnly = $false }; Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue }
Clean
New-Item -ItemType Directory "$fx\left\docs\deep", "$fx\left\docs\none", "$fx\right", "$fx\outside" -Force | Out-Null
$long = (1..60000 | ForEach-Object { "line $_ of the packed file" }) -join "`r`n"
$umlaut = "Gr$([char]0xFC)$([char]0xDF)e.txt"
[IO.File]::WriteAllText("$fx\left\docs\readme.txt", $long); [IO.File]::WriteAllText("$fx\left\docs\deep\$umlaut", 'u')
[IO.File]::WriteAllText("$fx\left\one.txt", 'one'); [IO.File]::WriteAllText("$fx\left\two.txt", 'two'); [IO.File]::WriteAllText("$fx\left\locked.txt", 'locked')
[IO.File]::SetLastWriteTime("$fx\left\one.txt", [DateTime]::new(2024, 7, 15, 10, 30, 20))
$noise = [byte[]]::new(300MB); [Random]::new(5).NextBytes($noise); [IO.File]::WriteAllBytes("$fx\left\noise.bin", $noise); $noise = $null
New-Item -ItemType Junction -Path "$fx\left\link" -Target "$fx\outside" | Out-Null
$f = [IO.File]::Create("$fx\left\vast.bin"); $f.Close(); fsutil sparse setflag "$fx\left\vast.bin" | Out-Null
$f = [IO.File]::OpenWrite("$fx\left\vast.bin"); $f.SetLength(4500MB); $f.Position = 4400MB; $f.WriteByte(7); $f.Close()
$file = [IO.File]::Create("$fx\right\old.zip"); $z = [IO.Compression.ZipArchive]::new($file, 'Create')
foreach ($n in 'one.txt', 'sub/keep.txt') { $w = [IO.StreamWriter]::new($z.CreateEntry($n).Open()); $w.Write("old $n"); $w.Dispose() }; $z.Dispose(); $file.Dispose()
Set-Content -LiteralPath "$fx\right\old.zip" -Stream Zone.Identifier -Value "[ZoneTransfer]`r`nZoneId=3"

# What another program finds in the archive (reading checks the checksums)
function Inside([string]$zip) {
    $a = [IO.Compression.ZipFile]::OpenRead($zip)
    try { @($a.Entries | Sort-Object FullName | ForEach-Object { if ($_.FullName.EndsWith('/')) { $_.FullName } else { $r = [IO.StreamReader]::new($_.Open()); $t = $r.ReadToEnd(); $r.Dispose(); "$($_.FullName)=$(if ($t.Length -gt 30) { $t.Length } else { $t })" } }) -join ',' } finally { $a.Dispose() }
}
function Go([string]$path) { [W]::SendMessage($script:main, 0x111, [IntPtr]3013, [IntPtr]::Zero) | Out-Null; $e = Ctl 5 0; [W]::SetText($e, 0x0C, [IntPtr]::Zero, $path) | Out-Null; Key @(0x0D) $e; Wait }
function Later([int]$a) { [W]::PostMessage($script:main, 0x111, [IntPtr](3000 + $a), [IntPtr]::Zero) | Out-Null }
function Names { @(0..((Count) - 1) | ForEach-Object { [F]::Item($listL, $_, 0) }) }
function RightNames { $l = Ctl 1 1; $n = [int][W]::SendMessage($l, 0x1004, 0, 0); @(0..($n - 1) | ForEach-Object { [F]::Item($l, $_, 0) }) }
function BoxText($d) { if ($d -ne [IntPtr]::Zero) { [W]::Text([W]::GetDlgItem($d, 0xFFFF)) } }
function Press([int]$id) { $d = Dialog; [W]::PostMessage([W]::GetDlgItem($d, $id), 0x00F5, 0, 0) | Out-Null; [void](WaitFor { [W]::FindWindow('#32770', 'Ferrum Navigator') -eq [IntPtr]::Zero }) }
function Ask([int]$a) { Later $a; [void](WaitFor { Shown 101 }) }
function To { [W]::Text((C 101)) }
function SetTo([string]$path) { [W]::SetText((C 101), 0x0C, [IntPtr]::Zero, $path) | Out-Null }
function Hash([string]$p) { (Get-FileHash -LiteralPath $p).Hash }
$COPY = 27; $MOVE = 28; $PACK = 39

$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx\left`"", "`"$fx\right`"")
# Alt+F5
Goto 'docs'; Chord @(0x12) 0x74
Check 'Alt+F5 suggests an archive in the other panel' ((WaitFor { Shown 101 }) -and (To) -eq "$fx\right\docs.zip" -and -not (Shown 102) -and -not (Shown 103)) "to='$(To)'"
Shot 'pack-ask'
Click 1; [void](Closed)
Check 'another program can read all of it' ((WaitFor { Test-Path "$fx\right\docs.zip" }) -and (Inside "$fx\right\docs.zip") -eq "docs/,docs/deep/,docs/deep/$umlaut=u,docs/none/,docs/readme.txt=$($long.Length)") (Inside "$fx\right\docs.zip")
Check 'it is much smaller' ((Get-Item "$fx\right\docs.zip").Length -lt $long.Length / 4) "$((Get-Item "$fx\right\docs.zip").Length)"
Goto 'one'; Key @(0x2D); Goto 'link'; Key @(0x2D); Goto 'two'; Key @(0x2D); Ask $PACK
Check 'several files suggest the name of their folder' ((To) -eq "$fx\right\left.zip") "to='$(To)'"
SetTo "$fx\right\mine"; Click 1
Check 'a junction is left out, and that is said' (WaitFor { (Win) -ne [IntPtr]::Zero -and [W]::Text((C 100)) -match 'link: links are not packed' }) "text='$([W]::Text((C 100)))'"
Click 1; [void](Closed)
Check 'a name without extension becomes a .zip' ((WaitFor { Test-Path "$fx\right\mine.zip" }) -and (Inside "$fx\right\mine.zip") -eq 'one.txt=one,two.txt=two') 'differs'
$a = [IO.Compression.ZipFile]::OpenRead("$fx\right\mine.zip"); $time = $a.GetEntry('one.txt').LastWriteTime.DateTime; $a.Dispose()
Check 'with the local time of the file' ($time -eq [DateTime]::new(2024, 7, 15, 10, 30, 20)) "$time"
$null = New-Item -ItemType Directory "$fx\tar"; & "$env:SystemRoot\System32\tar.exe" -xf "$fx\right\mine.zip" -C "$fx\tar"
Check 'and tar unpacks it' ((Read-Text "$fx\tar\one.txt") -eq 'one' -and (Read-Text "$fx\tar\two.txt") -eq 'two') 'tar cannot'
Go "$fx\right\mine.zip"
Check 'we open it, too' ((Names) -contains 'one' -and (Names) -contains 'two') "$((Names) -join ',')"
Go "$fx\left"

# F5 into an archive in the other panel
[W]::SendMessage($main, 0x111, [IntPtr]3002, [IntPtr]::Zero) | Out-Null
[W]::SendMessage($main, 0x111, [IntPtr]3013, [IntPtr]::Zero) | Out-Null; $e = Ctl 5 1; if ($e -eq [IntPtr]::Zero) { $e = Ctl 5 0 }
[W]::SetText($e, 0x0C, [IntPtr]::Zero, "$fx\right\old.zip") | Out-Null; Key @(0x0D) $e; Start-Sleep -Milliseconds 400
[W]::SendMessage($main, 0x111, [IntPtr]3002, [IntPtr]::Zero) | Out-Null
Goto 'one'; Ask $COPY
Check 'F5 suggests the archive the other panel shows' ((To) -eq "$fx\right\old.zip\") "to='$(To)'"
Click 1
Check 'a file already in it is asked about' (WaitFor { Shown 104 }) 'no review'
Shot 'pack-review'
Click 113; Click 1; [void](Closed)
Check 'both are kept' ((WaitFor { (Inside "$fx\right\old.zip") -eq 'one (2).txt=one,one.txt=old one.txt,sub/keep.txt=old sub/keep.txt' })) (Inside "$fx\right\old.zip")
Check 'the panel shows the new file' (WaitFor { (RightNames) -contains 'one (2)' }) "$((RightNames) -join ',')"
Goto 'one'; Ask $COPY; Click 1; [void](WaitFor { Shown 104 }); Click 110; Click 1; [void](Closed)
Check 'or the old one replaced' (WaitFor { (Inside "$fx\right\old.zip") -match ',one\.txt=one,' }) (Inside "$fx\right\old.zip")
Goto 'two'; Ask $COPY; SetTo "$fx\right\old.zip\sub\new\"; Click 1; [void](Closed)
Check 'also into a new folder in it' (WaitFor { (Inside "$fx\right\old.zip") -match 'sub/new/two\.txt=two' }) (Inside "$fx\right\old.zip")
Check 'the archive keeps its mark of a download' ((Get-Content -LiteralPath "$fx\right\old.zip" -Stream Zone.Identifier -ErrorAction SilentlyContinue) -contains 'ZoneId=3') 'lost'
[IO.File]::WriteAllText("$fx\left\gone.txt", 'gone'); $null = New-Item -ItemType Directory "$fx\left\away"; [IO.File]::WriteAllText("$fx\left\away\in.txt", 'in'); [void](WaitFor { (Names) -contains 'gone' -and (Names) -contains 'away' })
Goto 'gone'; Key @(0x2D); Goto 'away'; Key @(0x2D); Ask $MOVE; $to = To; Click 1; [void](Closed)
Check 'F6 moves files and folders into it' ($to -eq "$fx\right\old.zip\" -and (WaitFor { -not (Test-Path "$fx\left\gone.txt") -and -not (Test-Path "$fx\left\away") }) -and (Inside "$fx\right\old.zip") -match 'away/in\.txt=in,gone\.txt=gone') "to='$to' $(Inside "$fx\right\old.zip")"
# Deleting in it
Go "$fx\right\old.zip"; Goto 'gone'; $before = Hash "$fx\right\old.zip"; Later 30; $t = BoxText (Dialog); Shot 'pack-delete'; Press 7
Check 'F8 asks, and No changes nothing' ($t -match 'Delete from the archive old\.zip\?.*cannot be undone' -and (Hash "$fx\right\old.zip") -eq $before) "text='$t'"
Key @(0x2D); Goto 'away'; Key @(0x2D); Later 30; [void](Dialog); Press 6
Check 'Yes deletes a file and a folder' (WaitFor { (Inside "$fx\right\old.zip") -notmatch 'gone|away' }) (Inside "$fx\right\old.zip")
Check 'both panels show that' (WaitFor { (Names) -notcontains 'gone' -and (RightNames) -notcontains 'gone' -and (Names) -contains 'one' -and (RightNames) -contains 'one' }) "$((Names) -join ',') | $((RightNames) -join ',')"
Go "$fx\right\old.zip\sub\new"; Goto 'two'; Later 33; [void](Dialog); Press 6
Check 'the last file takes its folder along, and the panel goes up' ((WaitFor { [W]::Text($script:pathL) -match 'old\.zip\\sub$' }) -and (WaitFor { (Names) -contains 'keep' }) -and (Inside "$fx\right\old.zip") -notmatch 'sub/new') "path='$([W]::Text($script:pathL))' $(Inside "$fx\right\old.zip")"
Check 'deleting keeps the mark of a download' ((Get-Content -LiteralPath "$fx\right\old.zip" -Stream Zone.Identifier -ErrorAction SilentlyContinue) -contains 'ZoneId=3' -and (Temps) -eq 0) 'lost'
Go "$fx\left"

# Failures leave it as it was
$before = Hash "$fx\right\old.zip"
$lock = [IO.File]::Open("$fx\left\locked.txt", 'Open', 'Read', 'None')
Goto 'locked'; Ask $COPY; Click 1
Check 'a locked file stops with a question' (WaitFor { Shown 131 }) 'no question'
Click 131; [void](WaitFor { Shown 122 }); Click 1; [void](Closed); $lock.Dispose()
Check 'skipping the only file changes nothing' ((Hash "$fx\right\old.zip") -eq $before -and (Temps) -eq 0) "temps=$(Temps)"
Goto 'noise'; Ask $COPY; Click 1; $ran = WaitFor { (Temps) -gt 0 }; [void](WaitFor { Shown 120 } 3000)
$there = (Hash "$fx\right\old.zip") -eq $before; Click 2; [void](WaitFor { (Win) -eq [IntPtr]::Zero -or (Shown 122) }); if (Shown 122) { Click 1 }; [void](Closed)
Check 'stopping leaves the archive as it was' ($ran -and $there -and (Hash "$fx\right\old.zip") -eq $before -and (Temps) -eq 0) "ran=$ran there=$there temps=$(Temps)"
(Get-Item "$fx\right\old.zip").IsReadOnly = $true
Goto 'two'; Ask $COPY; Click 1; [void](WaitFor { Shown 131 }); $t = [W]::Text((C 100)); Click 131; [void](WaitFor { Shown 122 }); Click 1; [void](Closed)
Check 'a read-only archive is not replaced' ($t -match 'read-only' -and (Hash "$fx\right\old.zip") -eq $before -and (Temps) -eq 0) "text='$t' temps=$(Temps)"

# Large
Goto 'noise'; Ask $PACK; SetTo "$fx\right\noise.zip"; $sw = [Diagnostics.Stopwatch]::StartNew(); Click 1; [void](WaitFor { (Win) -eq [IntPtr]::Zero -and (Test-Path "$fx\right\noise.zip") } 60000)
Write-Host "INFO 300 MB that do not shrink: $($sw.ElapsedMilliseconds) ms"
Goto 'vast'; $p.Refresh(); $memory = $p.PrivateMemorySize64; Ask $PACK; SetTo "$fx\right\vast.zip"; $sw.Restart(); Click 1; [void](WaitFor { Test-Path "$fx\right\vast.zip" } 90000); $took = $sw.ElapsedMilliseconds; [void](Closed)
$p.Refresh(); $grown = [int](($p.PrivateMemorySize64 - $memory) / 1MB)
Write-Host "INFO 4.4 GB of zeros: $took ms, memory +$grown MB"
$a = [IO.Compression.ZipFile]::OpenRead("$fx\right\vast.zip"); $s = $a.Entries[0].Open(); $buf = [byte[]]::new(4MB); $len = 0L; $sum = 0L
while (($n = $s.Read($buf, 0, $buf.Length)) -gt 0) { $len += $n; if ($len -gt 4390MB -and $len -lt 4410MB) { foreach ($i in 0..($n - 1)) { $sum += $buf[$i] } } }; $s.Dispose(); $a.Dispose()
Check 'a file beyond 4 GB comes back whole' ($len -eq 4500MB -and $sum -eq 7 -and $grown -lt 100) "length=$len sum=$sum memory=$grown"
# A crash midway
$before = Hash "$fx\right\mine.zip"
Goto 'vast'; Ask $COPY; SetTo "$fx\right\mine.zip\"; Click 1; $ran = WaitFor { (Temps) -gt 0 }; $p.Kill(); $p.WaitForExit()
Launch @("`"$fx\left`"", "`"$fx\right`""); $t = BoxText (Dialog)
Check 'after a crash the next start says so' ($ran -and $t -match 'Packing was interrupted' -and $t -match 'Delete the unfinished') "ran=$ran text='$t'"
Press 6; [void](WaitFor { (Temps) -eq 0 })
Check 'the archive is unharmed and the rest is removed' ((Hash "$fx\right\mine.zip") -eq $before -and (Temps) -eq 0) "temps=$(Temps)"
Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($lock) { $lock.Dispose() }; if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Clean
if ((Test-Path "$TestWork\jobs") -and -not (Get-ChildItem "$TestWork\jobs")) { Remove-Item "$TestWork\jobs" }
Write-Host "$failures failure(s)"
exit $failures
