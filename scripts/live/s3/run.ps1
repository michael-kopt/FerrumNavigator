# Checks S3 against SeaweedFS in a container, with the real AWS CLI. The CLI
# need not be installed: its package can be unpacked into local\aws\cli with
#   msiexec /a AWSCLIV2.msi /qn TARGETDIR=...\local\aws\cli
# Everything is in local\s3; the user's own .aws folder is not used.
param([int]$Port = 22063, [switch]$Keep)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..\..\..").Path
$work = Join-Path $root 'local\s3'
$name = 'fn-s3-test'
function Check($what) { if ($LASTEXITCODE) { throw "$what failed ($LASTEXITCODE)" } }
New-Item -ItemType Directory -Force "$work\home" | Out-Null
$cli = Join-Path $root 'local\aws\cli\Amazon\AWSCLIV2'
if (Test-Path "$cli\aws.exe") { $env:PATH = "$cli;$env:PATH" }
(Get-Content "$PSScriptRoot\config" -Raw).Replace('PORT', "$Port").Replace('WORK', $work) | Set-Content "$work\config" -NoNewline
# Good for so short that they are asked for again and again.
$until = (Get-Date).ToUniversalTime().AddMinutes(20).ToString('yyyy-MM-ddTHH:mm:ssZ')
"{`"Version`": 1, `"AccessKeyId`": `"fntestann`", `"SecretAccessKey`": `"protects/nothing+1`", `"Expiration`": `"$until`"}" | Set-Content "$work\keys.json"
$cargo = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$env:USERPROFILE\.cargo" }
$rustup = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { "$env:USERPROFILE\.rustup" }
docker run -d --name $name -p "127.0.0.1:${Port}:8333" chrislusf/seaweedfs:latest server '-dir=/data' '-s3' '-ip=127.0.0.1' '-ip.bind=0.0.0.0' '-master.volumeSizeLimitMB=256' '-master.telemetry=false' | Out-Null; Check 'docker run'
try {
    $env:CARGO_HOME = $cargo; $env:RUSTUP_HOME = $rustup
    $env:USERPROFILE = "$work\home"; $env:HOME = "$work\home"
    $env:AWS_CONFIG_FILE = "$work\config"; $env:AWS_SHARED_CREDENTIALS_FILE = "$work\none"
    $env:AWS_EC2_METADATA_DISABLED = 'true'
    # Until it has users it lets everyone in.
    foreach ($i in 1..30) {
        $said = Get-Content "$PSScriptRoot\users" | docker exec -i $name weed shell '-master=127.0.0.1:9333' 2>&1 | Out-String
        if ($said -match "bucket other") { break }
        Start-Sleep -Milliseconds 500
    }
    foreach ($i in 1..20) { aws s3api list-buckets --profile wrong *> $null; if ($LASTEXITCODE) { break }; Start-Sleep -Milliseconds 300 }
    if (-not $LASTEXITCODE) { throw "The server lets everyone in: $said" }
    cargo test --offline -q -p ferrum-windows -- --ignored --nocapture buckets_there
    $result = $LASTEXITCODE
    # What another program sees.
    aws s3 ls s3://photos --recursive --profile test
    if ($result) { docker logs $name *> "$work\server.log" }
} finally {
    if (-not $Keep) { docker rm -f $name | Out-Null }
}
exit $result
