# Checks signing in through Windows' ssh.exe against a server in a container.
# Everything it makes is in local\ssh; the user's own .ssh folder is not used.
param([int]$Port = 22022, [switch]$Keep)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..\..\..").Path
$work = Join-Path $root 'local\ssh'
$name = 'fn-ssh-test'
$ssh = "$env:SystemRoot\System32\OpenSSH"
function Check($what) { if ($LASTEXITCODE) { throw "$what failed ($LASTEXITCODE)" } }
New-Item -ItemType Directory -Force $work | Out-Null

foreach ($k in @(@('plain', ''), @('locked', 'right-Phrase1'), @('other', ''))) {
    $file = Join-Path $work $k[0]
    if (-not (Test-Path $file)) {
        & "$ssh\ssh-keygen.exe" -q -t ed25519 -N $k[1] -C "fn-test-$($k[0])" -f $file; Check 'ssh-keygen'
        # ssh.exe refuses a private key that others can read.
        icacls $file /inheritance:r /grant:r "$([Security.Principal.WindowsIdentity]::GetCurrent().Name):F" | Out-Null; Check 'icacls'
    }
}
rustc --edition 2024 -O -o "$work\probe.exe" "$PSScriptRoot\probe.rs"; Check 'rustc'
docker build -q -t $name $PSScriptRoot | Out-Null; Check 'docker build'
docker run -d --rm --name $name --tmpfs "/tiny:size=1m,mode=1777" -p "127.0.0.1:${Port}:22" -p "127.0.0.1:$($Port + 10):23" $name | Out-Null; Check 'docker run'
try {
    Get-Content "$work\plain.pub", "$work\locked.pub" | docker exec -i $name sh -c 'umask 077; mkdir -p /home/key/.ssh; tr -d "\r" > /home/key/.ssh/authorized_keys; chown -R key: /home/key/.ssh'
    Check 'authorized_keys'
    & "$work\probe.exe" $work $Port
    $result = $LASTEXITCODE
    # The core's own SFTP code, as a user and as root.
    $words = "$ssh\ssh.exe", '-F', 'none', '-T', '-p', $Port, '-l', 'key'
    foreach ($o in "IdentityFile=`"$work\plain`"", 'IdentitiesOnly=yes', 'IdentityAgent=none', 'BatchMode=yes', "UserKnownHostsFile=`"$work\known`"") { $words += '-o', $o }
    $env:FERRUM_SFTP = ($words + '-s', '127.0.0.1', 'sftp') -join '|'
    $env:FERRUM_SSH = ($words + '127.0.0.1') -join '|'
    $env:FERRUM_SFTP_ROOT = ($words + '127.0.0.1', 'sudo /usr/lib/openssh/sftp-server') -join '|'
    # A second server with SFTP switched off.
    docker exec $name sh -c 'grep -v "^Subsystem" /etc/ssh/sshd_config > /etc/ssh/off; /usr/sbin/sshd -f /etc/ssh/off -p 23 -o PidFile=none'; Check 'the server without SFTP'
    $env:FERRUM_SFTP_OFF = (($words | ForEach-Object { if ($_ -is [int]) { $_ + 10 } else { $_ } }) + '-o', 'StrictHostKeyChecking=accept-new') -join '|'
    cargo test --offline -q -p ferrum-core -- --ignored --nocapture sftp::tests::a_real_server
    if ($LASTEXITCODE) { $result = 1 }
    cargo test --offline -q -p ferrum-windows -- --ignored --nocapture a_real_server --skip webdav
    if ($LASTEXITCODE) { $result = 1 }
} finally {
    if (-not $Keep) { docker stop -t 1 $name | Out-Null }
}
exit $result
