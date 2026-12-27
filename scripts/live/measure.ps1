# M8: the speed targets of section 5 of the plan. Run with pwsh -STA.
# Times end when the row is painted into the window; what the display adds
# after that is not measured.
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type @"
using System; using System.Collections.Generic; using System.Diagnostics; using System.IO; using System.Runtime.InteropServices; using System.Text; using System.Threading;
public static class T {
    [DllImport("user32.dll")] static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] static extern IntPtr SendMessageTimeoutW(IntPtr h, uint m, IntPtr w, IntPtr l, uint f, uint ms, out IntPtr r);
    [DllImport("user32.dll")] static extern bool RedrawWindow(IntPtr h, IntPtr r, IntPtr g, uint f);
    [DllImport("user32.dll")] public static extern uint GetGuiResources(IntPtr p, uint f);
    static double Ms(long from) { return (Stopwatch.GetTimestamp() - from) * 1000.0 / Stopwatch.Frequency; }
    // Key down until handled and the window painted
    public static double[] Keys(IntPtr list, IntPtr main, int[] keys, int count, int pause) { var all = new double[count];
        for (int i = 0; i < count; i++) { long t = Stopwatch.GetTimestamp(); SendMessageW(list, 0x100, (IntPtr)keys[i % keys.Length], (IntPtr)1); RedrawWindow(list, IntPtr.Zero, IntPtr.Zero, 0x100); all[i] = Ms(t); if (pause > 0) Thread.Sleep(pause); }
        return all; }
    // How long the window takes to answer, asked again and again
    static volatile bool stop; static List<double> waits; static Thread thread;
    public static void Watch(IntPtr main) { stop = false; waits = new List<double>(); thread = new Thread(() => { while (!stop) { long t = Stopwatch.GetTimestamp(); IntPtr r; SendMessageTimeoutW(main, 0, IntPtr.Zero, IntPtr.Zero, 0, 20000, out r); waits.Add(Ms(t)); Thread.Sleep(1); } }); thread.Start(); }
    public static double[] End() { stop = true; thread.Join(); return waits.ToArray(); }
    // A ZIP with a million empty files, all in one folder
    public static void Zip(string path, int count) {
        using (var f = new BufferedStream(File.Create(path), 1 << 20)) using (var w = new BinaryWriter(f)) {
            var at = new uint[count]; long pos = 0;
            for (int i = 0; i < count; i++) { at[i] = (uint)pos; var n = Encoding.ASCII.GetBytes("file" + i.ToString("d7") + ".txt"); w.Write(0x04034b50u); w.Write((ushort)20); w.Write(0L); w.Write(0L); w.Write((uint)0); w.Write((ushort)n.Length); w.Write((ushort)0); w.Write(n); pos += 30 + n.Length; }
            long start = pos;
            for (int i = 0; i < count; i++) { var n = Encoding.ASCII.GetBytes("file" + i.ToString("d7") + ".txt"); w.Write(0x02014b50u); w.Write((ushort)20); w.Write((ushort)20); w.Write((ushort)0); w.Write((ushort)0); w.Write((ushort)0); w.Write((ushort)0x5921); w.Write(0u); w.Write(0u); w.Write(0u); w.Write((ushort)n.Length); w.Write((ushort)0); w.Write((ushort)0); w.Write((ushort)0); w.Write((ushort)0); w.Write(0u); w.Write(at[i]); w.Write(n); pos += 46 + n.Length; }
            w.Write(0x06064b50u); w.Write(44L); w.Write((ushort)45); w.Write((ushort)45); w.Write(0u); w.Write(0u); w.Write((long)count); w.Write((long)count); w.Write(pos - start); w.Write(start);
            w.Write(0x07064b50u); w.Write(0u); w.Write(pos); w.Write(1u);
            w.Write(0x06054b50u); w.Write(0u); w.Write((ushort)0xFFFF); w.Write((ushort)0xFFFF); w.Write(0xFFFFFFFFu); w.Write(0xFFFFFFFFu); w.Write((ushort)0);
        } }
}
"@
$fx = Join-Path $Root 'measure-fixture'; $env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-measure-$PID.ini"
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
[void][IO.Directory]::CreateDirectory("$fx\to")
$k100 = "$TestFixtures\fixture-100k"
function Say([string]$name, [double[]]$v) { $s = $v | Sort-Object; $q = { param($x) $s[[math]::Min($s.Count - 1, [int][math]::Floor($x * $s.Count))] }
    Write-Host ("{0,-46} median {1,7:n1}  95% {2,7:n1}  99% {3,7:n1}  worst {4,7:n1} ms  ({5})" -f $name, (& $q 0.5), (& $q 0.95), (& $q 0.99), $s[-1], $s.Count); $script:last = @((& $q 0.5), (& $q 0.95), (& $q 0.99), $s[-1]) }
function Target([string]$name, [double]$is, [double]$limit) { Check "$name" ($is -le $limit) ("{0:n1} ms, target {1} ms" -f $is, $limit) }
function Go([string]$path) { [W]::SendMessage($script:main, 0x111, [IntPtr]3013, [IntPtr]::Zero) | Out-Null; $e = Ctl 5 0; [W]::SetText($e, 0x0C, [IntPtr]::Zero, $path) | Out-Null; Key @(0x0D) $e }
function Resources { $p.Refresh(); [pscustomobject]@{ MB = [math]::Round($p.PrivateMemorySize64 / 1MB, 1); Handles = $p.HandleCount; GDI = [T]::GetGuiResources($p.Handle, 0); User = [T]::GetGuiResources($p.Handle, 1); Threads = $p.Threads.Count } }
$ErrorActionPreference = 'Stop'
try {
# Startup: process start until both panels show their rows
$start = foreach ($i in 0..20) {
    $sw = [Diagnostics.Stopwatch]::StartNew(); $script:p = [Diagnostics.Process]::Start($Exe, "`"$TestFixtures\m2`" `"$TestFixtures\right`"")
    do { [Threading.Thread]::Sleep(1); $script:main = [V]::FindWindowW('FerrumNavigator', [IntPtr]::Zero); if ($main -eq [IntPtr]::Zero) { $p.Refresh(); $script:main = $p.MainWindowHandle } } while ($main -eq [IntPtr]::Zero)
    while (-not (Visible $main) -or [int][W]::SendMessage((Ctl 1 0), 0x1004, 0, 0) -lt 2 -or [int][W]::SendMessage((Ctl 1 1), 0x1004, 0, 0) -lt 1) { [Threading.Thread]::Sleep(1) }
    $sw.Elapsed.TotalMilliseconds; Quit; Start-Sleep -Milliseconds 100
}
Write-Host ("{0,-46} {1:n1} ms" -f 'Startup, first', $start[0]); Say 'Startup, warm' $start[1..20]; Target 'startup' $last[0] 300

# Entering a folder with 100,000 files
$log = "$fx\timing.log"; $env:FERRUM_TIMINGS = '1'
$script:p = Start-Process $Exe -ArgumentList "`"$k100`"", "`"$fx\to`"" -PassThru -RedirectStandardError $log
Start-Sleep -Milliseconds 1500; $p.Refresh(); $script:main = $p.MainWindowHandle; $script:listL = Ctl 1 0; $script:statusL = Ctl 2 0; $script:pathL = Ctl 0 0; Wait
$enter = [Collections.Generic.List[double]]::new(); $sorted = [Collections.Generic.List[double]]::new()
foreach ($i in 1..15) {
    Key @(0x08); [void](WaitFor { (Count) -lt 100 -and [W]::Text($statusL) -notmatch 'loading' }); Start-Sleep -Milliseconds 100
    $sw = [Diagnostics.Stopwatch]::StartNew(); Key @(0x0D); while ((Count) -lt 100) { }; $enter.Add($sw.Elapsed.TotalMilliseconds)
    while ((Count) -ne 100021 -or [W]::Text($statusL) -match 'loading') { }; $sorted.Add($sw.Elapsed.TotalMilliseconds)
}
Say '100,000 files: first rows' $enter; Target 'first rows' $last[0] 100
Say '100,000 files: complete and sorted' $sorted

# Keys
Key @(0x24); Say 'Arrow and Insert, idle' ([T]::Keys($listL, $main, @(0x28, 0x2D), 200, 5)); Target 'keys when idle' $last[1] 16.7
Key @(0x24); Say 'Page down, 100,000 files' ([T]::Keys($listL, $main, @(0x22), 1500, 0)); Target 'scrolling 100,000 files, 99%' $last[2] 33

# Background work: a search through the drive's project folder and a copy, while keys and folder changes go on
$block = [byte[]]::new(16MB); [Random]::new(3).NextBytes($block); $f = [IO.File]::Create("$fx\big.bin"); foreach ($i in 1..96) { $f.Write($block, 0, $block.Length) }; $f.Dispose()
Go $fx; Wait; Goto 'big'; [W]::PostMessage($main, 0x111, [IntPtr]3027, [IntPtr]::Zero) | Out-Null; [void](WaitFor { Shown 101 })
[W]::SendMessage($main, 0x111, [IntPtr]3032, [IntPtr]::Zero) | Out-Null; [void](WaitFor { [V]::FindWindowW('FerrumFind', [IntPtr]::Zero) -ne [IntPtr]::Zero })
$find = [V]::FindWindowW('FerrumFind', [IntPtr]::Zero); [W]::SetText([W]::GetDlgItem($find, 101), 0x0C, [IntPtr]::Zero, $TestFixtures) | Out-Null; [W]::SetText([W]::GetDlgItem($find, 103), 0x0C, [IntPtr]::Zero, '*') | Out-Null
[T]::Watch($main)
[W]::PostMessage($find, 0x111, [IntPtr]1, [IntPtr]::Zero) | Out-Null; Click 1; Go $k100
$busy = [T]::Keys($listL, $main, @(0x28, 0x2D), 200, 5)
foreach ($i in 1..4) { Key @(0x08); Start-Sleep -Milliseconds 120; Key @(0x0D); Start-Sleep -Milliseconds 300 }
$waits = [T]::End()
Write-Host "INFO search: $([V]::Part([W]::GetDlgItem($find, 131), 0)); copied so far: $(if (Test-Path "$fx\to\big.bin") { 'all' } else { 'part' })"
Say 'Arrow and Insert, copy and search running' $busy; Target 'keys under load' $last[1] 16.7
Say 'Window answers, copy and search running' $waits; Target 'no stall under load' $last[3] 100
[W]::PostMessage($find, 0x10, 0, 0) | Out-Null; [void](WaitFor { (Win) -eq [IntPtr]::Zero } 20000)

# A server that does not answer (an address reserved for documentation)
Go "$TestFixtures\m2"; Wait; [T]::Watch($main); Go '\\192.0.2.1\share'; Start-Sleep -Milliseconds 1500
$state = [W]::Text($statusL); [W]::SendMessage($main, 0x111, [IntPtr]3002, [IntPtr]::Zero) | Out-Null
$other = [T]::Keys((Ctl 1 1), $main, @(0x28, 0x26), 200, 5); Start-Sleep -Milliseconds 1500; [W]::SendMessage($main, 0x111, [IntPtr]3002, [IntPtr]::Zero) | Out-Null
Go "$TestFixtures\m2"; $back = WaitFor { (Count) -gt 2 -and [W]::Text($pathL) -like '*m2' }; $waits = [T]::End()
Write-Host "INFO while waiting the panel says: $state"
Say 'Window answers, a server is silent' $waits; Target 'no stall by a silent server' $last[3] 100
Check 'the panel can leave the silent server at once' $back "path=$([W]::Text($pathL))"

# 100 folder changes, then rest
foreach ($i in 1..10) { Go $k100; Wait; Go "$TestFixtures\m2"; Wait }; Start-Sleep -Milliseconds 1500; $a = Resources
foreach ($i in 1..100) { Go "$TestFixtures\right"; Go "$TestFixtures\m2"; if ($i % 10 -eq 0) { Go $k100; Wait } }; Go "$TestFixtures\m2"; Wait; Start-Sleep -Milliseconds 2000; $b = Resources
Write-Host "INFO before $($a -replace '[@{}]'), after 210 changes $($b -replace '[@{}]')"
Check 'nothing grows' ($b.MB -lt $a.MB + 8 -and $b.Handles -le $a.Handles + 10 -and $b.GDI -le $a.GDI + 5 -and $b.User -le $a.User + 5) 'grew'
$cpu = $p.TotalProcessorTime.TotalMilliseconds; Start-Sleep -Seconds 4; $p.Refresh(); $cpu = $p.TotalProcessorTime.TotalMilliseconds - $cpu
Check 'at rest it uses no processor time' ($cpu -le 16) "$cpu ms in 4 s"

# A million rows
[T]::Zip("$fx\million.zip", 1000000); $sw = [Diagnostics.Stopwatch]::StartNew(); Go "$fx\million.zip"; $all = WaitFor { (Count) -eq 1000001 } 30000
Write-Host "INFO a ZIP with 1,000,000 files opens in $($sw.ElapsedMilliseconds) ms, $((Resources).MB) MB"
Check 'a million rows' $all "count=$(Count) status=$([W]::Text($statusL))"
if ($all) { Wait; Key @(0x24); Say 'Page down, 1,000,000 rows' ([T]::Keys($listL, $main, @(0x22), 1500, 0)); Target 'scrolling a million rows, 99%' $last[2] 33
    Say 'Arrow and Insert, 1,000,000 rows' ([T]::Keys($listL, $main, @(0x28, 0x2D), 200, 0)); Target 'marking among a million' $last[1] 16.7 }
Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
if (Test-Path $log) { Copy-Item $log "$TestRoot\out\measure-timing.log" }
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Remove-Item $fx -Recurse -Force
if ((Test-Path "$TestWork\jobs") -and -not (Get-ChildItem "$TestWork\jobs")) { Remove-Item "$TestWork\jobs" }
Write-Host "$failures failure(s)"
exit $failures
