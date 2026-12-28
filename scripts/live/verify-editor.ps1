# The editor behind F4: text, hex, encodings, search, saving and a large file.
# Run it in the virtual machine (run-vm.ps1 -Names editor).
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Drawing, System.Windows.Forms, System.IO.Compression
# Characters go through SendMessageW: the A form would convert them.
Add-Type 'using System;using System.Runtime.InteropServices;public static class M{[DllImport("user32.dll")]public static extern uint GetMenuItemID(IntPtr m,int p);[DllImport("user32.dll")]public static extern IntPtr SendMessageW(IntPtr h,uint m,IntPtr w,IntPtr l);}'
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'editor-fixture'; $out = Join-Path $TestRoot 'out'
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
[void][IO.Directory]::CreateDirectory("$fx\right")
[IO.File]::WriteAllText("$fx\text.txt", ((1..5000 | ForEach-Object { "line $_" }) -join "`r`n"))
[IO.File]::WriteAllText("$fx\text.txt:note", 'kept')
[IO.File]::WriteAllBytes("$fx\data.bin", [byte[]](0..255 + 0..255))
[IO.File]::WriteAllBytes("$fx\ansi.txt", [byte[]](0x47, 0x72, 0xFC, 0xDF, 0x65, 13, 10))
[IO.File]::WriteAllText("$fx\readonly.txt", 'fixed'); [IO.File]::SetAttributes("$fx\readonly.txt", 'ReadOnly')
$line = [Text.Encoding]::ASCII.GetBytes(('x' * 1022) + "`r`n"); $block = [byte[]]::new(1MB)
for ($i = 0; $i -lt 1024; $i++) { [Array]::Copy($line, 0, $block, $i * 1024, 1024) }
$s = [IO.File]::Create("$fx\huge.log"); for ($i = 0; $i -lt 100; $i++) { $s.Write($block) }; $s.Write([Text.Encoding]::ASCII.GetBytes('NEEDLE')); $s.Close(); $length = 100MB + 6
$file = [IO.File]::Create("$fx\pack.zip"); $zip = [IO.Compression.ZipArchive]::new($file, 'Create')
foreach ($n in 'docs/inside.txt', 'docs/other.txt') { $w = [IO.StreamWriter]::new($zip.CreateEntry($n).Open()); $w.Write("text of $n"); $w.Dispose() }; $zip.Dispose(); $file.Dispose()
function Read-Member($name) { $z = [IO.Compression.ZipArchive]::new([IO.File]::OpenRead("$fx\pack.zip"), 'Read'); $r = [IO.StreamReader]::new($z.GetEntry($name).Open()); $r.ReadToEnd(); $r.Dispose(); $z.Dispose() }
function Swap([string]$text, [string]$with, [int]$button) { Cmd 120; $h = Ed; [void][W]::SendMessage([W]::GetDlgItem($h, 5), 0xF1, [IntPtr]0, 0); [void][W]::SetText([W]::GetDlgItem($h, 3), 0x0C, [IntPtr]::Zero, $text); [void][W]::SetText([W]::GetDlgItem($h, 8), 0x0C, [IntPtr]::Zero, $with); Cmd $button; [void](WaitFor { (Status 0) -notmatch 'Searching' } 20000) }
$ini = "$fx\fn.ini"; $oldFile = $env:FERRUM_SETTINGS; $env:FERRUM_SETTINGS = $ini
[IO.File]::WriteAllText($ini, "version=1`ntheme=dark`neditor=cmd.exe /c copy %1 edited.copy`nend`n")
function Ed { $h = [V]::FindWindowW('FerrumEditor', [IntPtr]::Zero); $h }
function Status($part) { [V]::Part([W]::GetDlgItem((Ed), 10), $part) }
function EKey([int[]]$keys) { Key $keys (Ed); Start-Sleep -Milliseconds 40 }
function Put([string]$text) { foreach ($c in $text.ToCharArray()) { [void][M]::SendMessageW((Ed), 0x102, [IntPtr][int]$c, [IntPtr]1) }; Start-Sleep -Milliseconds 40 }
function Cmd([int]$id) { [void][W]::SendMessage((Ed), 0x111, [IntPtr]$id, [IntPtr]::Zero); Start-Sleep -Milliseconds 60 }
function Ask([int]$id) { [void][W]::PostMessage((Ed), 0x111, [IntPtr]$id, [IntPtr]::Zero); Start-Sleep -Milliseconds 300 }
function Names { @(0..((Count) - 1) | ForEach-Object { [F]::Item($listL, $_, 0) }) }
function Box { [void](WaitFor { [W]::FindWindow('#32770', 'Editor') -ne [IntPtr]::Zero } 3000); [W]::FindWindow('#32770', 'Editor') }
function BoxSays { [W]::Text([W]::GetDlgItem((Box), 0xFFFF)) }
function Answer([int]$id) { [void][W]::PostMessage((Box), 0x111, [IntPtr]$id, [IntPtr]::Zero); Start-Sleep -Milliseconds 400 }
function Save { Cmd 100; WaitFor { (Status 0) -eq 'Saved' } 20000 }
function Edit($name) { Goto $name; Key @(0x73); [void](WaitFor { (Ed) -ne [IntPtr]::Zero }) }
function Leave { [void][W]::PostMessage((Ed), 0x10, 0, 0); WaitFor { (Ed) -eq [IntPtr]::Zero } 2000 }
function Hex($path) { [Convert]::ToHexString([IO.File]::ReadAllBytes($path)) }
function Find([string]$text, [int]$bytes = 0) { Cmd 117; $h = Ed; [void][W]::SendMessage([W]::GetDlgItem($h, 5), 0xF1, [IntPtr]$bytes, 0)
    [void][W]::SetText([W]::GetDlgItem($h, 3), 0x0C, [IntPtr]::Zero, $text); Cmd 1; [void](WaitFor { (Status 0) -notmatch 'Searching' } 20000) }
function Picture($name, $of = (Ed)) { [void][W]::Front($of); Start-Sleep -Milliseconds 300; $s = [Windows.Forms.Screen]::PrimaryScreen.Bounds; $b = [Drawing.Bitmap]::new($s.Width, $s.Height); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen(0, 0, 0, 0, $b.Size); $g.Dispose(); $b.Save("$out\editor-$name.png"); $b.Dispose() }
$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx`"", "`"$fx\right`"")

# Text
Edit 'text'
Check 'F4 opens the editor' ([V]::Title((Ed)) -like '*\text.txt - Editor') ([V]::Title((Ed)))
Check 'as UTF-8, the caret at the start' ((Status 1) -eq 'Line 1, column 1' -and (Status 2) -like 'UTF-8*' -and (Status 3) -eq 'INS') "'$(Status 1)' '$(Status 2)' '$(Status 3)'"
Put 'Zoë '; Check 'what is typed changes the title' ([V]::Title((Ed)) -like '`**' -and (Status 1) -eq 'Line 1, column 5') "$([V]::Title((Ed))) $(Status 1)"
Picture 'text-dark'
Cmd 110; Check 'Undo takes the word back' ([V]::Title((Ed)) -notlike '`**' -and (Status 1) -eq 'Line 1, column 1') "$([V]::Title((Ed))) $(Status 1)"
Cmd 111; EKey 0x23; Put "`r"; Put 'new'
Check 'Save writes the file' (Save) (Status 0)
$text = [IO.File]::ReadAllText("$fx\text.txt")
Check 'with its own line breaks' ($text.StartsWith("Zoë line 1`r`nnew`r`nline 2`r`n") -and $text.EndsWith('line 5000')) $text.Substring(0, 30)
Check 'and keeps its streams' ([IO.File]::ReadAllText("$fx\text.txt:note") -eq 'kept') 'lost'
Check 'nothing else is left there' (@(Get-ChildItem $fx -Filter '*fn-new*').Count -eq 0) 'left over'
Find 'LINE 4000'; [void](WaitFor { (Status 1) -match '^Line 4' })
Check 'Find ignores the case' ((Status 1) -eq 'Line 4,001, column 10') (Status 1)
Cmd 118; [void](WaitFor { (Status 0) -match 'Continued' }); Check 'and goes on at the other end' ((Status 0) -match 'Continued') (Status 0)
Picture 'found-dark'
Find 'no such text'; Check 'missing text is reported' ((Status 0) -match 'not found') (Status 0)
Cmd 113; $clip = [Windows.Forms.Clipboard]::GetText(); Check 'Copy takes the selection' ($clip -eq 'line 4000') "'$clip'"
[Windows.Forms.Clipboard]::SetText("a`nb"); Cmd 114; Check 'Paste puts it in' ((Status 1) -eq 'Line 4,002, column 2') (Status 1)
Cmd 110
Swap 'line 49' 'row <49>' 9; Check 'Replace finds the first place' ((Status 1) -match '^Line 4,901,') (Status 1)
Cmd 9; [void](WaitFor { (Status 1) -match '^Line 4,902' } 2000); Check 'and then replaces it and goes on' ((Status 1) -match '^Line 4,902,') (Status 1)
Picture 'replace-dark'
Swap 'line 4' 'r4' 13; Check 'Replace all tells how many' ((Status 0) -eq '1,110 places replaced') (Status 0)
Cmd 110; Cmd 110; Check 'and is undone as one step' ([V]::Title((Ed)) -notlike '``**') ([V]::Title((Ed)))
Cmd 2; Check 'Esc closes the bar' (-not (Visible ([W]::GetDlgItem((Ed), 8)))) 'open'
Put 'x'
$old = (Ed); Goto 'text'; Key @(0x73); Check 'F4 again shows the same window' ((Ed) -eq $old) 'another one'
Ask 103; $said = BoxSays; Check 'closing asks about the changes' ($said -match 'Save the changes') $said; Picture 'ask-dark'
Answer 2; Check 'Cancel goes on' ((Ed) -eq $old -and [V]::Title((Ed)) -like '`**') 'closed'
Ask 103; Answer 7; Check "Don't save closes and changes nothing" ((Ed) -eq [IntPtr]::Zero -and [IO.File]::ReadAllText("$fx\text.txt") -eq $text) 'open or written'

# Hex
Edit 'data'
Check 'a binary file opens as hex' ((Status 1) -eq 'Offset 0 (0)' -and (Status 3) -eq 'OVR') "'$(Status 1)' '$(Status 3)'"
Put 'fF'; Check 'digits change a byte' ((Status 1) -eq 'Offset 1 (1)') (Status 1)
Put "`t"; Put 'A'
Find 'FE ?F 00' 1; Check 'bytes are found' ((Status 1) -eq 'Offset 101 (257)') (Status 1)
Picture 'hex-dark'
[void](Save); $hex = Hex "$fx\data.bin"; Check 'and saved' ($hex.StartsWith('FF410203') -and $hex.Length -eq 1024) $hex.Substring(0, 8)
Check 'the editor closes' (Leave) 'open'

# Encodings: 300 converts to one, 200 reads as one, 400 is with a mark.
Edit 'ansi'
Check 'an ANSI file is recognised' ((Status 2) -match '1252') (Status 2)
Put ([string][char]0x65E5); Check 'a character that it lacks is refused' ((Status 0) -match 'UTF-8') (Status 0)
$bar = [W]::GetMenu((Ed)); $convert = [W]::GetSubMenu([W]::GetSubMenu($bar, 3), 1)
Check 'the menu offers to convert' ([W]::MenuText($convert, 0) -eq 'UTF-8' -and [W]::MenuText($convert, 1) -match 'mark') ([W]::MenuText($convert, 1))
Cmd ([M]::GetMenuItemID($convert, 0)); Put ([string][char]0x65E5); [void](Save)
Check 'converting to UTF-8 makes room for it' ((Hex "$fx\ansi.txt") -eq 'E697A54772C3BCC39F650D0A') (Hex "$fx\ansi.txt")
Cmd ([M]::GetMenuItemID($convert, 2)); [void](Save)
Check 'UTF-16 gets a byte-order mark' ((Hex "$fx\ansi.txt").StartsWith('FFFEE565')) (Hex "$fx\ansi.txt")
Cmd 110; Cmd 110; Cmd 110; Check 'and all of it can be undone' ((Status 2) -match '1252') (Status 2)
[void][W]::PostMessage((Ed), 0x10, 0, 0); Answer 7

# Other programs
Edit 'text'; [IO.File]::WriteAllText("$fx\text.txt", 'from outside'); [void][W]::SendMessage((Ed), 6, [IntPtr]1, 0)
Check 'a file that changed is read again' ((Status 0) -match 'Read again') (Status 0)
Put 'mine '; [IO.File]::WriteAllText("$fx\text.txt", 'again from outside'); Ask 100; $said = BoxSays
Check 'saving asks before it replaces the work of others' ($said -match 'Another program') $said
Answer 7; Check 'No leaves it' ([IO.File]::ReadAllText("$fx\text.txt") -eq 'again from outside') 'written'
Ask 100; Answer 6; [void](WaitFor { (Status 0) -eq 'Saved' }); Check 'Yes replaces it' ([IO.File]::ReadAllText("$fx\text.txt") -eq 'mine from outside') ([IO.File]::ReadAllText("$fx\text.txt"))
[void](Leave)
Edit 'readonly'; Put 'x'; Ask 100; $said = BoxSays; Check 'a read-only file is explained' ($said -match 'read-only') $said; Answer 1; Answer 2
[void][W]::PostMessage((Ed), 0x10, 0, 0); Answer 7; Check 'and stays' ([IO.File]::ReadAllText("$fx\readonly.txt") -eq 'fixed') 'changed'

# Large
Goto 'huge'; $before = (Get-Process -Id $p.Id).PrivateMemorySize64
$sw = [Diagnostics.Stopwatch]::StartNew(); Key @(0x73); $t = $sw.ElapsedMilliseconds; Check "100 MB open at once ($t ms)" ((Ed) -ne [IntPtr]::Zero -and $t -lt 500) "$t ms"
$sw.Restart(); [void][W]::SendMessage((Ed), 0x115, [IntPtr]7, 0); $t = $sw.ElapsedMilliseconds; Check "scrolling to the end takes $t ms" ($t -lt 300) "$t ms"
$sw.Restart(); Find 'needle'; $t = $sw.ElapsedMilliseconds; [void](WaitFor { (Status 1) -match 'Line 102,401' } 15000)
Check "the end is found ($t ms), and its line" ((Status 1) -eq 'Line 102,401, column 7') (Status 1)
Put 'changed'; Cmd 131; Cmd 130; Ask 100; $said = BoxSays; Picture 'forget-dark'
Check 'it says that saving ends what can be undone' ($said -match 'no longer be undone') $said
Answer 6; Check 'it is saved' (WaitFor { (Status 0) -eq 'Saved' } 20000) (Status 0)
Put 'x'; EKey 0x08; Check 'and that is said only once' (Save) (Status 0)
$s = [IO.File]::OpenRead("$fx\huge.log"); [void]$s.Seek(-9, 'End'); $end = [byte[]]::new(9); [void]$s.Read($end); $now = $s.Length; $s.Close()
Check 'with the change' ($now -eq $length + 1 -and [Text.Encoding]::ASCII.GetString($end) -eq "`r`nchanged") "$now '$([Text.Encoding]::ASCII.GetString($end))'"
$grown = ((Get-Process -Id $p.Id).PrivateMemorySize64 - $before) / 1MB; Check "memory stays bounded ($([int]$grown) MB)" ($grown -lt 60) "$grown MB"
[void](Leave)

# In an archive
Goto 'pack'; Key @(0x0D); Wait; Goto 'docs'; Key @(0x0D); Wait; Edit 'inside'
Check 'F4 opens a file in a ZIP archive' ([V]::Title((Ed)) -like '*\pack.zip\docs\inside.txt - Editor') ([V]::Title((Ed)))
Put 'new '; Check 'Save puts it back' (Save) (Status 0)
Check 'and only that is changed' ((Read-Member 'docs/inside.txt') -eq 'new text of docs/inside.txt' -and (Read-Member 'docs/other.txt') -eq 'text of docs/other.txt') (Read-Member 'docs/inside.txt')
Wait; Check 'the panel shows it' ((Names) -contains 'inside' -and (Names) -contains 'other') ((Names) -join ',')
[void](Leave); Edit 'inside'; Put 'very '; Check 'it can be opened and saved again' ((Save) -and (Read-Member 'docs/inside.txt') -eq 'very new text of docs/inside.txt') (Status 0)
[void](Leave); Key @(0x08); Wait; Key @(0x08); Wait
Check 'nothing is left of it' (@(Get-ChildItem $fx -Filter '*fn-*').Count -eq 0 -and @(Get-ChildItem ([IO.Path]::GetTempPath()) -Filter 'fn-edit-*').Count -eq 0) 'left over'

# Wide characters and the light theme; then the other editor and the exit.
[IO.File]::WriteAllText("$fx\text.txt", "One`ttab`r`n" + [string][char]0x6F22 + [char]0x5B57 + " Größe Привет`r`n`r`n" + ('long ' * 80))
function Look($name) { Goto 'text'; Key @(0x72); [void](WaitFor { (Vw) -ne [IntPtr]::Zero }); Key @(0x57) (Vw); Picture $name (Vw); [void][W]::PostMessage((Vw), 0x10, 0, 0); [void](WaitFor { (Vw) -eq [IntPtr]::Zero }) }
function Vw { [V]::FindWindowW('FerrumViewer', [IntPtr]::Zero) }
Look 'viewer-dark'; Choose 4009; Look 'viewer-light'; Edit 'text'; Cmd 116; Picture 'light'; [void](Leave)
Goto 'ansi'; Chord @(0x12) 0x72
Check 'Alt+F3 starts the editor from the settings' (WaitFor { [IO.File]::Exists("$fx\edited.copy") }) 'no copy'
Edit 'text'; Put 'x'; [void][W]::PostMessage($main, 0x10, 0, 0); $said = BoxSays
Check 'the program asks before it ends' ($said -match 'Save the changes') $said
Answer 2; Check 'Cancel keeps it running' (-not $p.HasExited -and (Ed) -ne [IntPtr]::Zero) 'ended'
[void][W]::PostMessage($main, 0x10, 0, 0); Answer 6
Check 'Save writes the file and ends it' ($p.WaitForExit(5000) -and [IO.File]::ReadAllText("$fx\text.txt").StartsWith("xOne")) 'not'
} catch { Write-Host "FAIL stopped: $($_.Exception.Message) at line $($_.InvocationInfo.ScriptLineNumber)"; $failures++ }
finally {
    if ($p -and -not $p.HasExited) { $p.Kill() }
    $env:FERRUM_SETTINGS = $oldFile
    if ([IO.File]::Exists("$fx\readonly.txt")) { [IO.File]::SetAttributes("$fx\readonly.txt", 'Normal') }
    if ([IO.Directory]::Exists($fx)) { Start-Sleep -Milliseconds 300; [IO.Directory]::Delete($fx, $true) }
}
Write-Host "$failures failure(s)"
exit $failures
