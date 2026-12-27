# M5: Ctrl+M multi-rename. Run with pwsh -STA.
param([string]$Exe, [string]$Root, [string]$Shots)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'rename-fixture'
$jobs = Join-Path $TestWork 'jobs'
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-rename-$PID.ini"
function Clean { Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue }
function Make([string]$dir, [string[]]$names) {
    New-Item -ItemType Directory "$fx\$dir" -Force | Out-Null
    foreach ($n in $names) { [IO.Directory]::CreateDirectory((Split-Path "$fx\$dir\$n")) | Out-Null; [IO.File]::WriteAllText("$fx\$dir\$n", $n) }
}
# name=content, in order, case as on the disk
function Disk([string]$dir) {
    $base = "$fx\$dir\"
    (@([IO.Directory]::GetFiles("$fx\$dir", '*', 'AllDirectories')) | ForEach-Object { "$($_.Substring($base.Length))=$([IO.File]::ReadAllText($_))" } | Sort-Object -CaseSensitive) -join ' '
}
function Journals { @(Get-ChildItem $jobs -Filter *.job -ErrorAction Ignore).Count }
function MR { [V]::FindWindowW('FerrumRename', [IntPtr]::Zero) }
function M([int]$id) { [W]::GetDlgItem((MR), $id) }
function Put([int]$id, [string]$text) { [W]::SetText((M $id), 0x0C, [IntPtr]::Zero, $text) | Out-Null; if ($id -in 101, 103, 104) { [W]::SendMessage((MR), 0x111, [IntPtr](0x50000 + $id), (M $id)) | Out-Null } }
function Pick([int]$id, [int]$index) { [W]::SendMessage((M $id), 0x14E, $index, 0) | Out-Null; [W]::SendMessage((MR), 0x111, [IntPtr](0x10000 + $id), (M $id)) | Out-Null }
function Press([int]$id) { [W]::PostMessage((M $id), 0x00F5, 0, 0) | Out-Null; Start-Sleep -Milliseconds 150 }
function Can([int]$id) { [W]::IsWindowEnabled((M $id)) }
function State { [V]::Part((M 131), 0) }
function Lines { $n = [int][W]::SendMessage((M 130), 0x1004, 0, 0); (@(0..($n - 1)) | ForEach-Object { $e = [F]::Item((M 130), $_, 1); "$([F]::Item((M 130), $_, 0))$(if ($e) { ".$e" })>$([F]::Item((M 130), $_, 2))" }) -join ' ' }
function Checks([int]$row) { [F]::Item((M 130), $row, 6) }
function Read-Done { WaitFor { (State) -and (State) -notmatch 'Reading' } }
function Renamed { WaitFor { (State) -match '^(Renamed|Old names|Nothing was|Stopped)' } 30000 }
function Box { $sw = [Diagnostics.Stopwatch]::StartNew()
    do { $d = [W]::FindWindow('#32770', 'Multi-rename'); if ($d -ne [IntPtr]::Zero) { return $d }; Start-Sleep -Milliseconds 40 } while ($sw.ElapsedMilliseconds -lt 3000)
    [IntPtr]::Zero }
function BoxText($d) { [W]::Text([W]::GetDlgItem($d, 0xFFFF)) }
function Answer($d, [int]$id) { [W]::PostMessage([W]::GetDlgItem($d, $id), 0x00F5, 0, 0) | Out-Null; Start-Sleep -Milliseconds 250 }
function Act([int]$a) { [W]::PostMessage($script:main, 0x111, [IntPtr](3000 + $a), [IntPtr]::Zero) | Out-Null }
$BranchView = 35; $MultiRename = 37
if (-not $Shots) { $Shots = "${TestRoot}out" }
Add-Type 'using System;using System.Runtime.InteropServices;public static class Z{[DllImport("user32.dll")]public static extern bool IsZoomed(IntPtr h);}'
function In-Front { WaitFor { [W]::GetForegroundWindow() -eq (MR) } 3000 }
function Type-Keys([int[]]$keys) { foreach ($k in $keys) { [W]::keybd_event($k, 0, 0, [UIntPtr]::Zero); [W]::keybd_event($k, 0, 2, [UIntPtr]::Zero); Start-Sleep -Milliseconds 80 } }
function Start-On([string]$dir) {
    Launch @("`"$fx\$dir`"", "`"$fx`"")
    $script:listL = $script:listL; $script:main = $script:main
}
# Marks every row but `..` and opens the window
function Ask([switch]$Key) {
    Key @(0x24, 0x28); $n = (Count) - 1; Key (@(0x2D) * $n)
    if ($Key) { Chord @(0x11) 0x4D } else { Act $MultiRename }
    [void](WaitFor { (MR) -ne [IntPtr]::Zero }); [void](Read-Done)
}
function Picture([string]$name) {
    if (-not $Shots) { return }
    Assert-TestPath $Shots
    $r = New-Object F+RECT; [void][F]::GetWindowRect((MR), [ref]$r)
    $b = New-Object Drawing.Bitmap ($r.R - $r.L), ($r.B - $r.T); $g = [Drawing.Graphics]::FromImage($b); $dc = $g.GetHdc()
    [void][F]::PrintWindow((MR), $dc, 2); $g.ReleaseHdc($dc); $b.Save("$Shots\rename-$name.png"); $g.Dispose(); $b.Dispose()
}

Clean
Make 'mix' 'a-b.txt', 'abc.txt', 'b-a.txt', 'bca.txt', 'cab.txt', 'Zed.TXT'
Make 'tree' 'one\x.txt', 'one\y.txt', 'two\x.txt', 'two\other.txt'
Make 'many' (1..3000 | ForEach-Object { '{0:d4}.txt' -f $_ })
$ErrorActionPreference = 'Stop'

try {
# Preview
Start-On 'mix'
$before = Disk 'mix'; $stamp = (Get-Item "$fx\mix").LastWriteTimeUtc
Ask -Key
Check 'Ctrl+M lists the marked files in panel order' ((Lines) -eq 'a-b.txt>a-b.txt abc.txt>abc.txt b-a.txt>b-a.txt bca.txt>bca.txt cab.txt>cab.txt Zed.TXT>Zed.TXT') "lines='$(Lines)'"
Check 'without a change there is nothing to rename' (-not (Can 1) -and (Checks 0) -eq '' -and (State) -match 'Unchanged: 6') "state='$(State)'"
Check 'it is maximized and in front' ([Z]::IsZoomed((MR)) -and (In-Front)) 'no'
# As in Total Commander: buttons, counter, places, order
Press 146; Check 'the button [C] adds a counter' ([W]::Text((M 101)) -eq '[N][C]' -and (Lines) -match '^a-b.txt>a-b1.txt abc.txt>abc2.txt') "mask='$([W]::Text((M 101)))' lines='$(Lines)'"
Put 115 '10'; Put 116 '5'; Pick 117 2
Check 'which is defined at the right' ((Lines) -match '^a-b.txt>a-b010.txt abc.txt>abc015.txt') "lines='$(Lines)'"
Put 101 '[N]'; Put 103 'b|c'; Put 104 'B|C'; $l = Lines; Press 112
Check 'several texts, and only the first place' ($l -cmatch '^a-b.txt>a-B.txt abc.txt>aBC.txt' -and (Lines) -cmatch 'abc.txt>aBc.txt') "all='$l' once='$(Lines)'"
Picture 'like-tc'
Press 112; Put 103 't'; Put 104 'x'; $l = Lines; Press 113
Check 'the extension can be left alone' ($l -match '^a-b.txt>a-b.xxx' -and (Lines) -match '^a-b.txt>a-b.txt') "with='$l' without='$(Lines)'"
Press 113; Put 103 ''; Put 104 ''; Put 101 '[C]'; Put 115 '1'; Put 116 '1'; Pick 117 0
$hd = [IntPtr][W]::SendMessage((M 130), 0x101F, 0, 0); $r = New-Object F+RECT; [void][F]::GetWindowRect($hd, [ref]$r)
Add-Type 'using System;using System.Runtime.InteropServices;public static class Y{[DllImport("user32.dll")]public static extern bool SetCursorPos(int x,int y);[DllImport("user32.dll")]public static extern void mouse_event(uint f,int x,int y,uint d,UIntPtr e);}'
function Click-Head { [void](In-Front); [void][Y]::SetCursorPos($r.L + 40, ($r.T + $r.B) / 2); Start-Sleep -Milliseconds 600; [Y]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero); [Y]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 300 }
$l = Lines; Click-Head; $up = Lines; Click-Head
Check 'a header sorts, and the counter follows' ($up -match '^a-b.txt>1.txt .*Zed.TXT>6.TXT$' -and (Lines) -match '^Zed.TXT>1.TXT .*a-b.txt>6.txt$') "first='$l' up='$up' down='$(Lines)'"
Click-Head; Put 101 '[N]'
Press 143; $d = [IntPtr]::Zero; [void](WaitFor { $script:d = [W]::FindWindow('#32770', 'Range'); $script:d -ne [IntPtr]::Zero })
[W]::SendMessage([W]::GetDlgItem($d, 101), 0xB1, 1, 3) | Out-Null; [void](WaitFor { [W]::Text([W]::GetDlgItem($d, 102)) -eq '2-3' }); $t = [W]::Text([W]::GetDlgItem($d, 102))
$b = New-Object Drawing.Bitmap 500, 300; $g = [Drawing.Graphics]::FromImage($b); $dc = $g.GetHdc(); [void][F]::PrintWindow($d, $dc, 2); $g.ReleaseHdc($dc); $b.Save("$Shots\rename-range.png"); $g.Dispose(); $b.Dispose()
[W]::PostMessage($d, 0x111, [IntPtr]1, [IntPtr]::Zero) | Out-Null; [void](WaitFor { [W]::Text((M 101)) -match 'N2-3' })
Check 'Range inserts the selected characters' ($t -eq '2-3' -and [W]::Text((M 101)) -eq '[N2-3][N]') "range='$t' mask='$([W]::Text((M 101)))'"
Put 101 '[N]'
[IO.File]::WriteAllLines("$fx\names.txt", [string[]]@('1.txt', '2.txt', '3.txt', '4.txt', '5.txt', "$([char]0xE4).txt"))
[void](In-Front); Press 119; Start-Sleep -Milliseconds 300; Type-Keys @(0x28, 0x0D); [void](WaitFor { [W]::GetForegroundWindow() -ne (MR) } 8000); Start-Sleep -Milliseconds 1500
[Windows.Forms.SendKeys]::SendWait("$fx\names.txt"); [Windows.Forms.SendKeys]::SendWait('{ENTER}')
Check 'names come from a file' ((WaitFor { (State) -match 'from the list' } 8000) -and (Lines) -match "^a-b.txt>1.txt .*Zed.TXT>$([char]0xE4).txt$") "lines='$(Lines)' state='$(State)'"
[IO.File]::Delete("$fx\names.txt")
Put 101 '[N1]_[C10+5:3]'; Put 102 'bak'
Check 'name characters, counter and extension' ((Lines) -match '^a-b.txt>a_010.bak abc.txt>a_015.bak .*Zed.TXT>Z_035.bak$') "lines='$(Lines)'"
Check 'the change can be made' ((Can 1) -and (State) -match '^To rename: 6') "state='$(State)'"
Picture 'preview'
Put 101 '[P]-[Y]-[M]-[D]-[C]'
Check 'folder name and date' ((Lines) -match ">mix-$((Get-Date).ToString('yyyy-MM-dd'))-1.bak") "lines='$(Lines)'"
Put 101 '[X]'
Check 'an unknown placeholder is reported' (-not (Can 1) -and (Checks 0) -match '\[X\] is not a placeholder') "check='$(Checks 0)'"
Put 101 'same'; Put 102 '[E]'
Check 'one name for several is reported' (-not (Can 1) -and (Checks 0) -match 'Another item') "check='$(Checks 0)'"
Put 101 'con'
Check 'so is a reserved name' (-not (Can 1) -and (Checks 0) -match 'reserved') "check='$(Checks 0)'"
Picture 'problem'
Put 101 '[N]'; Put 103 '('; Press 105
Check 'and a wrong expression' ((Checks 0) -match 'Regular expression') "check='$(Checks 0)'"
Check 'the preview wrote nothing' ((Disk 'mix') -ceq $before -and (Get-Item "$fx\mix").LastWriteTimeUtc -eq $stamp -and (Journals) -eq 0) "disk='$(Disk 'mix')'"

# Swap, three-way cycle and case only, in one go; then undo
Put 103 '^(\w)-(\w)\.|^([abc])([abc]{2})\.|^(Z)ed\.TXT$'
Put 104 '$2$4$1$3.'
$swap = Lines
Put 103 '^([abc])(-?)([abc]+)\.'; Put 104 '$3$2$1.'
$lines = Lines
Check 'swaps and a cycle are allowed' ((Can 1) -and $lines -match 'a-b.txt>b-a.txt abc.txt>bca.txt b-a.txt>a-b.txt bca.txt>cab.txt cab.txt>abc.txt') "lines='$lines' state='$(State)'"
Pick 107 1
Check 'a change of case only too' ((Lines) -cmatch 'Zed.TXT>zed.txt' -and (Can 1)) "lines='$(Lines)'"
Press 1; [void](Renamed)
$after = 'a-b.txt=b-a.txt abc.txt=cab.txt b-a.txt=a-b.txt bca.txt=abc.txt cab.txt=bca.txt zed.txt=Zed.TXT'
Check 'Rename does all of them' ((Disk 'mix') -ceq $after) "disk='$(Disk 'mix')' state='$(State)'"
Check 'and leaves no record or temporary name' ((Journals) -eq 0 -and (Temps) -eq 0) "records=$(Journals) temps=$(Temps)"
Check 'the rules start afresh with the new names' ((WaitFor { (Lines) -cmatch 'zed.txt>zed.txt' }) -and -not (Can 1) -and (Can 111)) "lines='$(Lines)'"
Check 'the panel follows' (WaitFor { (0..((Count) - 1) | ForEach-Object { [F]::Item($listL, $_, 0) }) -ccontains 'zed' }) 'old name shown'
Press 111; [void](WaitFor { (State) -match '^Old names' })
Press 121; $d = [IntPtr]::Zero; [void](WaitFor { $script:d = [W]::FindWindow('#32770', 'Result list'); $script:d -ne [IntPtr]::Zero }); $t = [W]::Text([W]::GetDlgItem($d, 101))
[W]::PostMessage($d, 0x111, [IntPtr]2, [IntPtr]::Zero) | Out-Null; [void](WaitFor { [W]::IsWindowEnabled((MR)) })
Check 'the result list names them' ($t -match 'zed\.txt') "text='$t'"
Check 'Undo gives every old name back' ((Disk 'mix') -ceq $before) "disk='$(Disk 'mix')'"

# A file that appears after the preview, and an undo that no longer fits
[void](WaitFor { (Lines) -cmatch 'Zed.TXT>Zed.TXT' }); [void](Read-Done)
Put 101 '[N]-new'; [void](WaitFor { Can 1 }); [IO.File]::WriteAllText("$fx\mix\abc-new.txt", 'late')
Press 1; $d = Box
Check 'a name taken meanwhile stops all of it' ($d -ne [IntPtr]::Zero -and (BoxText $d) -match 'Nothing was renamed' -and (Disk 'mix') -ceq ("$before abc-new.txt=late".Split(' ') | Sort-Object -CaseSensitive | Join-String -Separator ' ')) "disk='$(Disk 'mix')'"
if ($d -ne [IntPtr]::Zero) { Answer $d 2 }
[IO.File]::Delete("$fx\mix\abc-new.txt")
$blocked = -not (Can 1)
[void][W]::Front($script:main); Start-Sleep -Milliseconds 200; [void][W]::Front((MR))
Check 'back in the window the folder is looked at again' ($blocked -and (WaitFor { Can 1 })) "blocked=$blocked state='$(State)'"
Press 1; [void](WaitFor { (State) -match '^Renamed' }); $renamed = Disk 'mix'
Check 'afterwards it works' ($renamed -match 'abc-new.txt=abc.txt') "disk='$renamed'"
[IO.File]::Move("$fx\mix\abc-new.txt", "$fx\mix\moved.txt"); [IO.File]::WriteAllText("$fx\mix\abc-new.txt", 'another')
$changed = Disk 'mix'; Press 111; $d = Box
Check 'Undo refuses when a file was exchanged' ($d -ne [IntPtr]::Zero -and (BoxText $d) -match 'Something else has this name' -and (Disk 'mix') -ceq $changed) "disk='$(Disk 'mix')'"
if ($d -ne [IntPtr]::Zero) { Answer $d 2 }

# Presets
Put 101 '[C:3]'; Put 108 'Numbers'; Press 109
Check 'a preset is saved' (WaitFor { (Test-Path $env:FERRUM_SETTINGS) -and (Get-Content $env:FERRUM_SETTINGS -Raw) -match "rename_preset=Numbers\t\[C:3\]" }) 'not in the settings'
Press 2; [void](WaitFor { (MR) -eq [IntPtr]::Zero }); Quit
Start-On 'tree'
Act $BranchView; [void](WaitFor { (Count) -eq 5 }); Ask
Pick 108 0
Check 'and is there after a restart' ((Lines) -match '>001.txt .*>004.txt') "lines='$(Lines)'"

# Several folders
Put 101 'z'
Check 'one name twice in one folder is a problem' (-not (Can 1)) "state='$(State)'"
Put 101 '[P]-[N]'; [void](WaitFor { Can 1 }); Press 1; [void](Renamed)
Check 'files are renamed in their own folders' ((Disk 'tree') -ceq 'one\one-x.txt=one\x.txt one\one-y.txt=one\y.txt two\two-other.txt=two\other.txt two\two-x.txt=two\x.txt') "disk='$(Disk 'tree')'"
Check 'the branch view follows' (WaitFor { (Count) -eq 5 -and @(1..4 | Where-Object { [F]::Item($listL, $_, 0) -match '^(one|two)-' }).Count -eq 4 }) 'old names shown'
Press 2; Quit

# Stop in the middle
Start-On 'many'; Ask
Put 101 '[C2:4]'; [void](WaitFor { Can 1 } 10000)
$all = Disk 'many'
Press 1; [void](WaitFor { (State) -match 'Renaming: [1-9]' }); Press 2
[void](WaitFor { (State) -match '^(Stopped|Renamed)' } 30000)
$files = @([IO.Directory]::GetFiles("$fx\many")); $stopped = State
Check 'Stop leaves part of them, none lost' ($stopped -match '^Stopped' -and $files.Count -eq 3000 -and (Test-Path "$fx\many\3001.txt")) "state='$stopped' files=$($files.Count)"
$d = [W]::FindWindow('#32770', 'Multi-rename'); if ($d -ne [IntPtr]::Zero) { Answer $d 2 }
[void](WaitFor { Can 111 }); Press 111; [void](WaitFor { (State) -match '^Old names' } 30000)
Check 'Undo takes the part back' ((Disk 'many') -ceq $all) "state='$(State)'"

# Killed in the middle, then started again
[void](Read-Done); Put 101 '[C2:4]'; [void](WaitFor { Can 1 } 10000); Press 1
[void](WaitFor { [IO.File]::Exists("$fx\many\3001.txt") }); $p.Kill(); $p.WaitForExit()
$files = @([IO.Directory]::GetFiles("$fx\many")).Count; $half = Disk 'many'
Check 'a killed rename leaves its record' ($files -eq 3000 -and (Journals) -eq 1 -and $half -cne $all) "files=$files records=$(Journals)"
$script:p = Start-Process $Exe -ArgumentList "`"$fx\many`"", "`"$fx`"" -PassThru
$d = Dialog; $t = if ($d -ne [IntPtr]::Zero) { BoxText $d } else { '' }
Check 'the next start explains it and asks' ($t -match 'Renaming was interrupted' -and $t -match 'old names back' -and (Disk 'many') -ceq $half) "text='$t'"
if ($d -ne [IntPtr]::Zero) { Answer $d 6 }
Check 'Yes gives the old names back' (WaitFor { (Disk 'many') -ceq $all -and (Journals) -eq 0 } 30000) "records=$(Journals)"
$p.Refresh(); $script:main = $p.MainWindowHandle; Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Clean
if ((Test-Path $jobs) -and -not (Get-ChildItem $jobs)) { Remove-Item $jobs }
Write-Host "$failures failure(s)"
exit $failures
