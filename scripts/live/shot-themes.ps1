# Pictures of the light and the dark theme, with every file type. Run with pwsh -STA.
param([string]$Exe, [string]$Out, [string]$Font = '', [string[]]$Themes = @('light', 'dark'))
. (Join-Path $PSScriptRoot 'guard.ps1'); . (Join-Path $PSScriptRoot 'common.ps1')
if (-not $Exe) { $Exe = Join-Path $PSScriptRoot '..\..\dist\dev\fn.exe' }; if (-not $Out) { $Out = "${TestRoot}out" }
Add-Type -AssemblyName System.Drawing
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = "$TestWork\themes"; if (Test-Path $fx) { Remove-Item $fx -Recurse -Force }
foreach ($d in 'Documents', 'Pictures', 'source', '.git') { [void][IO.Directory]::CreateDirectory("$fx\a\$d") }
[void][IO.Directory]::CreateDirectory("$fx\b\folder one"); [void][IO.Directory]::CreateDirectory("$fx\b\folder two")
$n = 0
foreach ($f in 'setup.exe', 'build.ps1', 'kernel32.dll', 'settings.ini', 'readme.txt', 'letter.docx', 'invoice.pdf', 'budget.xlsx', 'talk.pptx', 'photo.jpg', 'song.mp3', 'film.mkv', 'backup.zip', 'windows.iso', 'package.msi', 'main.rs', 'index.ts', 'data.sqlite', 'server.pem', 'inter.ttf', 'novel.epub', 'mail.eml', 'part.stl', 'download.crdownload', 'LICENSE', 'hidden.txt') { $n++; [IO.File]::WriteAllBytes("$fx\a\$f", [byte[]]::new($n * 4321)) }
foreach ($f in 'one.txt', 'two.txt', 'three.zip', 'four.exe') { [IO.File]::WriteAllText("$fx\b\$f", 'x') }
(Get-Item "$fx\a\hidden.txt").Attributes = 'Hidden'; (Get-Item "$fx\a\.git").Attributes = 'Hidden'
foreach ($theme in $Themes) {
    $env:FERRUM_SETTINGS = "$TestWork\ferrum-themes-$PID.ini"
    Set-Content $env:FERRUM_SETTINGS "version=1`ntheme=$theme`nfont=$Font`nend`n"
    Launch @("`"$fx\a`"", "`"$fx\b`"")
    Key @(0x24, 0x28, 0x28); Key @(0x2D); foreach ($i in 1..12) { Key @(0x28) }; Key @(0x2D); Start-Sleep -Milliseconds 400
    $r = New-Object F+RECT; [void][F]::GetWindowRect($main, [ref]$r)
    $b = New-Object Drawing.Bitmap ($r.R - $r.L), ($r.B - $r.T); $g = [Drawing.Graphics]::FromImage($b); $dc = $g.GetHdc()
    [void][F]::PrintWindow($main, $dc, 2); $g.ReleaseHdc($dc); $b.Save("$Out\theme-$theme.png"); $g.Dispose(); $b.Dispose()
    Write-Host "$theme $($r.R - $r.L)x$($r.B - $r.T)"
    Quit; Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -Force -ErrorAction SilentlyContinue
}
Remove-Item $fx -Recurse -Force
