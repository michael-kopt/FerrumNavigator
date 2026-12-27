# M6 slice 2: copying out of ZIP archives (F5) and unpacking them (Alt+F9). Run with pwsh -STA.
param([string]$Exe, [string]$Root, [string]$Shots)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing, System.IO.Compression
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'unpack-fixture'
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-unpack-$PID.ini"
function Clean { if (Test-Path "$fx\right\trap") { [IO.Directory]::Delete("$fx\right\trap") }; Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue }
Clean
New-Item -ItemType Directory "$fx\left", "$fx\right", "$fx\outside" -Force | Out-Null
[IO.File]::WriteAllText($env:FERRUM_SETTINGS, "version=1`nunpack_ask_gb=2`nend`n")
function New-Zip([string]$path, [scriptblock]$fill) {
    $file = [IO.File]::Create($path); $script:zip = [IO.Compression.ZipArchive]::new($file, 'Create')
    & $fill; $script:zip.Dispose(); $file.Dispose()
}
function Put([string]$name, [string]$text) {
    $e = $script:zip.CreateEntry($name); $e.LastWriteTime = [DateTimeOffset]::new([DateTime]::new(2024, 7, 15, 10, 30, 0))
    if ($name -notmatch '/$') { $w = [IO.StreamWriter]::new($e.Open()); $w.Write($text); $w.Dispose() }
}
$long = (1..60000 | ForEach-Object { "line $_ of the packed file" }) -join "`r`n"
$umlaut = "Gr$([char]0xFC)$([char]0xDF)e.txt"
New-Zip "$fx\left\pack.zip" { Put 'docs/readme.txt' $long; Put 'docs/deep/more.txt' 'more'; Put 'empty/' ''; Put 'top.txt' 'top'; Put $umlaut 'u' }
New-Zip "$fx\left\other.zip" { Put 'top.txt' 'other top'; Put 'con.txt' 'reserved'; Put '../../escape.txt' 'evil' }
New-Zip "$fx\left\trap.zip" { Put 'trap/evil.txt' 'evil'; Put 'fine.txt' 'fine' }
New-Zip "$fx\left\huge.zip" { $e = $script:zip.CreateEntry('zeros.bin', 'Fastest'); $s = $e.Open(); $block = [byte[]]::new(16MB); foreach ($i in 1..192) { $s.Write($block, 0, $block.Length) }; $s.Dispose() }
New-Zip "$fx\left\many.zip" { foreach ($i in 1..3000) { Put "d$($i % 30)/f$i.txt" "file $i" } }
# Claims more than the drive has free: 4 GB for each of many 1-byte files
$free = [IO.DriveInfo]::new($fx.Substring(0, 1)).AvailableFreeSpace
$claims = [int]($free / 4GB) + 20
New-Zip "$fx\left\liar.zip" { foreach ($i in 1..$claims) { Put "l$i" 'x' } }
$b = [IO.File]::ReadAllBytes("$fx\left\liar.zip"); $at = [BitConverter]::ToUInt32($b, $b.Length - 6)
while ($b[$at + 2] -eq 1) { $b[$at + 24] = 0xFE; $b[$at + 25] = $b[$at + 26] = $b[$at + 27] = 0xFF; $at += 46 + [BitConverter]::ToUInt16($b, $at + 28) + [BitConverter]::ToUInt16($b, $at + 30) + [BitConverter]::ToUInt16($b, $at + 32) }
[IO.File]::WriteAllBytes("$fx\left\liar.zip", $b)
$b = [IO.File]::ReadAllBytes("$fx\left\pack.zip"); $b[2000] = $b[2000] -bxor 0x55; [IO.File]::WriteAllBytes("$fx\left\wrong.zip", $b)
[IO.File]::WriteAllText("$fx\left\note.txt", 'note')
Set-Content -LiteralPath "$fx\left\pack.zip" -Stream Zone.Identifier -Value "[ZoneTransfer]`r`nZoneId=3"
New-Item -ItemType Junction -Path "$fx\right\trap" -Target "$fx\outside" | Out-Null
function Left { (Get-ChildItem "$fx\left" -File | Sort-Object Name | ForEach-Object { "$($_.Name) $($_.Length) $($_.LastWriteTimeUtc.Ticks)" }) -join "`n" }

function PathText { [W]::Text($script:pathL) }
function Go([string]$path) { [W]::SendMessage($script:main, 0x111, [IntPtr]3013, [IntPtr]::Zero) | Out-Null; $e = Ctl 5 0; [W]::SetText($e, 0x0C, [IntPtr]::Zero, $path) | Out-Null; Key @(0x0D) $e; Wait }
function Later([int]$a) { [W]::PostMessage($script:main, 0x111, [IntPtr](3000 + $a), [IntPtr]::Zero) | Out-Null }
function BoxText($d) { if ($d -ne [IntPtr]::Zero) { [W]::Text([W]::GetDlgItem($d, 0xFFFF)) } }
function Press([int]$id) { $d = Dialog; [W]::PostMessage([W]::GetDlgItem($d, $id), 0x00F5, 0, 0) | Out-Null; [void](WaitFor { [W]::FindWindow('#32770', 'Ferrum Navigator') -eq [IntPtr]::Zero }) }
function Ask([int]$a) { Later $a; [void](WaitFor { Shown 101 }) }
function To([string]$path) { [W]::SetText((C 101), 0x0C, [IntPtr]::Zero, $path) | Out-Null }
function Has([string]$rel, [string]$text) { (Read-Text "$fx\$rel") -eq $text }
$COPY = 27; $UNPACK = 38

$ErrorActionPreference = 'Stop'
try {
$before = Left
Launch @("`"$fx\left`"", "`"$fx\right`"")
# F5 in an archive
Go "$fx\left\pack.zip"; Goto 'docs'; Ask $COPY
Check 'F5 in an archive suggests the other panel' ([W]::Text((C 101)) -eq "$fx\right\") "to='$([W]::Text((C 101)))'"
Check 'and offers only what archives have' ((Shown 102) -and -not (Shown 103) -and -not (Shown 105) -and -not (Shown 109)) 'other options'
Shot 'unpack-ask'
Click 102; Click 1; [void](Closed)
Check 'a folder comes out complete' ((WaitFor { Has 'right\docs\deep\more.txt' 'more' }) -and (Has 'right\docs\readme.txt' $long)) 'files differ'
$f = Get-Item "$fx\right\docs\readme.txt"
Check 'with its date' ($f.LastWriteTime -eq [DateTime]::new(2024, 7, 15, 10, 30, 0)) "$($f.LastWriteTime)"
Check 'and the mark of a download' ((Get-Content -LiteralPath $f.FullName -Stream Zone.Identifier -ErrorAction SilentlyContinue) -contains 'ZoneId=3') 'no mark'
[IO.File]::WriteAllText("$fx\right\top.txt", 'mine')
Goto 'top'; Ask $COPY; Click 1
Check 'a file already there is asked about' ((WaitFor { Shown 104 }) -and (Has 'right\top.txt' 'mine')) 'no review'
Click 113; Click 1; [void](Closed)
Check 'and both can be kept' ((WaitFor { Has 'right\top (2).txt' 'top' }) -and (Has 'right\top.txt' 'mine')) 'files differ'
Goto 'top'; Ask $COPY; To 'sub\'; Click 1; [void](Closed)
Check 'a relative place starts beside the archive' (WaitFor { Has 'left\sub\top.txt' 'top' }) 'not there'
Remove-Item "$fx\left\sub" -Recurse
Later 35; Start-Sleep -Milliseconds 400; Key @(0x6A); Ask $COPY; Click 108; To "$fx\right\branch\"; Click 1; [void](Closed)
Check 'the branch view copies out with folders' ((WaitFor { Has 'right\branch\docs\deep\more.txt' 'more' }) -and (Has "right\branch\$umlaut" 'u')) "$((Get-ChildItem "$fx\right\branch" -Recurse -Name) -join ',')"
Later 35; Start-Sleep -Milliseconds 300

# Alt+F9
Go "$fx\left\pack.zip\docs"; Ask $UNPACK
Check 'Alt+F9 inside takes the whole archive' ([W]::Text((C 100)) -match 'Unpack .*pack\.zip' -and (Shown 109)) "text='$([W]::Text((C 100)))'"
Shot 'unpack-whole'
Click 1; [void](Closed)
Check 'into a folder with its name' ((WaitFor { Has "right\pack\$umlaut" 'u' }) -and (Has 'right\pack\docs\deep\more.txt' 'more') -and (Test-Path "$fx\right\pack\empty")) 'files differ'
Go "$fx\left"; Goto 'other'; Chord @(0x12) 0x78; Check "Alt+F9 opens the question" (WaitFor { Shown 101 }) "no window"
Click 109; To "$fx\right\flat"; Click 1
Check 'a name Windows cannot have is said' ((WaitFor { (Win) -ne [IntPtr]::Zero -and [W]::Text((C 100)) -match 'con\.txt: the name cannot be used' -and [W]::Text((C 100)) -match 'other\.zip: not everything in it: 1 with unsafe names' })) "text='$([W]::Text((C 100)))'"
Shot 'unpack-refused'
Click 1; [void](Closed)
Check 'without its own folder the files go straight in' ((WaitFor { Has 'right\flat\top.txt' 'other top' }) -and @(Get-ChildItem "$fx\right\flat").Count -eq 1) 'files differ'
Check 'nothing leaves the destination' (-not (Get-ChildItem $fx -Recurse -Filter 'escape*') -and -not (Test-Path (Join-Path $Root 'escape.txt'))) 'escaped'
Goto 'note'; Later $UNPACK; $t = BoxText (Dialog)
Check 'Alt+F9 on another file says what it needs' ($t -match 'cursor on an archive') "text='$t'"
Press 2

# A junction at the destination
Goto 'trap'; Ask $UNPACK; Click 109; Click 1
Check 'a junction in the way is a conflict' (WaitFor { Shown 104 }) 'no review'
Click 112; Click 1; [void](Closed)
Check 'and nothing goes through it' ((WaitFor { Has 'right\fine.txt' 'fine' }) -and -not (Get-ChildItem "$fx\outside")) 'went through'

# Damage
Go "$fx\left\wrong.zip\docs"; Goto 'readme'; Ask $COPY; To "$fx\right\wrong\"; Click 1
Check 'damaged contents stop with a question' ((WaitFor { Shown 131 }) -and [W]::Text((C 100)) -match 'damaged') "text='$([W]::Text((C 100)))'"
Click 131; [void](WaitFor { Shown 122 }); Click 1; [void](Closed)
Check 'and leave no file' (-not (Get-ChildItem "$fx\right\wrong" -Force)) 'something is there'

# Sizes
Go "$fx\left"; Goto 'huge'; Ask $UNPACK; Click 1; $t = BoxText (Dialog)
Check 'more than the limit asks first' ($t -match 'unpacks 3\.0 GB in 1 file' -and $t -notmatch 'free') "text='$t'"
Press 7; [void](Closed)
Check 'and No writes nothing' (-not (Test-Path "$fx\right\huge")) 'written'
Goto 'huge'; Ask $UNPACK; Click 1; Press 6
$ran = WaitFor { (Temps) -gt 0 }; if (WaitFor { Shown 120 } 3000) { Click 2 }
[void](WaitFor { Shown 122 }); if (Shown 122) { Click 1 }; [void](Closed)
Check 'stopping removes the unfinished file' ($ran -and (Temps) -eq 0 -and -not (Get-ChildItem "$fx\right\huge" -Force -ErrorAction SilentlyContinue)) "ran=$ran temps=$(Temps)"
Goto 'liar'; Ask $UNPACK; Click 1; $t = BoxText (Dialog)
Check 'more than the free space is said' ($t -match 'Only .* are free') "text='$t'"
Press 6; [void](WaitFor { Shown 132 }); $t = [W]::Text((C 100)); Click 132; [void](WaitFor { Shown 122 } 20000); Click 1; [void](Closed)
Check 'a false size is found out' ($t -match 'size of this file is not as recorded' -and -not (Get-ChildItem "$fx\right\liar" -Force)) "text='$t'"
$sw = [Diagnostics.Stopwatch]::StartNew(); Goto 'many'; Ask $UNPACK; $sw.Restart(); Click 1; [void](WaitFor { (Win) -eq [IntPtr]::Zero } 30000); $took = $sw.ElapsedMilliseconds
Write-Host "INFO 3,000 small files: $took ms"
Check '3,000 files come out' (@(Get-ChildItem "$fx\right\many" -Recurse -File).Count -eq 3000) 'count differs'
Quit
Check 'the archives are as they were' ((Left) -eq $before -and (Temps) -eq 0) 'changed'
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Clean
if ((Test-Path "$TestWork\jobs") -and -not (Get-ChildItem "$TestWork\jobs")) { Remove-Item "$TestWork\jobs" }
Write-Host "$failures failure(s)"
exit $failures
