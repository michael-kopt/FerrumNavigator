# Slice 6: Explorer context menu and dragging out. Run with pwsh -STA.
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
$src = Get-Content (Join-Path $PSScriptRoot 'verify-m2.ps1')
$head = (($src -join "`n") -split '(?m)^# Settings of its own')[0] -replace 'param\([^)]*\)', '' -replace '(?m)^Assert-TestPath \$Fixture', '' -replace '(?m)^\. \(Join-Path .*guard\.ps1.*$', ''
$helpers = @'
function Ctl([int]$part, [int]$side) { [W]::GetDlgItem($script:main, 100 + $part * 10 + $side) }
function Key([int[]]$keys, $target = $script:listL) { foreach ($k in $keys) { [W]::SendMessage($target, 0x100, [IntPtr]$k, [IntPtr]1) | Out-Null } }
function Char([string]$text) { foreach ($ch in $text.ToCharArray()) { [W]::SendMessage($script:listL, 0x100, [IntPtr][int][char]::ToUpper($ch), [IntPtr]1) | Out-Null; [W]::SendMessage($script:listL, 0x102, [IntPtr][int]$ch, [IntPtr]1) | Out-Null } }
function Focused { [int][W]::SendMessage($script:listL, 0x100C, [IntPtr]-1, [IntPtr]1) }
function Visible($h) { [W]::IsWindowVisible($h) }
function Wait { $sw = [Diagnostics.Stopwatch]::StartNew()
    while ([W]::Text($script:statusL) -match 'loading' -and $sw.ElapsedMilliseconds -lt 10000) { Start-Sleep -Milliseconds 20 }
    Start-Sleep -Milliseconds 150 }
function Launch([string[]]$arguments) {
    $script:p = Start-Process $Exe -ArgumentList $arguments -PassThru
    Start-Sleep -Milliseconds 1500; $script:p.Refresh(); $script:main = $script:p.MainWindowHandle
    $script:listL = Ctl 1 0; $script:statusL = Ctl 2 0
    Wait
}
function Quit { $script:p.CloseMainWindow() | Out-Null; if (-not $script:p.WaitForExit(5000)) { $script:p.Kill() } }
'@
Invoke-Expression $head
Add-Type @"
using System; using System.Runtime.InteropServices; using System.Text;
public static class V {
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowW(string c, IntPtr t);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "SendMessageW")] public static extern IntPtr SendText(IntPtr h, uint m, IntPtr w, StringBuilder l);
    [DllImport("user32.dll")] public static extern int GetScrollPos(IntPtr h, int bar);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
    [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("kernel32.dll")] static extern IntPtr VirtualAllocEx(IntPtr p, IntPtr a, UIntPtr size, uint type, uint protect);
    [DllImport("kernel32.dll")] static extern bool VirtualFreeEx(IntPtr p, IntPtr a, UIntPtr size, uint type);
    [DllImport("kernel32.dll")] static extern bool ReadProcessMemory(IntPtr p, IntPtr a, byte[] buf, UIntPtr size, out UIntPtr read);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("user32.dll")] static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    // SB_GETTEXTW is not marshalled across processes: use a buffer in the target.
    public static string Part(IntPtr status, int part) {
        if (status == IntPtr.Zero) return "";
        uint pid; GetWindowThreadProcessId(status, out pid);
        var proc = OpenProcess(0x0038, false, pid);
        var mem = VirtualAllocEx(proc, IntPtr.Zero, (UIntPtr)2048, 0x3000, 0x04);
        int len = (int)SendMessageW(status, 0x040D, (IntPtr)part, mem) & 0xFFFF;
        var buf = new byte[2048]; UIntPtr read;
        ReadProcessMemory(proc, mem, buf, (UIntPtr)2048, out read);
        VirtualFreeEx(proc, mem, UIntPtr.Zero, 0x8000); CloseHandle(proc);
        return Encoding.Unicode.GetString(buf, 0, Math.Min(len, 1000) * 2);
    }
    public static string Title(IntPtr h) { var b = new StringBuilder(512); GetWindowTextW(h, b, 512); return b.ToString(); }
}
"@
$failures = 0
$helpers = @'
function Ctl([int]$part, [int]$side) { [W]::GetDlgItem($script:main, 100 + $part * 10 + $side) }
function Key([int[]]$keys, $target = $script:listL) { foreach ($k in $keys) { [W]::SendMessage($target, 0x100, [IntPtr]$k, [IntPtr]1) | Out-Null } }
function Char([string]$text) { foreach ($ch in $text.ToCharArray()) { [W]::SendMessage($script:listL, 0x100, [IntPtr][int][char]::ToUpper($ch), [IntPtr]1) | Out-Null; [W]::SendMessage($script:listL, 0x102, [IntPtr][int]$ch, [IntPtr]1) | Out-Null } }
function Focused { [int][W]::SendMessage($script:listL, 0x100C, [IntPtr]-1, [IntPtr]1) }
function Visible($h) { [W]::IsWindowVisible($h) }
function Wait { $sw = [Diagnostics.Stopwatch]::StartNew()
    while ([W]::Text($script:statusL) -match 'loading' -and $sw.ElapsedMilliseconds -lt 10000) { Start-Sleep -Milliseconds 20 }
    Start-Sleep -Milliseconds 150 }
function Launch([string[]]$arguments) {
    $script:p = Start-Process $Exe -ArgumentList $arguments -PassThru
    Start-Sleep -Milliseconds 1500; $script:p.Refresh(); $script:main = $script:p.MainWindowHandle
    $script:listL = Ctl 1 0; $script:statusL = Ctl 2 0
    Wait
}
function Quit { $script:p.CloseMainWindow() | Out-Null; if (-not $script:p.WaitForExit(5000)) { $script:p.Kill() } }
function Chord([int[]]$mods, [int]$key) {
    # Real input goes to whatever window is in front: never send it elsewhere.
    $wasFront = [W]::GetForegroundWindow() -eq $main
    if (-not [W]::Front($main)) { Start-Sleep -Milliseconds 300; if (-not [W]::Front($main)) { throw "not in front: input not sent" } }
    # Let activation settle (focus moves to the panel) before the keys.
    if (-not $wasFront) { Start-Sleep -Milliseconds 400 }
    Start-Sleep -Milliseconds 100
    foreach ($m in $mods) { [W]::keybd_event($m, 0, 0, [UIntPtr]::Zero) }
    [W]::keybd_event($key, 0, 1, [UIntPtr]::Zero)          # extended: arrows, not numpad
    [W]::keybd_event($key, 0, 3, [UIntPtr]::Zero)
    foreach ($m in $mods) { [W]::keybd_event($m, 0, 2, [UIntPtr]::Zero) }
    Start-Sleep -Milliseconds 200
}
'@
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System; using System.Runtime.InteropServices; using System.Text; using System.Collections.Generic;
public static class M {
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowW(string c, string t);
    [DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern int GetMenuItemCount(IntPtr h);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetMenuStringW(IntPtr h, uint id, StringBuilder s, int max, uint flags);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint f, int x, int y, uint d, UIntPtr e);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr c);
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
    [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("kernel32.dll")] static extern IntPtr VirtualAllocEx(IntPtr p, IntPtr a, UIntPtr size, uint type, uint protect);
    [DllImport("kernel32.dll")] static extern bool VirtualFreeEx(IntPtr p, IntPtr a, UIntPtr size, uint type);
    [DllImport("kernel32.dll")] static extern bool ReadProcessMemory(IntPtr p, IntPtr a, int[] buf, UIntPtr size, out UIntPtr read);
    [DllImport("kernel32.dll")] static extern bool WriteProcessMemory(IntPtr p, IntPtr a, int[] buf, UIntPtr size, out UIntPtr written);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    // LVM_GETITEMRECT with the RECT in the list's own process.
    public static int[] ItemRect(IntPtr list, int row) {
        uint pid; GetWindowThreadProcessId(list, out pid);
        var proc = OpenProcess(0x0038, false, pid);
        var mem = VirtualAllocEx(proc, IntPtr.Zero, (UIntPtr)16, 0x3000, 0x04);
        var rect = new int[] { 2, 0, 0, 0 }; UIntPtr n;
        WriteProcessMemory(proc, mem, rect, (UIntPtr)16, out n);
        SendMessageW(list, 0x100E, (IntPtr)row, mem);
        ReadProcessMemory(proc, mem, rect, (UIntPtr)16, out n);
        VirtualFreeEx(proc, mem, UIntPtr.Zero, 0x8000); CloseHandle(proc);
        return rect;
    }
    public static IntPtr Menu() { var h = FindWindowW("#32768", null); return (h != IntPtr.Zero && IsWindowVisible(h)) ? h : IntPtr.Zero; }
    public static string[] Items(IntPtr menuWindow) {
        var menu = SendMessageW(menuWindow, 0x01E1, IntPtr.Zero, IntPtr.Zero);   // MN_GETHMENU
        var list = new List<string>(); int n = GetMenuItemCount(menu);
        for (int i = 0; i < n; i++) { var b = new StringBuilder(256); GetMenuStringW(menu, (uint)i, b, 256, 0x400); list.Add(b.ToString().Replace("&", "")); }
        return list.ToArray();
    }
    public static IntPtr WindowOf(uint pid, string like) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); var b = new StringBuilder(512); GetWindowTextW(h, b, 512);
            if (p == pid && IsWindowVisible(h) && b.ToString().Contains(like)) { found = h; return false; } return true; }, IntPtr.Zero);
        return found;
    }
}
"@
[M]::SetThreadDpiAwarenessContext([IntPtr]::new(-4)) | Out-Null
$Fixture = Join-Path $Root 'shell-fixture'
Remove-Item $Fixture -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$Fixture\sub" -Force | Out-Null
foreach ($n in 'alpha.txt', 'beta.txt', 'gamma.txt') { Set-Content "$Fixture\$n" $n }
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-shell-$PID.ini"
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Invoke-Expression $helpers
Launch @("`"$Fixture`"")
function Goto($prefix) {
    # Retry while the listing is still arriving: the cursor must leave "..".
    for ($try = 0; $try -lt 5; $try++) { Key @(0x24); Char $prefix; Start-Sleep -Milliseconds 150; if ((Focused) -gt 0) { return }; Start-Sleep -Milliseconds 1100 }
}
function WaitMenu { $sw = [Diagnostics.Stopwatch]::StartNew(); while ([M]::Menu() -eq [IntPtr]::Zero -and $sw.ElapsedMilliseconds -lt 5000) { Start-Sleep -Milliseconds 50 }; Start-Sleep -Milliseconds 300; [M]::Menu() }
function MenuKey($menu, [int[]]$keys) { foreach ($k in $keys) { [M]::PostMessageW($menu, 0x100, [IntPtr]$k, [IntPtr]1) | Out-Null; Start-Sleep -Milliseconds 100 } }
function WaitWindow($like) { $sw = [Diagnostics.Stopwatch]::StartNew(); $h = [IntPtr]::Zero
    while ($h -eq [IntPtr]::Zero -and $sw.ElapsedMilliseconds -lt 8000) { $h = [M]::WindowOf([uint32]$p.Id, $like); Start-Sleep -Milliseconds 100 }; $h }
$ext = if ((Get-ItemProperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced).HideFileExt -eq 1) { '' } else { '.txt' }
function Properties($menu) { MenuKey $menu @(0x26, 0x0D) }   # Up selects the last item, Properties

Goto 'alpha'
[M]::PostMessageW($listL, 0x100, [IntPtr]0x5D, [IntPtr]1) | Out-Null   # Menu key
$menu = WaitMenu
$items = if ($menu -ne [IntPtr]::Zero) { [M]::Items($menu) } else { @() }
Check 'the Menu key opens the Explorer menu' ($items -contains 'Properties' -and $items.Count -gt 4) "items: $($items -join ' | ')"
Check 'the menu has Open and Copy but no Rename' (($items -match '^Open').Count -gt 0 -and $items -contains 'Copy' -and -not ($items -contains 'Rename')) "items: $($items -join ' | ')"
if ($menu -ne [IntPtr]::Zero) { Properties $menu }
$props = WaitWindow "alpha$ext Properties"
Check 'Properties shows the cursor file' ($props -ne [IntPtr]::Zero) 'no window'
if ($props -ne [IntPtr]::Zero) { [M]::PostMessageW($props, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 500 }
Check 'focus returns to the panel' ((Focused) -ge 0 -and [W]::Focus($main) -eq $listL) "focus=$([W]::Focus($main)) list=$listL"

Goto 'beta'; Key @(0x2D, 0x2D)   # mark beta and gamma; cursor moves past them
[M]::PostMessageW($listL, 0x100, [IntPtr]0x5D, [IntPtr]1) | Out-Null
$menu = WaitMenu
if ($menu -ne [IntPtr]::Zero) { Properties $menu }
$props = WaitWindow "beta$ext, ... Properties"
Check 'with marks, the menu acts on the marked files' ($props -ne [IntPtr]::Zero) 'no window naming both files'
if ($props -ne [IntPtr]::Zero) { [M]::PostMessageW($props, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 500 }

$r = New-Object M+RECT; [M]::GetWindowRect($listL, [ref]$r) | Out-Null
$below = [IntPtr]((($r.B - $r.T) - 20) * 65536 + 40)   # client point near the bottom: no row
[M]::PostMessageW($listL, 0x0204, [IntPtr]2, $below) | Out-Null; [M]::PostMessageW($listL, 0x0205, [IntPtr]0, $below) | Out-Null
$menu = WaitMenu
$items = if ($menu -ne [IntPtr]::Zero) { [M]::Items($menu) } else { @() }
Check 'a right-click on empty space gives the folder menu' ($items -contains 'New' -or ($items -match '^Paste').Count -gt 0) "items: $($items -join ' | ')"
if ($menu -ne [IntPtr]::Zero) { MenuKey $menu @(0x1B, 0x1B) }
Start-Sleep -Milliseconds 300
Check 'Esc closes it' ([M]::Menu() -eq [IntPtr]::Zero) 'menu still open'

Chord @(0x10) 0x79   # Shift+F10, real keys
$menu = WaitMenu
Check 'Shift+F10 opens the menu' ($menu -ne [IntPtr]::Zero) 'no menu'
if ($menu -ne [IntPtr]::Zero) { MenuKey $menu @(0x1B) }
Start-Sleep -Milliseconds 300

# Drag: a test drop target records what arrives.
$script:dropped = $null
$target = Join-Path $Root 'drop-target'
Remove-Item $target -Recurse -Force -ErrorAction SilentlyContinue; New-Item -ItemType Directory $target | Out-Null
Start-Process explorer.exe $target
$explorer = [IntPtr]::Zero; $sw = [Diagnostics.Stopwatch]::StartNew()
$shellApp = New-Object -ComObject Shell.Application
function ExplorerAt { @($shellApp.Windows() | Where-Object { $_.LocationURL -like '*/drop-target' }) }
while ($explorer -eq [IntPtr]::Zero -and $sw.ElapsedMilliseconds -lt 8000) { Start-Sleep -Milliseconds 200; $w = ExplorerAt | Select-Object -First 1; if ($w) { $explorer = [IntPtr][long]$w.HWND } }
$main_r = New-Object M+RECT; [M]::GetWindowRect($main, [ref]$main_r) | Out-Null
[W]::SendMessage($explorer, 0x0112, [IntPtr]0xF120, [IntPtr]::Zero) | Out-Null   # SC_RESTORE
Add-Type -Name Mv -Namespace X -MemberDefinition '[DllImport("user32.dll")] public static extern bool MoveWindow(System.IntPtr h, int x, int y, int w, int hh, bool r); [DllImport("user32.dll")] public static extern bool SetWindowPos(System.IntPtr h, System.IntPtr a, int x, int y, int w, int hh, uint f);'
[X.Mv]::SetWindowPos($explorer, [IntPtr]-1, $main_r.R - 900, $main_r.T + 300, 800, 600, 0x40) | Out-Null
Start-Sleep -Milliseconds 1500
$fr = New-Object M+RECT; [M]::GetWindowRect($explorer, [ref]$fr) | Out-Null
Key @(0x24)
if (-not [W]::Front($main)) { throw 'not in front' }
Start-Sleep -Milliseconds 300
# A marked row (beta) carries both marks.
$row = [IntPtr]2   # LVIR_LABEL of the item rect
$rect = [M]::ItemRect($listL, 3)   # beta (after .. and sub, alpha)
$x = $r.L + $rect[0] + 20; $y = $r.T + [int](($rect[1] + $rect[3]) / 2)
$screen = [Windows.Forms.SystemInformation]::VirtualScreen
function Set-MousePosition([int]$mx, [int]$my) {
    # Injected input, as a real mouse: SetCursorPos alone does not drive a drag.
    $nx = [int](($mx - $screen.Left) * 65535 / ($screen.Width - 1)); $ny = [int](($my - $screen.Top) * 65535 / ($screen.Height - 1))
    [M]::mouse_event(0x8001 -bor 0x4000, $nx, $ny, 0, [UIntPtr]::Zero)
}
Set-MousePosition $x $y; Start-Sleep -Milliseconds 100
[M]::mouse_event(0x02, 0, 0, 0, [UIntPtr]::Zero)
$tx = [int](($fr.L + $fr.R) / 2); $ty = [int](($fr.T + $fr.B) / 2)
for ($i = 1; $i -le 20; $i++) {
    Set-MousePosition ($x + [int](($tx - $x) * $i / 20)) ($y + [int](($ty - $y) * $i / 20))
    Start-Sleep -Milliseconds 40; [Windows.Forms.Application]::DoEvents()
}
for ($i = 0; $i -lt 10; $i++) { Start-Sleep -Milliseconds 30; [Windows.Forms.Application]::DoEvents() }
[M]::mouse_event(0x04, 0, 0, 0, [UIntPtr]::Zero)
$sw = [Diagnostics.Stopwatch]::StartNew()
while ($null -eq $script:dropped -and $sw.ElapsedMilliseconds -lt 3000) { Start-Sleep -Milliseconds 30; [Windows.Forms.Application]::DoEvents() }
$names = @(Get-ChildItem $target -Name | Sort-Object)
Check 'dragging a marked row into Explorer carries the marked files' (($names -join ',') -eq 'beta.txt,gamma.txt') "arrived: $($names -join ',')"
ExplorerAt | ForEach-Object { $_.Quit() }
Start-Sleep -Milliseconds 800
Check 'Explorer moved them (same drive) and the panel refreshed' (-not (Test-Path "$Fixture\beta.txt") -and [int][W]::SendMessage($listL, 0x1004, 0, 0) -eq 3) "rows=$([int][W]::SendMessage($listL, 0x1004, 0, 0))"
Check 'the app is still responsive' ($p.Responding -and -not $p.HasExited) 'not responding'
Quit
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Remove-Item $Fixture -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item $target -Recurse -Force -ErrorAction SilentlyContinue
Write-Host "$failures failure(s)"
exit $failures
