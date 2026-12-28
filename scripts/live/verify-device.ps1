# Files on a connected device: list, copy both ways, new folder, rename, view,
# edit, delete. Run it in the virtual machine (run-vm.ps1 -Names device).
# Windows also offers a memory stick as a portable device, which stands in for
# a phone here: the machine needs one that is empty but for earlier runs.
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
$stick = Get-Volume | Where-Object { $_.DriveType -eq 'Removable' -and $_.FileSystemLabel -eq 'STICK' -and $_.DriveLetter } | Select-Object -First 1
if (-not $stick) { 'SKIP no memory stick called STICK is connected'; exit 0 }
$E = "$($stick.DriveLetter):\devtest"
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'device-fixture'; $out = Join-Path $TestRoot 'out'
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
if ([IO.Directory]::Exists($E)) { [IO.Directory]::Delete($E, $true) }
foreach ($d in "$fx\tree\sub", "$fx\back", "$E\photos") { [void][IO.Directory]::CreateDirectory($d) }
[IO.File]::WriteAllText("$fx\tree\one.txt", 'the first'); [IO.File]::WriteAllText("$fx\tree\sub\empty.txt", '')
$bytes = [byte[]]::new(30MB); [Random]::new(5).NextBytes($bytes); [IO.File]::WriteAllBytes("$fx\big.bin", $bytes)
$then = [datetime]'2024-01-06T07:08:10'; [IO.File]::SetLastWriteTime("$fx\tree\one.txt", $then)
[IO.File]::WriteAllText("$E\notes.txt", "from the device`r`n"); [IO.File]::WriteAllText("$E\photos\p1.jpg", 'p1'); [IO.File]::SetLastWriteTime("$E\photos\p1.jpg", $then)
$env:FERRUM_DRIVES_AS_DEVICES = '1'; $env:TEMP = $env:TMP = "$fx\temp"
$ini = "$fx\fn.ini"; $env:FERRUM_SETTINGS = $ini; [IO.File]::WriteAllText($ini, "version=1`ntheme=dark`nend`n")
function Path { [W]::Text($pathL) }
function Names { @(0..((Count) - 1) | ForEach-Object { [F]::Item($listL, $_, 0) }) }
function Has($name) { @(Names) -contains $name }
function Say($d) { [W]::Text([W]::GetDlgItem($d, 0xFFFF)) }
function Push($d, [int]$id) { [void][W]::PostMessage([W]::GetDlgItem($d, $id), 0x00F5, 0, 0); Start-Sleep -Milliseconds 300 }
function To([string]$text) { [void][W]::SetText((C 101), 0x0C, [IntPtr]::Zero, $text) }
function Menu([int[]]$keys) { if ([W]::FindWindow('#32768', $null) -eq [IntPtr]::Zero) { throw 'no menu open: input not sent' }; foreach ($k in $keys) { [W]::keybd_event($k, 0, 0, [UIntPtr]::Zero); [W]::keybd_event($k, 0, 2, [UIntPtr]::Zero); Start-Sleep -Milliseconds 80 } }
function Picture($name) { Start-Sleep -Milliseconds 300; $s = [Windows.Forms.Screen]::PrimaryScreen.Bounds; $b = [Drawing.Bitmap]::new($s.Width, $s.Height); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen(0, 0, 0, 0, $b.Size); $g.Dispose(); $b.Save("$out\device-$name.png"); $b.Dispose() }
function Type-Path([string]$to) { Chord @(0x11) 0x4C; $edit = [W]::Focus($main); [void][W]::SetText($edit, 0x0C, [IntPtr]::Zero, $to); Chord @() 0x0D; Start-Sleep -Milliseconds 300; Wait }
function Refused([int[]]$mods, [int]$key) { Chord $mods $key; $d = Dialog; $said = if ($d -ne [IntPtr]::Zero) { Say $d } else { '(nothing)' }; if ($d -ne [IntPtr]::Zero) { [void][W]::PostMessage($d, 0x111, [IntPtr]2, 0); [void](WaitFor { -not (Visible $d) }) }; $said }
$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx`"", "`"$fx\back`""); $listR = Ctl 1 1; $pathR = Ctl 0 1; $drive = Ctl 9 0

# In the menu of drives, and into its folders
Chord @(0x12) 0x70; Start-Sleep -Milliseconds 700; Picture 'menu'; Menu 0x26, 0x0D; Start-Sleep -Milliseconds 500; Wait
$root = Path; Check 'the last item of the drive menu is the device' ($root -match '^\\\\device:\\[^\\]+\\$') $root
if ($root -notmatch '^\\\\device:') { throw 'not on the device' }
Check 'it shows its storage' ((Count) -ge 1) "rows=$(Count): $(Names)"
Key @(0x24); Key @(0x0D); Start-Sleep -Milliseconds 500; Wait; $storage = Path
Check 'Enter opens the storage' ($storage -ne $root -and (Has 'devtest')) "$storage : $(Names)"
Goto 'devtest'; Key @(0x0D); Start-Sleep -Milliseconds 300; Wait; $dev = Path
Check 'folders open' ((Has 'photos') -and (Has 'notes')) "$dev : $(Names)"
if (-not (Has 'photos')) { throw 'not in the test folder' }
Picture 'panel'
$row = @(Names).IndexOf('notes'); $cells = 0..5 | ForEach-Object { [F]::Item($listL, $row, $_) }
Check 'with sizes and dates' (($cells -join '|') -match '\b17\b' -and ($cells -join '|') -match '\d:\d\d') ($cells -join '|')

# From the device
Open 'notes' 0x74; Check 'F5 offers the other panel' ([W]::Text((C 101)) -eq "$fx\back\") ([W]::Text((C 101)))
Click 1; [void](Closed); Check 'a file comes over' (WaitFor { (Read-Text "$fx\back\notes.txt") -eq "from the device`r`n" }) (Read-Text "$fx\back\notes.txt")
Open 'photos' 0x74; Click 1; [void](Closed)
Check 'a folder with its files' (WaitFor { (Read-Text "$fx\back\photos\p1.jpg") -eq 'p1' }) 'missing'
Check 'and their dates' ([Math]::Abs(([IO.File]::GetLastWriteTime("$fx\back\photos\p1.jpg") - $then).TotalSeconds) -le 2) ([IO.File]::GetLastWriteTime("$fx\back\photos\p1.jpg"))

# To the device: the right panel shows it, the left the disk
Type-Path "$fx\tree"; Check 'a typed path leads back' ((Path) -eq "$fx\tree") (Path)
Type-Path $dev; Check 'and one on the device to it' ((Path) -eq $dev -and (Has 'photos')) (Path)
Type-Path $fx
Open 'tree' 0x74; To "$dev\"; Click 1; [void](Closed)
Check 'a folder goes there' (WaitFor { (Read-Text "$E\tree\one.txt") -eq 'the first' -and [IO.File]::Exists("$E\tree\sub\empty.txt") }) 'missing'
Open 'big' 0x74; To "$dev\"; Click 1; [void](WaitFor { (Win) -eq [IntPtr]::Zero } 60000)
Check 'a large file, byte for byte' ([IO.File]::Exists("$E\big.bin") -and (Get-FileHash "$E\big.bin").Hash -eq (Get-FileHash "$fx\big.bin").Hash) 'differs'
[IO.File]::WriteAllText("$fx\tree\one.txt", 'changed since')
Open 'tree' 0x74; To "$dev\"; Click 1; [void](WaitFor { Shown 104 })
Check 'what is there already is asked about' (Shown 104) 'no question'
Click 110; Start-Sleep -Milliseconds 200; if (Shown 104) { Click 1 }; [void](Closed)
Check 'a replaced file has the new content' (WaitFor { (Read-Text "$E\tree\one.txt") -eq 'changed since' }) (Read-Text "$E\tree\one.txt")
Check 'and nothing is left over' (@(Get-ChildItem $E -Recurse | Where-Object Name -match '~fn|\.old|\.new').Count -eq 0) "$(Get-ChildItem $E -Recurse -Name)"
[IO.File]::WriteAllText("$fx\moved.txt", 'moving'); Chord @(0x11) 0x52; Wait
Open 'moved' 0x75; To "$dev\"; Click 1; [void](Closed)
Check 'a moved file is there and gone here' (WaitFor { (Read-Text "$E\moved.txt") -eq 'moving' -and -not [IO.File]::Exists("$fx\moved.txt") }) 'not moved'

# New folder, rename, delete
Type-Path $dev
Chord @() 0x76; [void](WaitFor { [W]::FindWindow('#32770', 'New folder') -ne [IntPtr]::Zero }); $d = [W]::FindWindow('#32770', 'New folder')
[void][W]::SetText([W]::GetDlgItem($d, 101), 0x0C, [IntPtr]::Zero, 'made\deep'); Push $d 1; Wait
Check 'F7 makes folders' ((WaitFor { [IO.Directory]::Exists("$E\made\deep") }) -and (WaitFor { Has 'made' })) "$(Names)"
Goto 'moved'; Chord @(0x10) 0x75; $prompt = Ctl 4 0; [void][W]::SetText($prompt, 0x0C, [IntPtr]::Zero, 'renamed.txt'); Chord @() 0x0D
Check 'Shift+F6 renames' ((WaitFor { [IO.File]::Exists("$E\renamed.txt") -and -not [IO.File]::Exists("$E\moved.txt") }) -and (WaitFor { Has 'renamed' })) "$(Names) / $(Get-ChildItem $E -Name)"
Goto 'made'; Chord @() 0x77; $d = Dialog; $said = Say $d; Picture 'delete'; Push $d 7
Check 'F8 says that it is for good, and No keeps it' ($said -match 'from the device' -and $said -match 'cannot be undone' -and [IO.Directory]::Exists("$E\made")) $said
Goto 'made'; Chord @() 0x77; $d = Dialog; Push $d 6
Check 'Yes deletes a folder with all in it' ((WaitFor { -not [IO.Directory]::Exists("$E\made") }) -and (WaitFor { -not (Has 'made') })) "$(Names)"
Open 'renamed' 0x75; To "$fx\back\"; Click 1; [void](Closed)
Check 'a file moves from the device' (WaitFor { (Read-Text "$fx\back\renamed.txt") -eq 'moving' -and -not [IO.File]::Exists("$E\renamed.txt") }) 'not moved'

# Enter opens a copy in the program for such files; for .cmd it runs it
[void][IO.Directory]::CreateDirectory("$fx\temp"); [IO.File]::WriteAllText("$E\proof.cmd", "@echo %~f0>`"$fx\opened.txt`"`r`n"); Chord @(0x11) 0x52; [void](WaitFor { Has 'proof' })
Goto 'proof'; Key @(0x0D)
Check 'Enter opens a copy in its program' (WaitFor { (Read-Text "$fx\opened.txt") -like "$fx\temp\Ferrum Navigator\*\proof.cmd*" } 10000) (Read-Text "$fx\opened.txt")
$copy = @(Get-ChildItem "$fx\temp" -Recurse -File)
Check 'which is read-only' ($copy.Count -eq 1 -and $copy[0].IsReadOnly) "$($copy.FullName)"
Check 'and the status line is back' (WaitFor { [W]::Text($statusL) -notmatch 'Opening' }) ([W]::Text($statusL))
[void][W]::Front($main)

# View, quick view and edit
Goto 'notes'; Key @(0x72); [void](WaitFor { [V]::FindWindowW('FerrumViewer', [IntPtr]::Zero) -ne [IntPtr]::Zero }); $v = [V]::FindWindowW('FerrumViewer', [IntPtr]::Zero)
Check 'F3 shows a file' ([V]::Title($v) -like '*notes.txt*Viewer*' -and [V]::Part([W]::GetDlgItem($v, 10), 0) -match '17') "$([V]::Title($v)) / $([V]::Part([W]::GetDlgItem($v, 10), 0))"
[void][W]::PostMessage($v, 0x10, 0, 0); [void](WaitFor { [V]::FindWindowW('FerrumViewer', [IntPtr]::Zero) -eq [IntPtr]::Zero })
Chord @(0x11) 0x51; $q = [W]::GetDlgItem($main, 190)
Check 'the quick view, too' (WaitFor { [V]::Part([W]::GetDlgItem($q, 10), 0) -match '^17 bytes' }) ([V]::Part([W]::GetDlgItem($q, 10), 0))
Chord @(0x11) 0x51
Goto 'notes'; Key @(0x73); [void](WaitFor { [V]::FindWindowW('FerrumEditor', [IntPtr]::Zero) -ne [IntPtr]::Zero }); $v = [V]::FindWindowW('FerrumEditor', [IntPtr]::Zero)
foreach ($c in 'edited '.ToCharArray()) { [void][W]::SendMessage($v, 0x102, [IntPtr][int]$c, [IntPtr]1) }
[void][W]::SendMessage($v, 0x111, [IntPtr]100, [IntPtr]::Zero)
Check 'F4 changes a file there' ((WaitFor { [V]::Part([W]::GetDlgItem($v, 10), 0) -eq 'Saved' }) -and (Read-Text "$E\notes.txt") -eq "edited from the device`r`n") "$([V]::Part([W]::GetDlgItem($v, 10), 0)) / $(Read-Text "$E\notes.txt")"
[void][W]::PostMessage($v, 0x10, 0, 0); [void](WaitFor { [V]::FindWindowW('FerrumEditor', [IntPtr]::Zero) -eq [IntPtr]::Zero })

# What does not work says so
Goto 'notes'; $said = Refused @(0x12) 0x74; Check 'packing is refused with the reason' ($said -match 'Archives on a device') $said
$said = Refused @(0x12) 0x76; Check 'so is searching' ($said -match 'Searching on a device') $said
[void][W]::Front($main); $before = $p.HandleCount
Quit; Check 'the program ends' ($p.HasExited -and $p.ExitCode -eq 0) "exit=$($p.ExitCode)"
Check 'the copies are gone then' (-not [IO.Directory]::Exists("$fx\temp\Ferrum Navigator")) "$(Get-ChildItem "$fx\temp" -Recurse -Name)"

# The next start is where the last one ended, also without the device
Launch @(); Check 'the next start shows the device again' ((Path) -eq $dev -and (Has 'photos')) "$(Path) : $(Names)"; Quit

} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill() }; if ([IO.Directory]::Exists($E)) { [IO.Directory]::Delete($E, $true) } }
"failures: $failures"
exit $failures
