# M3 slice 4: F5 copy, F6 move, Shift+F6 rename, conflicts, errors,
# progress, and dropping files into a panel. Run with pwsh -STA.
param([string]$Exe, [string]$Root, [string]$Shots)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot "common-copy.ps1")
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'copy-fixture'
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
$L = "$fx\left"; $R = "$fx\right"
New-Item -ItemType Directory "$L\folder\deep", $R -Force | Out-Null
foreach ($n in 'alpha.txt', 'beta.txt', 'held.txt', 'name.old.txt', 'zeta.txt') { Set-Content "$L\$n" "left $n" -NoNewline }
Set-Content "$L\folder\deep\in.txt" 'deep' -NoNewline
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-copy-$PID.ini"

$ErrorActionPreference = 'Stop'
try {
Launch @("`"$L`"", "`"$R`"")
$listL = $script:listL; $listR = Ctl 1 1; $main = $script:main

# The question
Open 'alpha' 0x74
Check 'F5 asks, naming the file' ([W]::Text((C 100)) -match 'Copy "alpha.txt"') "text='$([W]::Text((C 100)))'"
Check 'and suggests the other panel' ([W]::Text((C 101)) -eq "$R\") "to='$([W]::Text((C 101)))'"
Check 'the main window waits' (-not [W]::IsWindowEnabled($main)) 'enabled'
Check 'the target field has the focus' ([W]::Focus($main) -eq [W]::GetDlgItem((C 101), 1001)) 'elsewhere'
Chord @() 0x1B (Win)
Check 'Esc closes, nothing is copied' ((Closed) -and @(Get-ChildItem $R).Count -eq 0) 'still open or copied'
Check 'the panel has the keyboard again' ([W]::IsWindowEnabled($main) -and [W]::Focus($main) -eq $listL) 'no focus'

# Copy
Open 'alpha' 0x74; Chord @() 0x0D (Win)
Check 'Enter copies' (WaitFor { (Read-Text "$R\alpha.txt") -eq 'left alpha.txt' }) 'missing'
Check 'the window goes by itself' (Closed) 'still open'
Check 'the other panel shows it' (WaitFor { [int][W]::SendMessage($listR, 0x1004, 0, 0) -eq 2 }) 'not listed'

# Conflicts
Set-Content "$R\alpha.txt" 'right' -NoNewline
Goto 'alpha'; Key @(0x2D); Key @(0x2D)      # marks alpha and beta
Chord @() 0x74; [void](WaitFor { Shown 101 })
Shot "ask"
Check 'marks are counted' ([W]::Text((C 100)) -match '2 items') "text='$([W]::Text((C 100)))'"
Click 1; [void](WaitFor { Shown 104 })
Check 'an existing file stops for a decision' ((Shown 104) -and [int][W]::SendMessage((C 104), 0x1004, 0, 0) -eq 1 -and [F]::Item((C 104), 0, 0) -eq 'alpha.txt') "text='$([W]::Text((C 100)))'"
Check 'both sides are shown' ([F]::Item((C 104), 0, 1) -match '14 B' -and [F]::Item((C 104), 0, 2) -match '5 B') "new='$([F]::Item((C 104), 0, 1))' old='$([F]::Item((C 104), 0, 2))'"
Check 'nothing was written yet' ((Read-Text "$R\alpha.txt") -eq 'right' -and -not (Test-Path "$R\beta.txt")) 'written'
Check 'Continue waits for the decision' (-not [W]::IsWindowEnabled((C 1))) 'enabled'
Click 112
Shot "review"
Check 'Skip decides' ([W]::IsWindowEnabled((C 1)) -and [F]::Item((C 104), 0, 3) -eq 'Skip') "do='$([F]::Item((C 104), 0, 3))'"
Chord @() 0x0D (Win)
Check 'the other file is copied' ((Closed) -and (WaitFor { Test-Path "$R\beta.txt" })) 'missing'
Check 'the skipped one is untouched' ((Read-Text "$R\alpha.txt") -eq 'right') 'changed'
Check 'the marks are gone' (WaitFor { [W]::Text($statusL) -notmatch 'marked|selected' }) "status='$([W]::Text($statusL))'"
Open 'alpha' 0x74; Click 1; [void](WaitFor { Shown 104 }); Click 113; Click 1
Check 'Keep both adds a number' ((Closed) -and (WaitFor { (Read-Text "$R\alpha (2).txt") -eq 'left alpha.txt' }) -and (Read-Text "$R\alpha.txt") -eq 'right') 'missing or changed'
Open 'alpha' 0x74; Click 1; [void](WaitFor { Shown 104 }); Click 110; Click 1
Check 'Overwrite replaces' ((Closed) -and (WaitFor { (Read-Text "$R\alpha.txt") -eq 'left alpha.txt' })) "text='$(Read-Text "$R\alpha.txt")'"

# Refusals
Open 'folder' 0x74; [W]::SetText((C 101), 0x0C, [IntPtr]::Zero, "$L\folder\deep\") | Out-Null; Click 1
Check 'a folder cannot go into itself' ((WaitFor { Shown 122 }) -and [W]::Text((C 122)) -match 'into itself') 'no report'
Chord @() 0x1B (Win); [void](Closed)
Open 'zeta' 0x74; [W]::SetText((C 101), 0x0C, [IntPtr]::Zero, "$R\a*b") | Out-Null; Click 1
$d = Dialog
Check 'a bad name is explained and can be fixed' ($d -ne [IntPtr]::Zero -and [W]::Text([W]::GetDlgItem($d, 0xFFFF)) -match "'\*'" -and (Shown 101)) 'no message'
if ($d -ne [IntPtr]::Zero) { [W]::PostMessage([W]::GetDlgItem($d, 2), 0x00F5, 0, 0) | Out-Null; Start-Sleep -Milliseconds 200 }
[W]::SetText((C 101), 0x0C, [IntPtr]::Zero, "$R\made\here.txt") | Out-Null; Click 1
Check 'a new name in a new folder works' ((Closed) -and (WaitFor { Test-Path "$R\made\here.txt" })) 'missing'

# Move
Open 'folder' 0x75
Check 'F6 asks to move' ([W]::Text((C 100)) -match 'Move "folder"' -and [W]::Text((C 1)) -eq 'Move') "text='$([W]::Text((C 100)))'"
Chord @() 0x0D (Win)
Check 'the whole folder moves' ((Closed) -and (WaitFor { (Read-Text "$R\folder\deep\in.txt") -eq 'deep' -and -not (Test-Path "$L\folder") })) 'not moved'

# A locked file
$lock = [IO.File]::Open("$L\held.txt", 'Open', 'Read', 'None')
Open 'held' 0x74; Click 1
Check 'a locked file stops with a question' ((WaitFor { Shown 130 }) -and [W]::Text((C 100)) -match 'held.txt') 'no question'
Shot "question"
Check 'the panels can be used meanwhile' ([W]::IsWindowEnabled($main)) 'disabled'
Click 130
Check 'Retry asks again while it is locked' (WaitFor { Shown 130 }) 'no question'
$lock.Dispose(); Click 130
Check 'and succeeds once it is free' ((Closed) -and (WaitFor { Test-Path "$R\held.txt" })) 'missing'
$lock = [IO.File]::Open("$L\zeta.txt", 'Open', 'Read', 'None')
Open 'zeta' 0x74; Click 1; [void](WaitFor { Shown 130 }); Click 131
[void](WaitFor { Shown 122 }); Shot "report"
Check 'Skip ends with a report' ((WaitFor { Shown 122 }) -and [W]::Text((C 122)) -match 'zeta.txt') "text='$([W]::Text((C 122)))'"
$lock.Dispose(); Chord @() 0x0D (Win); [void](Closed)

# Rename
Goto 'name'
Chord @(0x10) 0x75; $prompt = Ctl 4 0
$sel = [int][W]::SendMessage($prompt, 0x00B0, 0, 0)
Check 'Shift+F6 offers the name without its extension selected' ((Visible $prompt) -and [W]::Text($prompt) -eq 'name.old.txt' -and ($sel -shr 16) -eq 8 -and ($sel -band 0xFFFF) -eq 0) "text='$([W]::Text($prompt))' sel=$sel"
[W]::SetText($prompt, 0x0C, [IntPtr]::Zero, 'beta.txt') | Out-Null
[W]::PostMessage($prompt, 0x100, [IntPtr]0x0D, [IntPtr]1) | Out-Null
$d = Dialog
Check 'an existing name is refused' ($d -ne [IntPtr]::Zero -and [W]::Text([W]::GetDlgItem($d, 0xFFFF)) -match 'already exists') 'no message'
if ($d -ne [IntPtr]::Zero) { [W]::PostMessage([W]::GetDlgItem($d, 2), 0x00F5, 0, 0) | Out-Null; Start-Sleep -Milliseconds 200 }
[W]::SetText($prompt, 0x0C, [IntPtr]::Zero, 'Renamed.txt') | Out-Null
[W]::PostMessage($prompt, 0x100, [IntPtr]0x0D, [IntPtr]1) | Out-Null
Check 'Enter renames' (WaitFor { (Test-Path "$L\Renamed.txt") -and -not (Test-Path "$L\name.old.txt") }) 'not renamed'
Check 'the cursor stays on it' (WaitFor { [F]::Item($listL, (Focused), 0) -ceq 'Renamed' }) "cursor='$([F]::Item($listL, (Focused), 0))'"
Chord @(0x10) 0x75
[W]::SetText($prompt, 0x0C, [IntPtr]::Zero, 'RENAMED.txt') | Out-Null
[W]::PostMessage($prompt, 0x100, [IntPtr]0x0D, [IntPtr]1) | Out-Null
Check 'case alone can change' (WaitFor { @(Get-ChildItem $L -Name) -ccontains 'RENAMED.txt' }) 'unchanged'
Check 'no window was needed' ((Win) -eq [IntPtr]::Zero) 'a window is open'
[W]::PostMessage($main, 0x111, [IntPtr]3034, 0) | Out-Null; Start-Sleep -Milliseconds 300
Check 'Rename from the menu keeps its prompt open' (Visible $prompt) 'closed at once'
[W]::PostMessage($prompt, 0x100, [IntPtr]0x1B, [IntPtr]1) | Out-Null; Start-Sleep -Milliseconds 200

# Dropping: a real mouse drag from the left panel to the right one
$screen = [Windows.Forms.SystemInformation]::VirtualScreen
function Mouse([int]$x, [int]$y) { [D]::mouse_event(0xC001, [int](($x - $screen.Left) * 65535 / ($screen.Width - 1)), [int](($y - $screen.Top) * 65535 / ($screen.Height - 1)), 0, [UIntPtr]::Zero) }
function Drag([int]$fromRow, [int[]]$to) {
    if (-not [W]::Front($main)) { throw 'not in front: input not sent' }
    $r = [D]::ItemRect($listL, $fromRow); $pt = [int[]]@(($r[0] + 60), [int](($r[1] + $r[3]) / 2)); [void][D]::ClientToScreen($listL, $pt)
    Mouse $pt[0] $pt[1]; Start-Sleep -Milliseconds 80; [D]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero)
    for ($i = 1; $i -le 15; $i++) { Mouse ($pt[0] + ($to[0] - $pt[0]) * $i / 15) ($pt[1] + ($to[1] - $pt[1]) * $i / 15); Start-Sleep -Milliseconds 20 }
    Start-Sleep -Milliseconds 200; [D]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 300
}
function RowOf($list, $name) { $n = [int][W]::SendMessage($list, 0x1004, 0, 0); for ($i = 0; $i -lt $n; $i++) { if ([F]::Item($list, $i, 0) -eq $name) { return $i } }; -1 }
$rows = [int][W]::SendMessage($listR, 0x1004, 0, 0)
$last = [D]::ItemRect($listR, $rows - 1); $below = [int[]]@(($last[0] + 60), ($last[3] + 60)); [void][D]::ClientToScreen($listR, $below)
Drag (RowOf $listL 'RENAMED') $below
Check 'a drop asks to copy into the panel' ((WaitFor { Shown 101 }) -and [W]::Text((C 101)) -eq "$R\" -and [W]::Text((C 1)) -eq 'Copy') "to='$([W]::Text((C 101)))'"
if (Shown 101) { Chord @() 0x0D (Win) }
Check 'and Enter copies' (WaitFor { Test-Path "$R\RENAMED.txt" }) 'missing'
[void](Closed); Start-Sleep -Milliseconds 300
$f = [D]::ItemRect($listR, (RowOf $listR 'folder')); $on = [int[]]@(($f[0] + 60), [int](($f[1] + $f[3]) / 2)); [void][D]::ClientToScreen($listR, $on)
Drag (RowOf $listL 'zeta') $on
Check 'on a folder it goes into that folder' ((WaitFor { Shown 101 }) -and [W]::Text((C 101)) -eq "$R\folder\") "to='$([W]::Text((C 101)))'"
if (Shown 101) { Chord @() 0x1B (Win) }; [void](Closed)

# A long copy: progress, Stop, and closing the app
$big = [IO.File]::Create("$L\big.bin"); $block = New-Object byte[] (16MB); (New-Object Random 1).NextBytes($block)
for ($i = 0; $i -lt 192; $i++) { $big.Write($block, 0, $block.Length) }; $big.Dispose()
[void](WaitFor { (RowOf $listL 'big') -ge 0 })
Open 'big' 0x74; Click 1
$seen = WaitFor { Shown 120 } 4000
if ($seen) { Start-Sleep -Milliseconds 150; $detail = [W]::Text((C 121)); $total = [W]::Text((C 145)); Shot "progress"; Click 2 }
Check 'a long copy shows its progress' ($seen -and $detail -match '^Copy' -and $total -match '/ 3,?072.0 M') "seen=$seen detail='$detail' total='$total'"
Check 'Stop leaves no part of it' ((WaitFor { (Shown 122) -or (Win) -eq [IntPtr]::Zero }) -and (WaitFor { (Temps) -eq 0 }) -and -not (Test-Path "$R\big.bin")) "temps=$(Temps)"
if ((Win) -ne [IntPtr]::Zero) { Chord @() 0x0D (Win); [void](Closed) }
Open 'big' 0x75; [W]::SetText((C 101), 0x0C, [IntPtr]::Zero, "$R\") | Out-Null; Chord @() 0x1B (Win); [void](Closed)
Open 'big' 0x74; Click 1; [void](WaitFor { Shown 120 } 4000)
[W]::PostMessage($main, 0x10, 0, 0) | Out-Null; $d = Dialog
$asked = $d -ne [IntPtr]::Zero -and [W]::Text([W]::GetDlgItem($d, 0xFFFF)) -match 'Stop and exit'
if ($asked) { [W]::PostMessage([W]::GetDlgItem($d, 6), 0x00F5, 0, 0) | Out-Null }
Check 'closing during a copy asks first' $asked 'no question'
Check 'then stops cleanly and exits' ($p.WaitForExit(5000) -and (Temps) -eq 0 -and -not (Test-Path "$R\big.bin") -and (Test-Path "$L\big.bin")) "exited=$($p.HasExited) temps=$(Temps)"
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }; if ($lock) { $lock.Dispose() } }
$ErrorActionPreference = 'Continue'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
Write-Host "$failures failure(s)"
exit $failures
