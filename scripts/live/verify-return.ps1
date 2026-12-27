# Coming back from an archive or folder: the list goes from one to the other at
# once, without showing its top first. Run it in the virtual machine
# (run-vm.ps1 -Names return).
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Drawing
# Takes pictures of a part of the screen as fast as it can, and counts what is
# neither the first nor the last of them.
[void][Drawing.Bitmap]::new(1, 1)
$parts = @([AppDomain]::CurrentDomain.GetAssemblies() | Where-Object { $_.Location -match 'Drawing|Private\.Windows' } | ForEach-Object Location) + 'System.Collections', 'System.Security.Cryptography', 'System.Runtime.InteropServices', 'System.Threading.Thread', 'System.Linq', 'System.Runtime', 'System.Runtime.Extensions'
Add-Type -ReferencedAssemblies $parts -TypeDefinition @'
using System; using System.Collections.Generic; using System.Diagnostics; using System.Drawing; using System.Drawing.Imaging; using System.Linq; using System.Security.Cryptography; using System.Threading;
public static class Film {
    static List<Bitmap> frames; static Thread thread;
    static string Hash(Bitmap b) { var d = b.LockBits(new Rectangle(0, 0, b.Width, b.Height), ImageLockMode.ReadOnly, PixelFormat.Format32bppRgb); var a = new byte[d.Stride * d.Height]; System.Runtime.InteropServices.Marshal.Copy(d.Scan0, a, 0, a.Length); b.UnlockBits(d); return Convert.ToHexString(MD5.HashData(a)); }
    public static void Start(int x, int y, int w, int h, int ms) {
        frames = new List<Bitmap>();
        thread = new Thread(() => { var sw = Stopwatch.StartNew(); while (sw.ElapsedMilliseconds < ms) { var b = new Bitmap(w, h, PixelFormat.Format32bppRgb); using (var g = Graphics.FromImage(b)) g.CopyFromScreen(x, y, 0, 0, b.Size); frames.Add(b); Thread.Sleep(1); } });
        thread.Start(); }
    public static string End(string save) {
        thread.Join(); var h = frames.Select(Hash).ToList(); int between = 0; string first = h[0], last = h[h.Count - 1];
        for (int i = 0; i < h.Count; i++) if (h[i] != first && h[i] != last) { if (between++ < 3) frames[i].Save(save + between + ".png"); }
        int n = frames.Count; foreach (var f in frames) f.Dispose();
        return between + " of " + n + (first == last ? " same" : ""); }
}
'@
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'return-fixture'; $out = Join-Path $TestRoot 'out'
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
foreach ($i in 10..60) { [void][IO.Directory]::CreateDirectory("$fx\folder$i") }
# Many, so that the list comes in parts and what to come back to is in the last.
foreach ($i in 10..40) { [IO.File]::WriteAllText("$fx\file$i.txt", 'x') }
foreach ($i in 10000..17999) { [IO.File]::Create("$fx\file$i.txt").Dispose() }
[IO.File]::WriteAllText("$fx\folder60\inside.txt", 'x')
Compress-Archive "$fx\file1?.txt" "$fx\packed.zip"
$ini = "$fx\fn.ini"; $oldFile = $env:FERRUM_SETTINGS; $env:FERRUM_SETTINGS = $ini
[IO.File]::WriteAllText($ini, "version=1`ntheme=dark`nend`n")
function Trip($name, [string]$what) {
    Goto $name; Wait; $cursor = Focused; $top = [int][W]::SendMessage($listL, 0x1027, 0, 0)
    Key @(0x0D); Wait; Start-Sleep -Milliseconds 300
    # Without the header, whose arrow and widths may follow.
    $r = New-Object F+RECT; [void][F]::GetWindowRect($listL, [ref]$r)
    [Film]::Start($r.L + 2, $r.T + 40, 300, $r.B - $r.T - 80, 900); Start-Sleep -Milliseconds 150
    [void][W]::PostMessage($listL, 0x100, [IntPtr]0x08, [IntPtr]1)
    $film = [Film]::End("$out\return-$what-"); Wait
    Check "back from ${what}: the cursor is on it" ((Focused) -eq $cursor -and $top -gt 0) "at $(Focused), was $cursor, top $top"
    Check "back from ${what}: nothing is shown in between" ($film -match '^0 of \d+$') "in between: $film"
    "INFO $what $film"
}
$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx`"", "`"$fx`"")
foreach ($again in 1..3) { Trip 'packed' 'an archive'; Trip 'folder60' 'a folder' }
$name = [F]::Item($listL, (Focused), 0); Check 'the list goes on working' ($name -match 'folder60') $name
Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }; $env:FERRUM_SETTINGS = $oldFile }
$ErrorActionPreference = 'Continue'
Start-Sleep -Milliseconds 300
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
Write-Host "$failures failure(s)"
exit $failures
