# The mouse in the lists: hover, right button marks, holding it opens the
# menu, two slow clicks rename in place; executables on top. Uses the real
# mouse: run it in the virtual machine (run-vm.ps1 -Names mouse).
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type 'using System; using System.Runtime.InteropServices; public static class T { [DllImport("user32.dll")] public static extern uint GetDoubleClickTime(); }'
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'mouse-fixture'; $out = Join-Path $TestRoot 'out'
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$fx\docs", "$fx\other" -Force | Out-Null
foreach ($n in 'alpha.txt', 'beta.txt', 'gamma.pdf', 'run.ps1', 'tool.exe', 'zeta.txt') { Set-Content "$fx\$n" $n -NoNewline }
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-mouse-$PID.ini"
Set-Content $env:FERRUM_SETTINGS "version=1`ntheme=light`nend`n"

$screen = [Windows.Forms.SystemInformation]::VirtualScreen
function Mouse([int]$x, [int]$y) { [D]::mouse_event(0xC001, [int](($x - $screen.Left) * 65535 / ($screen.Width - 1)), [int](($y - $screen.Top) * 65535 / ($screen.Height - 1)), 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 60 }
function Button([int]$flag) { if ([W]::GetForegroundWindow() -ne $main) { throw 'not in front: no click sent' }; [D]::mouse_event($flag, 0, 0, 0, [UIntPtr]::Zero) }
function RowOf($name) { $n = Count; for ($i = 0; $i -lt $n; $i++) { if ([F]::Item($listL, $i, 0) -eq $name) { return $i } }; -1 }
function At([int]$row) { $r = [D]::ItemRect($listL, $row); $pt = [int[]]@(($r[0] + 60), [int](($r[1] + $r[3]) / 2)); [void][D]::ClientToScreen($listL, $pt); $pt }
function Over($name) { $pt = At (RowOf $name); Mouse $pt[0] $pt[1] }
function Marked { @(0..((Count) - 1) | Where-Object { ([int][W]::SendMessage($listL, 0x102C, [IntPtr]$_, [IntPtr]2)) -band 2 } | ForEach-Object { [F]::Item($listL, $_, 0) }) -join ',' }
function Names { @(0..((Count) - 1) | ForEach-Object { [F]::Item($listL, $_, 0) }) -join ' ' }
function MenuUp { ([W]::Flags($main) -band 0x4) -ne 0 }
function Pixel([int]$x, [int]$y) { $b = [Drawing.Bitmap]::new(1, 1); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen($x, $y, 0, 0, $b.Size); $c = $b.GetPixel(0, 0).ToArgb() -band 0xFFFFFF; $g.Dispose(); $b.Dispose(); '{0:X6}' -f $c }
function Picture($name) { $r = New-Object F+RECT; [void][F]::GetWindowRect($main, [ref]$r); $b = [Drawing.Bitmap]::new($r.R - $r.L, $r.B - $r.T); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen($r.L, $r.T, 0, 0, $b.Size); $b.Save("$out\$name.png"); $g.Dispose(); $b.Dispose() }

(Get-Item "$fx\zeta.txt").Attributes = 'Hidden'
$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx`"", "`"$fx\other`"")
if (-not [W]::Front($main)) { Start-Sleep -Milliseconds 400; if (-not [W]::Front($main)) { throw 'not in front' } }
$prompt = Ctl 4 0; $double = [int][T]::GetDoubleClickTime()

# Hover
$pt = At (RowOf 'beta'); $empty = @(($pt[0] + 80), $pt[1])
Mouse ($pt[0] + 600) ($pt[1] + 500); Start-Sleep -Milliseconds 400; $before = Pixel $empty[0] $empty[1]
Mouse $pt[0] $pt[1]; Start-Sleep -Milliseconds 700; $after = Pixel $empty[0] $empty[1]
Check 'the pointer leaves the row its color' ($before -eq 'ECECEC' -and $after -eq $before) "before=$before after=$after"

# The bar covers the icon, which keeps its color
function IconColors { $r = [D]::ItemRect($listL, (Focused)); $pt = [int[]]@($r[0], $r[1]); [void][D]::ClientToScreen($listL, $pt); $h = $r[3] - $r[1]
    $b = [Drawing.Bitmap]::new(24, $h); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen($pt[0], $pt[1], 0, 0, $b.Size); $c = @{}
    for ($x = 1; $x -lt 24; $x++) { for ($y = 2; $y -lt $h - 2; $y++) { $c['{0:X6}' -f ($b.GetPixel($x, $y).ToArgb() -band 0xFFFFFF)]++ } }; $g.Dispose(); $b.Dispose(); $c }
Key @(0x24, 0x28); Start-Sleep -Milliseconds 300; $c = IconColors
Check 'under the cursor a folder is yellow on the bar' ($c['D29500'] -gt 20 -and $c['00AAAA'] -gt 20 -and -not $c['ECECEC']) (($c.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First 4 | ForEach-Object { "$($_.Key)=$($_.Value)" }) -join ' ')
Key @(0x28, 0x28); Start-Sleep -Milliseconds 300; $c = IconColors
Check 'and a file black' ($c['000000'] -gt 20 -and $c['00AAAA'] -gt 20 -and -not $c['ECECEC']) (($c.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First 4 | ForEach-Object { "$($_.Key)=$($_.Value)" }) -join ' ')
Key @(0x23); Start-Sleep -Milliseconds 300; Picture 'mouse-hidden'

# Right button
Over 'beta'; Button 8; Start-Sleep -Milliseconds 80; Button 16; Start-Sleep -Milliseconds 300
Check 'a right click marks the file' ((Marked) -eq 'beta') "marked='$(Marked)'"
Check 'and puts the cursor there, without a menu' ((Focused) -eq (RowOf 'beta') -and -not (MenuUp)) "row=$(Focused) menu=$(MenuUp)"
Over 'docs'; Button 8; Start-Sleep -Milliseconds 80; Button 16; Start-Sleep -Milliseconds 300
Check 'a folder too' ((Marked) -eq 'docs,beta') "marked='$(Marked)'"
Over 'beta'; Button 8; Start-Sleep -Milliseconds 80; Button 16; Start-Sleep -Milliseconds 300
Check 'a second right click unmarks it' ((Marked) -eq 'docs') "marked='$(Marked)'"
Over '..'; Button 8; Start-Sleep -Milliseconds 80; Button 16; Start-Sleep -Milliseconds 300
Check 'nothing happens on ..' ((Marked) -eq 'docs' -and -not (MenuUp)) "marked='$(Marked)'"
Over 'alpha'; Button 8; $opened = WaitFor { MenuUp } 5000
Check 'holding the right button opens the menu' $opened 'no menu'
[D]::mouse_event(16, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 500
Check 'which stays when the button goes up' (MenuUp) 'closed or chosen'
Check 'holding marks nothing' ((Marked) -eq 'docs') "marked='$(Marked)'"
if (MenuUp) { [W]::keybd_event(0x1B, 0, 0, [UIntPtr]::Zero); [W]::keybd_event(0x1B, 0, 2, [UIntPtr]::Zero) }
Check 'Esc closes it' (WaitFor { -not (MenuUp) }) 'still open'
Over 'docs'; Button 8; Start-Sleep -Milliseconds 80; Button 16; Start-Sleep -Milliseconds 300

# Two slow clicks
function Click1 { Button 2; Start-Sleep -Milliseconds 50; Button 4 }
Over 'alpha'; Click1; Start-Sleep -Milliseconds ($double + 500)
Check 'one click does not rename' (-not (Visible $prompt)) 'edit open'
Click1; [void](WaitFor { Visible $prompt } 3000); Start-Sleep -Milliseconds 200
$r = New-Object F+RECT; [void][F]::GetWindowRect($prompt, [ref]$r); $pt = At (RowOf 'alpha')
Check 'the second slow click edits the name in its row' ((Visible $prompt) -and $pt[1] -gt $r.T -and $pt[1] -lt $r.B) "visible=$(Visible $prompt) top=$($r.T) bottom=$($r.B) row=$($pt[1])"
Check 'with the extension, and the keyboard' ([W]::Text($prompt) -eq 'alpha.txt' -and [W]::Focus($main) -eq $prompt) "text='$([W]::Text($prompt))'"
Check 'the status line stays' (Visible $statusL) 'hidden'
Picture 'mouse-rename'
Chord @() 0x1B
Check 'Esc leaves the name' (-not (Visible $prompt) -and (Test-Path "$fx\alpha.txt")) 'open or renamed'
Click1; Start-Sleep -Milliseconds ($double + 400); Click1; [void](WaitFor { Visible $prompt } 3000)
[W]::SetText($prompt, 0x0C, [IntPtr]::Zero, 'inline.txt') | Out-Null; Chord @() 0x0D
Check 'Enter renames' (WaitFor { (Test-Path "$fx\inline.txt") -and -not (Test-Path "$fx\alpha.txt") }) 'not renamed'
Check 'and the list shows it' (WaitFor { (RowOf 'inline') -ge 0 }) (Names)
Start-Sleep -Milliseconds 300
Over 'beta'; Click1; Start-Sleep -Milliseconds ($double + 300); Over 'zeta'; Click1; Start-Sleep -Milliseconds ($double + 500)
Check 'clicks on two names do not rename' (-not (Visible $prompt)) 'edit open'
Chord @(0x10) 0x75
$s = New-Object F+RECT; [void][F]::GetWindowRect($prompt, [ref]$s); $list = New-Object F+RECT; [void][F]::GetWindowRect($listL, [ref]$list)
Check 'Shift+F6 still asks below the list' ((Visible $prompt) -and $s.T -ge $list.B - 2) "visible=$(Visible $prompt) top=$($s.T) list=$($list.B)"
Chord @() 0x1B
Over 'docs'; Click1; Start-Sleep -Milliseconds 60; Click1
Check 'a double click still opens' (WaitFor { [W]::Text($pathL) -match 'docs$' }) "path='$([W]::Text($pathL))'"
Start-Sleep -Milliseconds ($double + 300)
Check 'and does not rename' (-not (Visible $prompt)) 'edit open'
Chord @() 0x08; Wait

# Executables on top
Check 'by name at first' ((Names) -eq '.. docs other beta gamma inline run tool zeta') (Names)
Choose 4010
Check 'View > Executable files on top' ((Names) -eq '.. docs other run tool beta gamma inline zeta') (Names)
Quit
Check 'the choice is saved' ((Get-Content $env:FERRUM_SETTINGS -Raw) -match 'programs_first=1') 'not saved'
Launch @("`"$fx`"", "`"$fx\other`"")
Check 'and used at the next start' ((Names) -eq '.. docs other run tool beta gamma inline zeta') (Names)
Quit
}
catch { Check 'the script ran to its end' $false "$($_.Exception.Message) at line $($_.InvocationInfo.ScriptLineNumber)"; [D]::mouse_event(20, 0, 0, 0, [UIntPtr]::Zero); if ($p -and -not $p.HasExited) { $p.Kill() } }
finally { Start-Sleep -Milliseconds 300; Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue; Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -Force -ErrorAction SilentlyContinue }
& (Join-Path $PSScriptRoot 'shot-themes.ps1') -Exe $Exe -Out $out
Write-Host "$failures failure(s)"
exit [int]($failures -gt 0)
