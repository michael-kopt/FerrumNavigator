# M8: moving between displays with different scaling. Run with pwsh -STA.
param([string]$Exe, [string]$Root, [string]$Shots)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Collections.Generic; using System.Runtime.InteropServices;
public static class S {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    delegate bool Each(IntPtr m, IntPtr dc, ref RECT r, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumDisplayMonitors(IntPtr dc, IntPtr clip, Each e, IntPtr l);
    [DllImport("shcore.dll")] static extern int GetDpiForMonitor(IntPtr m, int kind, out uint x, out uint y);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int w, int t, uint f);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
    public static List<int[]> Displays() { var all = new List<int[]>(); EnumDisplayMonitors(IntPtr.Zero, IntPtr.Zero, (IntPtr m, IntPtr dc, ref RECT r, IntPtr l) => { uint x, y; GetDpiForMonitor(m, 0, out x, out y); all.Add(new[] { r.L, r.T, r.R, r.B, (int)x }); return true; }, IntPtr.Zero); return all; }
}
"@
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-dpi-$PID.ini"
function Rect($h) { $r = New-Object F+RECT; [void][F]::GetWindowRect($h, [ref]$r); $r }
$ErrorActionPreference = 'Stop'
try {
$displays = [S]::Displays()
Write-Host "INFO displays: $(($displays | ForEach-Object { "$($_[2] - $_[0])x$($_[3] - $_[1]) at $([int]($_[4] / 96 * 100))%" }) -join ', ')"
if (@($displays | ForEach-Object { $_[4] } | Sort-Object -Unique).Count -lt 2) { Write-Host 'INFO only one scaling here: nothing to compare' }
Launch @("`"$TestFixtures\m2`"", "`"$TestFixtures\right`"")
[void][S]::ShowWindow($main, 9)
$first = $null
foreach ($d in @($displays) + @(, $displays[0])) {
    [void][S]::SetWindowPos($main, 0, $d[0] + 80, $d[1] + 80, 0, 0, 0x15); Start-Sleep -Milliseconds 400
    $w = [int]((900) * $d[4] / 96); $h = [int](480 * $d[4] / 96); [void][S]::SetWindowPos($main, 0, $d[0] + 40, $d[1] + 40, $w, $h, 0x14); Start-Sleep -Milliseconds 400
    $scale = $d[4] / 96
    $row = [D]::ItemRect($listL, 1); $rowH = ($row[3] - $row[1]) / $scale
    $col = [int][S]::SendMessageW($listL, 0x101D, [IntPtr]0, [IntPtr]::Zero) / $scale
    $path = Rect $pathL; $pathH = ($path.B - $path.T) / $scale
    $m = Rect $main; $l = Rect $listL; $r = Rect (Ctl 1 1); $st = Rect $statusL
    $fits = $l.L -ge $m.L -and $r.R -le $m.R -and $l.R -le $r.L -and $st.B -le $m.B -and $st.T -ge $l.B - 2
    $now = "row $([math]::Round($rowH, 1)), column $([math]::Round($col)), path $([math]::Round($pathH, 1))"
    Write-Host "INFO at $([int]($scale * 100))%: $now (in 100% pixels)"
    Check "at $([int]($scale * 100))% the window knows its scaling" ([S]::GetDpiForWindow($main) -eq $d[4]) "dpi=$([S]::GetDpiForWindow($main))"
    Check '  and everything is inside, in order' $fits "main=$($m.L),$($m.T),$($m.R),$($m.B) left=$($l.L),$($l.R) right=$($r.L),$($r.R) status=$($st.T),$($st.B)"
    if (-not $first) { $first = @($rowH, $col, $pathH) }
    $off = @(($rowH / $first[0]), ($col / $first[1]), ($pathH / $first[2])) | ForEach-Object { [math]::Abs($_ - 1) } | Measure-Object -Maximum
    Check '  and rows, columns and path bar have the same size as on the first' ($off.Maximum -lt 0.12) $now
    if ($Shots) { Assert-TestPath $Shots; $b = New-Object Drawing.Bitmap ($m.R - $m.L), ($m.B - $m.T); $g = [Drawing.Graphics]::FromImage($b); $dc = $g.GetHdc(); [void][F]::PrintWindow($main, $dc, 2); $g.ReleaseHdc($dc); $b.Save("$Shots\dpi-$([int]($scale * 100)).png"); $g.Dispose(); $b.Dispose() }
}
Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Write-Host "$failures failure(s)"
exit $failures
