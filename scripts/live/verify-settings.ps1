# The settings window, fn.ini in the profile and beside the program, and the dark
# menu bar. Run it in the virtual machine (run-vm.ps1 -Names settings).
param([string]$Exe, [string]$Root, [string]$WinRar)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Drawing
Add-Type 'using System; using System.Runtime.InteropServices; public static class S { [DllImport("user32.dll")] public static extern uint GetMenuState(IntPtr m, uint i, uint f); }'
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'settings-fixture'; $out = Join-Path $TestRoot 'out'
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
foreach ($d in "$fx\app", "$fx\files\folder", "$fx\roaming\Ferrum Navigator\sync") { [void][IO.Directory]::CreateDirectory($d) }
[IO.File]::WriteAllText("$fx\files\alpha.txt", 'x'); Copy-Item $Exe "$fx\app\fn.exe"; $Exe = "$fx\app\fn.exe"
$profileDir = "$fx\roaming\Ferrum Navigator"; $ini = "$profileDir\fn.ini"; $own = "$fx\app\fn.ini"
[IO.File]::WriteAllText("$profileDir\sync\pair", 'known')
[IO.File]::WriteAllText("$profileDir\settings.ini", "version=1`ntheme=light`nkey.new_tab=Ctrl+N`ncolor=#00a000 rs`nend`n")
$oldFile = $env:FERRUM_SETTINGS; $oldRoaming = $env:APPDATA; $env:FERRUM_SETTINGS = $null; $env:APPDATA = "$fx\roaming"
function Rect($h) { $r = New-Object F+RECT; [void][F]::GetWindowRect($h, [ref]$r); $r }
function Bitmap($h) { $r = Rect $h; $b = [Drawing.Bitmap]::new($r.R - $r.L, $r.B - $r.T); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen($r.L, $r.T, 0, 0, $b.Size); $g.Dispose(); $b }
function Picture($h, $name) { Start-Sleep -Milliseconds 350; $b = Bitmap $h; $b.Save("$out\settings-$name.png"); $b.Dispose() }
# Brightness of the row of the menu bar, to the right of its items: 0 to 765.
function BarLight { Start-Sleep -Milliseconds 300; $b = Bitmap $main; $li = Rect $listL; $w = Rect $main; $c = $null
    $top = [Windows.Forms.SystemInformation]::CaptionHeight + [Windows.Forms.SystemInformation]::FrameBorderSize.Height + 10
    $c = $b.GetPixel($b.Width - 60, $top); $b.Dispose(); $c.R + $c.G + $c.B }
Add-Type -AssemblyName System.Windows.Forms
function Settings { [W]::FindWindow('#32770', 'Settings') }
function Field([int]$id) { [W]::GetDlgItem((Settings), $id) }
function Show { [void][W]::PostMessage($main, 0x111, [IntPtr]3058, [IntPtr]::Zero); [void](WaitFor { (Settings) -ne [IntPtr]::Zero }); Start-Sleep -Milliseconds 200 }
function Page([int]$n) { [void][W]::SendMessage((Field 100), 0x186, [IntPtr]$n, 0); [void][W]::SendMessage((Settings), 0x111, [IntPtr](0x10000 + 100), (Field 100)); Start-Sleep -Milliseconds 200 }
function Push([int]$id) { [void][W]::PostMessage((Field $id), 0xF5, 0, 0); Start-Sleep -Milliseconds 400 }
function Is([int]$id) { [int][W]::SendMessage((Field $id), 0xF0, 0, 0) -eq 1 }
function Fill([int]$id, [string]$text) { [void][W]::SetText((Field $id), 0x0C, [IntPtr]::Zero, $text) }
function Ini([string]$file = $ini) { if (Test-Path $file) { [IO.File]::ReadAllText($file) } else { '' } }
$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx\files`"", "`"$fx\files`"")
$st = "$profileDir\fn-state.ini"
Check 'the old settings.ini becomes fn.ini' ((Test-Path $ini) -and -not (Test-Path "$profileDir\settings.ini")) ((Get-ChildItem $profileDir -Name) -join ', ')
$light = BarLight
$bar = [W]::GetMenu($main); $ticked = 0
foreach ($m in 0..5) { $sub = [W]::GetSubMenu($bar, $m); foreach ($i in 0..([W]::GetMenuItemCount($sub) - 1)) { if ([S]::GetMenuState($sub, $i, 0x400) -band 8) { $ticked++ } } }
$options = [W]::GetSubMenu($bar, 6); $texts = @(0..([W]::GetMenuItemCount($options) - 1) | ForEach-Object { [W]::MenuText($options, $_) }) -join '|'
Check 'the menus have no check marks, and lead to the settings' ($ticked -eq 0 -and $texts -match '^Settings\|') "ticked=$ticked options='$texts'"
Chord @(0x12) 0x56; Picture $main 'menu-light'; Chord @() 0x1B; Chord @() 0x1B

Show
Check 'the window shows the settings in effect' ((Is 202) -and (Is 213) -and (Is 214) -and -not (Is 211) -and [W]::Text((Field 207)) -eq '10') "light=$(Is 202) brackets=$(Is 213) keys=$(Is 214) size=$([W]::Text((Field 207)))"
Page 1; Picture (Settings) 'display-light'
Push 203; Push 211; Push 213; Push 214; Push 3
$name = [F]::Raw($listL, 1, 0); $file = [F]::Raw($listL, 2, 0)
Check 'Apply changes the panels at once' ($name -eq 'folder' -and $file -eq 'alpha.txt' -and (Settings) -ne [IntPtr]::Zero) "folder='$name' file='$file'"
Check 'and saves' ((Ini) -match 'theme=dark' -and (Ini) -match 'full_names=1' -and (Ini) -match 'folder_brackets=0' -and (Ini) -match 'function_keys=0') (Ini)
Check 'what only the file has stays' ((Ini) -match 'key\.new_tab=Ctrl\+N' -and (Ini) -match 'color=#00a000 rs') (Ini)
Picture (Settings) 'display-dark'
# File colors: the extensions as text, a new line, and the standard ones back.
Page 2; $n = [int][W]::SendMessage((Field 501), 0x18B, 0, 0)
$high = [int][W]::SendMessage((Field 501), 0x1A1, 0, 0); Check 'in lines with some room' ($high -ge 20 -and [W]::Text((Field 508)) -eq 'De&fault') "height=$high button='$([W]::Text((Field 508)))'"
Check 'the colors of file types are listed' ($n -eq 15 -and [W]::Text((Field 503)) -match '^exe com scr ') "lines=$n first='$([W]::Text((Field 503)))'"
Fill 503 'exe .COM;*.scr'; Push 506; Fill 503 'zzz yyy'; Picture (Settings) 'colors-dark'; Push 3
Check 'changed and added ones are saved' ((Ini) -match '(?m)^color=#0000e0 #00ffff exe com scr\r?$' -and (Ini) -match '(?m)^color=#000000 #ffffff zzz yyy\r?$') (((Ini) -split "`n" -match '^color=') -join '|')
Push 508; $n = [int][W]::SendMessage((Field 501), 0x18B, 0, 0); Push 3
Check 'Default brings the usual ones back' ($n -eq 14 -and (Ini) -match '(?m)^color=#0000e0 #00ffff exe com scr appref-ms' -and (Ini) -notmatch 'zzz') "lines=$n"
Page 1
foreach ($m in @(221, 'none'), @(223, 'original'), @(222, 'generic')) { Push $m[0]; Push 3; Start-Sleep -Milliseconds 500; $icons = [W]::SendMessage($listL, 0x1002, [IntPtr]1, 0)
    Check "icons: $($m[1])" ((Ini) -match "(?m)^icons=$($m[1])\r?$" -and $icons -ne $before) "list=$icons before=$before"; $before = $icons; if ($m[1] -ne 'generic') { Picture $main "icons-$($m[1])" } }
Page 3
Page 3
Check 'a page replaces the one before' ((Visible (Field 302)) -and -not (Visible (Field 211)) -and -not (Visible (Field 401))) 'visible'
Start-Sleep -Milliseconds 300; $none = [W]::Text((Field 307)); Fill 305 "$fx\files"; Start-Sleep -Milliseconds 400; $wrong = [W]::Text((Field 307))
Check 'it says when UnRAR is not there' ($none -match 'only listed' -and $wrong -match 'no UnRAR\.exe') "none='$none' wrong='$wrong'"
Fill 305 ''; Fill 314 "$fx\files"; Start-Sleep -Milliseconds 400; $wrong = [W]::Text((Field 316)); Check 'and that Rar is not' ($wrong -match 'no Rar\.exe') "wrong='$wrong'"
if ($WinRar) { Fill 314 $WinRar; Start-Sleep -Milliseconds 400; Check 'Rar alone does for both' ([W]::Text((Field 316)) -match '^Found' -and [W]::Text((Field 307)) -match 'Not needed') "unrar='$([W]::Text((Field 307)))' rar='$([W]::Text((Field 316)))'"
    Fill 305 $WinRar; Start-Sleep -Milliseconds 400; Check 'UnRAR is found' ([W]::Text((Field 307)) -match '^Found') "text='$([W]::Text((Field 307)))'" } else { Fill 314 '' }
Fill 302 'my editor.exe'; Fill 309 '7'; Fill 311 ''; Picture (Settings) 'programs-dark'
Page 0; Fill 403 '5'; Check 'how many at a time is there' ([W]::Text((Field 412)) -eq '3' -and [W]::Text((Field 414)) -eq '2') "files=$([W]::Text((Field 412))) transfers=$([W]::Text((Field 414)))"; Fill 412 '5'; Fill 414 '99'; Picture (Settings) 'general-dark'
Check 'the place of the file is shown' ((Is 406) -and -not (Is 407) -and [W]::Text((Field 408)) -eq $ini) "file='$([W]::Text((Field 408)))'"
Push 1
Check 'OK closes and saves' ((Settings) -eq [IntPtr]::Zero -and (Ini) -match 'editor=my editor\.exe' -and (Ini) -match 'unpack_ask_gb=7' -and (Ini) -match 'compare_seconds=5' -and ((Ini) -match "(?m)^unrar=$([regex]::Escape($WinRar))\r?\nrar=$([regex]::Escape($WinRar))\r?$")) (Ini)
Check 'the numbers at a time are saved, in their range' ((Ini) -match '(?m)^files_at_once=5\r?$' -and (Ini) -match '(?m)^transfers_at_once=8\r?$') (Ini)
Check 'an empty number changes nothing' ((Ini) -match 'unpack_ask_files=100000') (Ini)
Check 'the panel has the focus again' ([W]::Focus($main) -eq $listL) "focus=$([W]::Focus($main))"
$dark = BarLight
Check 'the menu bar is dark in Dark' ($light -gt 600 -and $dark -lt 200) "light=$light dark=$dark"
Chord @(0x12) 0x56; Picture $main 'menu-dark'; Chord @() 0x1B; Chord @() 0x1B
Show; Push 202; Push 2
Check 'Cancel changes nothing' ((Ini) -match 'theme=dark' -and (Settings) -eq [IntPtr]::Zero) (Ini)

# Portable
Show; Page 0; Push 407; Push 3
Check 'the settings move beside the program' ((Test-Path $own) -and [W]::Text((Field 408)) -eq $own -and (Get-Content "$fx\app\sync\pair") -eq 'known') "file='$([W]::Text((Field 408)))'"
Push 1; Quit
[IO.File]::WriteAllText($ini, "version=1`ntheme=light`nend`n")
Launch @("`"$fx\files`"", "`"$fx\files`"")
Check 'and are used from there at the next start' ((BarLight) -lt 200 -and [F]::Raw($listL, 1, 0) -eq 'folder') 'the ones in the profile'
Show; Page 0; $was = Is 407; Push 406; Push 1
Check 'back in the profile nothing stays beside the program' ($was -and (Ini) -match 'theme=dark' -and ((Get-ChildItem "$fx\app" -Name) -join ',') -eq 'fn.exe') "portable=$was app=$((Get-ChildItem "$fx\app" -Name) -join ',')"
$was = Ini; $stamp = (Get-Item $ini).LastWriteTimeUtc
Key @(0x28); Chord @(0x11) 0x4E; Quit
Check 'open tabs are in the state file, the settings stay untouched' ((Ini) -eq $was -and (Get-Item $ini).LastWriteTimeUtc -eq $stamp -and $was -notmatch 'left\.tab' -and $was -match '\[Shortcuts\]' -and ([regex]::Matches((Get-Content $st -Raw), 'left\.tab=')).Count -eq 2) ((Get-Content $st -Raw) -replace '\s+', ' ')
Check 'also after the end' (-not (Test-Path $own)) 'fn.ini is there again'
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }; $env:FERRUM_SETTINGS = $oldFile; $env:APPDATA = $oldRoaming }
$ErrorActionPreference = 'Continue'
Start-Sleep -Milliseconds 300
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
Write-Host "$failures failure(s)"
exit $failures
