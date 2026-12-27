# M8: the end-to-end release scenario (section 6 of the plan). Run with pwsh -STA.
param([string]$Exe, [string]$Root, [string]$Shots)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing, System.IO.Compression, System.IO.Compression.FileSystem
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'scenario-fixture'; $tree = "$fx\tree"; $dest = "$fx\dest"; $second = "$fx\second"
$dirL = "$dest\Fotos"; $dirR = $second
. (Join-Path $PSScriptRoot 'common-sync.ps1')
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-scenario-$PID.ini"
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
$umlaut = "Stra$([char]0xDF)e $([char]0x6771)$([char]0x4EAC)"; $emoji = [char]::ConvertFromUtf32(0x1F5FC)
$random = [Random]::new(8)
function Photo([string]$rel) { $b = [byte[]]::new($random.Next(20000, 200000)); $random.NextBytes($b); $p = "$tree\$rel"; [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($p)); [IO.File]::WriteAllBytes($p, $b); [IO.File]::SetLastWriteTime($p, $t) }
foreach ($n in 'day1\IMG_1.jpg', 'day1\IMG_2.JPG', 'day2\IMG_1.jpg', "day2\$umlaut\IMG_1.jpg", "day2\$umlaut\$emoji tower.jpg", 'home\cat.jpg') { Photo $n }
Put "$tree\day1\notes.txt" 'notes'; Put "$tree\day2\jpg-list.txt" 'not a picture'
$noise = [byte[]]::new(300MB); $random.NextBytes($noise); [IO.File]::WriteAllBytes("$fx\noise.bin", $noise); $noise = $null
New-Item -ItemType Directory $dest, "$fx\keep" -Force | Out-Null
# Hash by relative path
function Manifest([string]$dir) { $m = [ordered]@{}; foreach ($f in Get-ChildItem -LiteralPath $dir -Recurse -File -Force | Sort-Object FullName) { $m[$f.FullName.Substring($dir.Length + 1)] = (Get-FileHash -LiteralPath $f.FullName).Hash }; $m }
function Same($a, $b) { (($a.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" } | Sort-Object) -join '|') -ceq (($b.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" } | Sort-Object) -join '|') }
$original = Manifest $tree

function Act([int]$a) { [W]::PostMessage($script:main, 0x111, [IntPtr](3000 + $a), [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 150 }
function Status { [W]::Text($script:statusL) }
function Names { @(0..((Count) - 1) | ForEach-Object { [F]::Item($listL, $_, 0) }) }
function Go([string]$path) { [W]::SendMessage($script:main, 0x111, [IntPtr]3013, [IntPtr]::Zero) | Out-Null; $e = Ctl 5 0; [W]::SetText($e, 0x0C, [IntPtr]::Zero, $path) | Out-Null; Key @(0x0D) $e; Wait }
function MR { [V]::FindWindowW('FerrumRename', [IntPtr]::Zero) }
function M([int]$id) { [W]::GetDlgItem((MR), $id) }
function Rule([int]$id, [string]$text) { [W]::SetText((M $id), 0x0C, [IntPtr]::Zero, $text) | Out-Null; if ($id -in 101, 103, 104) { [W]::SendMessage((MR), 0x111, [IntPtr](0x50000 + $id), (M $id)) | Out-Null } }
function MPress([int]$id) { [W]::PostMessage((M $id), 0x00F5, 0, 0) | Out-Null; Start-Sleep -Milliseconds 150 }
function Can { [W]::IsWindowEnabled((M 1)) }
function MState { [V]::Part((M 131), 0) }
function News { $n = [int][W]::SendMessage((M 130), 0x1004, 0, 0); @(0..($n - 1) | ForEach-Object { [F]::Item((M 130), $_, 2) }) }
function MChecks { $n = [int][W]::SendMessage((M 130), 0x1004, 0, 0); (@(0..($n - 1) | ForEach-Object { [F]::Item((M 130), $_, 6) })) -join '; ' }

$ErrorActionPreference = 'Stop'
try {
# 1 Branch view, filtered for pictures
Launch @("`"$tree`"", "`"$dest`"")
Act 35; [void](WaitFor { (Status) -match 'All subfolders' -and (Status) -notmatch 'scanning' })
Chord @(0x11) 0x53; $e = Ctl 4 0; [W]::SetText($e, 0x0C, [IntPtr]::Zero, '*.jpg') | Out-Null; Key @(0x0D) $e; Start-Sleep -Milliseconds 200
$names = Names
Check '1 the branch view shows the six pictures and nothing else' (@($names | Where-Object { $_ -ne '..' }).Count -eq 6) "names=$($names -join ', ')"

# 2 Mark across folders; a collision is blocked
for ($i = 0; $i -lt (Count); $i++) { if ($names[$i] -notin '..', 'cat') { Key @(0x24); Key (@(0x28) * $i); Key @(0x2D) } }
Act 37; [void](WaitFor { (MR) -ne [IntPtr]::Zero -and (MState) -and (MState) -notmatch 'Reading' })
$first = @(News)
Check '2 five marked pictures are in the rename window' ($first.Count -eq 5 -and -not ($first -match 'cat')) "names=$($first -join ', ')"
Rule 101 'Paris'; Rule 102 '[E]'
Check '2 two with one name in one folder are blocked' (-not (Can) -and (MChecks) -match 'Another item') "checks=$(MChecks)"
MPress 1
Check '2 and Rename does nothing' (Same (Manifest $tree) $original) 'changed'

# 3 Rename, undo, repeat
Rule 101 'Paris_[C:3]'
$new = @(News)
Check '3 the names count from 001 and keep the extension' ((Can) -and (($new | Sort-Object) -join ',') -match '^Paris_001\.jpg,Paris_002\.jpg,Paris_003\.jpg,Paris_004\.jpg,Paris_005\.jpg$') "names=$($new -join ', ')"
MPress 1; [void](WaitFor { (MState) -match '^Renamed' })
$renamed = Manifest $tree
Check '3 renamed on the disk, contents untouched' ($renamed.Count -eq $original.Count -and @($renamed.Keys | Where-Object { $_ -match '\\Paris_00[1-5]\.jpg$' }).Count -eq 5 -and -not (Compare-Object @($renamed.Values) @($original.Values))) "names=$($renamed.Keys -join ', ')"
MPress 111; [void](WaitFor { (MState) -match '^Old names' })
Check '3 undo gives back every name' (Same (Manifest $tree) $original) "names=$((Manifest $tree).Keys -join ', ')"
[void](WaitFor { (MState) -notmatch 'Reading' }); Rule 101 'Paris_[C:3]'; [void](WaitFor { Can }); MPress 1; [void](WaitFor { (MState) -match '^Renamed' })
Check '3 the second time gives the same' (Same (Manifest $tree) $renamed) "names=$((Manifest $tree).Keys -join ', ')"
MPress 2; [void](WaitFor { (MR) -eq [IntPtr]::Zero })

# 4 Pack, browse, view, extract
$status = Status; $names = Names
if ((Status) -notmatch '5 of') { for ($i = 0; $i -lt (Count); $i++) { if ($names[$i] -like 'Paris*') { Key @(0x24); Key (@(0x28) * $i); Key @(0x2D) } } }
Act 39; [void](WaitFor { Shown 101 }); if (Shown 108) { [W]::SendMessage((C 108), 0xF1, 1, 0) | Out-Null }
[W]::SetText((C 101), 0x0C, [IntPtr]::Zero, "$dest\Fotos.zip") | Out-Null; Click 1; [void](Closed)
Check '4 the archive is there' (WaitFor { Test-Path "$dest\Fotos.zip" }) "status='$status'"
$expected = [ordered]@{}; foreach ($k in $renamed.Keys) { if ($k -match 'Paris') { $expected[$k] = $renamed[$k] } }
$a = [IO.Compression.ZipFile]::OpenRead("$dest\Fotos.zip"); $entries = @($a.Entries | Where-Object { -not $_.FullName.EndsWith('/') } | ForEach-Object { $_.FullName.Replace('/', '\') }); $a.Dispose()
Check '4 with the five pictures in their folders' (-not (Compare-Object @($expected.Keys) $entries)) "entries=$($entries -join ', ')"
Act 35; Start-Sleep -Milliseconds 300; Go "$dest\Fotos.zip\day2"
Check '4 it opens as a folder' ((Names) -contains $umlaut) "names=$((Names) -join ', ')"
Goto 'Paris'; Key @(0x72)
Check '4 F3 shows a picture in it' ((WaitFor { [V]::FindWindowW('FerrumViewer', [IntPtr]::Zero) -ne [IntPtr]::Zero }) -and [V]::Title([V]::FindWindowW('FerrumViewer', [IntPtr]::Zero)) -match 'Fotos\.zip\\day2\\Paris_') 'no viewer'
[W]::PostMessage([V]::FindWindowW('FerrumViewer', [IntPtr]::Zero), 0x10, 0, 0) | Out-Null; Start-Sleep -Milliseconds 200
Act 38; [void](WaitFor { Shown 101 }); [W]::SetText((C 101), 0x0C, [IntPtr]::Zero, $dest) | Out-Null; Click 1; [void](Closed)

# 5 The hashes; a stopped rewrite
Check '5 what came out has the hashes of the originals' ((WaitFor { Test-Path "$dirL\day2\$umlaut" }) -and (Same (Manifest $dirL) $expected)) "names=$((Manifest $dirL).Keys -join ', ')"
$zip = (Get-FileHash "$dest\Fotos.zip").Hash
Go $fx; Goto 'noise'; Act 27; [void](WaitFor { Shown 101 }); [W]::SetText((C 101), 0x0C, [IntPtr]::Zero, "$dest\Fotos.zip\") | Out-Null; Click 1
$ran = WaitFor { (Temps) -gt 0 }; [void](WaitFor { Shown 120 } 3000); Click 2; [void](WaitFor { (Win) -eq [IntPtr]::Zero -or (Shown 122) }); if (Shown 122) { Click 1 }; [void](Closed)
Check '5 a stopped rewrite leaves the archive as it was' ($ran -and (Get-FileHash "$dest\Fotos.zip").Hash -eq $zip -and (Temps) -eq 0) "ran=$ran temps=$(Temps)"
Go "$dest\Fotos.zip\day1"
Check '5 and readable' (@((Names) -like 'Paris*').Count -eq 2) "names=$((Names) -join ', ')"

# 6 One-way into a changed copy
Copy-Item -LiteralPath $dirL $second -Recurse
$victims = @(Get-ChildItem -LiteralPath $second -Recurse -File | Sort-Object FullName)
[IO.File]::WriteAllText($victims[0].FullName, 'changed'); [IO.File]::Delete($victims[1].FullName); Put "$second\added\new.txt" 'added'; Put "$second\day2\added.txt" 'added'
Go $dirL
[W]::SendMessage($main, 0x111, [IntPtr]3002, [IntPtr]::Zero) | Out-Null; [W]::SendMessage($main, 0x111, [IntPtr]3013, [IntPtr]::Zero) | Out-Null
[W]::SetText((Ctl 5 1), 0x0C, [IntPtr]::Zero, $second) | Out-Null; Key @(0x0D) (Ctl 5 1); Start-Sleep -Milliseconds 500; [W]::SendMessage($main, 0x111, [IntPtr]3002, [IntPtr]::Zero) | Out-Null
Act 42; [void](WaitFor { (SW) -ne [IntPtr]::Zero }); Tick 105 $true; Cmd 1; [void](Done-Scan); Mode 3
$lines = @(Lines)
Check '6 the plan has the change, the missing file and both extra ones' (@($lines -match ': Copy right$').Count -eq 2 -and (Has $lines @('added: Delete right', 'added\new.txt: Delete right', 'day2\added.txt: Delete right'))) "lines=$($lines -join ', ')"
SyncShot 'scenario'
Cmd 121; $text = Ask; Answer $YES
$done = WaitFor { (SStatus) -match '^Synchronized' } 20000
Check '6 applied' $done "status='$(SStatus)' text='$text'"
$rest = Differ
Check '6 both trees match' ($rest.Count -eq 0) "differ=$($rest -join ', ')"
Check '6 and the manifest' ((Same (Manifest $second) $expected) -and (Same (Manifest $dirL) $expected)) 'differ'
Cmd 2; Start-Sleep -Milliseconds 300
Check 'the source tree lost nothing' (Same (Manifest $tree) $renamed) 'changed'
Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
# Out of the Recycle Bin again: back to the fixture, which then goes.
foreach ($item in Recycled) { $item.InvokeVerb('undelete') }
if (@(Recycled).Count) { [void](WaitFor { @(Recycled).Count -eq 0 } 5000) }
$left = @(Recycled).Count; if ($left) { Write-Host "INFO $left items of the fixture stay in the Recycle Bin" }
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
Clean-Memory
if ((Test-Path "$TestWork\jobs") -and -not (Get-ChildItem "$TestWork\jobs")) { Remove-Item "$TestWork\jobs" }
Write-Host "$failures failure(s)"
exit $failures
