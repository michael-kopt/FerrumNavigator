# RAR archives through UnRAR.exe and Rar.exe. Run with pwsh -STA.
param([string]$Exe, [string]$Root, [string]$Shots, [string]$WinRar = '')
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
if (-not $Shots) { $Shots = "${TestRoot}out" }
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
# Nothing but these two files is needed, each in its own folder
$rar = "$fx\only\Rar.exe"; $null = New-Item -ItemType Directory "$fx\only"; Copy-Item (Join-Path $WinRar 'Rar.exe') $rar; $null = New-Item -ItemType Directory "$fx\free"; Copy-Item (Join-Path $WinRar 'UnRAR.exe') "$fx\free"; $free = "$fx\free"; $WinRar = "$fx\only"
 Push-Location "$fx\src"
& $rar a -cfg- -inul -r -ma5 "$fx\left\pack.rar" '--' '*'; & $rar a -cfg- -inul -r -ma4 -s "$fx\left\four.rar" '--' '*'
& $rar a -cfg- -inul -r -psecret "$fx\left\locked.rar" '--' 'top.txt'
& $rar a -cfg- -inul -r -ma4 -hpgeheim "$fx\left\hidden.rar" '--' '*'; & $rar a -cfg- -inul -r -ma5 "-hpgr$([char]0xFC)n" "$fx\left\umlaut.rar" '--' '*'; Pop-Location
Set-Content -LiteralPath "$fx\left\pack.rar" -Stream Zone.Identifier -Value "[ZoneTransfer]`r`nZoneId=3"
$bytes = [IO.File]::ReadAllBytes("$fx\left\pack.rar"); [IO.File]::WriteAllBytes("$fx\left\cut.rar", $bytes[0..($bytes.Length - 100)])
$hash = (Get-FileHash "$fx\left\pack.rar").Hash

function PathText { [W]::Text($script:pathL) }
function Names { @(0..((Count) - 1) | ForEach-Object { [F]::Item($listL, $_, 0) }) }
function Enter { Key @(0x0D); Wait }
function Later([int]$a) { [W]::PostMessage($script:main, 0x111, [IntPtr](3000 + $a), [IntPtr]::Zero) | Out-Null }
function Viewer { [V]::FindWindowW('FerrumViewer', [IntPtr]::Zero) }
function CloseViewer { $v = Viewer; if ($v -ne [IntPtr]::Zero) { [W]::SendMessage($v, 0x100, [IntPtr]0x1B, [IntPtr]1) | Out-Null; [void](WaitFor { (Viewer) -eq [IntPtr]::Zero }) } }
function Ed { [V]::FindWindowW('FerrumEditor', [IntPtr]::Zero) }
function BoxText($d) { if ($d -ne [IntPtr]::Zero) { [W]::Text([W]::GetDlgItem($d, 0xFFFF)) } }
function Dismiss { $d = [W]::FindWindow('#32770', 'Ferrum Navigator'); if ($d -ne [IntPtr]::Zero) { [W]::PostMessage([W]::GetDlgItem($d, 2), 0x00F5, 0, 0) | Out-Null }; [void](WaitFor { [W]::FindWindow('#32770', 'Ferrum Navigator') -eq [IntPtr]::Zero }) }
function To { [W]::Text((C 101)) }
function SetTo([string]$path) { [W]::SetText((C 101), 0x0C, [IntPtr]::Zero, $path) | Out-Null }
function Ask([int]$a) { Later $a; [void](WaitFor { Shown 101 }) }
function CloseWin { if ((Win) -ne [IntPtr]::Zero) { [W]::PostMessage((Win), 0x10, 0, 0) | Out-Null; [void](Closed) } }
$COPY = 27; $MOVE = 28; $UNPACK = 38; $PACK = 39

$ErrorActionPreference = 'Stop'
try {
# Without the setting
Launch @("`"$fx\left`"", "`"$fx\right`"")
Goto 'pack'; Enter
Check 'a RAR opens as a folder, also without a program' ((PathText) -match 'left\\pack\.rar$' -and ((Names) -join ',') -match 'docs.*top') "path='$(PathText)' names=$((Names) -join ',')"
Goto 'top'; $col = [F]::Item($listL, (Focused), 3) + [F]::Item($listL, (Focused), 2)
Check 'with the local time' ($col -match '2024' -and $col -match '10[:.]30') "columns='$col'"
Key @(0x72); $t = BoxText (Dialog)
Check 'F3 says that UnRAR has to be set' ($t -match '(?s)UnRAR.*Settings') "text='$t'"
Dismiss
Later 30; $t = BoxText (Dialog)
Check 'and so does F8' ($t -match 'changed by the program Rar\b') "text='$t'"
Dismiss
Later $COPY; $t = BoxText (Dialog); Dismiss; $none = -not (Shown 101); Key @(0x08); Wait; Goto 'pack'; Later $UNPACK; $u = BoxText (Dialog); Dismiss
Check 'F5 and Alt+F9 say that UnRAR is missing before anything starts' ($none -and -not (Shown 101) -and $t -match 'program UnRAR.*free' -and $u -eq $t) "none=$none F5='$t' unpack='$u'"
Ask $PACK; Click 172; Click 1; $t = BoxText (Dialog); Dismiss; CloseWin
Check 'packing with RAR says that Rar is missing' ($t -match 'packed by the program Rar\b') "text='$t'"
# Set it in the file and reload
Quit
$ini = Get-Content $env:FERRUM_SETTINGS -Raw
Check 'the settings file has lines for both' ($ini -match '(?m)^unrar=\r?$' -and $ini -match '(?m)^rar=\r?$') 'no line'
Launch @("`"$fx\left`"", "`"$fx\right`"")
[IO.File]::WriteAllText($env:FERRUM_SETTINGS, ($ini -replace '(?m)^unrar=', "unrar=$free"))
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
Goto 'cut'; Enter; $t = ''; $d = [W]::FindWindow('#32770', 'Ferrum Navigator'); if ($d -ne [IntPtr]::Zero) { $t = BoxText $d; Dismiss }
$shown = "$t $([W]::Text($script:statusL)) $((Names) -join ' ')"
Check 'a damaged one says so' ($shown -match 'damaged') "shown='$shown'"
if ((PathText) -match 'cut\.rar') { Key @(0x08); Wait }
Goto 'pack'; Enter; Goto 'top'; Later 30; $t = BoxText (Dialog); Dismiss; Key @(0x08); Wait
Check 'UnRAR alone changes nothing' ($t -match 'changed by the program Rar\b') "text='$t'"
[IO.File]::WriteAllText($env:FERRUM_SETTINGS, ((Get-Content $env:FERRUM_SETTINGS -Raw) -replace '(?m)^rar=', "rar=$WinRar"))
[W]::SendMessage($main, 0x111, [IntPtr]4005, [IntPtr]::Zero) | Out-Null
# Passwords
function Pw { $d = [W]::FindWindow('#32770', 'Password'); if ($d -ne [IntPtr]::Zero -and [W]::GetDlgItem($d, 103) -ne [IntPtr]::Zero) { $d } else { [IntPtr]::Zero } }
function Asked { [void](WaitFor { (Pw) -ne [IntPtr]::Zero }); (Pw) -ne [IntPtr]::Zero }
function PwState { [W]::Text([W]::GetDlgItem((Pw), 103)) }
function Give([string]$text) { [W]::SetText([W]::GetDlgItem((Pw), 101), 0x0C, [IntPtr]::Zero, $text) | Out-Null; [W]::PostMessage([W]::GetDlgItem((Pw), 1), 0xF5, 0, 0) | Out-Null }
function PwPicture([string]$name) { if (-not $Shots) { return }; Assert-TestPath $Shots; Start-Sleep -Milliseconds 300; $r = New-Object F+RECT; [void][F]::GetWindowRect((Pw), [ref]$r); $b = New-Object Drawing.Bitmap ($r.R - $r.L), ($r.B - $r.T); $g = [Drawing.Graphics]::FromImage($b); $dc = $g.GetHdc(); [void][F]::PrintWindow((Pw), $dc, 2); $g.ReleaseHdc($dc); $b.Save("$Shots\$name.png"); $g.Dispose(); $b.Dispose() }
function Cancel { [W]::PostMessage([W]::GetDlgItem((Pw), 2), 0xF5, 0, 0) | Out-Null; [void](WaitFor { (Pw) -eq [IntPtr]::Zero }) }
function Gone { WaitFor { (Pw) -eq [IntPtr]::Zero } }
Goto 'hidden'; Later 38; if (-not (Shown 101)) { [void](WaitFor { Shown 101 }) }; Click 1; $asked = Asked; Cancel; [void](Closed)
Check 'Alt+F9 asks for the password, and Cancel does nothing' ($asked -and -not (Get-ChildItem "$fx\right" -Recurse -Filter "$umlaut" | Where-Object FullName -match 'hidden') -and (Temps) -eq 0) "asked=$asked"
Goto 'hidden'; Key @(0x0D); $asked = Asked; PwPicture 'rar-password'; Cancel; Wait
Check 'an archive with hidden names asks when it is opened, and Cancel goes back' ($asked -and (PathText) -match 'left\\?$' -and [F]::Item($listL, (Focused), 0) -eq 'hidden') "asked=$asked path='$(PathText)'"
Key @(0x0D); [void](Asked); Give 'falsch'; $wrong = WaitFor { (PwState) -match 'wrong' }; Give 'geheim'; $gone = Gone; Wait
Check 'a wrong password is asked for again, the right one opens it' ($wrong -and $gone -and (PathText) -match 'hidden\.rar' -and (WaitFor { (Names) -contains 'docs' -and (Names) -contains 'top' })) "wrong=$wrong gone=$gone path='$(PathText)' names=$((Names) -join ',')"
Goto 'top'; Later 30; $t = BoxText (Dialog); if ($t -match 'cannot be undone') { [W]::PostMessage([W]::GetDlgItem((Dialog), 6), 0xF5, 0, 0) | Out-Null; Start-Sleep -Milliseconds 800; $t = BoxText (Dialog); if (-not $t) { $t = [W]::Text((C 100)) } }; Dismiss; CloseWin
Check 'it is not changed' (@(& $rar lb '-cfg-' '-pgeheim' "$fx\left\hidden.rar") -contains 'top.txt') "text='$t'"
Goto 'top'; Key @(0x72); $v = WaitFor { (Viewer) -ne [IntPtr]::Zero }; Check 'F3 in it does not ask again' ($v -and (Pw) -eq [IntPtr]::Zero) "viewer=$v"; CloseViewer
Remove-Item "$fx\right\docs" -Recurse -Force -ErrorAction SilentlyContinue
Goto 'docs'; Ask $COPY; Click 1; [void](Closed)
Check 'nor does F5, which unpacks' ((WaitFor { (Read-Text "$fx\right\docs\readme.txt") -eq $long }) -and (Read-Text "$fx\right\docs\$umlaut") -eq 'u' -and (Pw) -eq [IntPtr]::Zero) 'not unpacked'
Key @(0x08); Wait; Goto 'umlaut'; Key @(0x0D); [void](Asked); Give "gr$([char]0xFC)n"; [void](Gone); Wait
Goto 'top'; Key @(0x72); $v = WaitFor { (Viewer) -ne [IntPtr]::Zero }; Check 'also with letters that are not English' $v "viewer=$v path='$(PathText)'"; CloseViewer; Key @(0x08); Wait
Goto 'locked'; Enter; $quiet = (Pw) -eq [IntPtr]::Zero -and (Names) -contains 'top'; Goto 'top'; Key @(0x72); $asked = Asked; Give 'nein'; $wrong = WaitFor { (PwState) -match 'wrong' }; Give 'secret'; $v = WaitFor { (Viewer) -ne [IntPtr]::Zero }
Check 'names that are not hidden are shown, and F3 asks for the password' ($quiet -and $asked -and $wrong -and $v) "quiet=$quiet asked=$asked wrong=$wrong viewer=$v"
CloseViewer; Goto 'top'; Key @(0x73); $t = BoxText (Dialog); Dismiss
Check 'F4 does not take the password off a file' ($t -match 'protected with a password' -and (Ed) -eq [IntPtr]::Zero) "text='$t'"
Key @(0x08); Wait
Check 'no password is written down' (-not ((Get-ChildItem "$($env:FERRUM_SETTINGS -replace '\.ini$')*" | Get-Content -Raw) -match 'geheim')) 'found'
Goto 'pack'; Ask $PACK; SetTo "$fx\right\new.rar"; Click 1; [void](Closed)
Check 'Rar packs a new RAR' ((WaitFor { Test-Path "$fx\right\new.rar" }) -and (Get-Item "$fx\right\new.rar").Length -gt 100) 'no archive'
Check 'nothing changed the archive' ((Get-FileHash "$fx\left\pack.rar").Hash -eq $hash -and (Temps) -eq 0) 'changed'
# Changing one
function InRar { @(& $rar lb '-cfg-' "$fx\left\pack.rar") }
$null = New-Item -ItemType Directory "$fx\src\away"; [IO.File]::WriteAllText("$fx\src\away\in.txt", 'in'); [IO.File]::WriteAllText("$fx\src\gone.txt", 'gone'); [IO.File]::WriteAllText("$fx\src\top.txt", 'newer top')
Quit; Launch @("`"$fx\src`"", "`"$fx\left\pack.rar`"")
$l = Ctl 1 1; function RightNames { $rows = [int][W]::SendMessage($l, 0x1004, 0, 0); @(0..($rows - 1) | ForEach-Object { [F]::Item($l, $_, 0) }) }
Goto 'top'; Ask $COPY; $to = To; Click 1; $asked = WaitFor { Shown 104 }; Click 113; Click 1; [void](Closed)
Check 'F5 suggests the RAR in the other panel, and asks about a file in it' ($to -eq "$fx\left\pack.rar\" -and $asked) "to='$to' asked=$asked"
Check 'both are kept' (WaitFor { (InRar) -contains 'top (2).txt' -and (InRar) -contains 'top.txt' }) "$((InRar) -join ',')"
Goto 'top'; Ask $COPY; SetTo "$fx\left\pack.rar\docs\new\"; Click 1; [void](Closed)
Check 'also into a new folder in it' (WaitFor { (InRar) -contains 'docs\new\top.txt' }) "$((InRar) -join ',')"
Goto 'gone'; Key @(0x2D); Goto 'away'; Key @(0x2D); Ask $MOVE; Click 1; [void](Closed)
Check 'F6 moves files and folders into it' ((WaitFor { -not (Test-Path "$fx\src\gone.txt") -and -not (Test-Path "$fx\src\away") }) -and (InRar) -contains 'gone.txt' -and (InRar) -contains 'away\in.txt') "$((InRar) -join ',')"
Check 'the panel shows them' (WaitFor { (RightNames) -contains 'gone' -and (RightNames) -contains 'away' }) "$((RightNames) -join ',')"
[W]::SendMessage($main, 0x111, [IntPtr]3013, [IntPtr]::Zero) | Out-Null; $e = Ctl 5 0; [W]::SetText($e, 0x0C, [IntPtr]::Zero, "$fx\left\pack.rar") | Out-Null; Key @(0x0D) $e; Wait
Goto 'gone'; Key @(0x2D); Goto 'docs'; Key @(0x2D); Later 30; $t = BoxText (Dialog);
[W]::PostMessage([W]::GetDlgItem((Dialog), 6), 0x00F5, 0, 0) | Out-Null
Check 'F8 deletes a file and a folder in it' ($t -match 'cannot be undone' -and (WaitFor { -not ((InRar) -match 'docs|gone') }) -and (InRar) -contains 'top.txt' -and (InRar) -contains 'away\in.txt') "text='$t' $((InRar) -join ',')"
Check 'both panels show that' (WaitFor { (Names) -notcontains 'gone' -and (RightNames) -notcontains 'gone' -and (Names) -contains 'away' }) "$((Names) -join ',') | $((RightNames) -join ',')"
Goto 'top'; Key @(0x73); [void](WaitFor { (Ed) -ne [IntPtr]::Zero }); foreach ($c in 'mine '.ToCharArray()) { [void][W]::SendMessage((Ed), 0x102, [IntPtr][int]$c, [IntPtr]1) }
[void][W]::SendMessage((Ed), 0x111, [IntPtr]100, [IntPtr]::Zero); $edited = [V]::Title((Ed)) -replace '^.*pack\.rar\\| - Editor$'; $said = WaitFor { [V]::Part([W]::GetDlgItem((Ed), 10), 0) -eq 'Saved' } 20000; [void][W]::PostMessage((Ed), 0x10, 0, 0); [void](WaitFor { (Ed) -eq [IntPtr]::Zero })
$text = (& $rar p '-cfg-' -inul "$fx\left\pack.rar" $edited) -join ''
Check 'F4 edits a file in it' ($said -and $text -match '^mine ' -and (InRar) -contains 'away\in.txt') "said=$said file='$edited' text='$text'"
& $rar t '-cfg-' -inul "$fx\left\pack.rar"; $whole = $LASTEXITCODE -eq 0
Check 'Rar finds it in order, and it keeps the mark of a download' ($whole -and (Get-Content -LiteralPath "$fx\left\pack.rar" -Stream Zone.Identifier -ErrorAction SilentlyContinue) -contains 'ZoneId=3') "whole=$whole"
Check 'nothing temporary is left' ((Temps) -eq 0 -and -not (Get-ChildItem $fx -Recurse -Force -Filter '__rar*')) "$(Temps)"
Check 'no process of them is left' (-not (Get-Process UnRAR, Rar -ErrorAction SilentlyContinue)) 'left'
Quit
Check 'the settings stay' ((Get-Content $env:FERRUM_SETTINGS -Raw) -match "(?m)^unrar=$([regex]::Escape($free))\r?\nrar=$([regex]::Escape($WinRar))") 'lost'
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Clean
if ((Test-Path "$TestWork\jobs") -and -not (Get-ChildItem "$TestWork\jobs")) { Remove-Item "$TestWork\jobs" }
Write-Host "$failures failure(s)"
exit $failures
