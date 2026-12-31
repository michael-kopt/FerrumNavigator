# Containers: the window, folders, copying, renaming, deleting, the editor, the
# terminal, and what is said when there is none; then the same on a server
# without SFTP. docker\stand-in.rs plays
# Docker; run-vm.ps1 -Names docker brings it.
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
$stand = "${TestRoot}docker"
if (-not [IO.File]::Exists("$stand\docker.exe")) { 'SKIP only with the stand-in for Docker, from run-vm.ps1'; exit 0 }
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
Add-Type 'using System;using System.Runtime.InteropServices;public static class M{[DllImport("user32.dll")]public static extern IntPtr SendMessageW(IntPtr h,uint m,IntPtr w,IntPtr l);[DllImport("user32.dll")]public static extern uint GetMenuItemID(IntPtr m,int p);[DllImport("user32.dll")]public static extern bool IsWindowEnabled(IntPtr h);[DllImport("user32.dll")]public static extern uint GetMenuState(IntPtr m,uint p,uint f);}'
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'docker-fixture'; $out = Join-Path $TestRoot 'out'; $there = "$stand\box\work"
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
foreach ($d in "$fx\left\tree\empty", "$fx\right", "$fx\temp") { [void][IO.Directory]::CreateDirectory($d) }
$env:FERRUM_SETTINGS = "$fx\fn.ini"; $env:TEMP = "$fx\temp"; $env:TMP = $env:TEMP; $env:PATH = "$stand;$env:PATH"
# server-vm.ps1 lets in who has this key. The .ssh folder is put back at the end.
$keys = Join-Path $Root 'server-fixture'; [void][IO.Directory]::CreateDirectory($keys); foreach ($f in 'plain', 'plain.pub') { [IO.File]::Delete("$keys\$f") }
& "$env:SystemRoot\System32\OpenSSH\ssh-keygen.exe" -q -t ed25519 -N '' -f "$keys\plain"
icacls "$keys\plain" /inheritance:r /grant:r "$([Security.Principal.WindowsIdentity]::GetCurrent().Name):F" | Out-Null
$ssh = Join-Path $env:USERPROFILE '.ssh'; $aside = "$TestRoot\ssh-before-docker"; $had = [IO.Directory]::Exists($ssh)
if ($had) { [IO.Directory]::Move($ssh, $aside) }
[IO.File]::WriteAllText("$fx\fn.ini", "version=1`ntheme=dark`neditor=cmd.exe /c copy %1 `"$fx\opened.copy`"`nserver=Nas | 127.0.0.1 | fnserver | 22024 | $keys\plain`nend`n"); [IO.File]::WriteAllText("$fx\left\tree\one.txt", 'first')
$bytes = [byte[]]::new(20MB); [Random]::new(7).NextBytes($bytes); [IO.File]::WriteAllBytes("$fx\left\big.bin", $bytes)
foreach ($f in 'off.txt', 'stopped.txt') { [IO.File]::Delete("$stand\$f") }
function Path { [W]::Text($pathL) }
function Names { @(0..((Count) - 1) | ForEach-Object { [F]::Item($listL, $_, 0) }) }
function Say($d) { [W]::Text([W]::GetDlgItem($d, 0xFFFF)) }
function Push($d, [int]$id) { [void][W]::PostMessage([W]::GetDlgItem($d, $id), 0x00F5, 0, 0); Start-Sleep -Milliseconds 300 }
function Picture($name) { Start-Sleep -Milliseconds 300; $s = [Windows.Forms.Screen]::PrimaryScreen.Bounds; $b = [Drawing.Bitmap]::new($s.Width, $s.Height); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen(0, 0, 0, 0, $b.Size); $g.Dispose(); $b.Save("$out\docker-$name.png"); $b.Dispose() }
function Type-Path([string]$to) { Chord @(0x11) 0x4C; $edit = [W]::Focus($main); [void][W]::SetText($edit, 0x0C, [IntPtr]::Zero, $to); Chord @() 0x0D; Start-Sleep -Milliseconds 400; Wait }
function Titled([string]$title, [int]$ms = 8000) { $script:found = [IntPtr]::Zero; [void](WaitFor { $h = [W]::FindWindow('#32770', $title); if ($h -ne [IntPtr]::Zero -and (Visible $h)) { $script:found = $h }; $script:found -ne [IntPtr]::Zero } $ms); $script:found }
function To([string]$text) { [void][W]::SetText((C 101), 0x0C, [IntPtr]::Zero, $text) }
# The Unix programs may have the file open just then.
function Read-Text($f) { try { [IO.File]::ReadAllText($f) } catch { } }
function Hash($f) { if ([IO.File]::Exists($f)) { (Get-FileHash $f).Hash } }
function Remote([int]$row) { $menu = [W]::GetSubMenu([W]::GetMenu($main), 3); [void][W]::PostMessage($main, 0x111, [IntPtr][M]::GetMenuItemID($menu, $row), [IntPtr]0) }
function Menu([int[]]$keys) { if ([W]::FindWindow('#32768', $null) -eq [IntPtr]::Zero) { throw 'no menu open: input not sent' }; foreach ($k in $keys) { [W]::keybd_event($k, 0, 0, [UIntPtr]::Zero); [W]::keybd_event($k, 0, 2, [UIntPtr]::Zero); Start-Sleep -Milliseconds 80 } }
function Menu-Texts { $script:open = [IntPtr]::Zero; [void](WaitFor { $script:open = [W]::FindWindow('#32768', $null); $script:open -ne [IntPtr]::Zero -and (Visible $script:open) }); $m = [W]::SendMessage($script:open, 0x1E1, 0, 0); @(0..([W]::GetMenuItemCount($m) - 1) | ForEach-Object { ([W]::MenuText($m, $_) -split "`t")[0] }) -join '|' }
function Rect($h) { $r = New-Object F+RECT; [void][F]::GetWindowRect($h, [ref]$r); $r }
function Space { [W]::Text((Ctl 8 0)) }
function Places($d) { $l = [W]::GetDlgItem($d, 101); @(0..([int][W]::SendMessage($l, 0x18B, 0, 0) - 1) | ForEach-Object { $b = [Text.StringBuilder]::new(256); [void][W]::SendText($l, 0x189, [IntPtr]$_, $b); $b.ToString() }) -join '|' }
function Note { [W]::Text([W]::GetDlgItem($d, 103)) }
function Rows { [int][W]::SendMessage([W]::GetDlgItem($d, 101), 0x18B, 0, 0) }
function Close-It($w) { [void][W]::PostMessage($w, 0x111, [IntPtr]2, 0); [void](WaitFor { -not (Visible $w) }) }
$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx\left`"", "`"$fx\right`"")
[void](WaitFor { (Space) -match 'free' }); $high = (Rect (Ctl 8 0)).B - (Rect (Ctl 8 0)).T; $listTop = (Rect $listL).T
Check 'a folder here has no button to disconnect' (-not [W]::IsWindowVisible((Ctl 10 0))) 'visible'
Remote 3; $q = Dialog; $said = Say $q; Close-It $q; Check 'and there is nothing to disconnect' ($said -match 'no connection') $said

# The window
Chord @(0x11) 0x44; $d = Titled 'Docker containers on this computer'; [void](WaitFor { (Rows) -eq 2 }); Picture 'window'
Check 'the window lists what runs' ((Rows) -eq 2 -and (Note) -match 'lost when it is made anew') "$(Rows) $(Note)"
Push $d 1; $q = Dialog; $said = Say $q; Picture 'bare'; Close-It $q
Check 'one without a shell says so' ($said -match 'bare has no shell') $said
Remote 2; $d = Titled 'Docker containers on this computer'; [void](WaitFor { (Rows) -eq 2 }); [void][W]::SendMessage([W]::GetDlgItem($d, 101), 0x186, 1, 0); Push $d 1
[void](WaitFor { (Path) -like 'docker:*' } 10000); Wait; Picture 'panel'
Check 'Open shows the folder where its programs start' ((Path) -eq 'docker://web/work' -and "$(Names)" -match 'index') "$(Path): $(Names)"

# Files
$home2 = 'docker://web/work'
Goto 'sub'; Key @(0x0D); Start-Sleep -Milliseconds 400; Wait; Check 'Enter opens a folder' ((Path) -eq "$home2/sub" -and "$(Names)" -match 'deep') (Path)
Type-Path '/etc'; Check 'a typed path is one in the container' ((Path) -eq 'docker://web/etc') (Path)
Type-Path $home2; Open 'sub' 0x74; Click 1; [void](Closed); Check 'a folder comes over' (WaitFor { (Read-Text "$fx\right\sub\deep.txt") -eq 'deep' }) 'missing'
Type-Path "$fx\left"; Open 'tree' 0x74; To "$home2/"; Click 1; [void](Closed)
Check 'a folder goes there' (WaitFor { (Read-Text "$there\tree\one.txt") -eq 'first' -and [IO.Directory]::Exists("$there\tree\empty") }) "$(Get-ChildItem $there -Recurse -Name)"
[IO.File]::WriteAllText("$fx\left\tree\one.txt", 'second'); Open 'tree' 0x74; To "$home2/"; Click 1; [void](WaitFor { Shown 104 }); Check 'what is there already is asked about' (Shown 104) 'no question'
Click 110; Start-Sleep -Milliseconds 200; if (Shown 104) { Click 1 }; [void](Closed)
Check 'and replaced' (WaitFor { (Read-Text "$there\tree\one.txt") -eq 'second' }) (Read-Text "$there\tree\one.txt")
Open 'big' 0x74; To "$home2/"; Click 1; [void](WaitFor { (Win) -eq [IntPtr]::Zero } 60000); Check 'a large file arrives whole' ((Hash "$there\big.bin") -eq (Hash "$fx\left\big.bin")) 'differs'
Check 'with nothing left over' (@(Get-ChildItem $there -Recurse -Force | Where-Object Name -match '~fn').Count -eq 0) "$(Get-ChildItem $there -Recurse -Name)"
Type-Path $home2; Open 'tree' 0x75; To "$home2/sub/"; Click 1; [void](Closed)
Check 'F6 moves within the container' (WaitFor { [IO.File]::Exists("$there\sub\tree\one.txt") -and -not [IO.Directory]::Exists("$there\tree") }) "$(Get-ChildItem $there -Recurse -Name)"
Chord @() 0x76; $d = Titled 'New folder'; [void][W]::SetText([W]::GetDlgItem($d, 101), 0x0C, [IntPtr]::Zero, 'made'); Push $d 1; Check 'F7 makes a folder' (WaitFor { [IO.Directory]::Exists("$there\made") }) 'missing'; Wait
[IO.File]::WriteAllText("$there\made\x.txt", 'x')
Goto 'index'; Chord @(0x10) 0x75; [void][W]::SetText((Ctl 4 0), 0x0C, [IntPtr]::Zero, 'edit.txt'); Chord @() 0x0D; Wait
Check 'Shift+F6 renames' ((WaitFor { (Read-Text "$there\edit.txt") -eq 'hello' }) -and (WaitFor { @(Names) -contains 'edit' })) "$(Names)"
Goto 'made'; Chord @() 0x77; $q = Dialog; $said = Say $q; Picture 'delete'; Push $q 6
Check 'F8 deletes a folder for good, and names the container' ((WaitFor { -not [IO.Directory]::Exists("$there\made") }) -and $said -match 'container web.*cannot be undone') $said
function Ed { [V]::FindWindowW('FerrumEditor', [IntPtr]::Zero) }
Goto 'edit'; Chord @() 0x73; [void](WaitFor { (Ed) -ne [IntPtr]::Zero } 8000); [void][M]::SendMessageW((Ed), 0x102, [IntPtr]120, [IntPtr]1); [void][W]::PostMessage((Ed), 0x111, [IntPtr]100, 0)
Check 'F4 saves in the container' (WaitFor { (Read-Text "$there\edit.txt") -eq 'xhello' } 10000) (Read-Text "$there\edit.txt")
Check 'with nothing left beside it' (WaitFor { @(Get-ChildItem $there -Force | Where-Object Name -match '\.new\d').Count -eq 0 }) "$(Get-ChildItem $there -Name)"
[void][W]::PostMessage((Ed), 0x10, 0, 0); [void](WaitFor { (Ed) -eq [IntPtr]::Zero })

# The menu, a new file, and the properties
Goto 'edit'; Chord @() 0x5D; $texts = Menu-Texts; Picture 'menu'
Check 'the menu is our own' ($texts -eq 'View|Edit|Rename|Delete||New folder|New file||Copy server path|Properties') $texts
Menu 0x26, 0x26, 0x0D; Start-Sleep -Milliseconds 400; Check 'Copy server path gives the path there' ("$(Get-Clipboard)" -eq '/work/edit.txt') "$(Get-Clipboard)"
Chord @(0x10) 0x73; $q = Titled 'New file'; [void][W]::SetText([W]::GetDlgItem($q, 101), 0x0C, [IntPtr]::Zero, 'fresh.txt'); Picture 'new-file'; Push $q 1
Check 'Shift+F4 makes an empty file, with the cursor on it' ((WaitFor { [IO.File]::Exists("$there\fresh.txt") -and [F]::Item($listL, (Focused), 0) -like 'fresh*' }) -and [IO.FileInfo]::new("$there\fresh.txt").Length -eq 0) "$(Names) / $([F]::Item($listL, (Focused), 0))"
Goto 'edit'; Chord @(0x10) 0x73; $q = Titled 'New file'; [void][W]::SetText([W]::GetDlgItem($q, 101), 0x0C, [IntPtr]::Zero, 'edit.txt'); Push $q 1; $w = Titled 'Ferrum Navigator'; $said = Say $w; Close-It $w; Close-It $q
Check 'but not over one that is there' ($said -match 'edit\.txt' -and (Read-Text "$there\edit.txt") -eq 'xhello') $said
Wait; Goto 'edit'; Chord @(0x12) 0x0D; $q = Titled 'Properties'; Start-Sleep -Milliseconds 700; Picture 'properties'
Check 'Alt+Enter shows the properties' ([W]::Text([W]::GetDlgItem($q, 101)) -match '^[0-7]{4}$' -and [W]::Text([W]::GetDlgItem($q, 103)) -ne '' -and [W]::Text([W]::GetDlgItem($q, 104)) -ne '') "$([W]::Text([W]::GetDlgItem($q, 101))) $([W]::Text([W]::GetDlgItem($q, 103))) $([W]::Text([W]::GetDlgItem($q, 104)))"
[void][W]::SetText([W]::GetDlgItem($q, 103), 0x0C, [IntPtr]::Zero, 'nobody-of-that-name'); Push $q 1; $w = Titled 'Ferrum Navigator'; $said = Say $w; Close-It $w; Close-It $q
Check 'a user that is not there is refused' ($said -match 'nobody-of-that-name' -and $said -match 'number') $said
Type-Path "$fx\left"; Goto 'big'; Chord @(0x12) 0x0D; $q = Titled 'big.bin Properties'; Check 'here it is the window of Windows' ($q -ne [IntPtr]::Zero) 'not shown'; [void][W]::PostMessage($q, 0x10, 0, 0); [void](WaitFor { -not (Visible $q) })
Chord @(0x10) 0x73; $q = Titled 'New file'; [void][W]::SetText([W]::GetDlgItem($q, 101), 0x0C, [IntPtr]::Zero, 'here.txt'); Push $q 1; Check 'New file works here, too' (WaitFor { [IO.File]::Exists("$fx\left\here.txt") }) 'missing'

# Leaving
Chord @(0x12) 0x70; $texts = Menu-Texts; Picture 'drives'; Check 'the drive list has it at its end' ($texts -match '\|\|[^|]*web[^|]*$') $texts
Menu 0x26, 0x0D; [void](WaitFor { (Path) -like 'docker:*' } 10000); Wait; Check 'and goes back to its last folder' ((Path) -eq $home2) (Path)
$text = Rect (Ctl 8 0); $button = Rect (Ctl 10 0); Check 'the button to disconnect is beside the free space' ([W]::IsWindowVisible((Ctl 10 0)) -and $button.L -ge $text.R -and $button.L -lt $text.R + 30 -and [W]::Text((Ctl 10 0)) -eq 'Disconnect') "$($text.R) $($button.L)"
Check 'and the line is not higher' (($button.B - $button.T) -eq $high -and (Rect $listL).T -eq $listTop) "$($button.B - $button.T) $high, $((Rect $listL).T) $listTop"
[void][W]::PostMessage((Ctl 10 0), 0xF5, 0, 0); [void](WaitFor { (Path) -notlike 'docker:*' }); Wait
Check 'it goes to a folder here, without a question' ((Path) -notmatch '://' -and -not [W]::IsWindowVisible((Ctl 10 0)) -and [W]::Focus($main) -eq $listL) (Path)
Check 'and ends the shells' (WaitFor { @(Get-Process docker, sh -ErrorAction Ignore).Count -eq 0 }) "$(Get-Process docker, sh -ErrorAction Ignore)"
# A tab locked to a folder here, but free to leave it
Type-Path "$fx\left"; [void][W]::PostMessage($main, 0x111, [IntPtr]3046, [IntPtr]0); Start-Sleep -Milliseconds 300; Type-Path "$fx\right"; Type-Path $home2; [void](WaitFor { (Path) -eq $home2 })
[void][W]::PostMessage((Ctl 10 0), 0xF5, 0, 0); [void](WaitFor { (Path) -notlike 'docker:*' }); Wait; Check 'a locked tab goes back to its folder' ((Path) -eq "$fx\left") (Path); Picture 'locked'
[void][W]::PostMessage($main, 0x111, [IntPtr]3046, [IntPtr]0); Start-Sleep -Milliseconds 300
Type-Path $home2; [void](WaitFor { (Path) -eq $home2 })
Remote 4; $d = Titled 'Send command'; [void][W]::SetText([W]::GetDlgItem($d, 101), 0x0C, [IntPtr]::Zero, 'pwd; ls'); Push $d 1; [void](WaitFor { [W]::Text([W]::GetDlgItem($d, 103)) -match 'Done|Ended|Not' } 15000); Picture 'command'
$said = [W]::Text([W]::GetDlgItem($d, 102)); Check 'Send command runs in the container' ($said -match '^/work\s' -and $said -match 'edit\.txt') $said; Close-It $d; Wait
Chord @(0x11) 0x50; $line = $null; [void](WaitFor { $script:line = @(Get-CimInstance Win32_Process -Filter "Name='docker.exe'" | Where-Object CommandLine -match ' -it ')[0]; $null -ne $script:line } 8000)
Check 'Ctrl+P opens a terminal there' ($line.CommandLine -match 'exec -it -w /work web sh -c') $line.CommandLine
if ($line) { Stop-Process -Id $line.ProcessId -ErrorAction Ignore }; Start-Sleep -Milliseconds 700

# The end, the next start, and what can be wrong
Quit; Check 'the program ends, and its shells with it' ($p.ExitCode -eq 0 -and (WaitFor { @(Get-Process docker, sh -ErrorAction Ignore).Count -eq 0 })) "exit=$($p.ExitCode) $(Get-Process docker, sh -ErrorAction Ignore)"
Launch @(); [void](WaitFor { @(Names) -contains 'edit' } 10000); Check 'the next start shows the container again' ((Path) -eq $home2 -and @(Names) -contains 'edit') "$(Path): $(Names)"
Get-Process docker, sh -ErrorAction Ignore | Stop-Process -Force -ErrorAction Ignore; Start-Sleep -Milliseconds 300
Chord @(0x11) 0x52; Start-Sleep -Milliseconds 700; Wait; Check 'after a restart of the container it goes on' (@(Names) -contains 'edit' -and [W]::Text($statusL) -notmatch 'Cannot') "$([W]::Text($statusL))"
[IO.File]::WriteAllText("$stand\stopped.txt", ''); Get-Process docker, sh -ErrorAction Ignore | Stop-Process -Force -ErrorAction Ignore; Start-Sleep -Milliseconds 300
Chord @(0x11) 0x52; [void](WaitFor { [W]::Text($statusL) -match 'stopped' }); Check 'one that was stopped says so' ([W]::Text($statusL) -match 'web is stopped') ([W]::Text($statusL))
[IO.File]::WriteAllText("$stand\off.txt", ''); Remote 2; $d = Titled 'Docker containers on this computer'; [void](WaitFor { (Note) -match 'Start' }); Picture 'off'
Check 'without Docker it says what to do' ((Note) -match 'Start Docker Desktop' -and -not [M]::IsWindowEnabled([W]::GetDlgItem($d, 1))) (Note)
[IO.File]::Delete("$stand\off.txt"); Push $d 102; Check 'and Refresh asks again' (WaitFor { (Rows) -eq 2 }) (Note); Close-It $d

# A server without SFTP, and its containers
$ErrorActionPreference = 'Continue'; foreach ($f in 'off.txt', 'stopped.txt') { [IO.File]::Delete("$stand\$f") }; $ErrorActionPreference = 'Stop'
if (-not [IO.File]::Exists("${TestRoot}server-in-vm.txt")) { throw 'no server: only in the virtual machine' }
Type-Path "$fx\left"
Chord @(0x11) 0x46; $d = Titled 'Connections'; Push $d 106; $q = Dialog; if ((Say $q) -match 'not known') { Push $q 6; $q = [IntPtr]::Zero; [void](WaitFor { $h = Dialog; if ($h -ne [IntPtr]::Zero -and (Say $h) -notmatch 'not known') { $script:q = $h }; $script:q -ne [IntPtr]::Zero } 15000) }
$said = Say $q; Picture 'server'; Close-It $q
Check 'a server without SFTP is reached through its shell' ($said -match 'connection to Nas works' -and $said -match 'through its shell') $said
Push $d 104; [void](WaitFor { (Path) -like 'ssh:*' } 15000); Wait
Check 'and shows its files' ((Path) -eq 'ssh://Nas/work' -and @(Names) -contains 'edit') "$(Path): $(Names)"
[IO.File]::WriteAllText("$fx\left\tree\one.txt", 'third'); Type-Path "$fx\left"; Open 'tree' 0x74; To 'ssh://Nas/work/'; Click 1; [void](Closed)
Check 'a folder goes there, too' (WaitFor { (Read-Text "$there\tree\one.txt") -eq 'third' }) "$(Get-ChildItem $there -Recurse -Name)"
# From server to server, and within one
Type-Path 'ssh://Nas/work'; Open 'tree' 0x74; Check 'F5 offers a folder here' ([W]::Text((C 101)) -eq "$fx\right\") ([W]::Text((C 101)))
To 'ssh://Nas/work/sub/near/'; Click 1; [void](Closed); Check 'F5 copies within the server' (WaitFor { (Read-Text "$there\sub\near\tree\one.txt") -eq 'third' }) "$(Get-ChildItem $there -Recurse -Name)"
foreach ($way in @('ssh://Nas/work/sub/near/', 'on the server'), @('docker://web/work/sub/again/', 'through this computer')) {
    Open 'big' 0x74; To $way[0]; Click 1; $says = WaitFor { [W]::Text((C 121)) -match $way[1] } 15000; Picture ($way[1] -replace ' ', '-'); [void](WaitFor { (Win) -eq [IntPtr]::Zero } 60000)
    $copy = "$there\sub\$($way[0].Split('/')[-2])\big.bin"; Check "a large file goes $($way[1])" ($says -and (Hash $copy) -eq (Hash "$there\big.bin")) "said: $says, $([IO.File]::Exists($copy))"
}
Open 'tree' 0x74; To 'docker://web/work/sub/again/'; Click 1; [void](Closed); Check 'and to a container here' (WaitFor { (Read-Text "$there\sub\again\tree\one.txt") -eq 'third' }) "$(Get-ChildItem $there -Recurse -Name)"
Type-Path 'ssh://Nas/work/sub/near'; Open 'tree' 0x75; To 'docker://web/work/sub/moved/'; Click 1; [void](Closed)
Check 'F6 moves it there' (WaitFor { (Read-Text "$there\sub\moved\tree\one.txt") -eq 'third' -and -not [IO.Directory]::Exists("$there\sub\near\tree") }) "$(Get-ChildItem $there -Recurse -Name)"
foreach ($d in 'near', 'again', 'moved') { [IO.Directory]::Delete("$there\sub\$d", $true) }
Type-Path 'ssh://Nas/work'; Goto 'tree'; Chord @() 0x77; $q = Dialog; $said = Say $q; Push $q 6
Check 'and is deleted there' ((WaitFor { -not [IO.Directory]::Exists("$there\tree") }) -and $said -match 'server') $said
Wait; Remote 2; $d = Titled 'Docker containers on Nas'; [void](WaitFor { (Rows) -eq 2 } 15000); Picture 'far'
Check 'Containers lists those of the server' ((Rows) -eq 2 -and (Note) -match 'lost when') "$(Rows) $(Note)"
[void][W]::SendMessage([W]::GetDlgItem($d, 101), 0x186, 1, 0); Push $d 1; $far = 'docker://web@Nas/work'
[void](WaitFor { (Path) -like 'docker:*' } 15000); Wait; Picture 'far-panel'
Check 'and Open shows one' ((Path) -eq $far -and @(Names) -contains 'edit') "$(Path): $(Names)"
[IO.File]::Delete("$there\big.bin"); Type-Path "$fx\left"; Open 'big' 0x74; To "$far/"; Click 1; [void](WaitFor { (Win) -eq [IntPtr]::Zero } 60000)
Check 'a large file arrives whole there' ((Hash "$there\big.bin") -eq (Hash "$fx\left\big.bin")) 'differs'
Type-Path $far; Goto 'big'; Chord @() 0x77; $q = Dialog; $said = Say $q; Push $q 6
Check 'the question names both' ((WaitFor { -not [IO.File]::Exists("$there\big.bin") }) -and $said -match 'container web@Nas') $said
Wait; Remote 2; $d = Titled 'Docker containers on Nas'; Check 'from there it lists the same ones' (WaitFor { (Rows) -eq 2 } 15000) (Note); Close-It $d
Chord @(0x11) 0x50; $line = $null; [void](WaitFor { $script:line = @(Get-CimInstance Win32_Process -Filter "Name='ssh.exe' AND ParentProcessId=$($p.Id)" | Where-Object CommandLine -match ' -t ')[0]; $null -ne $script:line } 8000)
Check 'Ctrl+P opens a terminal in it' ($line.CommandLine -match 'docker exec -it -w .*/work.* web sh -c') $line.CommandLine
if ($line) { Stop-Process -Id $line.ProcessId -ErrorAction Ignore }; Start-Sleep -Milliseconds 700

# Several to leave
Remote 3; $d = Titled 'Disconnect'; Picture 'disconnect'; $said = Places $d; Check 'the window lists what is connected' ($said -match 'Nas.*SSH' -and $said -cmatch 'web@Nas.*Container') $said
$l = [W]::GetDlgItem($d, 101); [void][W]::SendMessage($l, 0x185, 0, -1); [void][W]::SendMessage($l, 0x185, 1, 0); Push $d 1; [void](WaitFor { (Path) -notlike 'docker:*' }); Wait
Check 'with a server its containers go' ((Path) -notmatch '://' -and (WaitFor { @(Get-CimInstance Win32_Process -Filter "Name='ssh.exe' AND ParentProcessId=$($p.Id)").Count -eq 0 })) (Path)
Type-Path $far; [void](WaitFor { (Path) -eq $far } 15000); Wait

# As root
function Ticked { $menu = [W]::GetSubMenu([W]::GetMenu($main), 3); [void][W]::SendMessage($main, 0x117, $menu, [IntPtr]3); ([M]::GetMenuState($menu, 6, 0x400) -band 8) -ne 0 }
Type-Path "$fx\left"; Remote 6; $q = Dialog; $said = Say $q; Close-It $q; Check 'Work as root needs a server' ($said -match 'Open one first') $said
Type-Path 'ssh://Nas/work'; Check 'usually nobody is root' (-not (Ticked) -and (Space) -notmatch 'ROOT') (Space)
Remote 6; $w = Titled 'Sign in' 15000; Picture 'sudo'; [void][W]::SetText([W]::GetDlgItem($w, 101), 0x0C, [IntPtr]::Zero, 'wrong'); Push $w 1; [void](WaitFor { -not (Visible $w) })
$w = Titled 'Sign in' 15000; Check 'a wrong password is asked for again' ($w -ne [IntPtr]::Zero -and (Path) -eq 'ssh://Nas/work') (Path)
[void][W]::SetText([W]::GetDlgItem($w, 101), 0x0C, [IntPtr]::Zero, 'right-Root1'); Push $w 1; [void](WaitFor { (Path) -like 'ssh-root:*' } 15000); Wait; Picture 'root'
Check 'the same folder opens as root' ((Path) -eq 'ssh-root://Nas/work' -and @(Names) -contains 'edit') "$(Path): $(Names)"
Check 'and the panel says so' ((Space) -match '^AS ROOT' -and (Ticked)) "$(Space) $(Ticked)"
Remote 4; $d = Titled 'Send command'; [void][W]::SetText([W]::GetDlgItem($d, 101), 0x0C, [IntPtr]::Zero, 'echo root=$FN_ROOT; cat; pwd'); Push $d 1; [void](WaitFor { [W]::Text([W]::GetDlgItem($d, 103)) -match 'Done|Ended|Not' } 15000)
$said = [W]::Text([W]::GetDlgItem($d, 102)); Check 'commands run as root, and do not get the password' ($said -match 'root=1\s+/work' -and $said -notmatch 'right-Root1') $said; Close-It $d; Wait
Goto 'edit'; Chord @() 0x77; $q = Dialog; $said = Say $q; Picture 'root-ask'; Close-It $q; Check 'questions say so, too' ($said -match 'server Nas as root\?') $said
Goto 'edit'; Chord @(0x12) 0x72; [void](WaitFor { [IO.File]::Exists("$fx\opened.copy") } 8000); $copy = @(Get-ChildItem "$fx\temp" -Recurse -Filter 'edit.txt')[0].FullName
foreach ($word in 'once', 'twice') {
  Start-Sleep -Milliseconds 700; [IO.File]::WriteAllText($copy, $word); $q = Titled 'Ferrum Navigator' 15000; $said = Say $q
  Check "saving in another program asks, $word" ($said -match 'to the server as root\?' -and $said -notmatch 'Always') $said
  Push $q 6; Check "and uploads, $word" (WaitFor { (Read-Text "$there\edit.txt") -eq $word } 10000) (Read-Text "$there\edit.txt")
}
Remote 6; [void](WaitFor { (Path) -like 'ssh:*' } 15000); Wait; Check 'the same command goes back' ((Path) -eq 'ssh://Nas/work' -and -not (Ticked)) (Path)
[IO.File]::WriteAllText("$stand\denied.txt", ''); [IO.File]::WriteAllText("$stand\asked.txt", '')
Remote 2; $d = Titled 'Docker containers on Nas'; $q = Titled 'Ferrum Navigator' 15000; $said = Say $q; Check 'where only root may use Docker it offers that' ($said -match 'does not let this user in' -and $said -match 'as root') $said
Push $q 6; Check 'and then lists them' ((WaitFor { (Rows) -eq 2 } 15000) -and (Note) -match 'asked as root') "$(Rows) $(Note)"
[void][W]::SendMessage([W]::GetDlgItem($d, 101), 0x186, 1, 0); Push $d 1; [void](WaitFor { (Path) -like 'docker:*' } 15000); Wait
Check 'one opens as its own user' ((Path) -eq $far -and (Read-Text "$stand\asked.txt") -notmatch '-u 0') "$(Path) $(Read-Text "$stand\asked.txt")"
Remote 6; [void](WaitFor { (Path) -like 'docker-root:*' } 15000); Wait; Picture 'root-far'
Check 'and as root when asked to' ((Path) -eq 'docker-root://web@Nas/work' -and (Read-Text "$stand\asked.txt") -match 'exec -i -u 0 ' -and (Space) -match '^AS ROOT') "$(Path) $(Space) $(Read-Text "$stand\asked.txt")"
[IO.File]::Delete("$stand\denied.txt")
Quit; Check 'the program ends' ($p.HasExited -and $p.ExitCode -eq 0) "exit=$($p.ExitCode)"
Launch @(); [void](WaitFor { @(Names) -contains 'edit' } 15000); Check 'the next start, not as root, signs in and shows it again' ((Path) -eq $far -and @(Names) -contains 'edit') "$(Path): $(Names) $([W]::Text($statusL))"
$saved = "$([IO.File]::ReadAllText("$fx\fn.ini"))$([IO.File]::ReadAllText("$fx\fn-state.ini"))"; Check 'the password for sudo is in no file' ($saved -notmatch 'right-Root1') 'found'
Quit; Check 'and ends' ($p.HasExited -and $p.ExitCode -eq 0) "exit=$($p.ExitCode)"
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally {
  if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }
  if ([IO.Directory]::Exists($ssh)) { [IO.Directory]::Delete($ssh, $true) }; if ($had) { [IO.Directory]::Move($aside, $ssh) }
}
Get-Process docker, sh -ErrorAction Ignore | Stop-Process -Force -ErrorAction Ignore; Start-Sleep -Milliseconds 700
[IO.Directory]::Delete($fx, $true); [IO.Directory]::Delete($stand, $true)
"failures: $failures"
exit $failures
