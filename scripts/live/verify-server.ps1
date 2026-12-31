# Servers over SSH: drive menu, sign-in windows, folders, viewer, terminal.
# Only for the virtual machine (run-vm.ps1 -Names server), where server-vm.ps1
# starts the server. It uses the .ssh folder of the test account and puts back
# what was there.
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
if (-not [IO.File]::Exists("${TestRoot}server-in-vm.txt")) { 'SKIP only for the virtual machine'; exit 0 }
$tools = "$env:SystemRoot\System32\OpenSSH"
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$at = '127.0.0.1'; $port = 22022; $user = 'fnserver'
$fx = Join-Path $Root 'server-fixture'; $out = Join-Path $TestRoot 'out'
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
foreach ($d in "$fx\left", "$fx\right") { [void][IO.Directory]::CreateDirectory($d) }
$ini = "$fx\fn.ini"; $env:FERRUM_SETTINGS = $ini
[void][IO.Directory]::CreateDirectory("$fx\temp"); $env:TEMP = "$fx\temp"; $env:TMP = $env:TEMP
[IO.File]::WriteAllText($ini, "version=1`ntheme=dark`neditor=cmd.exe /c copy %1 `"$fx\opened.copy`"`nserver=Password | $at | $user | $port`nserver=Off | $at | $user | 1`nend`n")
$ssh = Join-Path $env:USERPROFILE '.ssh'; $aside = "$fx\ssh-before"; $had = [IO.Directory]::Exists($ssh)
if ($had) { [IO.Directory]::Move($ssh, $aside) }
[void][IO.Directory]::CreateDirectory($ssh)
[IO.File]::WriteAllText("$ssh\config", "Host fntest`n  HostName $at`n  Port $port`n  User $user`n  IdentityFile $($fx.Replace('\', '/'))/plain`n  IdentitiesOnly yes`nHost nosftp`n  ProxyCommand cmd /c echo subsystem request failed on channel 0 1>&2`nHost fnrun`n  HostName $at`n  Port 22023`n  User $user`n  IdentityFile $($fx.Replace('\', '/'))/plain`n  IdentitiesOnly yes`nHost ownsftp`n  HostName $at`n  Port 22023`n  User $user`n  IdentityFile $($fx.Replace('\', '/'))/plain`n  IdentitiesOnly yes`n  ProxyCommand cmd /c $fx\once.cmd`nHost *.example`n")
# The first connection is refused SFTP, the next ones get through.
[IO.File]::WriteAllText("$fx\once.cmd", "@if exist $fx\once.txt ($tools\ssh.exe -W ${at}:22023 fnrun) else (echo 1> $fx\once.txt& echo subsystem request failed on channel 0 1>&2)`r`n")
function Path { [W]::Text($pathL) }
function Names { @(0..((Count) - 1) | ForEach-Object { [F]::Item($listL, $_, 0) }) }
function Cells($name) { $row = @(Names).IndexOf($name); (0..5 | ForEach-Object { [F]::Item($listL, $row, $_) }) -join '|' }
function Say($d) { [W]::Text([W]::GetDlgItem($d, 0xFFFF)) }
function Push($d, [int]$id) { [void][W]::PostMessage([W]::GetDlgItem($d, $id), 0x00F5, 0, 0); Start-Sleep -Milliseconds 300 }
function Menu([int[]]$keys) { if ([W]::FindWindow('#32768', $null) -eq [IntPtr]::Zero) { throw 'no menu open: input not sent' }; foreach ($k in $keys) { [W]::keybd_event($k, 0, 0, [UIntPtr]::Zero); [W]::keybd_event($k, 0, 2, [UIntPtr]::Zero); Start-Sleep -Milliseconds 80 } }
function Picture($name) { Start-Sleep -Milliseconds 300; $s = [Windows.Forms.Screen]::PrimaryScreen.Bounds; $b = [Drawing.Bitmap]::new($s.Width, $s.Height); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen(0, 0, 0, 0, $b.Size); $g.Dispose(); $b.Save("$out\server-$name.png"); $b.Dispose() }
function Type-Path([string]$to) { Chord @(0x11) 0x4C; $edit = [W]::Focus($main); [void][W]::SetText($edit, 0x0C, [IntPtr]::Zero, $to); Chord @() 0x0D; Start-Sleep -Milliseconds 400; Wait }
function Titled([string]$title, [int]$ms = 8000) { $script:found = [IntPtr]::Zero; [void](WaitFor { $h = [W]::FindWindow('#32770', $title); if ($h -ne [IntPtr]::Zero -and (Visible $h)) { $script:found = $h }; $script:found -ne [IntPtr]::Zero } $ms); $script:found }
function Refused([int[]]$mods, [int]$key) { Chord $mods $key; $d = Dialog; $said = if ($d -ne [IntPtr]::Zero) { Say $d } else { '(nothing)' }; if ($d -ne [IntPtr]::Zero) { [void][W]::PostMessage($d, 0x111, [IntPtr]2, 0); [void](WaitFor { -not (Visible $d) }) }; $said }
$names = @{ F = 'fntest (.ssh\config)'; P = 'Password'; O = 'Off'; R = 'fnrun (.ssh\config)'; W = 'ownsftp (.ssh\config)' }
function Drives([string]$letter) {
  Chord @(0x11) 0x46; $w = Titled 'Connections'; if ($letter -eq 'S') { return }
  $list = [W]::GetDlgItem($w, 101); $row = [W]::SetText($list, 0x01A2, [IntPtr]-1, $names[$letter]); [void][W]::SendMessage($list, 0x0186, $row, 0)
  [void][W]::SendMessage($w, 0x111, [IntPtr](101 + 0x10000), $list); if ($letter -eq 'F') { Picture 'connections' }
  [void][W]::PostMessage([W]::GetDlgItem($w, 104), 0x00F5, 0, 0); [void](WaitFor { -not (Visible $w) })
}
function Mine { @(Get-CimInstance Win32_Process -Filter "Name='ssh.exe' AND ParentProcessId=$($p.Id)") }
function Password($d, [string]$word) { [void][W]::SetText([W]::GetDlgItem($d, 101), 0x0C, [IntPtr]::Zero, $word); Push $d 1 }
$ErrorActionPreference = 'Stop'
try {
# The key that the server takes
& "$tools\ssh-keygen.exe" -q -t ed25519 -N '' -f "$fx\plain"
icacls "$fx\plain" /inheritance:r /grant:r "$([Security.Principal.WindowsIdentity]::GetCurrent().Name):F" | Out-Null
Launch @("`"$fx\left`"", "`"$fx\right`"")

# A server from .ssh\config: the item before "Servers..."
Drives F; $d = Dialog; Picture 'trust'; $said = Say $d
Check 'a new server is shown with its fingerprint' ($said -match 'fntest is not known' -and $said -match 'SHA256:') $said
Push $d 7; Start-Sleep -Milliseconds 1500
Check 'No leaves the panel where it is' ((Path) -eq "$fx\left" -and [W]::FindWindow('#32770', 'Ferrum Navigator') -eq [IntPtr]::Zero) (Path)
Drives F; $d = Dialog; Push $d 6; [void](WaitFor { (Path) -like 'ssh:*' } 10000); Wait
Check 'Yes signs in with the key' ((Path) -like 'ssh://fntest*') (Path)
Check 'the server is known from now on' (([IO.File]::ReadAllText("$ssh\known_hosts")).Contains("[$at]:$port")) 'not in known_hosts'
if ((Path) -notlike 'ssh:*') { throw 'not on the server' }

# Folders
Type-Path '/etc'; Picture 'panel'
Check 'a typed path is one on the server' ((Path) -eq 'ssh://fntest/etc' -and (Count) -gt 40) "$(Path) rows=$(Count)"
Check 'files have permissions and owners' ((Cells 'hostname') -match '[rwx-]{9}') (Cells 'hostname')
function Attr { [int][W]::SendMessage($listL, 0x101D, [IntPtr]4, 0) }
$wide = Attr
Type-Path "$fx\left"; $back = Attr; Type-Path 'ssh://fntest/etc'
Check 'the column has room for them, and only there' ($back -lt $wide - 40 -and (Attr) -eq $wide) "$back, again $(Attr)"
Check 'the room on the server is shown' (([W]::Text((Ctl 8 0))) -match 'free') ([W]::Text((Ctl 8 0)))
Goto 'ssh'; Key @(0x0D); Start-Sleep -Milliseconds 400; Wait; Check 'Enter opens a folder' ((Path) -like 'ssh://fntest/etc/ss*') (Path)
Key @(0x08); Start-Sleep -Milliseconds 400; Wait; Check 'and Backspace leaves it' ((Path) -eq 'ssh://fntest/etc') (Path)
Type-Path '/etc/closed'; $status = [W]::Text($statusL)
Check 'a folder without access says so' ($status -match 'Cannot read folder') $status
Type-Path 'ssh://fntest/etc'; Goto 'hostname'

# Looking
Chord @() 0x72; $viewer = [IntPtr]::Zero; [void](WaitFor { $script:viewer = [W]::GetForegroundWindow(); $viewer -ne $main -and [V]::Title($viewer) -match 'hostname' })
Check 'F3 opens a file' ([V]::Title($viewer) -match 'hostname') ([V]::Title($viewer))
if ($viewer -ne $main) { Chord @() 0x1B $viewer }
Chord @(0x11) 0x51; Start-Sleep -Milliseconds 800; Picture 'quick'; Chord @(0x11) 0x51

# Copying from there
$there = "${TestRoot}server\root\home"; $home2 = 'ssh://fntest/home'
function To([string]$text) { [void][W]::SetText((C 101), 0x0C, [IntPtr]::Zero, $text) }
function Hash($f) { if ([IO.File]::Exists($f)) { (Get-FileHash $f).Hash } }
function Left-Over { @(Get-ChildItem $there, "$fx\left", "$fx\right" -Recurse -Force | Where-Object Name -match '~fn|\.old').Count }
$then = [datetime]'2024-01-06T07:08:10'; [IO.File]::SetLastWriteTime("$there\sub\deep.txt", $then)
Type-Path $home2; Open 'sub' 0x74; Check 'F5 offers the other panel' ([W]::Text((C 101)) -eq "$fx\right\") ([W]::Text((C 101)))
Click 1; [void](Closed); Check 'a folder comes over' (WaitFor { (Read-Text "$fx\right\sub\deep.txt") -eq 'deep' }) 'missing'
Check 'with its dates' ([IO.File]::GetLastWriteTime("$fx\right\sub\deep.txt") -eq $then) ([IO.File]::GetLastWriteTime("$fx\right\sub\deep.txt"))
Open 'odd' 0x74; To "$fx\right\"; Click 1; [void](WaitFor { Shown 149 }); Picture 'names'
Check 'a name that Windows cannot have is asked about' ((Shown 149) -and [W]::Text((C 100)) -match 'cannot be used') ([W]::Text((C 100)))
Click 149; [void](Closed); Check 'and gets a similar one' (WaitFor { @(Get-ChildItem "$fx\right" -Filter 'odd_*.txt').Count -eq 1 }) "$(Get-ChildItem "$fx\right" -Name)"

# Copying to it
[void][IO.Directory]::CreateDirectory("$fx\left\tree\empty"); [IO.File]::WriteAllText("$fx\left\tree\one.txt", 'first'); [IO.File]::SetLastWriteTime("$fx\left\tree\one.txt", $then)
[IO.File]::WriteAllText("$fx\left\mover.txt", 'moving')
$bytes = [byte[]]::new(400MB); [Random]::new(7).NextBytes($bytes); [IO.File]::WriteAllBytes("$fx\left\big.bin", $bytes); $bytes = $null
Type-Path "$fx\left"; Open 'tree' 0x74; To "$home2/"; Click 1; [void](Closed)
Check 'a folder goes there' (WaitFor { (Read-Text "$there\tree\one.txt") -eq 'first' -and [IO.Directory]::Exists("$there\tree\empty") }) "$(Get-ChildItem $there -Recurse -Name)"
Check 'dates go with it' ([IO.File]::GetLastWriteTime("$there\tree\one.txt") -eq $then) ([IO.File]::GetLastWriteTime("$there\tree\one.txt"))
[IO.File]::WriteAllText("$fx\left\tree\one.txt", 'second'); Open 'tree' 0x74; To "$home2/"; Click 1; [void](WaitFor { Shown 104 })
Check 'what is there already is asked about' (Shown 104) 'no question'
Click 110; Start-Sleep -Milliseconds 200; if (Shown 104) { Click 1 }; [void](Closed)
Check 'and replaced' (WaitFor { (Read-Text "$there\tree\one.txt") -eq 'second' }) (Read-Text "$there\tree\one.txt")
Open 'mover' 0x75; To "$home2/"; Click 1; [void](Closed)
Check 'F6 moves a file there' (WaitFor { (Read-Text "$there\mover.txt") -eq 'moving' -and -not [IO.File]::Exists("$fx\left\mover.txt") }) 'not moved'
# A large file, while its connections are cut twice
$clock = [Diagnostics.Stopwatch]::StartNew(); Open 'big' 0x74; To "$home2/"; Click 1
function Part { if ((Shown 142) -and [W]::Text((C 142)) -match '^(\d+) %') { [int]$Matches[1] } else { 0 } }
foreach ($n in 1, 2) { $size = Part; [void](WaitFor { (Part) -gt $size + 9 } 20000); $cut = Part; Mine | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction Ignore }; Start-Sleep -Milliseconds 300 }
Picture 'lost'
Check 'the copy was cut in the middle' ($cut -gt 9 -and $cut -lt 100) "at $cut %"
[void](WaitFor { (Win) -eq [IntPtr]::Zero } 90000); $clock.Stop()
Check 'a large file arrives whole all the same' ((Hash "$there\big.bin") -eq (Hash "$fx\left\big.bin")) 'differs'
"     400 MB up in $([int]$clock.Elapsed.TotalSeconds) s"
# Cancel: the old file stays
[IO.File]::WriteAllText("$there\big.bin", 'old'); Open 'big' 0x74; To "$home2/"; Click 1; [void](WaitFor { Shown 104 }); Click 110; Start-Sleep -Milliseconds 200; if (Shown 104) { Click 1 }
[void](WaitFor { (Part) -gt 9 } 20000); Click 2; [void](WaitFor { (Win) -eq [IntPtr]::Zero -or (Shown 122) } 15000); if (Shown 122) { Click 1 }
Check 'Cancel leaves the old file' ((Read-Text "$there\big.bin") -eq 'old') 'changed'
Check 'and nothing half done' (WaitFor { (Left-Over) -eq 0 } 8000) "$(Left-Over) left over"
# Several at a time: files of one copy, then two copies of the queue
foreach ($n in 'three', 'four') { [void][IO.Directory]::CreateDirectory("$fx\left\$n"); foreach ($i in 1..3) { $bytes = [byte[]]::new(120MB); [Random]::new($i).NextBytes($bytes); [IO.File]::WriteAllBytes("$fx\left\$n\$n$i.bin", $bytes) } }; $bytes = $null
Type-Path "$fx\left"; Open 'three' 0x74; To "$home2/"; Click 1
$many = WaitFor { (Shown 142) -and [W]::Text((C 121)) -match '3 files at a time' -and ($script:half = @(Get-ChildItem "$there\three" -Filter '~fn*').Count) -eq 3 } 15000; Picture 'several'
Check 'three files go at a time' ($many -and $half -eq 3) "text='$([W]::Text((C 121)))' half done=$half"
[void](WaitFor { (Win) -eq [IntPtr]::Zero } 60000)
Check 'and arrive whole' (@(1..3 | Where-Object { (Hash "$there\three\three$_.bin") -eq (Hash "$fx\left\three\three$_.bin") }).Count -eq 3) 'differ'
[IO.Directory]::Delete("$there\three", $true)
foreach ($n in 'three', 'four') { Open $n 0x74; To "$home2/"; Chord @() 0x71 (Win); Start-Sleep -Milliseconds 200 }
$both = WaitFor { [IO.Directory]::Exists("$there\three") -and [IO.Directory]::Exists("$there\four") -and @(Get-ChildItem "$there\three" -Filter '~fn*').Count -and @(Get-ChildItem "$there\four" -Filter '~fn*').Count } 15000
Check 'two of the queue go side by side' $both "$(Get-ChildItem "$there\three", "$there\four" -Name -ErrorAction Ignore)"
$right = { @(foreach ($n in 'three', 'four') { 1..3 | Where-Object { [IO.File]::Exists("$there\$n\$n$_.bin") } }).Count -eq 6 }
Check 'and end' ((WaitFor $right 60000) -and (WaitFor { (Left-Over) -eq 0 } 5000)) "$(Get-ChildItem "$there\three", "$there\four" -Name)"
foreach ($n in 'three', 'four') { [IO.Directory]::Delete("$there\$n", $true); [IO.Directory]::Delete("$fx\left\$n", $true) }
# And back, by moving
Type-Path $home2; Open 'tree' 0x75; To "$fx\right\"; Click 1; [void](Closed)
Check 'F6 moves a folder from there' (WaitFor { (Read-Text "$fx\right\tree\one.txt") -eq 'second' -and -not [IO.Directory]::Exists("$there\tree") }) 'not moved'
Check 'the panel shows that it is gone' (WaitFor { @(Names) -notcontains 'tree' }) "$(Names)"
Open 'mover' 0x75; To "$home2/sub/"; Click 1; [void](Closed)
Check 'F6 moves within the server' (WaitFor { [IO.File]::Exists("$there\sub\mover.txt") -and -not [IO.File]::Exists("$there\mover.txt") }) "$(Get-ChildItem $there -Recurse -Name)"

# Several names at once
function MR { [V]::FindWindowW('FerrumRename', [IntPtr]::Zero) }
function State { $h = MR; if ($h -ne [IntPtr]::Zero) { [V]::Part([W]::GetDlgItem($h, 131), 0) } }
function Press-MR([int]$id) { [void][W]::PostMessage([W]::GetDlgItem((MR), $id), 0x00F5, 0, 0) }
function Put-MR([int]$id, [string]$text) { $c = [W]::GetDlgItem((MR), $id); [void][W]::SetText($c, 0x0C, [IntPtr]::Zero, $text); [void][W]::SendMessage((MR), 0x111, [IntPtr](0x50000 + $id), $c) }
function In-Many { (@(Get-ChildItem "$there\many" -Name) | Sort-Object) -join ' ' }
[void][IO.Directory]::CreateDirectory("$there\many"); foreach ($n in 'a', 'b', 'c') { [IO.File]::WriteAllText("$there\many\$n.txt", $n) }
Type-Path "$home2/many"; Key (@(0x24, 0x28) + @(0x2D) * 3); Chord @(0x11) 0x4D; [void](WaitFor { (State) -match '^To rename' })
Put-MR 101 'File [C]'; [void](WaitFor { (State) -match '^To rename: 3' }); Picture 'multi-rename'
Check 'the window lists what is on the server' ([F]::Item([W]::GetDlgItem((MR), 130), 0, 5) -eq "$home2/many") ([F]::Item([W]::GetDlgItem((MR), 130), 0, 5))
Press-MR 1; [void](WaitFor { (State) -match '^Renamed' } 20000)
Check 'several get new names at once' ((In-Many) -eq 'File 1.txt File 2.txt File 3.txt' -and (Read-Text "$there\many\File 1.txt") -eq 'a') "$(In-Many) | $(State)"
Check 'and the panel follows' (WaitFor { @(Names) -contains 'File 2' }) "$(Names)"
Press-MR 111; [void](WaitFor { (State) -match '^Old names' } 20000)
Check 'Undo gives the old ones back' ((In-Many) -eq 'a.txt b.txt c.txt') "$(In-Many) | $(State)"
[void][W]::PostMessage((MR), 0x10, [IntPtr]::Zero, [IntPtr]::Zero); [void](WaitFor { (MR) -eq [IntPtr]::Zero }); [IO.Directory]::Delete("$there\many", $true); Type-Path $home2

# Synchronizing with a folder here
function SW { [V]::FindWindowW('FerrumSync', [IntPtr]::Zero) }
function At([int]$id) { [W]::GetDlgItem((SW), $id) }
function SStatus { [V]::Part((At 131), 0) }
function SyncCmd([int]$id) { [void][W]::PostMessage((SW), 0x111, [IntPtr]$id, [IntPtr]::Zero); Start-Sleep -Milliseconds 200 }
function Say-Sync([int]$answer) { $d = Titled 'Synchronize folders'; $said = Say $d; [void][W]::PostMessage($d, 0x111, [IntPtr]$answer, [IntPtr]::Zero); $said }
[void][IO.Directory]::CreateDirectory("$there\sync\old"); [IO.File]::WriteAllText("$there\sync\old\gone.txt", 'old'); [IO.File]::WriteAllText("$there\sync\theirs.txt", 'theirs')
[void][IO.Directory]::CreateDirectory("$fx\left\sync\sub"); [IO.File]::WriteAllText("$fx\left\sync\sub\mine.txt", 'mine')
Type-Path "$home2/sync"; Chord @(0x11, 0x10) 0x53; [void](WaitFor { (SW) -ne [IntPtr]::Zero })
Check 'the address is filled in' ([W]::Text((At 101)) -eq "$home2/sync") ([W]::Text((At 101)))
[void][W]::SetText((At 102), 0x0C, [IntPtr]::Zero, "$fx\left\sync"); SyncCmd 1; [void](WaitFor { (SStatus) -match 'Proposed' } 20000); Picture 'sync'
Check 'both sides are compared' ((SStatus) -match 'copy 3 right .*copy 2 left') (SStatus)
SyncCmd 121; [void](Say-Sync 6); [void](WaitFor { (SStatus) -match '^Synchronized' } 20000)
Check 'both get what they lack' ((Read-Text "$there\sync\sub\mine.txt") -eq 'mine' -and (Read-Text "$fx\left\sync\old\gone.txt") -eq 'old' -and (SStatus) -match 'no differences') (SStatus)
[IO.Directory]::Delete("$fx\left\sync\old", $true); SyncCmd 1; [void](WaitFor { (SStatus) -match 'delete 2 left' } 20000); SyncCmd 121; $said = Say-Sync 6
Check 'deleting there is for good, and says so' ($said -match 'Delete from the left, for good: 2 items' -and $said -match 'Left: ssh://') $said
[void](WaitFor { (SStatus) -match '^Synchronized' } 20000)
Check 'what was deleted here goes there, too' (-not [IO.Directory]::Exists("$there\sync\old") -and [IO.File]::Exists("$there\sync\theirs.txt")) "$(Get-ChildItem "$there\sync" -Recurse -Name) | $(SStatus)"
SyncCmd 2; [void](WaitFor { (SW) -eq [IntPtr]::Zero }); Type-Path $home2; [IO.Directory]::Delete("$there\sync", $true); [IO.Directory]::Delete("$fx\left\sync", $true)

# Changing things there
Add-Type 'using System;using System.Runtime.InteropServices;public static class M{[DllImport("user32.dll")]public static extern IntPtr SendMessageW(IntPtr h,uint m,IntPtr w,IntPtr l);}'
function Ed { [V]::FindWindowW('FerrumEditor', [IntPtr]::Zero) }
function Put([string]$text) { foreach ($c in $text.ToCharArray()) { [void][M]::SendMessageW((Ed), 0x102, [IntPtr][int]$c, [IntPtr]1) }; Start-Sleep -Milliseconds 40 }
function Cmd([int]$id) { [void][W]::PostMessage((Ed), 0x111, [IntPtr]$id, [IntPtr]::Zero); Start-Sleep -Milliseconds 300 }
function Box { [void](WaitFor { [W]::FindWindow('#32770', 'Editor') -ne [IntPtr]::Zero } 4000); [W]::FindWindow('#32770', 'Editor') }
function There([string]$name, [string]$text) { WaitFor { (Read-Text "$there\$name") -eq $text } 10000 }
function Hidden { @(Get-ChildItem $there -Recurse -Force | Where-Object Name -match '\.new\d').Count }
[IO.File]::WriteAllText("$there\edit.txt", 'one'); $born = [IO.File]::GetCreationTime("$there\edit.txt"); Chord @(0x11) 0x52; Wait
Chord @() 0x76; $d = Titled 'New folder'; [void][W]::SetText([W]::GetDlgItem($d, 101), 0x0C, [IntPtr]::Zero, 'made\deep'); Push $d 1; Wait
Check 'F7 makes folders' ((WaitFor { [IO.Directory]::Exists("$there\made\deep") }) -and (WaitFor { @(Names) -contains 'made' })) "$(Names)"
[IO.File]::WriteAllText("$there\made\deep\a.txt", 'a'); [IO.File]::WriteAllText("$there\made\b.txt", 'b')
function Rename([string]$name, [string]$to) { Goto $name; Chord @(0x10) 0x75; [void][W]::SetText((Ctl 4 0), 0x0C, [IntPtr]::Zero, $to); Chord @() 0x0D; Wait }
Rename 'edit' 'other.txt'; Check 'Shift+F6 renames' ((WaitFor { [IO.File]::Exists("$there\other.txt") -and -not [IO.File]::Exists("$there\edit.txt") }) -and (WaitFor { @(Names) -contains 'other' })) "$(Names)"
Rename 'other' 'edit.txt'; [void](WaitFor { [IO.File]::Exists("$there\edit.txt") })
Goto 'edit'; Chord @(0x12) 0x0D; $d = Titled 'Properties'; Picture 'permissions'
Check 'Alt+Enter shows the properties' ([W]::Text([W]::GetDlgItem($d, 101)) -match '^[0-7]{3,4}$') ([W]::Text([W]::GetDlgItem($d, 101)))
[void][W]::SetText([W]::GetDlgItem($d, 101), 0x0C, [IntPtr]::Zero, '640'); Start-Sleep -Milliseconds 100
$boxes = (110..118 | ForEach-Object { [int][W]::SendMessage([W]::GetDlgItem($d, $_), 0xF0, 0, 0) }) -join ''
Check 'the boxes follow the number' ($boxes -eq '110100000') $boxes
Push $d 114; Check 'and the number the boxes' ([W]::Text([W]::GetDlgItem($d, 101)) -eq '0660') ([W]::Text([W]::GetDlgItem($d, 101)))
Push $d 2; [void](WaitFor { -not (Visible $d) })
Goto 'made'; Chord @() 0x77; $d = Dialog; $said = Say $d; Picture 'delete'; Push $d 7
Check 'F8 says that it is for good' ($said -match 'server fntest.*cannot be undone' -and [IO.Directory]::Exists("$there\made")) $said
Goto 'made'; Chord @() 0x77; $d = Dialog; Push $d 6
Check 'and deletes a folder with everything in it' ((WaitFor { -not [IO.Directory]::Exists("$there\made") }) -and (WaitFor { @(Names) -notcontains 'made' })) "$(Names)"

# The editor
Goto 'edit'; Chord @() 0x73; [void](WaitFor { (Ed) -ne [IntPtr]::Zero } 8000); Put 'x'; Cmd 100
Check 'F4 saves on the server' (There 'edit.txt' 'xone') (Read-Text "$there\edit.txt")
Check 'in the same file, with nothing beside it' ((WaitFor { (Hidden) -eq 0 }) -and [IO.File]::GetCreationTime("$there\edit.txt") -eq $born) "$(Hidden) beside it"
Start-Sleep -Milliseconds 700; [IO.File]::WriteAllText("$there\edit.txt", 'someone else'); Put 'y'; Cmd 100; $said = Say (Box); Picture 'conflict'
Check 'a file changed there is not replaced silently' ($said -match 'changed' -and (Read-Text "$there\edit.txt") -eq 'someone else') $said
[void][W]::PostMessage((Box), 0x111, [IntPtr]2, 0); Start-Sleep -Milliseconds 500
[void][W]::PostMessage((Ed), 0x10, 0, 0); Start-Sleep -Milliseconds 400; if ((Ed) -ne [IntPtr]::Zero) { [void][W]::PostMessage((Box), 0x111, [IntPtr]7, 0) }; [void](WaitFor { (Ed) -eq [IntPtr]::Zero })

# Another program
$copies = "$fx\temp\Ferrum Navigator\edit"
function Copy-Of { @(Get-ChildItem $copies -Recurse -Filter 'edit.txt' -ErrorAction Ignore)[0].FullName }
function No-Question { [W]::FindWindow('#32770', 'Ferrum Navigator') -eq [IntPtr]::Zero }
Goto 'edit'; Chord @(0x12) 0x72; [void](WaitFor { (Read-Text "$fx\opened.copy") -eq 'someone else' } 8000)
Check 'Alt+F3 opens a copy' ((Read-Text "$fx\opened.copy") -eq 'someone else') (Read-Text "$fx\opened.copy")
$copy = Copy-Of; [IO.File]::WriteAllText($copy, 'someone else'); Start-Sleep -Milliseconds 3500
Check 'saved without a change it asks nothing' (No-Question) 'a question'
[IO.File]::WriteAllText($copy, 'first'); $d = Titled 'Ferrum Navigator'; $said = Say $d; Picture 'upload'
Check 'when it is saved, FN asks' ($said -match 'Upload it to the server') $said
Push $d 6; Check 'and uploads it' (There 'edit.txt' 'first') (Read-Text "$there\edit.txt")
[IO.File]::WriteAllText($copy, 'second'); $d = Titled 'Ferrum Navigator'; Push $d 7; [void](There 'edit.txt' 'second'); Start-Sleep -Milliseconds 700
[IO.File]::WriteAllText($copy, 'third'); Check 'Always means without a question' ((There 'edit.txt' 'third') -and (No-Question)) (Read-Text "$there\edit.txt")
Start-Sleep -Milliseconds 700; [IO.File]::WriteAllText("$there\edit.txt", 'by someone'); [IO.File]::WriteAllText($copy, 'fourth'); $d = Titled 'Ferrum Navigator'; $said = Say $d; Picture 'upload2'
Check 'but not over what someone else changed' ($said -match 'was changed since' -and (Read-Text "$there\edit.txt") -eq 'by someone') $said
Push $d 7; Start-Sleep -Milliseconds 500
[void][W]::PostMessage($main, 0x10, 0, 0); $d = Titled 'Ferrum Navigator'; $said = Say $d; Picture 'exit'
Check 'Exit asks about what is not uploaded' ($said -match 'not on the server yet' -and $said -match 'edit\.txt') $said
Push $d 2; Start-Sleep -Milliseconds 500; Check 'Cancel stays' (-not $p.HasExited -and (No-Question)) 'ended'
# As after a crash
$p.Kill(); $p.WaitForExit(); Launch @("`"$fx\left`"", "`"$fx\right`""); $d = Titled 'Ferrum Navigator'; $said = Say $d; Picture 'lost-edit'
Check 'the next start offers what was not uploaded' ($said -match 'did not get to the server' -and $said -match 'edit\.txt') $said
Push $d 6; [void](WaitFor { -not (Visible $d) }); $d = Titled 'Ferrum Navigator' 10000; $said = Say $d
Check 'and still knows that the other file changed' ($said -match 'was changed since') $said
Push $d 6; Check 'Upload anyway replaces it' (There 'edit.txt' 'fourth') (Read-Text "$there\edit.txt")
Start-Sleep -Milliseconds 700; [IO.File]::WriteAllText((Copy-Of), 'fifth'); [void][W]::PostMessage($main, 0x10, 0, 0); $d = Titled 'Ferrum Navigator'; Push $d 6
Check 'Upload at the end uploads, and then ends' ((There 'edit.txt' 'fifth') -and $p.WaitForExit(10000) -and $p.ExitCode -eq 0) "$(Read-Text "$there\edit.txt"), ended=$($p.HasExited)"
if (-not $p.HasExited) { $p.Kill(); $p.WaitForExit() }
Check 'and leaves no copies' (-not [IO.Directory]::Exists("$fx\temp\Ferrum Navigator")) "$(Get-ChildItem "$fx\temp" -Recurse -Name)"
Launch @("`"$fx\left`"", "`"$fx\right`"")
Type-Path 'ssh://fntest/etc'


# A server from the settings, with a password
Drives P; $d = Titled 'Sign in'; Picture 'password'
Check 'a password is asked for' ($d -ne [IntPtr]::Zero) 'no window'
Password $d 'wrong'; $d2 = [IntPtr]::Zero; Start-Sleep -Milliseconds 500; $d2 = Titled 'Sign in' 10000; Picture 'wrong'
Check 'a wrong one is asked for again' ([W]::Text([W]::GetDlgItem($d2, 103)) -match 'wrong') ([W]::Text([W]::GetDlgItem($d2, 103)))
Password $d2 'right-Pass1'; [void](WaitFor { (Path) -like 'ssh://Password*' } 10000); Wait
Check 'the right one signs in' ((Path) -like 'ssh://Password*') (Path)
Drives O; $d = Titled 'Ferrum Navigator' 15000; $said = Say $d; Push $d 2
Check 'a server that does not answer says why' ($said -match 'Cannot connect to Off') $said
Check 'and the panel stays' ((Path) -like 'ssh://Password*') (Path)
Type-Path 'ssh://Off/etc'; [void](WaitFor { [W]::Text($statusL) -match 'Cannot' } 15000); $status = [W]::Text($statusL)
Check 'a panel says it in one line' ($status -match 'Cannot connect to Off: \S') $status

# The window with the servers
Drives S; $d = Titled 'Connections'; Picture 'window'
Check 'the window has the servers' ([int][W]::SendMessage([W]::GetDlgItem($d, 101), 0x018B, 0, 0) -eq 6 -and [W]::Text([W]::GetDlgItem($d, 111)) -eq $at) ([W]::Text([W]::GetDlgItem($d, 111)))
Push $d 102; [void][W]::SetText([W]::GetDlgItem($d, 111), 0x0C, [IntPtr]::Zero, 'new.example'); Push $d 1; [void](WaitFor { -not (Visible $d) })
$remoteIni = "$fx\fn-remote.ini"; $text = [IO.File]::ReadAllText($remoteIni)
Check 'a new one is saved' ($text -match 'sftp=new\.example \| new\.example') $text
Check 'those of .ssh\config are not' ($text -notmatch '=fn') $text
Check 'those of the old fn.ini moved over' ($text -match 'sftp=Password' -and [IO.File]::ReadAllText($ini) -notmatch 'server=') $text

# The menu Remote
$remote = [W]::GetSubMenu([W]::GetMenu($main), 3); $items = @(0..([W]::GetMenuItemCount($remote) - 1) | ForEach-Object { [W]::MenuText($remote, $_) }) -join '|'
Check 'the menu Remote has its commands' ([W]::MenuText([W]::GetMenu($main), 3) -eq '&Remote' -and $items -eq "New connection|Connections list`tCtrl+F|Docker containers`tCtrl+D|Disconnect|Send command||Work as root") $items
function Choose-Remote([int]$row) { $remote = [W]::GetSubMenu([W]::GetMenu($main), 3); [void][W]::PostMessage($main, 0x111, [IntPtr][D2]::GetMenuItemID($remote, $row), [IntPtr]0) }
Add-Type 'using System;using System.Runtime.InteropServices;public static class D2{[DllImport("user32.dll")]public static extern uint GetMenuItemID(IntPtr m,int p);}'
Choose-Remote 0; $d = Titled 'Connections'; Start-Sleep -Milliseconds 300; Picture 'new'
Check 'New connection begins with an empty one' ([int][W]::SendMessage([W]::GetDlgItem($d, 101), 0x018B, 0, 0) -eq 8 -and [W]::Text([W]::GetDlgItem($d, 111)) -eq '' -and [W]::Focus($main) -eq [W]::GetDlgItem($d, 111)) ([W]::Text([W]::GetDlgItem($d, 111)))
$proto = [W]::Text([W]::GetDlgItem($d, 108)); Check 'the protocol is there to choose' ($proto -match 'SFTP') $proto
$portBox = [W]::GetDlgItem($d, 113); foreach ($c in [char[]]'2a2-b0234') { [void][W]::SendMessage($portBox, 0x102, [int]$c, 0) }
Start-Sleep -Milliseconds 200; Check 'the port takes numbers only' ([W]::Text($portBox) -eq '22023') ([W]::Text($portBox))
function Pick([string]$name) { $list = [W]::GetDlgItem($d, 101); $row = [W]::SetText($list, 0x01A2, [IntPtr]-1, $name); [void][W]::SendMessage($list, 0x0186, $row, 0); [void][W]::PostMessage($d, 0x111, [IntPtr](101 + 0x10000), $list); Start-Sleep -Milliseconds 300 }
function Tested { $r = Titled 'Ferrum Navigator' 20000; $said = Say $r; Picture "test-$tests"; $script:tests++; Push $r 2; [void](WaitFor { -not (Visible $r) }); $said }
$script:tests = 1
Push $d 106; $said = Tested; Check 'a test without an address says so' ($said -match 'Type the address') $said
[void][W]::SetText([W]::GetDlgItem($d, 113), 0x0C, [IntPtr]::Zero, ''); Push $d 103; Start-Sleep -Milliseconds 300
Pick 'fntest (.ssh\config)'; Push $d 106; $said = Tested; Check 'Test connection says that it works' ($said -match 'The connection to fntest works') $said
Check 'and the window stays' ((Visible $d) -and [W]::Text([W]::GetDlgItem($d, 106)) -eq '&Test connection') ([W]::Text([W]::GetDlgItem($d, 106)))
Pick 'Off'; Push $d 106; $said = Tested; Check 'or what is wrong and what to do' ($said -match 'Cannot connect to Off' -and $said -match 'Check the port') $said
function Fill([string]$port, [string]$key) { Push $d 102; $i = 110; foreach ($v in 'tried', $at, $user, $port, $key) { [void][W]::SetText([W]::GetDlgItem($d, $i++), 0x0C, [IntPtr]::Zero, $v) } }
Pick 'nosftp (.ssh\config)'; Push $d 106; $said = Tested; Check 'a server without SFTP says what to switch on' ($said -match 'Signing in works' -and $said -match 'SFTP switched off') $said
Push $d 2; [void](WaitFor { -not (Visible $d) }); Check 'Cancel saves nothing' ([IO.File]::ReadAllText($remoteIni) -eq $text) ([IO.File]::ReadAllText($remoteIni))
Choose-Remote 0; $d = Titled 'Connections'; Push $d 103; Fill "$port" ''; Push $d 106; $w = Titled 'Sign in' 15000; Password $w 'right-Pass1'; $said = Tested
Check 'a test may ask for the password' ($said -match 'The connection to tried works') $said
Push $d 104; [void](WaitFor { (Path) -like 'ssh://tried*' } 10000); Wait; Check 'and connecting then does not ask again' ((Path) -like 'ssh://tried*') (Path)
Chord @(0x12) 0x70; Start-Sleep -Milliseconds 700; $m = [W]::SendMessage([W]::FindWindow('#32768', $null), 0x1E1, [IntPtr]0, [IntPtr]0); $items = @(0..([W]::GetMenuItemCount($m) - 1) | ForEach-Object { [W]::MenuText($m, $_) }) -join '|'
Picture 'menu'; Menu 0x1B; Check 'the drive menu has the connected servers only, at its end' ($items -match 'C:.*\|\|fntest' -and $items -notmatch 'Off|fnrun') $items
Drives R; $d = Dialog; Push $d 6; [void](WaitFor { (Path) -like 'ssh://fnrun*' } 10000); Wait
$before = @(Mine).ProcessId; Chord @(0x11) 0x50; $line = $null
[void](WaitFor { $new = @(Mine | Where-Object { $_.ProcessId -notin $before }); if ($new) { $script:line = $new[0] }; $null -ne $script:line } 8000)
Start-Sleep -Milliseconds 2500; Picture 'terminal'
Check 'Ctrl+P opens a terminal that stays' ($line.CommandLine -match ' -t .*fnrun' -and (Get-Process -Id $line.ProcessId -ErrorAction Ignore)) $line.CommandLine
if ($line) { Stop-Process -Id $line.ProcessId -ErrorAction Ignore }; Start-Sleep -Milliseconds 700
Choose-Remote 4; $d = Titled 'Send command'; function Status { [W]::Text([W]::GetDlgItem($d, 103)) }; function Output { [W]::Text([W]::GetDlgItem($d, 102)) }
function Run-There([string]$line) { [void][W]::SetText([W]::GetDlgItem($d, 101), 0x0C, [IntPtr]::Zero, $line); Push $d 1 }
Run-There 'echo I am %USERNAME%& ver'; [void](WaitFor { (Status) -match 'Done|Ended|Not' } 15000); Picture 'command'
Check 'Send command shows what the server says' ((Output) -match "I am $user" -and (Output) -match 'Windows' -and (Status) -eq 'Done.') "$(Status) / $(Output)"
Run-There 'echo wrong 1>&2& exit 7'; [void](WaitFor { (Status) -match '7|Not' } 15000)
Check 'and errors with their number' ((Output) -match 'wrong' -and (Output) -notmatch 'I am' -and (Status) -match 'code 7') "$(Status) / $(Output)"
Run-There 'echo @%SystemRoot%\System32\OpenSSH\sftp-server.exe> exec.cmd& dir /b exec.cmd'; [void](WaitFor { (Status) -match 'Done|Ended|Not' } 15000)
Run-There 'ping -n 60 127.0.0.1'; [void](WaitFor { (Output) -match 'bytes=32' } 15000); Check 'output comes while it runs' ((Status) -match 'Running') "$(Status) / $(Output)"
Push $d 2; $ask = Dialog; $said = Say $ask; Push $ask 7; Check 'closing then is asked about' ($said -match 'still running' -and (Visible $d)) $said
Push $d 104; Check 'Stop ends it' (WaitFor { (Status) -match 'Stopped' }) (Status)
Push $d 2; Check 'and the window closes' (WaitFor { -not (Visible $d) }) 'open'
# With SFTP switched off, but with the program for it
Choose-Remote 1; $d = Titled 'Connections'; Pick 'ownsftp (.ssh\config)'; Push $d 106; $said = Tested
Check 'where SFTP is off, its program is started' ($said -match 'The connection to ownsftp works' -and $said -match 'starts its program sftp-server') $said
Push $d 2; [void](WaitFor { -not (Visible $d) }); [IO.File]::Delete("$fx\once.txt")
Drives W; [void](WaitFor { (Path) -like 'ssh://ownsftp*' } 15000); Wait; Check 'and a folder opens' ((Path) -like 'ssh://ownsftp*' -and @(Names) -contains 'exec' -and [IO.File]::Exists("$fx\once.txt")) "$(Path): $(Names)"
Type-Path "$fx\left"; Choose-Remote 4; $d = Dialog; $said = Say $d; Push $d 2; Check 'without a server it says where commands go' ($said -match 'Open one first') $said
Check 'passwords are not' ($text -notmatch 'right-Pass1' -and [IO.File]::ReadAllText("$fx\fn-state.ini") -notmatch 'right-Pass1') 'found in a file'

# The end, and the next start
Type-Path 'ssh://fntest/etc'
$count = @(Mine).Count; Quit; $saved = @([IO.File]::ReadAllLines("$fx\fn-state.ini") -match 'columns'); Check 'the usual width is saved' ($saved.Count -gt 0 -and "$saved" -match "\b$back\b" -and "$saved" -notmatch "\b$wide\b") "usual $back, wide ${wide}: $saved"
Check 'the program ends' ($p.HasExited -and $p.ExitCode -eq 0) "exit=$($p.ExitCode)"
Check 'and its connections with it' ($count -gt 0 -and (WaitFor { @(Mine).Count -eq 0 })) "were $count, are $(@(Mine).Count)"
Launch @(); [void](WaitFor { (Count) -gt 40 } 10000)
Check 'the next start shows the server again' ((Path) -eq 'ssh://fntest/etc' -and (Count) -gt 40) "$(Path) rows=$(Count)"
Quit

# Another fingerprint than before: some other key is known for the server
$other = ([IO.File]::ReadAllText("$fx\plain.pub") -split ' ')[1]
[IO.File]::WriteAllText("$ssh\known_hosts", "[$at]:$port ssh-ed25519 $other`n")
Launch @(); $d = Titled 'Ferrum Navigator' 10000; Picture 'changed'; $said = Say $d
Check 'another fingerprint opens a window that says what to do' ($said -match 'another fingerprint' -and $said -match 'known_hosts') $said
[void][W]::PostMessage($d, 0x111, [IntPtr]2, 0); [void](WaitFor { [W]::Text($statusL) -match 'fingerprint' }); Start-Sleep -Milliseconds 1500; $status = [W]::Text($statusL)
Check 'then the panel says it, too, and there is one window only' ($status -match 'another fingerprint than before, so there is no connection' -and [W]::FindWindow('#32770', 'Ferrum Navigator') -eq [IntPtr]::Zero) $status
Chord @(0x11) 0x52; $d = Dialog; Check 'Ctrl+R tries again, and warns again' ((Say $d) -match 'another fingerprint') (Say $d)
[void][W]::PostMessage($d, 0x111, [IntPtr]2, 0); Start-Sleep -Milliseconds 700
Drives F; $d = Dialog; $said = Say $d; [void][W]::PostMessage($d, 0x111, [IntPtr]2, 0); Start-Sleep -Milliseconds 1500
Check 'so does the drive menu, once' ($said -match 'another fingerprint' -and [W]::FindWindow('#32770', 'Ferrum Navigator') -eq [IntPtr]::Zero) $said
Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally {
  if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }
  [IO.Directory]::Delete($ssh, $true); if ($had) { [IO.Directory]::Move($aside, $ssh) }
}
[IO.Directory]::Delete($fx, $true)
"failures: $failures"
exit $failures
