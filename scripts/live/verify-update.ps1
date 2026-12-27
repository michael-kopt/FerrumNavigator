# M8: the opt-in check for a newer version, against a server on this PC. Run with pwsh -STA.
param([string]$Exe, [string]$Root, [string]$Shots)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type 'using System; using System.Text; using System.Runtime.InteropServices; public static class M {
[DllImport("user32.dll")] public static extern IntPtr GetMenu(IntPtr h); [DllImport("user32.dll")] public static extern int GetMenuItemCount(IntPtr m);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetMenuStringW(IntPtr m, uint i, StringBuilder s, int n, uint f);
[DllImport("user32.dll")] public static extern uint GetMenuState(IntPtr m, uint i, uint f);
public static string Bar(IntPtr h) { var m = GetMenu(h); var all = new StringBuilder(); for (uint i = 0; i < GetMenuItemCount(m); i++) { var s = new StringBuilder(200); GetMenuStringW(m, i, s, 200, 0x400); all.Append(s).Append("|"); } return all.ToString().Replace("&", ""); }
public static bool Ticked(IntPtr h, uint id) { return (GetMenuState(GetMenu(h), id, 0) & 8) != 0; } }'
$fx = Join-Path $Root 'update-fixture'; Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory $fx | Out-Null
$ini = Join-Path $TestWork "ferrum-update-$PID.ini"; $env:FERRUM_SETTINGS = $ini
$state = [hashtable]::Synchronized(@{ answer = ''; seen = [Collections.ArrayList]::Synchronized([Collections.ArrayList]::new()); listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0) })
$state.listener.Start(); $env:FERRUM_UPDATE_PORT = $state.listener.LocalEndpoint.Port
$shellPs = [PowerShell]::Create().AddScript({ param($s) try { while ($true) { $c = $s.listener.AcceptTcpClient(); $io = $c.GetStream(); $b = [byte[]]::new(4096); $n = $io.Read($b, 0, 4096); [void]$s.seen.Add([Text.Encoding]::ASCII.GetString($b, 0, $n)); $a = [Text.Encoding]::ASCII.GetBytes($s.answer); $io.Write($a, 0, $a.Length); $c.Close() } } catch {} }).AddArgument($state)
$run = $shellPs.BeginInvoke()
$repo = 'https://github.com/michael-kopt/FerrumNavigator/releases'
function Answers([string]$to, [string]$status = '302 Found') { $script:state.answer = "HTTP/1.1 $status`r`n$(if ($to) { "Location: $to`r`n" })Content-Length: 0`r`nConnection: close`r`n`r`n" }
function Menu([int]$id) { [W]::PostMessage($script:main, 0x111, [IntPtr]$id, [IntPtr]::Zero) | Out-Null }
function Bar { [M]::Bar($script:main) }
function Say([int]$button = 2) { $d = Dialog; if ($d -eq [IntPtr]::Zero) { return '' }; $text = [W]::Text([W]::GetDlgItem($d, 0xFFFF)); [W]::PostMessage($d, 0x111, [IntPtr]$button, [IntPtr]::Zero) | Out-Null; [void](WaitFor { -not [W]::IsWindowVisible($d) }); $text }
function Seen { $script:state.seen.Count }
function Ini { Get-Content $ini -Raw }
$TOGGLE = 4006; $NOW = 4007; $SHOW = 4008; $NO = 7; $OK = 2
$ErrorActionPreference = 'Stop'
try {
Answers "$repo/tag/v9.1.0"
Launch @("`"$fx`"", "`"$fx`""); Start-Sleep -Milliseconds 700
Check 'by default nothing is asked' ((Seen) -eq 0 -and -not ((Test-Path $ini) -and (Ini) -match 'update_check=1') -and (Bar) -notmatch 'available') "seen=$(Seen) bar='$(Bar)'"
Choose $TOGGLE
Check 'once switched on, a newer version shows in the menu bar' ((WaitFor { (Bar) -match 'Version 9\.1\.0 is available' }) -and ((Test-Path $ini) -and (Ini) -match 'update_check=1') -and (Seen) -eq 1) "seen=$(Seen) bar='$(Bar)'"
$request = $state.seen[0]
Check 'the request says no more than it has to' ($request -match '^HEAD /michael-kopt/FerrumNavigator/releases/latest HTTP/1\.1' -and $request -match 'User-Agent: FerrumNavigator\r' -and $request -notmatch '(?i)cookie|referer|authorization|0\.1\.0') $request
Write-Host "INFO $(($request.Trim() -replace '\r\n', ' / '))"
Check 'and no window came up' ([W]::FindWindow('#32770', 'Ferrum Navigator') -eq [IntPtr]::Zero) 'a dialog'
Menu $SHOW; $text = Say $NO
Check 'the item offers the page and says what does not happen' ($text -match 'Version 9\.1\.0 is available\. You have \d' -and $text -match 'Nothing is downloaded or replaced') "text='$text'"
Quit
Launch @("`"$fx`"", "`"$fx`""); Start-Sleep -Milliseconds 700
Check 'a second start on the same day does not ask, but still shows it' ((Seen) -eq 1 -and (Bar) -match '9\.1\.0') "seen=$(Seen) bar='$(Bar)'"

$own = [regex]::Match([W]::Text($main), '\d+\.\d+\.\d+').Value
Answers "$repo/tag/v$own"; Menu $NOW; $text = Say $OK
Check 'asked for, the latest version is confirmed, and the item goes' ($text -match "latest version, $own" -and (Bar) -notmatch 'available') "text='$text' bar='$(Bar)'"
Answers $repo; Menu $NOW; $text = Say $OK
Check 'nothing published yet' ($text -match 'No version has been published') "text='$text'"
Answers 'https://example.com/tag/v9.9.9'; Menu $NOW; $text = Say $OK
Check 'another address is not believed' ($text -match 'another project' -and (Bar) -notmatch 'available') "text='$text'"
Answers '' '404 Not Found'; Menu $NOW; $text = Say $OK
Check 'an error is told when asked for' ($text -match 'status 404') "text='$text'"
Quit

# A day later, offline
$state.listener.Stop()
$stateFile = $ini -replace '\.ini$', '-state.ini'; [IO.File]::WriteAllText($stateFile, ((Get-Content $stateFile -Raw) -replace 'update_checked=\d+', 'update_checked=1000'))
$sw = [Diagnostics.Stopwatch]::StartNew(); Launch @("`"$fx`"", "`"$fx`""); $before = Seen; Start-Sleep -Milliseconds 2500
Check 'offline the start is quiet' ([W]::FindWindow('#32770', 'Ferrum Navigator') -eq [IntPtr]::Zero -and (Seen) -eq $before) 'a dialog'
$sw.Restart(); Key @(0x24); Check 'and the panels answer' ($sw.ElapsedMilliseconds -lt 200) "$($sw.ElapsedMilliseconds) ms"
Menu $NOW; $text = Say $OK
Check 'asked for, it says why it failed' ($text -match 'Could not look for a newer version:\s+\S') "text='$text'"
Write-Host "INFO offline: $($text -replace '\s+', ' ')"
# Switched off in the file while it runs
[IO.File]::WriteAllText($ini, ((Ini) -replace 'update_check=1', 'update_check=0')); Quit
Check 'switching it off in the file holds' ((Ini) -match 'update_check=0') ((Ini) -replace '\s+', ' ')
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }; $state.listener.Stop(); $shellPs.Dispose(); $env:FERRUM_UPDATE_PORT = $null }
$ErrorActionPreference = 'Continue'
Remove-Item "$($ini -replace '\.ini$')*" -ErrorAction SilentlyContinue; Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
if ((Test-Path "$TestWork\jobs") -and -not (Get-ChildItem "$TestWork\jobs")) { Remove-Item "$TestWork\jobs" }
Write-Host "$failures failure(s)"
exit $failures
