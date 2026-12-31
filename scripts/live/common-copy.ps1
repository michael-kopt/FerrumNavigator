# Helpers for the copy and fault checks. Dot-source after common.ps1.
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class D {
    [DllImport("user32.dll")] public static extern void mouse_event(uint f, int x, int y, uint d, UIntPtr e);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, int[] pt);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowEx(IntPtr p, IntPtr after, string c, string t);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("kernel32.dll")] static extern IntPtr VirtualAllocEx(IntPtr p, IntPtr a, UIntPtr size, uint type, uint protect);
    [DllImport("kernel32.dll")] static extern bool VirtualFreeEx(IntPtr p, IntPtr a, UIntPtr size, uint type);
    [DllImport("kernel32.dll")] static extern bool ReadProcessMemory(IntPtr p, IntPtr a, byte[] buf, UIntPtr size, out UIntPtr read);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("user32.dll")] static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
    public static int[] ItemRect(IntPtr list, int row) {
        uint pid; GetWindowThreadProcessId(list, out pid);
        var proc = OpenProcess(0x0038, false, pid);
        var mem = VirtualAllocEx(proc, IntPtr.Zero, (UIntPtr)64, 0x3000, 0x04);
        SendMessageW(list, 0x100E, (IntPtr)row, mem);
        var buf = new byte[16]; UIntPtr n;
        ReadProcessMemory(proc, mem, buf, (UIntPtr)16, out n);
        VirtualFreeEx(proc, mem, UIntPtr.Zero, 0x8000); CloseHandle(proc);
        return new int[] { BitConverter.ToInt32(buf, 0), BitConverter.ToInt32(buf, 4), BitConverter.ToInt32(buf, 8), BitConverter.ToInt32(buf, 12) };
    }
}
"@
function WaitFor([scriptblock]$cond, [int]$ms = 5000) { $sw = [Diagnostics.Stopwatch]::StartNew(); while (-not (& $cond) -and $sw.ElapsedMilliseconds -lt $ms) { Start-Sleep -Milliseconds 40 }; [bool](& $cond) }
function Win { $h = [IntPtr]::Zero
    while (($h = [D]::FindWindowEx([IntPtr]::Zero, $h, 'FerrumTransfer', [NullString]::Value)) -ne [IntPtr]::Zero) { if (Visible $h) { return $h } }
    [IntPtr]::Zero }
function C([int]$id) { [W]::GetDlgItem((Win), $id) }
function Shown([int]$id) {
    if ((Win) -eq [IntPtr]::Zero) { return $false }
    # A short report has no field: its text is in the label, over the button Close.
    (Visible (C $id)) -or ($id -eq 122 -and (Visible (C 1)) -and [W]::Text((C 1)) -eq 'Close')
}
function Closed { WaitFor { (Win) -eq [IntPtr]::Zero } }
function Click([int]$id) { [W]::PostMessage((C $id), 0x00F5, 0, 0) | Out-Null; Start-Sleep -Milliseconds 150 }
function Goto($name) { for ($i = 0; $i -lt 10; $i++) { Key @(0x24); Char $name; Start-Sleep -Milliseconds 120; if ([F]::Item($listL, (Focused), 0) -like "$name*") { return } } }
# Whatever writes the file may still have it open: then there is no text yet.
function Read-Text($p) { if (Test-Path -LiteralPath $p) { try { [IO.File]::ReadAllText($p) } catch [IO.IOException] { } } }
function Temps { @(Get-ChildItem $fx -Recurse -Force -Filter '~fn-*').Count }
function Open([string]$name, [int]$key) { Goto $name; Chord @() $key; [void](WaitFor { Shown 101 }) }
function Dialog { $sw = [Diagnostics.Stopwatch]::StartNew()
    do { $d = [W]::FindWindow('#32770', 'Ferrum Navigator'); if ($d -ne [IntPtr]::Zero -and (Visible $d)) { return $d }; Start-Sleep -Milliseconds 50 } while ($sw.ElapsedMilliseconds -lt 3000)
    [IntPtr]::Zero }

# With -Shots <folder>: pictures of the windows, to look at.
function Shot([string]$name) {
    if (-not $Shots) { return }
    Assert-TestPath $Shots
    $r = New-Object F+RECT; [void][F]::GetWindowRect((Win), [ref]$r)
    $b = New-Object Drawing.Bitmap ($r.R - $r.L), ($r.B - $r.T); $g = [Drawing.Graphics]::FromImage($b); $dc = $g.GetHdc()
    [void][F]::PrintWindow((Win), $dc, 2); $g.ReleaseHdc($dc); $b.Save("$Shots\copy-$name.png"); $g.Dispose(); $b.Dispose()
}
