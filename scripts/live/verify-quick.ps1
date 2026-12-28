# The quick view panel (Ctrl+Q). Run it in the virtual machine
# (run-vm.ps1 -Names quick).
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Drawing, System.IO.Compression
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'quick-fixture'; $out = Join-Path $TestRoot 'out'
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
foreach ($d in "$fx\a\folder", "$fx\b") { [void][IO.Directory]::CreateDirectory($d) }
[IO.File]::WriteAllText("$fx\a\alpha.txt", ((1..500 | ForEach-Object { "line $_ of the text" }) -join "`r`n"))
[IO.File]::WriteAllBytes("$fx\a\beta.bin", [byte[]](0..255 + 0..255))
[IO.File]::WriteAllText("$fx\a\delta.md", 'short'); [IO.File]::WriteAllText("$fx\b\other.txt", 'x')
$file = [IO.File]::Create("$fx\a\gamma.zip"); $zip = [IO.Compression.ZipArchive]::new($file, 'Create')
$w = [IO.StreamWriter]::new($zip.CreateEntry('inside.txt').Open()); $w.Write('from the archive'); $w.Dispose(); $zip.Dispose(); $file.Dispose()
$ini = "$fx\fn.ini"; $oldFile = $env:FERRUM_SETTINGS; $env:FERRUM_SETTINGS = $ini
[IO.File]::WriteAllText($ini, "version=1`ntheme=light`nend`n")
function Quick { [W]::GetDlgItem($main, 190) }
function Info([int]$part = 0) { [V]::Part([W]::GetDlgItem((Quick), 10), $part) }
function Title([int]$side) { [W]::Text((Ctl 0 $side)) }
function Info-Is($pattern) { WaitFor { (Info) -match $pattern } 3000 }
function Focus { [W]::Focus($main) }
function Picture($name) { Start-Sleep -Milliseconds 300; [void][W]::Front($main); $r = New-Object F+RECT; [void][F]::GetWindowRect($main, [ref]$r); $b = [Drawing.Bitmap]::new($r.R - $r.L, $r.B - $r.T); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen($r.L, $r.T, 0, 0, $b.Size); $g.Dispose(); $b.Save("$out\quick-$name.png"); $b.Dispose() }
$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx\a`"", "`"$fx\b`"")
$listR = Ctl 1 1; Key @(0x24, 0x28, 0x28)
Chord @(0x11) 0x51
Check 'Ctrl+Q shows the file in place of the other panel' ((Info-Is '\d+ bytes') -and -not (Visible $listR) -and (Visible (Quick)) -and (Title 1) -eq "$fx\a\alpha.txt" -and (Info 1) -match '^Text') "$(Title 1) / $(Info) / $(Info 1)"
Check 'the panel keeps the focus' ((Focus) -eq $listL) "focus=$(Focus)"
Picture 'light'
Key @(0x28); Check 'it follows the cursor, bytes in hex' ((Info-Is '^512 bytes') -and (Info 1) -match '^Hex') "$(Info) / $(Info 1)"
Key @(0x28); Check 'a small file' (Info-Is '^5 bytes') (Info)
[IO.File]::WriteAllText("$fx\a\delta.md", 'longer now'); Check 'a file that changes is read again' (WaitFor { (Info) -match '^10 bytes' } 5000) (Info)
Key @(0x24, 0x28); [void](WaitFor { (Title 1) -eq 'folder' -and (Info) -eq '' }); Check 'a folder has its name' ((Title 1) -eq 'folder' -and (Info) -eq '') "$(Title 1) / $(Info)"
Picture 'folder'
Key @(0x28, 0x28, 0x28, 0x28); Key @(0x0D); Wait; Key @(0x24, 0x28)
Check 'a file in an archive' ((Info-Is '^16 bytes') -and (Title 1) -match 'gamma\.zip\\inside\.txt$') "$(Title 1) / $(Info)"
Key @(0x24, 0x0D); Wait

# Into it and back
Key @(0x24, 0x28, 0x28); [void](Info-Is 'Tab to'); Chord @() 0x09
Check 'Tab goes into it' ((Focus) -eq (Quick) -and (Info) -match 'F7 find') "focus=$(Focus) quick=$(Quick) / $(Info)"
Chord @() 0x23; Check 'End scrolls it, not the panel' ((Info 2) -eq '100%' -and (Focused) -eq 2) "$(Info 2) row=$(Focused)"
Picture 'inside'
[void][W]::PostMessage((Quick), 0x7B, (Quick), [IntPtr]-1); Start-Sleep -Milliseconds 400
Check 'the right button shows a menu there' (([W]::Flags($main) -band 4) -ne 0) "flags=$([W]::Flags($main))"
Picture 'menu'; Chord @() 0x1B; [void](WaitFor { (Focus) -eq (Quick) })
Chord @() 0x57; Check 'W turns wrapping off' ((Info 1) -notmatch 'Wrap') (Info 1)
Chord @() 0x09; Check 'Tab comes back' ((Focus) -eq $listL) "focus=$(Focus)"
Key @(0x28, 0x28); [void](Info-Is '^10 bytes'); Check 'the next file is not wrapped either' ((Info 1) -match '^Text' -and (Info 1) -notmatch 'Wrap') (Info 1)
Chord @() 0x09; Chord @() 0x1B; Check 'so does Esc, and it stays' ((Focus) -eq $listL -and (Visible (Quick))) "focus=$(Focus)"
Chord @() 0x09; Chord @() 0x2D; Check 'shortcuts work from inside: Insert marks' ([W]::Text($statusL) -match '1 of \d') ([W]::Text($statusL))
[void](WaitFor { (Focus) -eq (Quick) })
Chord @(0x11) 0x51; Check 'Ctrl+Q from inside closes it' ((Quick) -eq [IntPtr]::Zero -and (Focus) -eq $listL -and (Visible $listR) -and (Title 1) -eq "$fx\b") "quick=$(Quick) focus=$(Focus) title=$(Title 1)"

# The file is free, and the other panel can be had
Chord @(0x11) 0x51; Key @(0x24, 0x28, 0x28); [void](Info-Is '\d+ bytes')
$ok = $true; try { [IO.File]::Move("$fx\a\alpha.txt", "$fx\a\renamed.txt") } catch { $ok = $false }
Check 'a file that is shown can be renamed' $ok 'refused'
Start-Sleep -Milliseconds 400
Chord @(0x12) 0x71; Start-Sleep -Milliseconds 300; Chord @() 0x0D; Start-Sleep -Milliseconds 600
Check 'choosing the drive of the covered panel shows it' ((Quick) -eq [IntPtr]::Zero -and (Visible $listR) -and (Focus) -eq $listR) "quick=$(Quick) focus=$(Focus) right=$listR"
Quit
[IO.File]::WriteAllText($ini, "version=1`ntheme=dark`nend`n")
Launch @("`"$fx\a`"", "`"$fx\b`""); Key @(0x24, 0x28, 0x28, 0x28); Chord @(0x11) 0x51; [void](Info-Is 'bytes'); Picture 'dark'; Quit
Check 'closing the program with it open' ($p.HasExited -and $p.ExitCode -eq 0) "exit=$($p.ExitCode)"
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }; $env:FERRUM_SETTINGS = $oldFile }
$ErrorActionPreference = 'Continue'
Start-Sleep -Milliseconds 300
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
Write-Host "$failures failure(s)"
exit $failures
