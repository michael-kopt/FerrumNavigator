# New folder, messages, "Overwrite all", the locked separator, sizes being
# added up and windows in the middle of the screen. Run it in the virtual
# machine (run-vm.ps1 -Names dialogs).
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'dialogs-fixture'; $out = Join-Path $TestRoot 'out'; $L = "$fx\left"; $R = "$fx\right"
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
foreach ($d in "$L\Trip [2026]", $R) { [void][IO.Directory]::CreateDirectory($d) }
foreach ($n in 'one', 'two', 'three') { [IO.File]::WriteAllText("$L\$n.txt", "left $n"); [IO.File]::WriteAllText("$R\$n.txt", 'right') }
$ini = "$fx\fn.ini"; $oldFile = $env:FERRUM_SETTINGS; $env:FERRUM_SETTINGS = $ini
[IO.File]::WriteAllText($ini, "version=1`ntheme=dark`nlock_split=1`nend`n")
$MOVE = 0x200; $DOWN = 0x201; $UP = 0x202
function Folder { [W]::FindWindow('#32770', 'New folder') }
function Name { [W]::GetDlgItem((Folder), 101) }
function OpenFolder { Chord @() 0x76; [void](WaitFor { (Folder) -ne [IntPtr]::Zero }) }
function Push($d, [int]$id) { [void][W]::PostMessage([W]::GetDlgItem($d, $id), 0xF5, 0, 0); Start-Sleep -Milliseconds 400 }
function Rect($h) { $r = New-Object F+RECT; [void][F]::GetWindowRect($h, [ref]$r); $r }
function Off($h) { $r = Rect $h; $a = [Windows.Forms.Screen]::PrimaryScreen.WorkingArea; $x = ($r.L + $r.R - $a.Left - $a.Right) / 2; $y = ($r.T + $r.B - $a.Top - $a.Bottom) / 2; "$x,$y" }
function Centered($h) { $x, $y = (Off $h) -split ','; $h -ne [IntPtr]::Zero -and [Math]::Abs([double]$x) -le 2 -and [Math]::Abs([double]$y) -le 2 }
function Picture($name) { Start-Sleep -Milliseconds 300; $s = [Windows.Forms.Screen]::PrimaryScreen.Bounds; $b = [Drawing.Bitmap]::new($s.Width, $s.Height); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen(0, 0, 0, 0, $b.Size); $g.Dispose(); $b.Save("$out\dialogs-$name.png"); $b.Dispose() }
function Drag([int]$by) { $m = Rect $main; $r = Rect (Ctl 1 0); $pt = [int[]](0, 0); [void][D]::ClientToScreen($main, $pt); $x = $r.R - $pt[0] + 2
    # Capturing the mouse reports where the pointer really is.
    [Windows.Forms.Cursor]::Position = [Drawing.Point]::new($pt[0] + $x + $by, $pt[1] + 300)
    foreach ($step in @(@($DOWN, 0), @($MOVE, $by), @($UP, $by))) { [void][W]::SendMessage($main, $step[0], [IntPtr]1, [IntPtr]((300 -shl 16) + $x + $step[1])) }; Start-Sleep -Milliseconds 200; (Rect (Ctl 1 0)).R - $r.R }
$ErrorActionPreference = 'Stop'
try {
Launch @("`"$L`"", "`"$R`"")

# New folder
Goto 'Trip'; OpenFolder
Check 'F7 offers the name under the cursor, brackets and all' ([W]::Text((Name)) -eq 'Trip [2026]') ([W]::Text((Name)))
Check 'in the middle of the screen' (Centered (Folder)) (Off (Folder))
Picture 'folder'
[void][W]::PostMessage([W]::GetDlgItem((Folder), 102), 0xF5, 0, 0); Start-Sleep -Milliseconds 500; Picture 'folder-menu'
$menu = [V]::FindWindowW('#32768', [IntPtr]::Zero); Check '+ shows a menu' ($menu -ne [IntPtr]::Zero -and (Visible $menu)) 'none'
Chord @() 0x28 (Folder); Chord @() 0x0D (Folder); Start-Sleep -Milliseconds 300
Check 'what is chosen takes the place of the selected text' ([W]::Text((Name)) -eq '[N]') ([W]::Text((Name)))
[void][W]::SetText((Name), 0x0C, [IntPtr]::Zero, '<1-3>part'); Push (Folder) 1; $d = Dialog
Check 'a range without a counter is explained' ([W]::Text([W]::GetDlgItem($d, 0xFFFF)) -match '\[C\]') ([W]::Text([W]::GetDlgItem($d, 0xFFFF)))
[void][W]::PostMessage($d, 0x111, [IntPtr]2, [IntPtr]::Zero); Start-Sleep -Milliseconds 300
[void][W]::SetText((Name), 0x0C, [IntPtr]::Zero, '<1-3>part[C]'); Push (Folder) 1; Wait
Check 'it makes three folders' ((Folder) -eq [IntPtr]::Zero -and (WaitFor { @(Get-ChildItem $L -Directory -Filter 'part*').Count -eq 3 })) ((Get-ChildItem $L -Name) -join ',')
Check 'with the cursor on the first' (WaitFor { [F]::Item($listL, (Focused), 0) -eq 'part1' }) ([F]::Item($listL, (Focused), 0))
OpenFolder; $n = [int][W]::SendMessage((Name), 0x146, 0, 0); Check 'the window remembers what was typed' ($n -eq 1) "items=$n"; Push (Folder) 2

# Deleting
Goto 'part3'; Chord @() 0x77; $d = Dialog
Check 'the question is in the middle of the screen' (Centered $d) (Off $d)
Picture 'delete'
[Windows.Forms.Clipboard]::Clear(); Chord @(0x11) 0x43 $d; Check 'Ctrl+C copies it' ([Windows.Forms.Clipboard]::GetText() -match 'Recycle Bin') ([Windows.Forms.Clipboard]::GetText())
Chord @() 0x1B $d; Check 'Esc is No' (-not (Visible $d) -and [IO.Directory]::Exists("$L\part3")) 'open or gone'
Chord @(0x10) 0x77; $d = Dialog; Picture 'forever'; Chord @() 0x0D $d; Check 'Enter does not delete for good' (-not (Visible $d) -and [IO.Directory]::Exists("$L\part3")) 'open or gone'
Chord @(0x10) 0x77; $d = Dialog; $said = [W]::Text([W]::GetDlgItem($d, 0xFFFF)); Chord @() 0x59 $d; Check 'Y does' (WaitFor { -not [IO.Directory]::Exists("$L\part3") }) "question open=$(Visible $d) said='$said' now='$([W]::Text([W]::GetDlgItem((Dialog), 0xFFFF)))' focus=$([W]::Text([W]::Focus($main)))"

# Overwrite all
foreach ($n in 'one', 'two', 'three') { Goto $n; Key @(0x2D) }
Chord @() 0x74; [void](WaitFor { Shown 101 }); Check 'the copy window is in the middle' (Centered (Win)) (Off (Win))
Click 1; [void](WaitFor { Shown 104 }); Start-Sleep -Milliseconds 300
Check 'so is the one with the conflicts' (Centered (Win)) (Off (Win))
Picture 'conflict'
Click 115
Check 'Overwrite all replaces everything at once' ((Closed) -and -not (@('one', 'two', 'three') | Where-Object { (Read-Text "$R\$_.txt") -ne "left $_" })) ((Get-ChildItem $R | ForEach-Object { Read-Text $_.FullName }) -join ',')

# Separator
$moved = Drag 90; Check 'a locked separator stays' ($moved -eq 0) "moved=$moved"
Quit
[IO.File]::WriteAllText($ini, "version=1`ntheme=light`nend`n")
Launch @("`"$env:SystemRoot`"", "`"$R`"")
$moved = Drag 90; Check 'without the lock it moves' ($moved -gt 60) "moved=$moved"; Picture 'separator'

# Sizes; the folder of Windows is only read
Goto 'WinSxS'; $row = Focused; Key @(0x20); $seen = ''
[void](WaitFor { $script:seen = [F]::Raw($listL, $row, 2); $script:seen -eq '?' } 3000)
Check 'the size column shows ? meanwhile' ($seen -eq '?') "shows '$seen'"
Goto 'WinSxS'; Chord @(0x11) 0x51; Start-Sleep -Milliseconds 700; Picture 'counting'
Check 'and then the size' (WaitFor { [F]::Raw($listL, $row, 2) -match '^\d[\d.,\s]+$' } 90000) ([F]::Raw($listL, $row, 2))
Chord @(0x11) 0x51; Quit
Launch @("`"$L`"", "`"$R`""); Goto 'one'; OpenFolder; Picture 'folder-light'; Push (Folder) 2; Chord @() 0x77; $d = Dialog; Picture 'delete-light'; Chord @() 0x1B $d; Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }; $env:FERRUM_SETTINGS = $oldFile }
$ErrorActionPreference = 'Continue'
Start-Sleep -Milliseconds 300
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
Write-Host "$failures failure(s)"
exit $failures
