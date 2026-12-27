# The Mark and View menus: marks that come back, filters, names on the
# clipboard, the order. Run it in the virtual machine (run-vm.ps1 -Names menus).
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
Add-Type 'using System; using System.Runtime.InteropServices; public static class S { [DllImport("user32.dll")] public static extern uint GetMenuState(IntPtr m, uint i, uint f); }'
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'menus-fixture'; $out = Join-Path $TestRoot 'out'
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
foreach ($d in "$fx\a\folder", "$fx\b\folder") { [void][IO.Directory]::CreateDirectory($d) }
$t = [datetime]'2024-05-01 12:00:00'
foreach ($f in 'alpha.txt', 'beta.txt', 'gamma.exe', 'delta.log') { foreach ($s in 'a', 'b') { [IO.File]::WriteAllText("$fx\$s\$f", $f); [IO.File]::SetLastWriteTime("$fx\$s\$f", $t) } }
[IO.File]::WriteAllText("$fx\a\alpha.txt", 'longer now')
$ini = "$fx\fn.ini"; $oldFile = $env:FERRUM_SETTINGS; $env:FERRUM_SETTINGS = $ini
[IO.File]::WriteAllText($ini, "version=1`ntheme=light`nend`n")
function Cmd([int]$id) { [void][W]::PostMessage($main, 0x111, [IntPtr]$id, [IntPtr]::Zero); Start-Sleep -Milliseconds 250 }
function Rows($list = $listL) { $n = [int][W]::SendMessage($list, 0x1004, 0, 0); @(for ($i = 0; $i -lt $n; $i++) { ([F]::Raw($list, $i, 0) -replace '[\[\]]', '') -replace '(?<=[^.])\.[^.]+$', '' }) -join ',' }
function Marks { $n = Count; @(for ($i = 0; $i -lt $n; $i++) { if ([int][W]::SendMessage($listL, 0x102C, [IntPtr]$i, [IntPtr]2) -band 2) { ([F]::Raw($listL, $i, 0) -replace '[\[\]]', '') -replace '(?<=[^.])\.[^.]+$', '' } }) -join ',' }
function Status { [W]::Text($statusL) }
function Clip { [Windows.Forms.Clipboard]::GetText() }
function Open-Menu([int]$letter) { Chord @(0x12) $letter; Start-Sleep -Milliseconds 350 }
function Close-Menu { Chord @() 0x1B; Chord @() 0x1B }
function Picture($name) { $r = New-Object F+RECT; [void][F]::GetWindowRect($main, [ref]$r); $b = [Drawing.Bitmap]::new($r.R - $r.L, $r.B - $r.T); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen($r.L, $r.T, 0, 0, $b.Size); $g.Dispose(); $b.Save("$out\menus-$name.png"); $b.Dispose() }
# What has a dot or a check mark in a menu, without the shortcuts.
function Ticked([int]$menu) { $sub = [W]::GetSubMenu([W]::GetMenu($main), $menu); @(0..([W]::GetMenuItemCount($sub) - 1) | Where-Object { [S]::GetMenuState($sub, $_, 0x400) -band 8 } | ForEach-Object { ([W]::MenuText($sub, $_) -split "`t")[0] }) -join ',' }
$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx\a`"", "`"$fx\b`"")
$listR = Ctl 1 1
$all = '..,folder,alpha,beta,delta,gamma'
Check 'the files are there' ((Rows) -eq $all) (Rows)

# Marks
Chord @(0x11) 0x6B; Check 'Ctrl+Num+ marks everything' ((Marks) -eq 'folder,alpha,beta,delta,gamma') (Marks)
Chord @(0x11) 0x6D; Check 'Ctrl+Num- unmarks it' ((Marks) -eq '') (Marks)
Key @(0x24, 0x28, 0x28); Chord @(0x12) 0x6B; Check 'Alt+Num+ marks the same extension' ((Marks) -eq 'alpha,beta') (Marks)
Cmd 3061; Check 'saving says how many' ((Status) -match '2 items saved') (Status)
Cmd 3059; Chord @() 0x6F; Check 'Num/ brings the marks back' ((Marks) -eq 'alpha,beta' -and (Status) -match '2 items marked again') "$(Marks) / $(Status)"

# Clipboard
Cmd 3065; $names = Clip; Check 'names' ($names -eq "alpha.txt`r`nbeta.txt" -and (Status) -match '2 names') "$names / $(Status)"
Cmd 3066; $names = Clip; Check 'names with path' ($names -eq "$fx\a\alpha.txt`r`n$fx\a\beta.txt") $names
Cmd 3067; $names = Clip; Check 'names with details' (($names -split "`r`n")[0] -match "^alpha\.txt`t10`t\S.*`t\S*$") $names
Cmd 3059; Key @(0x24, 0x28); Cmd 3068; $names = Clip; Check 'without marks the one under the cursor, a folder with a backslash' ($names.StartsWith("$fx\a\folder\`t")) $names

# A file of marks
$file = "$fx\marks.txt"; Key @(0x24, 0x28, 0x2D, 0x2D)
Cmd 3063; [void](WaitFor { [W]::GetForegroundWindow() -ne $main } 8000); Start-Sleep -Milliseconds 1200
[Windows.Forms.SendKeys]::SendWait($file); [Windows.Forms.SendKeys]::SendWait('{ENTER}')
[void](WaitFor { Test-Path $file } 8000); Start-Sleep -Milliseconds 400
Check 'marks are saved to a file' ([IO.File]::ReadAllText($file) -eq "folder\`r`nalpha.txt`r`n") ([IO.File]::ReadAllText($file))
[IO.File]::WriteAllText($file, "BETA.txt`r`n$fx\a\delta.log`r`nnobody.txt`r`n"); Cmd 3059
Cmd 3064; [void](WaitFor { [W]::GetForegroundWindow() -ne $main } 8000); Start-Sleep -Milliseconds 1200
[Windows.Forms.SendKeys]::SendWait($file); [Windows.Forms.SendKeys]::SendWait('{ENTER}')
[void](WaitFor { (Marks) -ne '' } 8000)
Check 'and loaded; what is not here is told' ((Marks) -eq 'beta,delta' -and (Status) -match 'not marked: 1') "$(Marks) / $(Status)"

# Filters
Cmd 3072; Check 'only marked files' ((Rows) -eq '..,beta,delta' -and (Status) -match 'Only what was marked') "$(Rows) / $(Status)"
Open-Menu 0x56; $ticked = Ticked 4; Close-Menu
Check 'the menu shows it' ($ticked -eq 'Only marked files,Sort by name') $ticked
Chord @(0x11) 0x7A; Check 'Ctrl+F11 shows programs and folders' ((Rows) -eq '..,folder,gamma' -and (Status) -match 'Only programs') "$(Rows) / $(Status)"
Chord @(0x11) 0x79; Check 'Ctrl+F10 shows all' ((Rows) -eq $all) (Rows)
Chord @(0x11) 0x7A; Chord @() 0x1B; Check 'so does Esc' ((Rows) -eq $all) (Rows)
Cmd 3059; Cmd 3072; Check 'without marks it says so' ((Rows) -eq $all -and (Status) -match 'Nothing is marked') "$(Rows) / $(Status)"

# Order
Cmd 3074; Check 'reversed' ((Rows) -eq '..,folder,gamma,delta,beta,alpha') (Rows)
Open-Menu 0x56; $ticked = Ticked 4; Close-Menu
Check 'the menu shows that, too' ($ticked -eq 'All files,Sort by name,Reversed order') $ticked
Chord @(0x11) 0x76; Open-Menu 0x56; $ticked = Ticked 4; Close-Menu
Check 'Ctrl+F7 does not sort' ($ticked -eq 'All files,Unsorted' -and (Rows) -match '^\.\.,folder,') "$ticked / $(Rows)"
Cmd 3005; Open-Menu 0x56; Picture 'view'; Close-Menu; Open-Menu 0x4D; Picture 'mark'; Close-Menu

# Comparing
Cmd 3069; [void](WaitFor { [W]::FindWindow('#32770', 'Ferrum Navigator') -ne [IntPtr]::Zero })
$d = [W]::FindWindow('#32770', 'Ferrum Navigator'); $said = [W]::Text([W]::GetDlgItem($d, 0xFFFF)); [void][W]::PostMessage($d, 0x111, [IntPtr]2, [IntPtr]::Zero); Start-Sleep -Milliseconds 400
Check 'the same files are hidden in both panels' ((Rows) -eq '..,folder,alpha' -and (Rows $listR) -eq '..,folder,alpha' -and (Marks) -eq 'alpha') "$(Rows) / $(Rows $listR) / $(Marks)"
Check 'and the message says so' ($said -match 'hidden\. Esc') $said
Chord @() 0x1B; Check 'Esc shows them in both' ((Rows) -eq $all -and (Rows $listR) -eq $all) "$(Rows) / $(Rows $listR)"
Quit
[IO.File]::WriteAllText($ini, "version=1`ntheme=dark`nend`n")
Launch @("`"$fx\a`"", "`"$fx\b`""); Open-Menu 0x56; Picture 'view-dark'; Close-Menu; Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }; $env:FERRUM_SETTINGS = $oldFile }
$ErrorActionPreference = 'Continue'
Start-Sleep -Milliseconds 300
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
Write-Host "$failures failure(s)"
exit $failures
