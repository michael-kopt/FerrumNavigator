# M8: paths beyond 260 characters, here and through a share. Run with pwsh -STA.
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.IO.Compression.FileSystem
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'paths-fixture'
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-paths-$PID.ini"
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
$part = 'a folder with quite a long name, number'
$deep = "$fx\left\" + ((1..8 | ForEach-Object { "$part $_" }) -join '\')
[void][IO.Directory]::CreateDirectory("$deep\inner"); [void][IO.Directory]::CreateDirectory("$fx\right")
[IO.File]::WriteAllText("$deep\one.txt", 'one'); [IO.File]::WriteAllText("$deep\two.txt", 'two'); [IO.File]::WriteAllText("$deep\inner\three.txt", 'three')
Write-Host "INFO $($deep.Length) characters"
function Act([int]$a) { [W]::PostMessage($script:main, 0x111, [IntPtr](3000 + $a), [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 200 }
function Go([string]$path) { [W]::SendMessage($script:main, 0x111, [IntPtr]3013, [IntPtr]::Zero) | Out-Null; $e = Ctl 5 0; [W]::SetText($e, 0x0C, [IntPtr]::Zero, $path) | Out-Null; Key @(0x0D) $e; Wait }
function Status { [W]::Text($script:statusL) }
function Names { @(0..((Count) - 1) | ForEach-Object { [F]::Item($listL, $_, 0) }) }
function To([string]$path) { [W]::SetText((C 101), 0x0C, [IntPtr]::Zero, $path) | Out-Null }
function Ask([int]$a) { Act $a; [void](WaitFor { Shown 101 }) }
function Prompt([string]$text) { $e = Ctl 4 0; [W]::SetText($e, 0x0C, [IntPtr]::Zero, $text) | Out-Null; [W]::PostMessage($e, 0x100, [IntPtr]0x0D, [IntPtr]1) | Out-Null; Start-Sleep -Milliseconds 300 }
function Text([string]$p) { if ([IO.File]::Exists($p)) { [IO.File]::ReadAllText($p) } }
function Dismiss { $d = [W]::FindWindow('#32770', 'Ferrum Navigator'); if ($d -ne [IntPtr]::Zero) { [W]::PostMessage($d, 0x111, [IntPtr]2, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 250 } }
$shell = New-Object -ComObject Shell.Application
function Run-In([string]$where, [string]$label) {
    Go $where
    Check "$label opens by its typed path" ((Names) -contains 'inner' -and (Names) -contains 'one' -and [W]::Text($pathL) -like "*number 8") "path='$([W]::Text($pathL))' status='$(Status)'"
    Goto 'inner'; Key @(0x0D); Wait
    Check '  Enter goes deeper' ((Names) -contains 'three') "names=$((Names) -join ', ')"
    Key @(0x08); Wait
    Check '  Backspace comes back, cursor on the folder' ([F]::Item($listL, (Focused), 0) -eq 'inner') "cursor='$([F]::Item($listL, (Focused), 0))'"
    Goto 'one'; Act 25; $v = { [V]::FindWindowW('FerrumViewer', [IntPtr]::Zero) }
    Check '  F3 shows a file' (WaitFor { (& $v) -ne [IntPtr]::Zero }) 'no viewer'
    [W]::PostMessage((& $v), 0x10, 0, 0) | Out-Null; [void](WaitFor { (& $v) -eq [IntPtr]::Zero })
    Act 29; $f = { [W]::FindWindow('#32770', 'New folder') }; [void](WaitFor { (& $f) -ne [IntPtr]::Zero }); [void][W]::SetText([W]::GetDlgItem((& $f), 101), 0x0C, [IntPtr]::Zero, 'made'); [void][W]::PostMessage([W]::GetDlgItem((& $f), 1), 0xF5, 0, 0)
    Check '  F7 makes a folder' (WaitFor { [IO.Directory]::Exists("$deep\made") }) "status='$(Status)'"; Dismiss
    [void](WaitFor { (Names) -contains 'two' }); Goto 'two'; Act 34; Prompt 'renamed.txt'
    Check '  a rename works' (WaitFor { (Text "$deep\renamed.txt") -eq 'two' }) "status='$(Status)'"; Dismiss
    Goto 'inner'; Ask 27; To "$fx\right\"; Click 1; [void](Closed)
    Check '  F5 copies out of it' (WaitFor { (Text "$fx\right\inner\three.txt") -eq 'three' }) 'not copied'
    Goto 'one'; Ask 27; To "$where\made\"; Click 1; [void](Closed)
    Check '  and into it' (WaitFor { (Text "$deep\made\one.txt") -eq 'one' }) 'not copied'
    Goto 'inner'; Ask 39; To "$fx\right\deep.zip"; Click 1; [void](Closed)
    $ok = WaitFor { Test-Path "$fx\right\deep.zip" }; $names = ''
    if ($ok) { $a = [IO.Compression.ZipFile]::OpenRead("$fx\right\deep.zip"); $names = ($a.Entries | ForEach-Object FullName) -join ','; $a.Dispose() }
    Check '  Alt+F5 packs from it' ($names -match 'inner/three\.txt') "names='$names'"
    Act 35; [void](WaitFor { (Status) -match 'All subfolders' })
    Check '  the branch view lists it' ((Names) -contains 'three') "names=$((Names) -join ', ')"
    Act 35; Start-Sleep -Milliseconds 300; Wait
    [IO.File]::WriteAllText("$deep\late.txt", 'late')
    Check '  a new file appears by itself' (WaitFor { (Names) -contains 'late' }) "names=$((Names) -join ', ')"
    Goto 'late'; Act 33; $d = Dialog; if ($d -ne [IntPtr]::Zero) { [W]::PostMessage([W]::GetDlgItem($d, 6), 0x00F5, 0, 0) | Out-Null }
    if ($where -notmatch '^\\\\') { Check '  deleting for good works' (WaitFor { -not [IO.File]::Exists("$deep\late.txt") }) "status='$(Status)'" }
    else { Start-Sleep -Milliseconds 900; $t = [W]::Text([W]::GetDlgItem((Dialog), 0xFFFF)); Check '  deleting for good is refused, with the reason' ([IO.File]::Exists("$deep\late.txt") -and $t -match 'longer than 260') "text='$t'"; [IO.File]::Delete("$deep\late.txt") }
    Dismiss
    # The Recycle Bin takes no path this long: it must be said, not deleted for good
    $binBefore = @($shell.Namespace(10).Items() | Where-Object { $_.Name -like 'renamed*' -and $_.ExtendedProperty('System.Recycle.DeletedFrom') -like '*paths-fixture*' }).Count
    Goto 'renamed'; Act 30; $d = Dialog; [W]::PostMessage([W]::GetDlgItem($d, 6), 0x00F5, 0, 0) | Out-Null; Start-Sleep -Milliseconds 1200
    $t = [W]::Text([W]::GetDlgItem((Dialog), 0xFFFF))
    $kept = [IO.File]::Exists("$deep\renamed.txt"); $bin = @($shell.Namespace(10).Items() | Where-Object { $_.Name -like 'renamed*' -and $_.ExtendedProperty('System.Recycle.DeletedFrom') -like '*paths-fixture*' }).Count
    Check '  F8 keeps the file and says why, or it is in the Recycle Bin' (($kept -and $t -match 'cannot go to the Recycle Bin|longer than 260') -or (-not $kept -and $bin -gt $binBefore)) "kept=$kept bin=$binBefore,$bin text='$t'"
    Dismiss
    # The same again from the start
    if ([IO.File]::Exists("$deep\renamed.txt")) { [IO.File]::Delete("$deep\renamed.txt") }; [IO.File]::WriteAllText("$deep\two.txt", 'two')
    if ([IO.Directory]::Exists("$deep\made")) { [IO.Directory]::Delete("$deep\made", $true) }
    Remove-Item "$fx\right\*" -Recurse -Force; [void](WaitFor { (Names) -contains 'two' })
}
$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx\left`"", "`"$fx\right`"")
Run-In $deep 'a long path'
Run-In (To-Share $deep) 'a long path on a share'
Go "$(To-Share $fx)\left"; Key @(0x08); Wait
Check 'Backspace on a share goes up' ((Names) -contains 'right') "names=$((Names) -join ', ')"
Quit
$script:p = Start-Process $Exe -PassThru; Start-Sleep -Milliseconds 1500; $p.Refresh(); $script:main = $p.MainWindowHandle; $pathL = Ctl 0 0
Check 'the share is there again after a restart' ([W]::Text($pathL) -match 'localhost') "path='$([W]::Text($pathL))'"
Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Remove-Item $fx -Recurse -Force
if ((Test-Path "$TestWork\jobs") -and -not (Get-ChildItem "$TestWork\jobs")) { Remove-Item "$TestWork\jobs" }
Write-Host "$failures failure(s)"
exit $failures
