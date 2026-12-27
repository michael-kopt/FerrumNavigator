# Marking with Ctrl+A and Space, the pack window with its formats, the order of
# columns, and the colors of all tool windows. Run it in the virtual machine
# (run-vm.ps1 -Names look).
param([string]$Exe, [string]$Root, [string]$WinRar)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'look-fixture'; $out = Join-Path $TestRoot 'out'; $L = "$fx\left"; $R = "$fx\right"
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
foreach ($d in "$L\docs\deep", "$L\docs\none", $R, "$fx\x") { [void][IO.Directory]::CreateDirectory($d) }
foreach ($n in 'docs\read.txt', 'docs\deep\more.log', 'alpha.txt', 'beta.log', 'gamma.txt') { [IO.File]::WriteAllText("$L\$n", "text of $n") }
[IO.File]::WriteAllText("$L\docs\deep\long.txt", 'line of text ' * 5000)
[IO.File]::WriteAllText("$R\alpha.txt", 'other')
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-look-$PID.ini"
Set-Content $env:FERRUM_SETTINGS "version=1`ntheme=light`n$(if ($WinRar) { "winrar=$WinRar`n" })end`n"
function Rect($h) { $r = New-Object F+RECT; [void][F]::GetWindowRect($h, [ref]$r); $r }
function Bitmap($h) { $r = Rect $h; $b = [Drawing.Bitmap]::new($r.R - $r.L, $r.B - $r.T); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen($r.L, $r.T, 0, 0, $b.Size); $g.Dispose(); $b }
function Picture($h, $name) { Start-Sleep -Milliseconds 350; $b = Bitmap $h; $b.Save("$out\$name.png"); $b.Dispose() }
# Share of the bright points in the window below its title, in percent.
function Bright($h) { $b = Bitmap $h; $n = 0; $all = 0
    for ($y = 40; $y -lt $b.Height - 12; $y += 5) { for ($x = 12; $x -lt $b.Width - 12; $x += 5) { $all++; $c = $b.GetPixel($x, $y); if ($c.R + $c.G + $c.B -gt 540) { $n++ } } }
    $b.Dispose(); [int](100 * $n / $all) }
function Cmd([int]$id) { [void][W]::PostMessage($main, 0x111, [IntPtr]$id, [IntPtr]::Zero); Start-Sleep -Milliseconds 350 }
function Act([int]$a) { Cmd (3000 + $a) }
function Status { [W]::Text($script:statusL) }
function SetTo([string]$path) { [W]::SetText((C 101), 0x0C, [IntPtr]::Zero, $path) | Out-Null }
function To { [W]::Text((C 101)) }
function On([int]$id) { [int][W]::SendMessage((C $id), 0xF0, 0, 0) -eq 1 }
function Tar([string]$file) { [void][IO.Directory]::CreateDirectory("$fx\x"); [IO.Directory]::Delete("$fx\x", $true); [void][IO.Directory]::CreateDirectory("$fx\x")
    & "$env:SystemRoot\System32\tar.exe" -xf $file -C "$fx\x" 2>&1 | Out-Null
    (Get-ChildItem "$fx\x" -Recurse -File | ForEach-Object { $_.FullName.Substring("$fx\x".Length + 1) } | Sort-Object) -join '|' }
function Marks { if ((Status) -match '(\d+) of (\d+) files?, (\d+) of (\d+) folder') { "$($Matches[1])/$($Matches[2]) $($Matches[3])/$($Matches[4])" } else { Status } }
function Shut($class) { $h = [V]::FindWindowW($class, [IntPtr]::Zero); if ($h -ne [IntPtr]::Zero) { [void][W]::PostMessage($h, 0x10, 0, 0); [void](WaitFor { [V]::FindWindowW($class, [IntPtr]::Zero) -eq [IntPtr]::Zero }) } }
$ErrorActionPreference = 'Stop'
try {
Launch @("`"$L`"", "`"$R`"")
$listL = $script:listL; $main = $script:main

# Marks
Chord @(0x11) 0x41
Check 'Ctrl+A marks all files and folders' ((Marks) -eq '3/3 1/1') "status='$(Status)'"
Picture $main 'look-light'
Act 18; Check 'they can be unmarked again' ((Status) -notmatch 'marked') "status='$(Status)'"
Goto 'docs'; $row = Focused; Chord @() 0x20
Check 'Space marks a folder and goes down' ((Focused) -eq $row + 1 -and (Marks) -eq '0/3 1/1') "row=$(Focused) after $row, status='$(Status)'"
$want = 65000 + (Get-Item "$L\docs\read.txt").Length + (Get-Item "$L\docs\deep\more.log").Length
$size = { [F]::Item($listL, $row, 2) -replace '\D' }
Check 'and shows how large it is' (WaitFor { (& $size) -eq "$want" }) "size='$([F]::Item($listL, $row, 2))' want=$want"
$row = Focused; Chord @() 0x20
Check 'Space marks a file and goes down' ((Focused) -eq $row + 1 -and (Marks) -eq '1/3 1/1') "row=$(Focused) status='$(Status)'"
Picture $main 'look-space'
Key @(0x24); $row = Focused; Chord @() 0x20
Check 'on the line of the parent folder it only goes down' ((Marks) -eq '1/3 1/1' -and (Focused) -eq 1) "row=$(Focused) status='$(Status)'"
Act 56; Act 18

# Columns
Chord @(0x11) 0x42; [void](WaitFor { (Status) -notmatch 'scanning' }); Start-Sleep -Milliseconds 300
$header = [W]::SendMessage($listL, 0x101F, 0, 0); $order = @(0..5 | ForEach-Object { [int][W]::SendMessage($header, 0x120F, [IntPtr]$_, [IntPtr]0) }) -join ' '
Check 'in a branch view Ext follows the name' ($order -eq '0 1 5 2 3 4') "order=$order"
Picture $main 'look-branch'
Choose 4011; Choose 4002; Picture $main 'look-branch-dark'; Choose 4009; Choose 4011
Chord @(0x11) 0x42; Start-Sleep -Milliseconds 300

# Packing
function Pack([string[]]$names) { Act 56; Act 18; foreach ($n in $names) { Goto $n; Key @(0x2D) }; Act 39; [void](WaitFor { Shown 101 }) }
Pack 'alpha'
Check 'one file starts as ZIP, others can be chosen' ((To) -eq "$R\alpha.zip" -and (On 170) -and [W]::IsWindowEnabled((C 175))) "to='$(To)'"
Check 'RAR only when WinRAR is there' ([W]::IsWindowEnabled((C 172)) -eq [bool]$WinRar) "enabled=$([W]::IsWindowEnabled((C 172)))"
Picture (Win) 'look-pack-light'
$seen = foreach ($id in 171..175) { if ([W]::IsWindowEnabled((C $id))) { Click $id; Split-Path (To) -Leaf } }
Check 'the name follows the packer' (($seen -join ' ') -eq "alpha.7z $(if ($WinRar) { 'alpha.rar ' })alpha.tar alpha.tgz alpha.txt.gz") "names=$($seen -join ' ')"
Click 1; [void](Closed)
Check 'GZ holds the file' ((WaitFor { Test-Path "$R\alpha.txt.gz" }) -and $(
    $z = [IO.Compression.GZipStream]::new([IO.File]::OpenRead("$R\alpha.txt.gz"), [IO.Compression.CompressionMode]::Decompress); $s = [IO.StreamReader]::new($z); $t = $s.ReadToEnd(); $s.Dispose(); $t -eq 'text of alpha.txt')) "text='$t'"
$all = 'alpha.txt|docs\deep\long.txt|docs\deep\more.log|docs\read.txt'
foreach ($x in @(171, '7z'), @(173, 'tar'), @(174, 'tgz'), @(172, 'rar')) {
    if ($x[0] -eq 172 -and -not $WinRar) { continue }
    Pack 'docs', 'alpha'
    if ($x[0] -eq 171) { Check 'GZ is not offered for several' (-not [W]::IsWindowEnabled((C 175)) -and (On 174)) "tgz=$(On 174)" }
    Click $x[0]; SetTo "$R\all"; Click 1; [void](Closed)
    $there = WaitFor { Test-Path "$R\all.$($x[1])" }; $found = if ($there) { Tar "$R\all.$($x[1])" }
    Check "Windows reads our .$($x[1])" ($found -eq $all) "found='$found'"
}
Pack 'docs', 'alpha'; Click 171; SetTo "$R\all.7z"; Click 1; $d = Dialog; $t = if ($d -ne [IntPtr]::Zero) { [W]::Text([W]::GetDlgItem($d, 0xFFFF)) }
Check 'an archive that is there is not replaced' ($t -match 'only be added to ZIP') "text='$t'"
[void][W]::PostMessage([W]::GetDlgItem($d, 2), 0xF5, 0, 0); Start-Sleep -Milliseconds 300
Click 180; $star = To; Click 1; [void](Closed)
Check 'each into an archive of its own' ($star -eq "$R\*.7z" -and (WaitFor { (Test-Path "$R\docs.7z") -and (Test-Path "$R\alpha.7z") }) -and (Tar "$R\docs.7z") -eq 'docs\deep\long.txt|docs\deep\more.log|docs\read.txt') "to='$star'"
Pack 'beta', 'docs'; Click 174; Click 179; SetTo "$R\moved.tgz"; Click 1; [void](Closed)
Check 'moving deletes what was packed' ((WaitFor { -not (Test-Path "$L\docs") }) -and -not (Test-Path "$L\beta.log") -and (Test-Path "$L\alpha.txt") -and (Tar "$R\moved.tgz") -eq 'beta.log|docs\deep\long.txt|docs\deep\more.log|docs\read.txt') "left=$((Get-ChildItem $L -Name) -join ',')"
Check 'no temporary files stay' ((Temps) -eq 0) "temps=$(Temps)"

# Colors
Act 18; Goto 'alpha'
$windows = @(
    @('ask', { Act 27 }, { Win }, { [void][W]::PostMessage((Win), 0x10, 0, 0); [void](Closed) }),
    @('pack', { Act 39 }, { Win }, { [void][W]::PostMessage((Win), 0x10, 0, 0); [void](Closed) }),
    @('find', { Act 32 }, { [V]::FindWindowW('FerrumFind', [IntPtr]::Zero) }, { Shut 'FerrumFind' }),
    @('rename', { Act 56; Act 37 }, { [V]::FindWindowW('FerrumRename', [IntPtr]::Zero) }, { Shut 'FerrumRename' }),
    @('sync', { Act 42; Start-Sleep -Milliseconds 400; $s = [V]::FindWindowW('FerrumSync', [IntPtr]::Zero); [void][W]::PostMessage($s, 0x111, [IntPtr]1, [IntPtr]::Zero); Start-Sleep -Milliseconds 900 }, { [V]::FindWindowW('FerrumSync', [IntPtr]::Zero) }, { Shut 'FerrumSync' }),
    @('transfers', { Act 55 }, { [V]::FindWindowW('FerrumBackground', [IntPtr]::Zero) }, { Shut 'FerrumBackground' }))
foreach ($theme in @('dark', 4002), @('light', 4009)) {
    Choose $theme[1]
    foreach ($w in $windows) {
        [void][W]::Front($main); & $w[1]; $h = [IntPtr]::Zero; [void](WaitFor { ($script:h = & $w[2]) -ne [IntPtr]::Zero -and (Visible $script:h) }); $h = & $w[2]
        if ($h -eq [IntPtr]::Zero) { Check "$($w[0]) opens in $($theme[0])" $false 'no window'; continue }
        [void][W]::Front($h); Picture $h "look-$($w[0])-$($theme[0])"; $share = Bright $h
        if ($theme[0] -eq 'dark') { Check "the window '$($w[0])' is dark" ($share -lt 12) "bright=$share%" } else { Check "the window '$($w[0])' is light" ($share -gt 75) "bright=$share%" }
        if ($w[0] -eq 'find' -and $theme[0] -eq 'dark') { Choose 4009; $now = Bright $h; Choose 4002; Check 'an open window follows the theme' ($now -gt 75 -and (Bright $h) -lt 12) "light=$now% dark=$(Bright $h)%" }
        & $w[3]
    }
}
Choose 4002; Picture $main 'look-dark'
Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
Write-Host "$failures failure(s)"
exit $failures
