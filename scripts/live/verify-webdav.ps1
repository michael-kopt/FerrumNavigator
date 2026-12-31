# Servers with WebDAV: the connection window, certificate and password, copying,
# renaming, deleting, the editor. The server is dav-server.cs, on 127.0.0.1.
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
Add-Type -Path (Join-Path $PSScriptRoot 'dav-server.cs')
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'webdav-fixture'; $out = Join-Path $TestRoot 'out'; $there = "$fx\there\my files"
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
foreach ($d in "$fx\left\tree\empty", "$fx\right", "$there\sub", "$fx\temp") { [void][IO.Directory]::CreateDirectory($d) }
$ini = "$fx\fn.ini"; $env:FERRUM_SETTINGS = $ini; $env:TEMP = "$fx\temp"; $env:TMP = $env:TEMP
[IO.File]::WriteAllText($ini, "version=1`ntheme=dark`nend`n")
[IO.File]::WriteAllText("$there\note & more #1.txt", 'one'); [IO.File]::WriteAllText("$fx\left\tree\one.txt", 'first')
$bytes = [byte[]]::new(30MB); [Random]::new(7).NextBytes($bytes); [IO.File]::WriteAllBytes("$there\big.bin", $bytes)
$dav = [DavServer]::new("$fx\there", $true); $plain = [DavServer]::new("$fx\there", $false)
function Path { [W]::Text($pathL) }
function Names { @(0..((Count) - 1) | ForEach-Object { [F]::Item($listL, $_, 0) }) }
function Say($d) { [W]::Text([W]::GetDlgItem($d, 0xFFFF)) }
function Push($d, [int]$id) { [void][W]::PostMessage([W]::GetDlgItem($d, $id), 0x00F5, 0, 0); Start-Sleep -Milliseconds 300 }
function Picture($name) { Start-Sleep -Milliseconds 300; $s = [Windows.Forms.Screen]::PrimaryScreen.Bounds; $b = [Drawing.Bitmap]::new($s.Width, $s.Height); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen(0, 0, 0, 0, $b.Size); $g.Dispose(); $b.Save("$out\webdav-$name.png"); $b.Dispose() }
function Type-Path([string]$to) { Chord @(0x11) 0x4C; $edit = [W]::Focus($main); [void][W]::SetText($edit, 0x0C, [IntPtr]::Zero, $to); Chord @() 0x0D; Start-Sleep -Milliseconds 400; Wait }
function Titled([string]$title, [int]$ms = 8000) { $script:found = [IntPtr]::Zero; [void](WaitFor { $h = [W]::FindWindow('#32770', $title); if ($h -ne [IntPtr]::Zero -and (Visible $h)) { $script:found = $h }; $script:found -ne [IntPtr]::Zero } $ms); $script:found }
function Refused([int[]]$mods, [int]$key) { Chord $mods $key; $d = Dialog; $said = if ($d -ne [IntPtr]::Zero) { Say $d } else { '(nothing)' }; if ($d -ne [IntPtr]::Zero) { [void][W]::PostMessage($d, 0x111, [IntPtr]2, 0); [void](WaitFor { -not (Visible $d) }) }; $said }
function Password($w, [string]$word) { [void][W]::SetText([W]::GetDlgItem($w, 101), 0x0C, [IntPtr]::Zero, $word); Push $w 1 }
function Field([int]$id) { [W]::Text([W]::GetDlgItem($d, $id)) }
function Fill([int]$id, [string]$text) { [void][W]::SetText([W]::GetDlgItem($d, $id), 0x0C, [IntPtr]::Zero, $text) }
function Protocol([int]$row) { $c = [W]::GetDlgItem($d, 108); [void][W]::SendMessage($c, 0x14E, $row, 0); [void][W]::PostMessage($d, 0x111, [IntPtr](108 + 0x10000), $c); Start-Sleep -Milliseconds 300 }
function To([string]$text) { [void][W]::SetText((C 101), 0x0C, [IntPtr]::Zero, $text) }
function Hash($f) { if ([IO.File]::Exists($f)) { (Get-FileHash $f).Hash } }
Add-Type 'using System;using System.Runtime.InteropServices;public static class M{[DllImport("user32.dll")]public static extern IntPtr SendMessageW(IntPtr h,uint m,IntPtr w,IntPtr l);[DllImport("user32.dll")]public static extern bool IsWindowEnabled(IntPtr h);[DllImport("user32.dll")]public static extern uint GetMenuItemID(IntPtr m,int p);}'
$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx\left`"", "`"$fx\right`"")

# The window
Chord @(0x11) 0x46; $d = Titled 'Connections'; Push $d 102
Check 'a private key belongs to SFTP' ([M]::IsWindowEnabled([W]::GetDlgItem($d, 114))) 'off'
Protocol 2; Check 'HTTP says that it is not safe' ((Field 107) -match 'Without encryption') (Field 107)
Protocol 1; Check 'and not to WebDAV' (-not [M]::IsWindowEnabled([W]::GetDlgItem($d, 114))) 'on'
Fill 110 'Files'; Fill 111 "https://ann@127.0.0.1:$($dav.Port)/my%20files/"; Push $d 106
$q = Titled 'Ferrum Navigator' 15000; $said = Say $q; Picture 'certificate'
Check 'an unknown certificate is shown' ($said -match 'Windows cannot check' -and ($said -replace '\s', ':').Contains($dav.Print)) $said
Check 'before anything is sent' ($dav.Asked.Count -eq 0) "$($dav.Asked)"
Push $q 7; [void](WaitFor { -not (Visible $q) }); Start-Sleep -Milliseconds 700
Check 'No ends the test' ((Field 106) -eq '&Test connection' -and $dav.Asked.Count -eq 0) "$(Field 106) $($dav.Asked)"
Check 'a whole address goes to its fields' ("$(Field 111)|$(Field 112)|$(Field 113)|$(Field 115)" -eq "127.0.0.1|ann|$($dav.Port)|/my files/") "$(Field 111)|$(Field 112)|$(Field 113)|$(Field 115)"
Push $d 106; $q = Titled 'Ferrum Navigator' 15000; Push $q 6
$w = Titled 'Sign in' 15000; Picture 'password'; Password $w 'wrong'; Start-Sleep -Milliseconds 700; $w = Titled 'Sign in' 10000
Check 'a wrong password is asked for again' ([W]::Text([W]::GetDlgItem($w, 103)) -match 'wrong') ([W]::Text([W]::GetDlgItem($w, 103)))
Password $w 'right'; $q = Titled 'Ferrum Navigator' 15000; $said = Say $q; Picture 'works'; Push $q 2; [void](WaitFor { -not (Visible $q) })
Check 'the test says that it works' ($said -match 'The connection to Files works') $said
Push $d 104; [void](WaitFor { (Path) -like 'dav://Files*' } 10000); Wait; Picture 'panel'
Check 'Connect asks nothing more and opens the first folder' ((Path) -eq 'dav://Files/my files' -and "$(Names)" -match 'note & more #1') "$(Path): $(Names)"
$remote = [IO.File]::ReadAllText("$fx\fn-remote.ini")
Check 'the connection is in fn-remote.ini' ($remote -match "(?m)^webdav=Files \| 127\.0\.0\.1 \| ann \| $($dav.Port) \| +\| /my files/\r?$" -and $remote -match '(?m)^certificate=127\.0\.0\.1:') $remote
Check 'and not in fn.ini' ([IO.File]::ReadAllText($ini) -notmatch 'webdav|127\.0')  'there, too'
Check 'the password is in none' (@(Get-ChildItem $fx -Filter '*.ini*' | Where-Object { [IO.File]::ReadAllText($_.FullName) -match 'right\b.*ann|ann.*\bright\b|QW5u|YW5uOnJpZ2h0' }).Count -eq 0) 'found'
Check 'the room is shown' (WaitFor { [W]::Text((Ctl 8 0)) -match 'free' }) ([W]::Text((Ctl 8 0)))

# Files
Open 'note' 0x74; To 'dav://Files/my files/sub/'; Click 1; [void](Closed)
Goto 'sub'; Key @(0x0D); Start-Sleep -Milliseconds 400; Wait; Check 'F5 copies within the server' (WaitFor { "$(Names)" -match 'note & more #1' }) "$(Names)"; Goto 'note'; Chord @() 0x77; $q = Dialog; Push $q 6; [void](WaitFor { "$(Names)" -notmatch 'note' }); Key @(0x08); Start-Sleep -Milliseconds 400; Wait
Goto 'sub'; Key @(0x0D); Start-Sleep -Milliseconds 400; Wait; Check 'Enter opens a folder' ((Path) -eq 'dav://Files/my files/sub') (Path); Key @(0x08); Start-Sleep -Milliseconds 400; Wait
$dav.CutAfter = 5000000; Open 'big' 0x74; Click 1; [void](WaitFor { (Win) -eq [IntPtr]::Zero } 60000)
Check 'a download goes on after the connection was lost' ((Hash "$fx\right\big.bin") -eq (Hash "$there\big.bin") -and $dav.CutAfter -eq -1) 'differs'
$home2 = 'dav://Files/my files'
Type-Path "$fx\left"; Open 'tree' 0x74; To "$home2/"; Click 1; [void](Closed)
Check 'a folder goes there' (WaitFor { (Read-Text "$there\tree\one.txt") -eq 'first' -and [IO.Directory]::Exists("$there\tree\empty") }) "$(Get-ChildItem $there -Recurse -Name)"
[IO.File]::WriteAllText("$fx\left\tree\one.txt", 'second'); Open 'tree' 0x74; To "$home2/"; Click 1; [void](WaitFor { Shown 104 })
Check 'what is there already is asked about' (Shown 104) 'no question'
Click 110; Start-Sleep -Milliseconds 200; if (Shown 104) { Click 1 }; [void](Closed)
Check 'and replaced' (WaitFor { (Read-Text "$there\tree\one.txt") -eq 'second' }) (Read-Text "$there\tree\one.txt")
Check 'with nothing left over' (@(Get-ChildItem $there -Recurse -Force | Where-Object Name -match '~fn|incoming').Count -eq 0) "$(Get-ChildItem $there -Recurse -Name)"
Type-Path $home2; Open 'tree' 0x75; To "$home2/sub/"; Click 1; [void](Closed)
Check 'F6 moves within the server' (WaitFor { [IO.File]::Exists("$there\sub\tree\one.txt") -and -not [IO.Directory]::Exists("$there\tree") }) "$(Get-ChildItem $there -Recurse -Name)"
Chord @() 0x76; $d = Titled 'New folder'; Fill 101 'made'; Push $d 1; Check 'F7 makes a folder' (WaitFor { [IO.Directory]::Exists("$there\made") }) 'missing'; Wait
[IO.File]::WriteAllText("$there\made\x.txt", 'x')
Goto 'note'; Chord @(0x10) 0x75; [void][W]::SetText((Ctl 4 0), 0x0C, [IntPtr]::Zero, 'edit.txt'); Chord @() 0x0D; Wait
Check 'Shift+F6 renames' ((WaitFor { (Read-Text "$there\edit.txt") -eq 'one' }) -and (WaitFor { @(Names) -contains 'edit' })) "$(Names)"
Goto 'made'; Chord @() 0x77; $q = Dialog; $said = Say $q; Push $q 6
Check 'F8 deletes a folder for good' ((WaitFor { -not [IO.Directory]::Exists("$there\made") }) -and $said -match 'cannot be undone') $said
function Ed { [V]::FindWindowW('FerrumEditor', [IntPtr]::Zero) }
Goto 'edit'; Chord @() 0x73; [void](WaitFor { (Ed) -ne [IntPtr]::Zero } 8000); [void][M]::SendMessageW((Ed), 0x102, [IntPtr]120, [IntPtr]1); [void][W]::PostMessage((Ed), 0x111, [IntPtr]100, 0)
Check 'F4 saves on the server' (WaitFor { (Read-Text "$there\edit.txt") -eq 'xone' } 10000) (Read-Text "$there\edit.txt")
Check 'with nothing left beside it' (WaitFor { @(Get-ChildItem $there -Force | Where-Object Name -match '\.new\d').Count -eq 0 }) "$(Get-ChildItem $there -Name)"
[void][W]::PostMessage((Ed), 0x10, 0, 0); [void](WaitFor { (Ed) -eq [IntPtr]::Zero })
$said = Refused @(0x12) 0x0D; Check 'properties are for SSH' ($said -match 'on servers with SSH') $said
$said = Refused @(0x11) 0x50; Check 'so is a terminal' ($said -match 'with SSH') $said
$remoteMenu = [W]::GetSubMenu([W]::GetMenu($main), 3); [void][W]::PostMessage($main, 0x111, [IntPtr][M]::GetMenuItemID($remoteMenu, 4), [IntPtr]0); $q = Dialog; $said = Say $q; Push $q 2; Check 'and are commands' ($said -match 'server with SSH') $said

# The next start; then another certificate at the same place would be asked about
Quit; Launch @(); $w = Titled 'Sign in' 10000; Password $w 'right'; [void](WaitFor { @(Names) -contains 'edit' } 10000)
Check 'the next start asks for the password only' ((Path) -eq $home2 -and @(Names) -contains 'edit') "$(Path): $(Names)"
Quit; [IO.File]::WriteAllText("$fx\fn-remote.ini", [regex]::Replace([IO.File]::ReadAllText("$fx\fn-remote.ini"), '(?m)^(certificate=.*\| ).*$', "`${1}$('0' * 64)"))
$dav.Asked.Clear(); Launch @(); $q = Titled 'Ferrum Navigator' 10000; $said = Say $q; Picture 'changed'
Check 'another certificate is a warning' ($said -match 'another certificate than the one you trusted' -and $dav.Asked.Count -eq 0) "$said $($dav.Asked)"
Push $q 7; Start-Sleep -Milliseconds 700; Check 'No reads nothing' ($dav.Asked.Count -eq 0) "$($dav.Asked)"

# Without encryption, and what is wrong
Chord @(0x11) 0x46; $d = Titled 'Connections'; Push $d 102; Fill 110 'Plain'; Fill 111 "http://ann@127.0.0.1:$($plain.Port)/none"; Push $d 106
$w = Titled 'Sign in' 15000; $said = [W]::Text([W]::GetDlgItem($w, 103)); Picture 'plain'; Password $w 'right'
$q = Titled 'Ferrum Navigator' 15000; $said = Say $q; Push $q 2; Check 'a folder that is not there says so' ($said -match 'not on the server') $said
[void](WaitFor { -not (Visible $q) }); Fill 115 '/'; Push $d 106; $w = Titled 'Sign in' 15000; Password $w 'right'; $q = Titled 'Ferrum Navigator' 15000; $said = Say $q; Push $q 2; Check 'HTTP works, too' ($said -match 'Plain works') $said
[void](WaitFor { -not (Visible $q) }); Protocol 1; Push $d 106; $q = Titled 'Ferrum Navigator' 15000; $said = Say $q; Picture 'wrong'; Push $q 2; Check 'HTTPS where there is none says so' ($said -match 'HTTPS') $said
[void](WaitFor { -not (Visible $q) }); Push $d 2; [void](WaitFor { -not (Visible $d) })
Quit; Check 'the program ends' ($p.HasExited -and $p.ExitCode -eq 0) "exit=$($p.ExitCode)"
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }; $dav.Stop(); $plain.Stop() }
[IO.Directory]::Delete($fx, $true)
"failures: $failures"
exit $failures
