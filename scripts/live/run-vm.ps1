# Runs the live suites in the virtual machine, not on this PC, and shows what failed.
#   pwsh -File scripts\live\run-vm.ps1 [-Exe <path>] [-Names m2,copy]
# The machine must be on, with the test account signed in and unlocked. In it,
# C:\FerrumNavigator has the fixtures and PowerShell 7. What is special to a
# machine is in local\vm.psd1, see vm.ps1.
param([string]$Exe, [string[]]$Names)
. (Join-Path $PSScriptRoot 'suites.ps1')
. (Join-Path $PSScriptRoot 'vm.ps1')
if (-not $Exe) { $Exe = Join-Path $PSScriptRoot '..\..\dist\dev\fn.exe' }
$Exe = (Resolve-Path $Exe).Path; $WinRar = $Vm.WinRar
$Names = if ($Names) { @($Names -split ',') } else { $Suites }
$id = Get-Date -Format 'MMdd-HHmmss'; $fn = 'C:\FerrumNavigator'
$local = "${LocalRoot}\out\vm-$id"; [void][IO.Directory]::CreateDirectory("$local\scripts")
# Right after signing in, the part of VMware Tools that reaches the desktop is not there yet.
$wait = [Diagnostics.Stopwatch]::StartNew()
do { $r = Guest 40 listProcessesInGuest; $ready = -not $VmExit -and $r -match 'explorer\.exe' -and $r -match "owner=[^,]*\\$([regex]::Escape($VmUser.UserName)), cmd=vmtoolsd\.exe"; if (-not $ready) { Start-Sleep 5 } } while (-not $ready -and $wait.Elapsed.TotalSeconds -lt 60)
if (-not $ready) { throw "the machine is not ready: $($r -split "`n" | Select-Object -Last 1)" }
if ((Guest 20 fileExistsInGuest "$fn\pwsh\pwsh.exe") -notmatch 'file exists') { throw 'no PowerShell 7 in the machine: it was set back to a snapshot without it' }
Copy-Item "$PSScriptRoot\*.ps1", "$PSScriptRoot\*.cs" "$local\scripts" -Exclude vm.ps1, run-vm.ps1, run-all.ps1
Compress-Archive "$local\scripts" "$local\scripts.zip"
$go = @"
`$fn='$fn'; `$out="`$fn\out\$id"; [void][IO.Directory]::CreateDirectory(`$out); `$env:PATH="`$fn\pwsh;`$env:PATH"; `$env:FERRUM_TEST_ROOT=`$fn
Add-Type 'using System.Runtime.InteropServices;public static class A{[DllImport("kernel32.dll")]public static extern uint SetThreadExecutionState(uint f);}'
[void][A]::SetThreadExecutionState([uint32]2147483651)   # the screen stays on while this runs
Expand-Archive "`$fn\scripts-$id.zip" `$fn -Force
if (Test-Path "`$fn\docker.zip") { Remove-Item "`$fn\docker" -Recurse -Force -ErrorAction SilentlyContinue; Expand-Archive "`$fn\docker.zip" `$fn -Force; Remove-Item "`$fn\docker.zip" }
if (Test-Path "`$fn\s3-tools.zip") { Remove-Item "`$fn\s3-tools" -Recurse -Force -ErrorAction SilentlyContinue; [void][IO.Directory]::CreateDirectory("`$fn\s3-tools"); tar.exe -xf "`$fn\s3-tools.zip" -C "`$fn\s3-tools"; Remove-Item "`$fn\s3-tools.zip" }
. "`$fn\scripts\suites.ps1"
Remove-Item "`$fn\work\*" -Recurse -Force -ErrorAction SilentlyContinue
foreach(`$n in '$($Names -join "','")'){
  `$a = (Get-SuiteArguments `$n `$fn '$WinRar') -join ' '
  `$sw=[Diagnostics.Stopwatch]::StartNew()
  `$q=Start-Process "`$fn\pwsh\pwsh.exe" "-STA -NoProfile -ExecutionPolicy Bypass -File `$fn\scripts\verify-`$n.ps1 -Exe `$fn\fn-$id.exe `$a" -PassThru -NoNewWindow -RedirectStandardOutput "`$out\`$n.log" -RedirectStandardError "`$out\`$n.err"
  `$null=`$q.Handle; `$over=-not `$q.WaitForExit(240000); if(`$over){ `$q.Kill(`$true); Get-Process "fn-$id" -ErrorAction Ignore | Stop-Process -Force }
  `$l=@(Get-Content "`$out\`$n.log"); "`$n `$(if(`$over){'TIMEOUT'}else{"exit=`$(`$q.ExitCode)"}) pass=`$(@(`$l -cmatch '^PASS').Count) sec=`$([int]`$sw.Elapsed.TotalSeconds)" | Add-Content "`$out\summary.txt"
  @(`$l -cmatch '^FAIL') + @(Get-Content "`$out\`$n.err" | Select-Object -First 5) | Add-Content "`$out\summary.txt" }
'done' | Add-Content "`$out\summary.txt"
"@
[IO.File]::WriteAllText("$local\go.ps1", $go)
foreach ($c in @("$local\scripts.zip", "$fn\scripts-$id.zip"), @("$local\go.ps1", "$fn\go-$id.ps1"), @($Exe, "$fn\fn-$id.exe")) { $r = Guest 60 copyFileFromHostToGuest $c[0] $c[1]; if ($VmExit) { throw "copying $($c[0]): $r" } }
if ('docker' -in $Names) {
  & "$PSScriptRoot\docker\pack.ps1" "$local\docker"; Compress-Archive "$local\docker" "$local\docker.zip"
  $r = Guest 60 copyFileFromHostToGuest "$local\docker.zip" "$fn\docker.zip"; if ($VmExit) { throw "copying docker.zip: $r" }
}
# weed.exe of SeaweedFS, and the unpacked AWS CLI in the folder aws; both stay in the machine.
if ('s3' -in $Names -and (Test-Path "${LocalRoot}\s3-tools.zip") -and (Guest 20 fileExistsInGuest "$fn\s3-tools\weed.exe") -notmatch 'file exists') {
  $r = Guest 120 copyFileFromHostToGuest "${LocalRoot}\s3-tools.zip" "$fn\s3-tools.zip"; if ($VmExit) { throw "copying s3-tools.zip: $r" }
}
# The server of the suites "server" and "docker" needs administrator rights, the suite does not.
function Server([string]$More) {
  [void](Guest 120 runProgramInGuest 'C:\Windows\System32\cmd.exe' "/c set FERRUM_TEST_ROOT=$fn&& $fn\pwsh\pwsh.exe -NoProfile -ExecutionPolicy Bypass -File $fn\scripts\server-vm.ps1 $More > $fn\out\server-vm.log 2>&1")
  $bad = $VmExit; [void](Guest 20 copyFileFromGuestToHost "$fn\out\server-vm.log" "$local\server-vm$More.log")
  if ($bad) { throw "the SSH server in the machine: $(Get-Content "$local\server-vm$More.log" -Raw)" }
}
$withServer = 'server' -in $Names -or 'docker' -in $Names
if ($withServer) {
  [IO.File]::WriteAllText("$local\vm.txt", 'virtual machine')
  foreach ($c in @("$local\vm.txt", "$fn\server-in-vm.txt"), @("$local\scripts\server-vm.ps1", "$fn\scripts\server-vm.ps1"), @("$local\scripts\guard.ps1", "$fn\scripts\guard.ps1")) { $r = Guest 30 copyFileFromHostToGuest $c[0] $c[1]; if ($VmExit) { throw "copying $($c[0]): $r" } }
  Server
}
try {
$r = Guest 30 runProgramInGuest -noWait -activeWindow -interactive "$fn\pwsh\pwsh.exe" -NoProfile -ExecutionPolicy Bypass -File "$fn\go-$id.ps1"; if ($VmExit) { throw "starting: $r" }
$sw = [Diagnostics.Stopwatch]::StartNew(); $sum = "$local\summary.txt"
while ($sw.Elapsed.TotalMinutes -lt 30) { Start-Sleep 10; [void](Guest 20 copyFileFromGuestToHost "$fn\out\$id\summary.txt" $sum); if ((Test-Path $sum) -and (Get-Content $sum -Tail 1) -eq 'done') { break } }
} finally { if ($withServer) { Server '-Stop' } }
if ('tabs' -in $Names) { foreach ($n in 'tabs-menu', 'tabs-split', 'tabs-fit', 'tabs-dark', 'tabs-moved') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\$n.png" "$local\$n.png") } }
if ('queue' -in $Names) { foreach ($n in 'queue-ask', 'queue-ask-all', 'queue-bar', 'queue-marked', 'queue-progress', 'queue-list', 'queue-light', 'queue-dark') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\$n.png" "$local\$n.png") } }
if ('rar' -in $Names) { [void](Guest 30 copyFileFromGuestToHost "$fn\out\rar-password.png" "$local\rar-password.png") }
if ('scale' -in $Names) { foreach ($n in 1..4) { [void](Guest 30 copyFileFromGuestToHost "$fn\out\scale-$n.png" "$local\scale-$n.png") } }
if ('sync' -in $Names) { foreach ($n in 'sync-like-tc', 'sync-asymmetric', 'sync-both') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\$n.png" "$local\$n.png") } }
if ('syncrun' -in $Names) { foreach ($n in ,'copy-stopped') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\$n.png" "$local\$n.png") } }
if ('rename' -in $Names) { foreach ($n in 'rename-like-tc', 'rename-range', 'rename-problem', 'rename-preview') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\$n.png" "$local\$n.png") } }
if ('look' -in $Names) { foreach ($n in 'light','dark','space','branch','branch-dark','pack-light','ask-dark','pack-dark','find-dark','rename-dark','sync-dark','transfers-dark','ask-light','find-light','rename-light','sync-light') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\look-$n.png" "$local\look-$n.png") } }
if ('settings' -in $Names) { foreach ($n in 'display-dark','programs-dark','general-dark','colors-dark','icons-none','icons-original','display-light','menu-dark','menu-light') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\settings-$n.png" "$local\settings-$n.png") } }
if ('menus' -in $Names) { foreach ($n in 'menus-mark', 'menus-view', 'menus-view-dark') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\$n.png" "$local\$n.png") } }
if ('quick' -in $Names) { foreach ($n in 'quick-light', 'quick-folder', 'quick-inside', 'quick-menu', 'quick-dark') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\$n.png" "$local\$n.png") } }
if ('dialogs' -in $Names) { foreach ($n in 'folder', 'folder-menu', 'delete', 'conflict', 'separator', 'counting', 'folder-light', 'delete-light', 'forever', 'forever-light', 'told') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\dialogs-$n.png" "$local\dialogs-$n.png") } }
if ('picture' -in $Names) { foreach ($n in 'plain', 'right', 'turned', 'broken', 'heic', 'missing', 'quick', 'quick-broken') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\picture-$n.png" "$local\picture-$n.png") } }
if ('editor' -in $Names) { foreach ($n in 'text-dark', 'found-dark', 'replace-dark', 'forget-dark', 'ask-dark', 'hex-dark', 'viewer-dark', 'viewer-light', 'light') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\editor-$n.png" "$local\editor-$n.png") } }
if ('mouse' -in $Names) { foreach ($n in 'mouse-rename', 'mouse-hidden', 'theme-light', 'theme-dark') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\$n.png" "$local\$n.png") } }
if ('phonelink' -in $Names) { foreach ($n in 'menu', 'explorer', 'move') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\phonelink-$n.png" "$local\phonelink-$n.png") } }
if ('device' -in $Names) { foreach ($n in 'menu', 'panel', 'delete') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\device-$n.png" "$local\device-$n.png") } }
if ('docker' -in $Names) { foreach ($n in 'window', 'bare', 'panel', 'delete', 'off', 'server', 'far', 'far-panel', 'sudo', 'root', 'root-ask', 'root-far', 'menu', 'new-file', 'properties', 'drives', 'disconnect', 'on-the-server', 'through-this-computer', 'command', 'locked') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\docker-$n.png" "$local\docker-$n.png") } }
if ('webdav' -in $Names) { foreach ($n in 'certificate', 'password', 'works', 'panel', 'changed', 'plain', 'wrong') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\webdav-$n.png" "$local\webdav-$n.png") } }
if ('s3' -in $Names) { foreach ($n in 'none', 'cue', 'window', 'sso', 'works', 'panel', 'buckets', 'missing') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\s3-$n.png" "$local\s3-$n.png") } }
if ('server' -in $Names) { foreach ($n in 'menu', 'trust', 'panel', 'password', 'wrong', 'window', 'terminal', 'quick', 'changed', 'names', 'lost', 'multi-rename', 'sync', 'several', 'permissions', 'delete', 'conflict', 'upload', 'upload2', 'exit', 'lost-edit', 'connections', 'new', 'command', 'test-2', 'test-3', 'test-4', 'test-6') { [void](Guest 30 copyFileFromGuestToHost "$fn\out\server-$n.png" "$local\server-$n.png") } }
foreach ($n in $Names) { [void](Guest 20 copyFileFromGuestToHost "$fn\out\$id\$n.log" "$local\$n.log") }
"after $([int]$sw.Elapsed.TotalSeconds) s, logs in $local"; Get-Content $sum
