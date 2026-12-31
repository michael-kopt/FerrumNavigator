# Checks files in containers, with GNU and with busybox programs. It starts and
# stops only its own containers, called fn-box-... One of them is a server with
# SSH, published on 127.0.0.1 only, that can use Docker, too. The user's own
# .ssh folder is not used.
param([int]$Port = 22042, [switch]$Keep)
$ErrorActionPreference = 'Stop'
$mine = 'fn-box-debian', 'fn-box-alpine', 'fn-box-user', 'fn-box-bare', 'fn-box-stopped', 'fn-box-server', 'fn-box-far'
$ssh = "$env:SystemRoot\System32\OpenSSH"; $work = Join-Path (Resolve-Path "$PSScriptRoot\..\..\..").Path 'local\ssh'
function Check($what) { if ($LASTEXITCODE) { throw "$what failed ($LASTEXITCODE)" } }
function Gone { $there = @(docker ps -a --format '{{.Names}}') | Where-Object { $_ -in $mine }; if ($there) { docker rm -f $there | Out-Null } }
# The last line is a comment, as PowerShell ends it with a return.
$fill = @'
set -e; umask 022; cd /work; printf nl > "new
line"; printf dash > ./-n; echo > .hidden; echo > 'it'\''s $(x)'; mkdir sub; echo > sub/deep.txt
ln -s ./-n to-file; ln -s sub to-folder; ln -s nowhere broken
#
'@.Replace("`r", '')
Gone
docker build -q -t fn-box-bare $PSScriptRoot | Out-Null; Check 'docker build'
docker build -q -t fn-box-server -f "$PSScriptRoot\Dockerfile.server" $PSScriptRoot | Out-Null; Check 'docker build'
New-Item -ItemType Directory -Force $work | Out-Null
if (-not (Test-Path "$work\plain")) {
    & "$ssh\ssh-keygen.exe" -q -t ed25519 -N '' -C fn-test-plain -f "$work\plain"; Check 'ssh-keygen'
    icacls "$work\plain" /inheritance:r /grant:r "$([Security.Principal.WindowsIdentity]::GetCurrent().Name):F" | Out-Null; Check 'icacls'
}
try {
    foreach ($one in @('debian', 'debian:stable-slim'), @('alpine', 'alpine'), @('far', 'alpine')) {
        docker run -d --rm --name "fn-box-$($one[0])" -w /work $one[1] sleep 600 | Out-Null; Check "docker run $($one[1])"
        $fill | docker exec -i "fn-box-$($one[0])" sh; Check 'the files'
    }
    docker run -d --rm --name fn-box-user -u 1000 --tmpfs '/tiny:size=1m,mode=1777' alpine sleep 600 | Out-Null; Check 'docker run'
    docker run -d --rm --name fn-box-bare fn-box-bare | Out-Null; Check 'docker run'
    docker create --name fn-box-stopped alpine sleep 600 | Out-Null; Check 'docker create'
    docker run -d --rm --name fn-box-server -v /var/run/docker.sock:/var/run/docker.sock -p "127.0.0.1:${Port}:22" fn-box-server | Out-Null; Check 'docker run'
    $fill | docker exec -i -w /work fn-box-server sh; Check 'the files'
    Get-Content "$work\plain.pub" | docker exec -i fn-box-server sh -c 'tr -d "\r" > /etc/ssh/keys'; Check 'the key'
    $env:FERRUM_SHELL_PORT = "$Port"; [IO.File]::Delete("$work\known-box")
    $env:FERRUM_SSH_OPTIONS = (@('-F', 'none') + ("IdentityFile=`"$work\plain`"", 'IdentitiesOnly=yes', 'IdentityAgent=none', 'BatchMode=yes', 'StrictHostKeyChecking=accept-new', "UserKnownHostsFile=`"$work\known-box`"" | ForEach-Object { '-o', $_ })) -join '|'
    $env:FERRUM_CONTAINERS = 'fn-box-debian,fn-box-alpine'
    cargo test --offline -q -p ferrum-windows -- --ignored --nocapture a_real_container --skip as_root
    $result = $LASTEXITCODE
    # Last, as the server has an sftp-server after it.
    cargo test --offline -q -p ferrum-windows -- --ignored --nocapture as_root
    if ($LASTEXITCODE) { $result = 1 }
} finally {
    if (-not $Keep) { Gone }
}
exit $result
