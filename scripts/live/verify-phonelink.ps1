# Phones linked with Phone Link in the drive menu. Run it in the virtual
# machine (run-vm.ps1 -Names phonelink). A folder stands in for the phone:
# Windows shows a real one in the same place of the user's folder.
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'phonelink-fixture'; $out = Join-Path $TestRoot 'out'
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
$phone = "$fx\CrossDevice\Test & phone\storage"
foreach ($d in "$phone\DCIM", "$fx\CrossDevice\Saved", "$fx\left", "$fx\right") { [void][IO.Directory]::CreateDirectory($d) }
[IO.File]::WriteAllText("$phone\hello.txt", 'from the phone')
$ini = "$fx\fn.ini"; $env:FERRUM_SETTINGS = $ini; [IO.File]::WriteAllText($ini, "version=1`ntheme=dark`nend`n")
$oldHome = $env:USERPROFILE; $env:USERPROFILE = $fx
function Menu([int[]]$keys) { if ([W]::FindWindow('#32768', $null) -eq [IntPtr]::Zero) { throw 'no menu open: input not sent' }; foreach ($k in $keys) { [W]::keybd_event($k, 0, 0, [UIntPtr]::Zero); [W]::keybd_event($k, 0, 2, [UIntPtr]::Zero); Start-Sleep -Milliseconds 80 } }
function Picture($name) { $s = [Windows.Forms.Screen]::PrimaryScreen.Bounds; $b = [Drawing.Bitmap]::new($s.Width, $s.Height); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen(0, 0, 0, 0, $b.Size); $g.Dispose(); $b.Save("$out\phonelink-$name.png"); $b.Dispose() }
$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx\left`"", "`"$fx\right`"")
Chord @(0x12) 0x70; Start-Sleep -Milliseconds 700; Menu 0x26, 0x0D; Start-Sleep -Milliseconds 500; Wait
Check 'the last item of the drive menu is the phone' ([W]::Text($pathL) -eq $phone) ([W]::Text($pathL))
Chord @(0x12) 0x70; Start-Sleep -Milliseconds 700; Picture 'menu'; Menu 0x0D; Start-Sleep -Milliseconds 500; Wait
Check 'there it is selected in the menu, not the drive' ([W]::Text($pathL) -eq $phone) ([W]::Text($pathL))
Open 'hello' 0x74; Click 1; [void](Closed)
Check 'a file is copied from it' (WaitFor { (Read-Text "$fx\right\hello.txt") -eq 'from the phone' }) 'missing'
[IO.File]::WriteAllText("$phone\DCIM\new.txt", 'x'); Goto 'DCIM'; Key @(0x0D); Wait
Check 'its folders open' ((Count) -eq 2) "rows=$(Count)"
Key @(0x24, 0x28); Chord @() 0x77; $d = Dialog; $said = if ($d -ne [IntPtr]::Zero) { [W]::Text([W]::GetDlgItem($d, 0xFFFF)) }
Check 'F8 says that only Explorer deletes there' ($said -match 'only Explorer') $said
if ($d -ne [IntPtr]::Zero) { [void][W]::PostMessage([W]::GetDlgItem($d, 7), 0x00F5, 0, 0); [void](WaitFor { -not (Visible $d) }) }
Check 'and deletes nothing' ([IO.File]::Exists("$phone\DCIM\new.txt")) 'gone'
# Explorer gets all that is marked.
[IO.File]::WriteAllText("$phone\DCIM\two.txt", 'x'); [IO.File]::WriteAllText("$phone\DCIM\other.txt", 'x'); [void](WaitFor { (Count) -eq 4 })
Goto 'new'; Key @(0x2D); Goto 'two'; Key @(0x2D)
Chord @() 0x77; $d = Dialog; if ($d -ne [IntPtr]::Zero) { [void][W]::PostMessage([W]::GetDlgItem($d, 6), 0x00F5, 0, 0) }
$shell = New-Object -ComObject Shell.Application; $script:seen = $null
function Selected { foreach ($w in $shell.Windows()) { try { if ($w.Document.Folder.Self.Path -eq "$phone\DCIM") { $script:seen = $w; return (@($w.Document.SelectedItems() | ForEach-Object { Split-Path $_.Path -Leaf } | Sort-Object) -join ',') } } catch { } } }
Check 'Yes shows the marked files in Explorer, selected' (WaitFor { (Selected) -eq 'new.txt,two.txt' } 10000) (Selected)
Start-Sleep -Milliseconds 500; Picture 'explorer'; if ($seen) { $seen.Quit() }; Start-Sleep -Milliseconds 500
[void][W]::Front($main); Chord @() 0x1B; Goto 'new'; Key @(0x2D); Goto 'two'; Key @(0x2D)
Open 'new' 0x75; Click 1; Start-Sleep -Milliseconds 800
Check 'F6 to a drive is refused' ([IO.File]::Exists("$phone\DCIM\new.txt") -and -not [IO.File]::Exists("$fx\right\new.txt")) 'moved'
Picture 'move'; Chord @() 0x1B (Win); [void](Closed)
Quit; Check 'the program ends' ($p.HasExited -and $p.ExitCode -eq 0) "exit=$($p.ExitCode)"
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }; $env:USERPROFILE = $oldHome }
[IO.Directory]::Delete($fx, $true)
"failures: $failures"
exit $failures
