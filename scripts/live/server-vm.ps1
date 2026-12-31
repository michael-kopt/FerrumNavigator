# The server for the suites "server" and "docker", in the virtual machine only: run-vm.ps1
# starts it there with administrator rights before the suite, and with -Stop
# afterwards. It needs the Windows feature "OpenSSH Server". Makes an account
# for the test and runs the service sshd for 127.0.0.1 only; -Stop deletes the
# account and puts back what was there.
param([switch]$Stop)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'guard.ps1')
$marker = "${TestRoot}server-in-vm.txt"
if (-not [IO.File]::Exists($marker)) { 'only for the virtual machine'; exit 1 }
$user = 'fnserver'; $base = "${TestRoot}server"; $srv = "$base\root"
$conf = "$env:ProgramData\ssh\sshd_config"; $before = "$base\sshd_config.before"
function Undo {
    Stop-Service sshd -Force -ErrorAction Ignore
    if ([IO.File]::Exists($before)) { [IO.File]::Copy($before, $conf, $true) } elseif ([IO.File]::Exists($conf)) { [IO.File]::Delete($conf) }
    $account = Get-LocalUser $user -ErrorAction Ignore
    if ($account) {
        if ([IO.Directory]::Exists("$srv\etc\closed")) { icacls "$srv\etc\closed" /remove:d $user | Out-Null }
        Remove-LocalUser $user
    }
    # Sessions end a little after the service, and hold the profile until then.
    Get-Process -IncludeUserName -ErrorAction Ignore | Where-Object UserName -eq "$env:COMPUTERNAME\$user" | Stop-Process -Force -ErrorAction Ignore
    $mine = { Get-CimInstance Win32_UserProfile | Where-Object { (Split-Path $_.LocalPath -Leaf) -match "^$user(\.|$)" } }
    foreach ($one in & $mine) {
        # sshd leaves the registry of the account loaded.
        foreach ($hive in "$($one.SID)_Classes", $one.SID) { reg unload "HKU\$hive" 2>&1 | Out-Null }
        # Otherwise the next run does it, after a restart of the machine.
        try { $one | Remove-CimInstance } catch { "left for the next run: $($one.LocalPath)" }
    }
    if ([IO.Directory]::Exists($base)) { [IO.Directory]::Delete($base, $true) }
}
if ($Stop) { Undo; [IO.File]::Delete($marker); 'stopped'; exit 0 }
if (-not (Get-Service sshd -ErrorAction Ignore)) { [IO.File]::Delete($marker); 'OpenSSH Server is not installed'; exit 1 }
# Left by a run that was cut short.
if ([IO.Directory]::Exists($base)) { Undo }

foreach ($d in "$srv\etc\ssh", "$srv\etc\closed", "$srv\home\sub") { [void][IO.Directory]::CreateDirectory($d) }
[IO.File]::WriteAllText("$srv\etc\hostname", "fntest`n")
foreach ($i in 1..45) { [IO.File]::WriteAllText("$srv\etc\file$i.conf", "$i") }
[IO.File]::WriteAllText("$srv\home\sub\deep.txt", 'deep'); [IO.File]::WriteAllText("$srv\home\odd$([char]0xF05C)name.txt", 'odd')
if ([IO.File]::Exists($conf)) { [IO.File]::Copy($conf, $before) } else { [void][IO.Directory]::CreateDirectory((Split-Path $conf)) }
[void](New-LocalUser $user -Password (ConvertTo-SecureString 'right-Pass1' -AsPlainText -Force) -PasswordNeverExpires)
Add-LocalGroupMember -SID S-1-5-32-545 -Member $user
icacls $srv /grant "${user}:(OI)(CI)RX" | Out-Null
# The suite looks at the results from outside.
icacls "$srv\home" /grant "${user}:(OI)(CI)M" '*S-1-5-32-545:(OI)(CI)M' | Out-Null
icacls "$srv\etc\closed" /deny "${user}:(OI)(CI)F" | Out-Null
$slash = $TestRoot.Replace('\', '/')
# The suite makes the key.
[IO.File]::WriteAllText($conf, @"
Port 22022
Port 22023
Port 22024
ListenAddress 127.0.0.1
AllowUsers $user
StrictModes no
AuthorizedKeysFile ${slash}work/server-fixture/plain.pub
ChrootDirectory ${slash}server/root
Subsystem sftp sftp-server.exe
# For commands: Windows runs none in a root folder of its own.
Match LocalPort 22023
  ChrootDirectory none
# A server without SFTP, for the suite "docker".
Match LocalPort 22024
  ChrootDirectory none
  ForceCommand ${slash}docker/shell.exe
"@)
Start-Service sshd
"sshd: $((Get-Service sshd).Status)"
