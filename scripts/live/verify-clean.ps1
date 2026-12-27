# M8: the packaged fn.exe as on a new PC, as far as this one allows: unpacked
# from the ZIP, new settings and profile folders, no tools on the path.
param([Parameter(Mandatory)][string]$Zip, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
if (-not $Root) { $Root = $TestWork }
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
$fx = Join-Path $Root 'clean-fixture'; Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
Expand-Archive $Zip "$fx\app"
$exe = (Get-ChildItem "$fx\app" -Recurse -Filter fn.exe).FullName
foreach ($d in 'profile', 'roaming', 'local', 'temp') { [void][IO.Directory]::CreateDirectory("$fx\$d") }
try {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    Check 'runs without administrator rights' (-not ([Security.Principal.WindowsPrincipal]$id).IsInRole('Administrator')) 'elevated'
    $info = [Diagnostics.ProcessStartInfo]::new($exe, "`"$fx`" `"$fx\app`""); $info.UseShellExecute = $false; $info.WorkingDirectory = Split-Path $exe
    $keep = 'SystemRoot', 'SystemDrive', 'ComSpec', 'windir', 'USERNAME', 'COMPUTERNAME', 'PROCESSOR_ARCHITECTURE', 'NUMBER_OF_PROCESSORS', 'ProgramData', 'ProgramFiles', 'PUBLIC', 'OS'
    foreach ($n in @($info.Environment.Keys)) { if ($n -notin $keep) { [void]$info.Environment.Remove($n) } }
    $info.Environment['PATH'] = "$env:SystemRoot\System32;$env:SystemRoot"
    $info.Environment['USERPROFILE'] = "$fx\profile"; $info.Environment['APPDATA'] = "$fx\roaming"; $info.Environment['LOCALAPPDATA'] = "$fx\local"; $info.Environment['TEMP'] = $info.Environment['TMP'] = "$fx\temp"
    $script:p = [Diagnostics.Process]::Start($info); Start-Sleep -Milliseconds 2500; $p.Refresh(); $main = $p.MainWindowHandle
    $listL = Ctl 1 0; $statusL = Ctl 2 0; $pathL = Ctl 0 0
    Check 'the window opens and lists both folders' ((Count) -ge 6 -and [W]::Text($pathL) -eq $fx -and [int][W]::SendMessage((Ctl 1 1), 0x1004, 0, 0) -ge 2) "rows=$(Count) path='$([W]::Text($pathL))'"
    $modules = @($p.Modules | ForEach-Object FileName)
    $other = @($modules | Where-Object { $_ -ne $exe -and $_ -notlike "$env:SystemRoot\*" })
    Check 'every loaded DLL belongs to Windows' ($other.Count -eq 0) ($other -join ', ')
    $runtime = @($modules | Where-Object { $_ -match '\\(vcruntime|msvcp|concrt)\d' })
    Check 'no Visual C++ runtime among them' ($runtime.Count -eq 0) ($runtime -join ', ')
    Write-Host "INFO $($modules.Count - 1) DLLs"
    $p.CloseMainWindow() | Out-Null; Check 'it closes cleanly' ($p.WaitForExit(5000) -and $p.ExitCode -eq 0) 'did not'
    Check 'the settings are in the new profile' (Test-Path "$fx\roaming\Ferrum Navigator\fn.ini") ((Get-ChildItem "$fx\roaming" -Recurse -Name) -join ', ')
} finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
Remove-Item $fx -Recurse -Force
Write-Host "$failures failure(s)"
exit $failures
