# M8: the packed ZIP, unpacked and started like a user would. Run with pwsh -STA.
param([string]$Zip, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
if (-not $Root) { $Root = $TestWork }
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
if (-not $Zip) { $Zip = (Get-ChildItem (Join-Path $PSScriptRoot '..\..\dist\fn-*.zip') | Sort-Object LastWriteTime | Select-Object -Last 1).FullName }
function WaitFor([scriptblock]$test, [int]$ms = 5000) { $sw = [Diagnostics.Stopwatch]::StartNew(); while ($sw.ElapsedMilliseconds -lt $ms) { if (& $test) { return $true }; Start-Sleep -Milliseconds 50 }; $false }
$fx = Join-Path $Root 'package-fixture'
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
$profile1 = Join-Path $env:APPDATA 'Ferrum Navigator'
function State { if (Test-Path $profile1) { (Get-ChildItem $profile1 -Recurse | ForEach-Object { "$($_.FullName) $($_.LastWriteTimeUtc.Ticks)" }) -join "`n" } else { 'none' } }
$before = State; $old = $env:FERRUM_SETTINGS; $env:FERRUM_SETTINGS = $null
function Run-Once { $p = Start-Process $script:exe -PassThru; try { $sw = [Diagnostics.Stopwatch]::StartNew(); while ($p.MainWindowHandle -eq 0 -and -not $p.HasExited -and $sw.ElapsedMilliseconds -lt 10000) { Start-Sleep -Milliseconds 50; $p.Refresh() }; $title = $p.MainWindowTitle; Start-Sleep -Milliseconds 500; [void]$p.CloseMainWindow(); $ended = $p.WaitForExit(5000); "$title|$ended|$($p.ExitCode)" } finally { if (-not $p.HasExited) { $p.Kill() } } }
try {
    $sum = (Get-Content "$Zip.sha256") -split '\s+'
    Check 'the checksum beside the ZIP fits' ($sum[0] -eq (Get-FileHash $Zip).Hash -and $sum[1] -eq (Split-Path $Zip -Leaf)) $sum[0]
    Expand-Archive $Zip $fx; $dir = (Get-ChildItem $fx).FullName; $exe = "$dir\fn.exe"
    $want = 'fn.exe', 'LICENSE-APACHE.txt', 'LICENSE-MIT.txt', 'README.txt', 'RELEASE-NOTES.txt', 'SHA256SUMS.txt', 'SHORTCUTS.txt', 'THIRD-PARTY-PACKAGES.txt', 'THIRD-PARTY-PHOSPHOR.txt', 'THIRD-PARTY-RUST-LIBRARY.html'
    $have = (Get-ChildItem $dir).Name
    Check 'everything is in it' (-not (Compare-Object $want $have)) ($have -join ', ')
    $wrong = @(Get-Content "$dir\SHA256SUMS.txt" | Where-Object { $h, $n = $_ -split '\s+', 2; (Get-FileHash "$dir\$n").Hash -ne $h })
    Check 'the checksums in it fit' ($wrong.Count -eq 0 -and (Get-Content "$dir\SHA256SUMS.txt").Count -eq $want.Count - 1) ($wrong -join ', ')
    # As README.txt says
    [IO.File]::WriteAllText("$dir\fn.ini", "version=1`r`nend`r`n")
    $first = Run-Once
    Check 'it starts and ends cleanly, with its own settings' ($first -match 'Ferrum Navigator.*\|True\|0$') $first
    Check 'which it writes beside itself' ((Get-Content "$dir\fn-state.ini" -Raw) -match 'left\.tab=' -and (Get-Content "$dir\fn.ini" -Raw) -match '\[Display\]' -and (Test-Path "$dir\fn.ini.bak") -and -not (Test-Path "$dir\fn.ini.damaged")) 'not written'
    Check 'and the profile is left alone' ($before -eq (State)) 'changed'
    [IO.File]::WriteAllText("$dir\fn.ini", 'rubbish')
    $p = Start-Process $exe -PassThru; [void](WaitFor { Test-Path "$dir\fn.ini.damaged" }); Start-Sleep -Milliseconds 300; $p.Kill(); $p.WaitForExit()
    Check 'a damaged settings file is set aside' ((Get-Content "$dir\fn.ini.damaged" -Raw) -eq 'rubbish') 'not set aside'
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
$env:FERRUM_SETTINGS = $old
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
Write-Host "$failures failure(s)"
exit $failures
