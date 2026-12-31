# Checks WebDAV against Apache in a container, over HTTPS and HTTP.
param([int]$Port = 22043, [switch]$Keep)
$ErrorActionPreference = 'Stop'
$name = 'fn-dav-test'
function Check($what) { if ($LASTEXITCODE) { throw "$what failed ($LASTEXITCODE)" } }
docker build -q -t $name $PSScriptRoot | Out-Null; Check 'docker build'
docker run -d --rm --name $name -p "127.0.0.1:${Port}:443" -p "127.0.0.1:$($Port + 1):80" $name | Out-Null; Check 'docker run'
try {
    $print = docker exec $name openssl x509 -in /etc/apache2/cert.pem -noout -fingerprint -sha256; Check 'the fingerprint'
    foreach ($i in 1..50) { docker exec $name sh -c 'test -s /var/run/apache2/apache2.pid'; if (-not $LASTEXITCODE) { break }; Start-Sleep -Milliseconds 100 }
    $env:FERRUM_DAV = "$Port|$($Port + 1)|$(($print -split '=')[1].Replace(':', ''))"
    cargo test --offline -q -p ferrum-windows -- --ignored --nocapture a_real_server_with_webdav
    $result = $LASTEXITCODE
    # Nothing may reach a server whose certificate is not the known one.
    $log = @(docker exec $name cat /var/log/apache2/other_vhosts_access.log /var/log/apache2/access.log)
    $first = $log | Where-Object { $_ -match ' HTTP/1' } | Select-Object -First 2
    "first requests:"; $first
    "refused with 401: $(@($log -match '" 401 ').Count)"
} finally {
    if (-not $Keep) { docker stop -t 1 $name | Out-Null }
}
exit $result
