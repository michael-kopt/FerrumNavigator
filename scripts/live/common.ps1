# Shared helpers for the live checks. Dot-source after guard.ps1.
Add-Type @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class W {
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr FindWindow(string c, string t);
    [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "SendMessageW")] public static extern IntPtr SendText(IntPtr h, uint m, IntPtr w, StringBuilder l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "SendMessageW")] public static extern IntPtr SetText(IntPtr h, uint m, IntPtr w, string l);
    [DllImport("user32.dll")] public static extern IntPtr GetWindow(IntPtr h, uint c);
    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr h, int id);
    [DllImport("user32.dll")] public static extern IntPtr GetMenu(IntPtr h);
    [DllImport("user32.dll")] public static extern IntPtr GetSubMenu(IntPtr h, int pos);
    [DllImport("user32.dll")] public static extern int GetMenuItemCount(IntPtr h);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetMenuStringW(IntPtr h, uint id, StringBuilder s, int max, uint flags);
    [DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr h);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
    public static string MenuText(IntPtr menu, int pos) { var b = new StringBuilder(256); GetMenuStringW(menu, (uint)pos, b, 256, 0x400); return b.ToString(); }
    public static int Flags(IntPtr main) { var info = new GUITHREADINFO(); info.cbSize = Marshal.SizeOf(info); GetGUIThreadInfo(GetWindowThreadProcessId(main, IntPtr.Zero), ref info); return info.flags; }
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint a, uint b, bool attach);
    [DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr h);
    [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
    public static bool Front(IntPtr h) {
        if (GetForegroundWindow() == h) return true;
        uint mine = GetCurrentThreadId(), theirs = GetWindowThreadProcessId(GetForegroundWindow(), IntPtr.Zero);
        AttachThreadInput(mine, theirs, true);
        SetForegroundWindow(h); BringWindowToTop(h);
        AttachThreadInput(mine, theirs, false);
        return GetForegroundWindow() == h;
    }
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, IntPtr pid);
    [StructLayout(LayoutKind.Sequential)] public struct GUITHREADINFO {
        public int cbSize, flags; public IntPtr active, focus, capture, menuOwner, moveSize, caret;
        public int l, t, r, b;
    }
    [DllImport("user32.dll")] public static extern bool GetGUIThreadInfo(uint thread, ref GUITHREADINFO info);
    public static IntPtr Focus(IntPtr main) {
        var info = new GUITHREADINFO(); info.cbSize = Marshal.SizeOf(info);
        GetGUIThreadInfo(GetWindowThreadProcessId(main, IntPtr.Zero), ref info); return info.focus;
    }
    public static string Text(IntPtr h) { var b = new StringBuilder(1024); SendText(h, 0x0D, (IntPtr)1024, b); return b.ToString().Trim(); }
}
'@
function Check($name, $ok, $detail) {
    if ($ok) { Write-Host "PASS $name" } else { Write-Host "FAIL $name : $detail"; $script:failures++ }
}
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
Add-Type @"
using System; using System.Runtime.InteropServices; using System.Text;
public static class F {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
    [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr c);
    [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("kernel32.dll")] static extern IntPtr VirtualAllocEx(IntPtr p, IntPtr a, UIntPtr size, uint type, uint protect);
    [DllImport("kernel32.dll")] static extern bool VirtualFreeEx(IntPtr p, IntPtr a, UIntPtr size, uint type);
    [DllImport("kernel32.dll")] static extern bool ReadProcessMemory(IntPtr p, IntPtr a, byte[] buf, UIntPtr size, out UIntPtr read);
    [DllImport("kernel32.dll")] static extern bool WriteProcessMemory(IntPtr p, IntPtr a, byte[] buf, UIntPtr size, out UIntPtr written);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("user32.dll")] static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    // LVM_GETITEMTEXTW with an LVITEMW and buffer in the list's process.
    // Without the brackets around folders; Raw is what the list shows.
    public static string Item(IntPtr list, int row, int column) {
        var text = Raw(list, row, column);
        return column == 0 && text.Length > 2 && text[0] == '[' && text[text.Length - 1] == ']' ? text.Substring(1, text.Length - 2) : text;
    }
    public static string Raw(IntPtr list, int row, int column) {
        uint pid; GetWindowThreadProcessId(list, out pid);
        var proc = OpenProcess(0x0038, false, pid);
        var mem = VirtualAllocEx(proc, IntPtr.Zero, (UIntPtr)4096, 0x3000, 0x04);
        var item = new byte[88];
        BitConverter.GetBytes(column).CopyTo(item, 8);
        BitConverter.GetBytes((long)mem + 128).CopyTo(item, 24);
        BitConverter.GetBytes(1000).CopyTo(item, 32);
        UIntPtr n; WriteProcessMemory(proc, mem, item, (UIntPtr)88, out n);
        int len = (int)SendMessageW(list, 0x1073, (IntPtr)row, mem);
        var buf = new byte[2000];
        ReadProcessMemory(proc, (IntPtr)((long)mem + 128), buf, (UIntPtr)2000, out n);
        VirtualFreeEx(proc, mem, UIntPtr.Zero, 0x8000); CloseHandle(proc);
        return Encoding.Unicode.GetString(buf, 0, Math.Max(0, Math.Min(len, 999)) * 2);
    }
}
"@
$failures = 0
function Ctl([int]$part, [int]$side) { [W]::GetDlgItem($script:main, 100 + $part * 10 + $side) }
function Key([int[]]$keys, $target = $script:listL) { foreach ($k in $keys) { [W]::SendMessage($target, 0x100, [IntPtr]$k, [IntPtr]1) | Out-Null } }
function Char([string]$text) { foreach ($ch in $text.ToCharArray()) { [W]::SendMessage($script:listL, 0x100, [IntPtr][int][char]::ToUpper($ch), [IntPtr]1) | Out-Null; [W]::SendMessage($script:listL, 0x102, [IntPtr][int]$ch, [IntPtr]1) | Out-Null } }
function Focused { [int][W]::SendMessage($script:listL, 0x100C, [IntPtr]-1, [IntPtr]1) }
function Count { [int][W]::SendMessage($script:listL, 0x1004, 0, 0) }
function Visible($h) { [W]::IsWindowVisible($h) }
function Wait { $sw = [Diagnostics.Stopwatch]::StartNew()
    while ([W]::Text($script:statusL) -match 'loading' -and $sw.ElapsedMilliseconds -lt 10000) { Start-Sleep -Milliseconds 20 }
    Start-Sleep -Milliseconds 150 }
function Launch([string[]]$arguments) {
    $script:p = Start-Process $Exe -ArgumentList $arguments -PassThru
    Start-Sleep -Milliseconds 1500; $script:p.Refresh(); $script:main = $script:p.MainWindowHandle
    $script:listL = Ctl 1 0; $script:statusL = Ctl 2 0; $script:pathL = Ctl 0 0
    Wait
}
function Quit { $script:p.CloseMainWindow() | Out-Null; if (-not $script:p.WaitForExit(5000)) { $script:p.Kill() } }
# Real key presses go to the window in front: bring `$to` forward first.
function Chord([int[]]$mods, [int]$key, $to = $script:main) {
    $wasFront = [W]::GetForegroundWindow() -eq $to
    if (-not [W]::Front($to)) { Start-Sleep -Milliseconds 300; if (-not [W]::Front($to)) { throw "not in front: input not sent" } }
    if (-not $wasFront) { Start-Sleep -Milliseconds 400 }
    Start-Sleep -Milliseconds 100
    foreach ($m in $mods) { [W]::keybd_event($m, 0, 0, [UIntPtr]::Zero) }
    [W]::keybd_event($key, 0, 1, [UIntPtr]::Zero)
    [W]::keybd_event($key, 0, 3, [UIntPtr]::Zero)
    foreach ($m in $mods) { [W]::keybd_event($m, 0, 2, [UIntPtr]::Zero) }
    Start-Sleep -Milliseconds 300
}
. (Join-Path $PSScriptRoot 'choose.ps1')
