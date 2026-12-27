# The drive bar, matching tab strips, the menus of tabs and of the gap, the
# Attr column and the column options. Uses the real mouse: run it in the
# virtual machine (run-vm.ps1 -Names tabs).
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'tabs-fixture'; $out = Join-Path $TestRoot 'out'
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$fx\docs\old", "$fx\other" -Force | Out-Null
foreach ($n in 'alpha.txt', 'beta.markdown', 'gamma.pdf') { Set-Content "$fx\$n" $n -NoNewline }
(Get-Item "$fx\alpha.txt").Attributes = 'Archive'; (Get-Item "$fx\beta.markdown").Attributes = 'ReadOnly, Archive'; (Get-Item "$fx\gamma.pdf").Attributes = 'Normal'
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-tabs-$PID.ini"
Set-Content $env:FERRUM_SETTINGS "version=1`ntheme=light`nend`n"

$screen = [Windows.Forms.SystemInformation]::VirtualScreen
function Rect($h) { $r = New-Object F+RECT; [void][F]::GetWindowRect($h, [ref]$r); $r }
function Mouse([int]$x, [int]$y) { [D]::mouse_event(0xC001, [int](($x - $screen.Left) * 65535 / ($screen.Width - 1)), [int](($y - $screen.Top) * 65535 / ($screen.Height - 1)), 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 100 }
function Click1([int]$down) { if ([W]::GetForegroundWindow() -ne $main) { throw 'not in front: no click sent' }; [D]::mouse_event($down, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 60; [D]::mouse_event($down * 2, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 300 }
function Picture($name) { $r = Rect $main; $b = [Drawing.Bitmap]::new($r.R - $r.L, $r.B - $r.T); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen($r.L, $r.T, 0, 0, $b.Size); $b.Save("$out\$name.png"); $g.Dispose(); $b.Dispose() }
function MenuUp { ([W]::Flags($main) -band 0x4) -ne 0 }
function PopupItems { $h = [W]::FindWindow('#32768', $null); $m = [W]::SendMessage($h, 0x1E1, [IntPtr]0, [IntPtr]0); $n = [W]::GetMenuItemCount($m); if ($n -gt 0) { 0..($n - 1) | ForEach-Object { [W]::MenuText($m, $_) } } }
function Press([int[]]$keys) { foreach ($k in $keys) { [W]::keybd_event($k, 0, 0, [UIntPtr]::Zero); [W]::keybd_event($k, 0, 2, [UIntPtr]::Zero); Start-Sleep -Milliseconds 60 }; Start-Sleep -Milliseconds 250 }
function Cmd([int]$id) { [void][W]::PostMessage($main, 0x111, [IntPtr]$id, [IntPtr]::Zero); Start-Sleep -Milliseconds 350; Wait }
function Tabs([int]$side) { [int][W]::SendMessage((Ctl 6 $side), 0x1304, 0, 0) }
function Sel([int]$side) { [int][W]::SendMessage((Ctl 6 $side), 0x130B, 0, 0) }
function Width([int]$column, $list = $listL) { [int][W]::SendMessage($list, 0x101D, [IntPtr]$column, [IntPtr]0) }
function Cells([int]$column) { @(0..((Count) - 1) | ForEach-Object { [F]::Item($listL, $_, $column) }) -join '|' }
function Client { $r = Rect $listL; $r.R - $r.L }
$duplicate, $rename, $lock, $loose, $copy, $save, $both, $load, $replace, $closeAll, $closeSame, $tabList = 3043..3054

$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx`"", "`"$fx\other`"")
if (-not [W]::Front($main)) { Start-Sleep -Milliseconds 400; if (-not [W]::Front($main)) { throw 'not in front' } }
$listR = Ctl 1 1

# Drive bar
$letter = $fx.Substring(0, 1)
Check 'each panel shows its drive' ([W]::Text((Ctl 7 0)) -like "$letter*" -and [W]::Text((Ctl 7 1)) -like "$letter*") "left='$([W]::Text((Ctl 7 0)))' right='$([W]::Text((Ctl 7 1)))'"
[void](WaitFor { [W]::Text((Ctl 8 0)) }); $space = [W]::Text((Ctl 8 0))
Check 'and its name and free space' ($space -match '^\[.+\]\s+[\d.]+ .B of [\d.]+ .B free$' -and [W]::Text((Ctl 8 1)) -eq $space) "text='$space'"
Check 'above the path' ((Rect (Ctl 7 0)).B -le (Rect $pathL).T) 'below'
$r = Rect (Ctl 7 0); Mouse (($r.L + $r.R) / 2) (($r.T + $r.B) / 2); Click1 2
Check 'a click lists the drives' ((MenuUp) -and @(PopupItems) -like "&${letter}:*") "$(PopupItems)"
Press @(0x1B); Check 'Esc closes it and the list has the keyboard' (-not (MenuUp) -and [W]::Focus($main) -eq $listL) 'focus elsewhere'

# Attr
Check 'the Attr column shows the attributes' ((Cells 4) -eq '|----|----|-a--|ra--|----') (Cells 4)

# Strips on both sides
Check 'no strips while each panel has one tab' (-not (Visible (Ctl 6 0)) -and -not (Visible (Ctl 6 1))) 'visible'
Chord @(0x11) 0x54; Wait
Check 'a second tab shows both strips' ((Visible (Ctl 6 0)) -and (Visible (Ctl 6 1)) -and (Tabs 0) -eq 2 -and (Tabs 1) -eq 1) "tabs=$(Tabs 0),$(Tabs 1)"
Check 'and the lists stay side by side' ((Rect $listL).T -eq (Rect $listR).T -and (Rect $listL).B -eq (Rect $listR).B) 'uneven'
Chord @(0x11) 0x57; Wait
Check 'closing it hides both' (-not (Visible (Ctl 6 0)) -and -not (Visible (Ctl 6 1))) 'visible'

# Tab menu
Chord @(0x11, 0x10) 0x54; Wait
Check 'Ctrl+Shift+T copies the tab and stays' ((Tabs 0) -eq 2 -and (Sel 0) -eq 0) "tabs=$(Tabs 0) sel=$(Sel 0)"
$r = Rect (Ctl 6 0); Mouse ($r.L + 15) (($r.T + $r.B) / 2); Click1 8
$items = @(PopupItems)
Check 'a right click on a tab opens its menu' ((MenuUp) -and $items.Count -eq 18) "$($items -join ' / ')"
Check 'with the entries of Total Commander' ($items[0] -eq "Duplicate this tab`tCtrl+Shift+T" -and $items[2] -eq 'Lock this tab' -and $items[7] -eq 'Copy tab to other panel' -and $items[14] -eq "Close this tab`tCtrl+W" -and $items[17] -eq "Show list of all tabs`tCtrl+Shift+A") "$($items -join ' / ')"
Picture 'tabs-menu'
Press @(0x28, 0x28, 0x28, 0x0D)
Key @(0x24); Char 'docs'; Key @(0x0D); Wait
Check 'in a locked tab another folder opens in a new one' ((Tabs 0) -eq 3 -and (Sel 0) -eq 1 -and [W]::Text($pathL) -eq "$fx\docs") "tabs=$(Tabs 0) sel=$(Sel 0) path='$([W]::Text($pathL))'"
Cmd $rename; $prompt = Ctl 4 0
Check 'Rename asks with the folder name' ((Visible $prompt) -and [W]::Text($prompt) -eq 'docs') "text='$([W]::Text($prompt))'"
[void][W]::SetText($prompt, 0x0C, [IntPtr]::Zero, 'Papers & more'); Press @(0x0D)
Cmd $loose; Key @(0x24); Char 'old'; Key @(0x0D); Wait
Check 'a loosely locked tab goes to other folders' ((Tabs 0) -eq 3 -and [W]::Text($pathL) -eq "$fx\docs\old") "tabs=$(Tabs 0) path='$([W]::Text($pathL))'"
Chord @(0x11) 0x09; Wait; Chord @(0x11, 0x10) 0x09; Wait
Check 'shown again it is in its own folder' ((Sel 0) -eq 1 -and [W]::Text($pathL) -eq "$fx\docs") "sel=$(Sel 0) path='$([W]::Text($pathL))'"
Key @(0x24); Char 'old'; Key @(0x0D); Wait
# Its label starts behind the first one.
$b = New-Object F+RECT; $r = Rect (Ctl 6 0)
Mouse ($r.L + 170) (($r.T + $r.B) / 2); $was = Sel 0; Picture 'tabs-strip'
Cmd $copy
Check 'Copy tab adds it to the other panel' ((Tabs 1) -eq 2 -and (Sel 1) -eq 0) "tabs=$(Tabs 1) sel=$(Sel 1)"

# Files of tabs
$file = "$fx\mine.tabs"
Cmd $both; [void](WaitFor { [W]::GetForegroundWindow() -ne $main } 8000); Start-Sleep -Milliseconds 1200
[Windows.Forms.SendKeys]::SendWait($file); [Windows.Forms.SendKeys]::SendWait('{ENTER}')
Check 'both panels are saved to a file' (WaitFor { Test-Path $file } 8000) 'no file'
Start-Sleep -Milliseconds 500; $text = Get-Content $file -Raw
Check 'with names and locks' ($text -match 'left\.tab_lock=folder' -and $text -match 'left\.tab_name=Papers & more' -and $text -match "left\.tab_lock=home .*\\docs\r?\n" -and $text -match 'right\.tab_name=Papers & more') $text
Cmd $closeSame; Check 'duplicates close, locked tabs stay' ((Tabs 0) -eq 2) "tabs=$(Tabs 0)"
Cmd 3000; Chord @(0x11) 0x54; Wait; Chord @(0x11) 0x54; Wait; $n = Tabs 0
Chord @(0x11, 0x10) 0x57; Wait
Check 'Ctrl+Shift+W leaves the shown and the locked ones' ($n -ge 4 -and (Tabs 0) -eq 3) "before=$n after=$(Tabs 0)"
Cmd $load; [void](WaitFor { [W]::GetForegroundWindow() -ne $main } 8000); Start-Sleep -Milliseconds 1200
[Windows.Forms.SendKeys]::SendWait($file); [Windows.Forms.SendKeys]::SendWait('{ENTER}')
Check 'loading adds the saved tabs' (WaitFor { (Tabs 0) -eq 6 -and (Tabs 1) -eq 4 } 8000) "tabs=$(Tabs 0),$(Tabs 1)"
Start-Sleep -Milliseconds 400
Cmd $replace; [void](WaitFor { [W]::GetForegroundWindow() -ne $main } 8000); Start-Sleep -Milliseconds 1200
[Windows.Forms.SendKeys]::SendWait($file); [Windows.Forms.SendKeys]::SendWait('{ENTER}')
Check 'or replaces them' (WaitFor { (Tabs 0) -eq 3 -and (Tabs 1) -eq 2 } 8000) "tabs=$(Tabs 0),$(Tabs 1)"
Wait; Start-Sleep -Milliseconds 400
Check 'with the shown one' ((Sel 0) -eq 1 -and [W]::Text($pathL) -eq "$fx\docs\old") "sel=$(Sel 0) path='$([W]::Text($pathL))'"
[void][W]::Front($main); Chord @(0x11, 0x10) 0x41
Check 'Ctrl+Shift+A lists the tabs with their folders' ((MenuUp) -and @(PopupItems).Count -eq 3 -and @(PopupItems)[0] -match "\t.*tabs-fixture$") "$(PopupItems)"
Press @(0x26, 0x0D); Wait
Check 'and goes to the chosen one' ((Sel 0) -eq 0 -and [W]::Text($pathL) -eq $fx) "sel=$(Sel 0) path='$([W]::Text($pathL))'"

# Moving tabs, with the keyboard and with the mouse
Chord @(0x11, 0x10) 0x22; Check 'Ctrl+Shift+PageDown moves the tab' ((Sel 0) -eq 1 -and [W]::Text($pathL) -eq $fx) "sel=$(Sel 0)"
Chord @(0x11, 0x10) 0x21; Chord @(0x11, 0x10) 0x21; Check 'Ctrl+Shift+PageUp moves it back, and not past the first' ((Sel 0) -eq 0 -and (Tabs 0) -eq 3) "sel=$(Sel 0)"
$r = Rect (Ctl 6 0); $y = ($r.T + $r.B) / 2; Mouse ($r.L + 15) $y; [D]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 80
foreach ($x in 40, 90, 140, 200, 260, 320, 380) { Mouse ($r.L + $x) $y }; $over = Sel 0; [D]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 300
Check 'the mouse drags a tab to the end' ($over -eq 2 -and (Sel 0) -eq 2 -and [W]::Text($pathL) -eq $fx -and [W]::Focus($main) -eq $listL) "over=$over sel=$(Sel 0) path='$([W]::Text($pathL))'"
Picture 'tabs-moved'
Chord @(0x11, 0x10) 0x21; Chord @(0x11, 0x10) 0x21

# The gap
$l = Rect $listL; $q = Rect $listR; Mouse (($l.R + $q.L) / 2) (($l.T + $l.B) / 2); Click1 8
$items = @(PopupItems)
Check 'a right click on the gap offers proportions and the lock' ((($items -join ' ') -replace '\s+', ' ') -eq '20/80 30/70 40/60 50/50 60/40 70/30 80/20 Lock the separator') "$items"
Picture 'tabs-split'
Press @(0x28, 0x28, 0x0D)
$l = Rect $listL; $q = Rect $listR; $share = ($l.R - $l.L) / ($q.R - $l.L)
Check '30/70 is applied' ([Math]::Abs($share - 0.3) -lt 0.02) "share=$share"
$l = Rect $listL; $q = Rect $listR; Mouse (($l.R + $q.L) / 2) (($l.T + $l.B) / 2); Click1 8; Press @(0x28, 0x28, 0x28, 0x28, 0x28, 0x0D)

# Columns
$old = 1..4 | ForEach-Object { Width $_ }
Choose 4011
Check 'extensions next to the names' ((Cells 0) -match 'alpha\.txt\|beta\.markdown\|gamma\.pdf' -and (Cells 1) -match '^\|*$') "$(Cells 0) / $(Cells 1)"
Cmd 3006; Check 'their column still sorts' ((Cells 0) -match 'beta\.markdown\|gamma\.pdf\|(mine\.tabs\|)?alpha\.txt') (Cells 0); Cmd 3005
Choose 4012; $new = 1..4 | ForEach-Object { Width $_ }
Check 'autosize narrows the columns' ($new[1] -lt $old[1]) "before=$old after=$new"
$sum = (0..4 | ForEach-Object { Width $_ } | Measure-Object -Sum).Sum
Check 'and the name fills the panel' ([Math]::Abs($sum - (Client)) -lt 8) "columns=$sum list=$(Client)"
Choose 4011; $ext = Width 1
Check 'the extension column fits the longest one' ((Cells 1) -match 'markdown' -and $ext -gt $new[0]) "ext=$ext before=$($new[0])"
Picture 'tabs-fit'
Choose 4012; $back = 1..4 | ForEach-Object { Width $_ }
Check 'switched off, the old widths return' ("$back" -eq "$old") "before=$old after=$back"
Choose 4012; Choose 4011; Choose 4002; Picture 'tabs-dark'; Choose 4009
Quit
$saved = (Get-Content $env:FERRUM_SETTINGS -Raw) + (Get-Content ($env:FERRUM_SETTINGS -replace '\.ini$', '-state.ini') -Raw)
Check 'options, names and locks are saved' ($saved -match 'full_names=1' -and $saved -match 'fit_columns=1' -and $saved -match 'left\.tab_name=Papers & more' -and $saved -match 'left\.tab_lock=folder') $saved
Launch @(); $listR = Ctl 1 1
Check 'and used at the next start' ((Tabs 0) -eq 3 -and (Cells 0) -match 'alpha\.txt' -and (Width 2) -lt $old[1]) "tabs=$(Tabs 0) $(Cells 0)"
Quit
}
catch { Check 'the script ran to its end' $false "$($_.Exception.Message) at line $($_.InvocationInfo.ScriptLineNumber)"; [D]::mouse_event(20, 0, 0, 0, [UIntPtr]::Zero); if ($p -and -not $p.HasExited) { $p.Kill() } }
finally { Start-Sleep -Milliseconds 300; Get-ChildItem $fx -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object { $_.IsReadOnly = $false }; Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue; Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -Force -ErrorAction SilentlyContinue }
Write-Host "$failures failure(s)"
exit [int]($failures -gt 0)
