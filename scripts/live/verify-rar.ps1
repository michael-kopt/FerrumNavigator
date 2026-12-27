# RAR archives through an installed WinRAR. Run with pwsh -STA.
param([string]$Exe, [string]$Root, [string]$Shots, [string]$WinRar = '')
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'rar-fixture'
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-rar-$PID.ini"
function Clean { Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue }
Clean
New-Item -ItemType Directory "$fx\left", "$fx\right", "$fx\src\docs\none" -Force | Out-Null
$umlaut = "Gr$([char]0xFC)$([char]0xDF)e $([char]0x4E2D)$([char]0x6587).txt"
$long = (1..60000 | ForEach-Object { "line $_ of the packed file" }) -join "`r`n"
[IO.File]::WriteAllText("$fx\src\docs\readme.txt", $long); [IO.File]::WriteAllText("$fx\src\docs\$umlaut", 'u'); [IO.File]::WriteAllText("$fx\src\top.txt", 'top')
[IO.File]::SetLastWriteTime("$fx\src\top.txt", [DateTime]::new(2024, 7, 15, 10, 30, 20))
$rar = Join-Path $WinRar 'Rar.exe'; Push-Location "$fx\src"
& $rar a -cfg- -inul -r -ma5 "$fx\left\pack.rar" '--' '*'; & $rar a -cfg- -inul -r -ma4 -s "$fx\left\four.rar" '--' '*'
& $rar a -cfg- -inul -r -psecret "$fx\left\locked.rar" '--' 'top.txt'; Pop-Location
Set-Content -LiteralPath "$fx\left\pack.rar" -Stream Zone.Identifier -Value "[ZoneTransfer]`r`nZoneId=3"
$bytes = [IO.File]::ReadAllBytes("$fx\left\pack.rar"); [IO.File]::WriteAllBytes("$fx\left\cut.rar", $bytes[0..($bytes.Length - 100)])
$hash = (Get-FileHash "$fx\left\pack.rar").Hash

function PathText { [W]::Text($script:pathL) }
function Names { @(0..((Count) - 1) | ForEach-Object { [F]::Item($listL, $_, 0) }) }
function Enter { Key @(0x0D); Wait }
function Later([int]$a) { [W]::PostMessage($script:main, 0x111, [IntPtr](3000 + $a), [IntPtr]::Zero) | Out-Null }
function Viewer { [V]::FindWindowW('FerrumViewer', [IntPtr]::Zero) }
function CloseViewer { $v = Viewer; if ($v -ne [IntPtr]::Zero) { [W]::SendMessage($v, 0x100, [IntPtr]0x1B, [IntPtr]1) | Out-Null; [void](WaitFor { (Viewer) -eq [IntPtr]::Zero }) } }
function BoxText($d) { if ($d -ne [IntPtr]::Zero) { [W]::Text([W]::GetDlgItem($d, 0xFFFF)) } }
function Dismiss { $d = [W]::FindWindow('#32770', 'Ferrum Navigator'); if ($d -ne [IntPtr]::Zero) { [W]::PostMessage([W]::GetDlgItem($d, 2), 0x00F5, 0, 0) | Out-Null }; [void](WaitFor { [W]::FindWindow('#32770', 'Ferrum Navigator') -eq [IntPtr]::Zero }) }
function To { [W]::Text((C 101)) }
function SetTo([string]$path) { [W]::SetText((C 101), 0x0C, [IntPtr]::Zero, $path) | Out-Null }
function Ask([int]$a) { Later $a; [void](WaitFor { Shown 101 }) }
function CloseWin { if ((Win) -ne [IntPtr]::Zero) { [W]::PostMessage((Win), 0x10, 0, 0) | Out-Null; [void](Closed) } }
$COPY = 27; $UNPACK = 38; $PACK = 39

$ErrorActionPreference = 'Stop'
try {
# Without the setting
Launch @("`"$fx\left`"", "`"$fx\right`"")
Goto 'pack'; Enter
Check 'a RAR opens as a folder, also without WinRAR' ((PathText) -match 'left\\pack\.rar$' -and ((Names) -join ',') -match 'docs.*top') "path='$(PathText)' names=$((Names) -join ',')"
Goto 'top'; $col = [F]::Item($listL, (Focused), 3) + [F]::Item($listL, (Focused), 2)
Check 'with the local time' ($col -match '2024' -and $col -match '10[:.]30') "columns='$col'"
Key @(0x72); $t = BoxText (Dialog)
Check 'F3 says that WinRAR has to be set' ($t -match 'WinRAR.*Settings') "text='$t'"
Dismiss
# Set it in the file and reload
Quit
$ini = Get-Content $env:FERRUM_SETTINGS -Raw
Check 'the settings file has a line for it' ($ini -match '(?m)^winrar=\r?$') 'no line'
Launch @("`"$fx\left`"", "`"$fx\right`"")
[IO.File]::WriteAllText($env:FERRUM_SETTINGS, ($ini -replace '(?m)^winrar=', "winrar=$WinRar"))
[W]::SendMessage($main, 0x111, [IntPtr]4005, [IntPtr]::Zero) | Out-Null
Goto 'pack'; Enter; Goto 'docs'; Enter
Check 'names are exact' ((Names) -contains [IO.Path]::GetFileNameWithoutExtension($umlaut)) "$((Names) -join ',')"
Goto 'readme'; Key @(0x72)
Check 'F3 shows a file in it' ((WaitFor { (Viewer) -ne [IntPtr]::Zero }) -and [V]::Title((Viewer)) -like '*pack.rar\docs\readme.txt - Viewer') 'no viewer'
CloseViewer
# F5 out
Key @(0x08); Wait; Goto 'docs'; Ask $COPY; $to = To; Click 1; [void](Closed)
Check 'F5 copies a folder out of it' ($to -eq "$fx\right\" -and (WaitFor { (Read-Text "$fx\right\docs\readme.txt") -eq $long }) -and (Read-Text "$fx\right\docs\$umlaut") -eq 'u' -and (Test-Path "$fx\right\docs\none")) "to='$to'"
Check 'which keeps the mark of a download' ((Get-Content -LiteralPath "$fx\right\docs\readme.txt" -Stream Zone.Identifier -ErrorAction SilentlyContinue) -contains 'ZoneId=3') 'lost'
Key @(0x08); Wait
# Alt+F9
Goto 'four'; Ask $UNPACK; Click 1; [void](Closed)
$top = Get-ChildItem "$fx\right" -Recurse -Filter top.txt | Select-Object -First 1
Check 'Alt+F9 unpacks a solid RAR 4' ($top -and (Read-Text $top.FullName) -eq 'top' -and $top.LastWriteTime -eq [DateTime]::new(2024, 7, 15, 10, 30, 20)) "found='$($top.FullName)' time=$($top.LastWriteTime)"
# Refusals
Goto 'locked'; Enter; Goto 'top'; Key @(0x72); $t = BoxText (Dialog)
Check 'a password is named as the reason' ($t -match 'password') "text='$t'"
Dismiss; Key @(0x08); Wait
Goto 'cut'; Enter; $t = ''; $d = [W]::FindWindow('#32770', 'Ferrum Navigator'); if ($d -ne [IntPtr]::Zero) { $t = BoxText $d; Dismiss }
$shown = "$t $([W]::Text($script:statusL)) $((Names) -join ' ')"
Check 'a damaged one says so' ($shown -match 'damaged') "shown='$shown'"
if ((PathText) -match 'cut\.rar') { Key @(0x08); Wait }
Goto 'pack'; Ask $PACK; SetTo "$fx\right\new.rar"; Click 1; [void](Closed)
Check 'WinRAR packs a new RAR' ((WaitFor { Test-Path "$fx\right\new.rar" }) -and (Get-Item "$fx\right\new.rar").Length -gt 100) 'no archive'
Quit; Launch @("`"$fx\src`"", "`"$fx\left\pack.rar`"")
$l = Ctl 1 1; $rows = [int][W]::SendMessage($l, 0x1004, 0, 0); $inRar = @(0..($rows - 1) | ForEach-Object { [F]::Item($l, $_, 0) }) -contains 'docs'
Goto 'top'; Ask $COPY; $to = To; SetTo "$fx\left\pack.rar\"; Click 1; $t = BoxText (Dialog)
Check 'F5 neither suggests a RAR nor puts files into it' ($inRar -and $to -notmatch '\.rar' -and $t -match 'only be put into ZIP') "inRar=$inRar to='$to' text='$t'"
Dismiss; CloseWin
Check 'nothing changed the archive' ((Get-FileHash "$fx\left\pack.rar").Hash -eq $hash -and (Temps) -eq 0) 'changed'
Check 'no WinRAR process is left' (-not (Get-Process UnRAR, Rar -ErrorAction SilentlyContinue)) 'left'
Quit
Check 'the setting stays' ((Get-Content $env:FERRUM_SETTINGS -Raw) -match "(?m)^winrar=$([regex]::Escape($WinRar))") 'lost'
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Clean
if ((Test-Path "$TestWork\jobs") -and -not (Get-ChildItem "$TestWork\jobs")) { Remove-Item "$TestWork\jobs" }
Write-Host "$failures failure(s)"
exit $failures
