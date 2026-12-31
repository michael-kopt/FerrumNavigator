# Checks M2 slice 1 (type-ahead, mark by mask, invert, quick filter, history)
# in the running app. Plain keys go as messages; chords that the app reads
# with GetKeyState go as real input to the foreground window.
# Usage: verify-m2.ps1 -Exe path -Fixture dir   (fixture: a\ b\ Cargo.toml
# lib.rs main.rs notes.bak readme.md report.pdf)
param([string]$Exe, [string]$Fixture)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Fixture
$ErrorActionPreference = 'Stop'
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
$failures = 0
function Check($name, $ok, $detail) {
    if ($ok) { Write-Host "PASS $name" } else { Write-Host "FAIL $name : $detail"; $script:failures++ }
}

# Settings of its own, empty: no saved tabs or window placement.
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-verify-$PID.ini"
$stateFile = $env:FERRUM_SETTINGS -replace '\.ini$', '-state.ini'
Remove-Item "$env:FERRUM_SETTINGS*", "$stateFile*" -ErrorAction SilentlyContinue
# Expanded by the app in the path-edit test.
$env:FERRUM_TEST_RIGHT = "$TestFixtures\right"
$p = Start-Process $Exe -ArgumentList "`"$Fixture`"", "`"$TestFixtures\right`"" -PassThru
Start-Sleep -Milliseconds 1500
$p.Refresh()
$main = $p.MainWindowHandle
$children = @(); $c = [W]::GetWindow($main, 5)
while ($c -ne [IntPtr]::Zero) { $children += $c; $c = [W]::GetWindow($c, 2) }
function Ctl([int]$part, [int]$side) { [W]::GetDlgItem($main, 100 + $part * 10 + $side) }
$pathL, $listL, $statusL, $labelL, $promptL, $pathEditL, $tabsL = (0..6 | ForEach-Object { Ctl $_ 0 })
$pathR, $listR, $statusR = (0..2 | ForEach-Object { Ctl $_ 1 })

function Key([int[]]$keys, $target = $listL) {
    foreach ($k in $keys) { [W]::SendMessage($target, 0x100, [IntPtr]$k, [IntPtr]1) | Out-Null }
}
function Char([string]$text) {
    foreach ($ch in $text.ToCharArray()) { [W]::SendMessage($listL, 0x102, [IntPtr][int]$ch, [IntPtr]1) | Out-Null }
}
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
function Count { [int][W]::SendMessage($listL, 0x1004, 0, 0) }
function Focused { [int][W]::SendMessage($listL, 0x100C, [IntPtr]-1, [IntPtr]1) }
function Selected { [int][W]::SendMessage($listL, 0x1032, 0, 0) }
function Wait { $sw = [Diagnostics.Stopwatch]::StartNew()
    while ([W]::Text($statusL) -match 'loading' -and $sw.ElapsedMilliseconds -lt 10000) { Start-Sleep -Milliseconds 20 }
    Start-Sleep -Milliseconds 150 }
function Prompt($text, [int]$accept) {
    [W]::SetText($promptL, 0x0C, [IntPtr]::Zero, $text) | Out-Null   # WM_SETTEXT (sends EN_CHANGE)
    if ($accept) { Key @($accept) $promptL }
}

Wait
# Rows: .., a, b, Cargo.toml, lib.rs, main.rs, notes.bak, readme.md, report.pdf
Check 'fixture has 9 rows' ((Count) -eq 9) "count=$(Count)"

Char 'm'; Check "type-ahead 'm' jumps to main.rs" ((Focused) -eq 5) "focused=$(Focused)"
Char 'r'; Check "'mr' matches nothing: cursor stays" ((Focused) -eq 5) "focused=$(Focused)"
Start-Sleep -Milliseconds 1100
Char 'r'; Check "after a pause 'r' starts over: readme.md" ((Focused) -eq 7) "focused=$(Focused)"
Char 'r'; Check "repeated 'r' cycles to report.pdf" ((Focused) -eq 8) "focused=$(Focused)"
Char 'r'; Check "repeated 'r' wraps to readme.md" ((Focused) -eq 7) "focused=$(Focused)"
Start-Sleep -Milliseconds 1100
Char 'rep'; Check "'rep' jumps to report.pdf" ((Focused) -eq 8) "focused=$(Focused)"

Key @(0x6A); Check 'numpad * marks all 6 files' ((Selected) -eq 6) "selected=$(Selected)"
Key @(0x6A); Check 'numpad * again unmarks them' ((Selected) -eq 0) "selected=$(Selected)"

Key @(0x6B)
Check 'numpad + opens the mask prompt' ([W]::IsWindowVisible($promptL) -and [W]::Text($labelL) -eq 'Mark:') "label='$([W]::Text($labelL))'"
Check 'prompt offers *.* first' ([W]::Text($promptL) -eq '*.*') "text='$([W]::Text($promptL))'"
Check 'prompt has the focus' ([W]::Focus($main) -eq $promptL) "focus=$([W]::Focus($main))"
Prompt '*.rs;*.toml' 0x0D
Check 'Enter marks *.rs;*.toml (3 files)' ((Selected) -eq 3) "selected=$(Selected)"
Check 'prompt closed, status back, list focused' (-not [W]::IsWindowVisible($promptL) -and [W]::IsWindowVisible($statusL) -and [W]::Focus($main) -eq $listL) "focus=$([W]::Focus($main))"
Key @(0x6D)
Check 'numpad - offers the last mask' ([W]::Text($promptL) -eq '*.rs;*.toml') "text='$([W]::Text($promptL))'"
Prompt 'lib.*' 0x0D; Check 'unmark lib.* leaves 2' ((Selected) -eq 2) "selected=$(Selected)"
Key @(0x6B); Prompt '*\' 0x1B; Check 'Esc cancels a mask' ((Selected) -eq 2) "selected=$(Selected)"
Key @(0x6B); Prompt '*\' 0x0D; Check 'mask *\ marks the 2 folders' ((Selected) -eq 4) "selected=$(Selected)"

# Quick filter (Ctrl+S needs real input).
Chord @(0x11) 0x53
Check 'Ctrl+S opens the filter prompt' ([W]::IsWindowVisible($promptL) -and [W]::Text($labelL) -eq 'Filter:') "label='$([W]::Text($labelL))' fg=$([W]::GetForegroundWindow()) main=$main"
Prompt 're' 0
Check "filter 're' applies while typing: readme.md, report.pdf" ((Count) -eq 3) "count=$(Count)"
Prompt '' 0; Check 'empty filter shows everything' ((Count) -eq 9) "count=$(Count)"
Prompt '*.rs' 0x1B
Check 'Esc in the prompt drops the filter' ((Count) -eq 9 -and [W]::Focus($main) -eq $listL) "count=$(Count)"
Chord @(0x11) 0x53; Prompt '*.rs' 0x0D
Check 'Enter keeps the filter: 2 files' ((Count) -eq 3 -and [W]::Text($statusL) -match 'Filter') "count=$(Count) status='$([W]::Text($statusL))'"
Check 'only visible marks show (main.rs)' ((Selected) -eq 1) "selected=$(Selected)"
Key @(0x1B); Check 'Esc in the list removes the filter' ((Count) -eq 9 -and (Selected) -eq 4) "count=$(Count) selected=$(Selected)"
Check 'status no longer mentions the filter' ([W]::Text($statusL) -notmatch 'Filter') "status='$([W]::Text($statusL))'"

# History.
Key @(0x24, 0x28, 0x0D); Wait   # Home, Down (a), Enter
Check 'entered a' ([W]::Text($pathL) -eq (Join-Path $Fixture 'a')) "path='$([W]::Text($pathL))'"
Chord @(0x12) 0x25; Wait          # Alt+Left
Check 'Alt+Left goes back with the cursor on a' ([W]::Text($pathL) -eq $Fixture -and (Focused) -eq 1) "path='$([W]::Text($pathL))' focused=$(Focused)"
Chord @(0x12) 0x27; Wait          # Alt+Right
Check 'Alt+Right goes forward again' ([W]::Text($pathL) -eq (Join-Path $Fixture 'a')) "path='$([W]::Text($pathL))'"
if (-not [W]::Front($main)) { throw "not in front: input not sent" }; Start-Sleep -Milliseconds 100
[W]::keybd_event(0x12, 0, 0, [UIntPtr]::Zero); [W]::keybd_event(0x28, 0, 1, [UIntPtr]::Zero)
[W]::keybd_event(0x28, 0, 3, [UIntPtr]::Zero); [W]::keybd_event(0x12, 0, 2, [UIntPtr]::Zero)
Start-Sleep -Milliseconds 400
$menu = [W]::FindWindow('#32768', $null)
Check 'Alt+Down opens the history menu' ($menu -ne [IntPtr]::Zero -and [W]::IsWindowVisible($menu)) "menu=$menu"
# The previous place starts highlighted: Enter chooses it.
if ([W]::FindWindow('#32768', $null) -eq [IntPtr]::Zero) { throw 'no menu open: input not sent' }; [W]::keybd_event(0x0D, 0, 0, [UIntPtr]::Zero); [W]::keybd_event(0x0D, 0, 2, [UIntPtr]::Zero)
Start-Sleep -Milliseconds 300; Wait
Check 'choosing the back place from the menu goes there, cursor on a' ([W]::Text($pathL) -eq $Fixture -and (Focused) -eq 1) "path='$([W]::Text($pathL))' focused=$(Focused)"


# ----- Slice 2: editable path and drive selection -----
function Visible($h) { [W]::IsWindowVisible($h) }
function PathEdit($text, [int]$key) {
    [W]::SetText($pathEditL, 0x0C, [IntPtr]::Zero, $text) | Out-Null
    Key @($key) $pathEditL; Start-Sleep -Milliseconds 100; Wait
}
Chord @(0x11) 0x4C   # Ctrl+L
Check 'Ctrl+L opens the path edit with the location' ((Visible $pathEditL) -and -not (Visible $pathL) -and [W]::Text($pathEditL) -eq $Fixture) "text='$([W]::Text($pathEditL))'"
Check 'path edit has the focus' ([W]::Focus($main) -eq $pathEditL) "focus=$([W]::Focus($main))"
PathEdit 'a' 0x0D
Check 'relative name opens the folder' ([W]::Text($pathL) -eq (Join-Path $Fixture 'a')) "path='$([W]::Text($pathL))'"
Check 'path bar is back and the list focused' (-not (Visible $pathEditL) -and (Visible $pathL) -and [W]::Focus($main) -eq $listL) "focus=$([W]::Focus($main))"
Chord @(0x11) 0x4C; PathEdit '..\readme.md' 0x0D
Check 'a file opens its folder with the cursor on it' ([W]::Text($pathL) -eq $Fixture -and (Focused) -eq 7) "path='$([W]::Text($pathL))' focused=$(Focused)"
Chord @(0x11) 0x4C; PathEdit 'no-such-folder' 0x0D
Check 'a missing path keeps the edit open' ((Visible $pathEditL) -and [W]::Text($pathL) -eq $Fixture) "visible=$(Visible $pathEditL)"
Key @(0x1B) $pathEditL; Start-Sleep -Milliseconds 100
Check 'Esc closes the edit without moving' (-not (Visible $pathEditL) -and [W]::Text($pathL) -eq $Fixture -and [W]::Focus($main) -eq $listL) "path='$([W]::Text($pathL))'"
# Clicking the path bar opens the edit too.
[W]::SendMessage($pathL, 0x201, [IntPtr]1, [IntPtr]0x00050005) | Out-Null
[W]::SendMessage($pathL, 0x202, [IntPtr]0, [IntPtr]0x00050005) | Out-Null
Start-Sleep -Milliseconds 100
Check 'a click on the path bar opens the edit' ((Visible $pathEditL)) "visible=$(Visible $pathEditL)"
PathEdit '%FERRUM_TEST_RIGHT%' 0x0D
Check 'environment variables expand' ([W]::Text($pathL) -ieq $env:FERRUM_TEST_RIGHT) "path='$([W]::Text($pathL))'"

# Alt+F1 on the left: the current drive starts selected, so Enter means its root.
$sysDrive = (Split-Path -Qualifier $Fixture).ToUpper()
Chord @(0x12) 0x70; Start-Sleep -Milliseconds 300
$menu = [W]::FindWindow('#32768', $null)
Check 'Alt+F1 opens the drive menu' ($menu -ne [IntPtr]::Zero -and (Visible $menu)) "menu=$menu"
if ([W]::FindWindow('#32768', $null) -eq [IntPtr]::Zero) { throw 'no menu open: input not sent' }; [W]::keybd_event(0x0D, 0, 0, [UIntPtr]::Zero); [W]::keybd_event(0x0D, 0, 2, [UIntPtr]::Zero)
Start-Sleep -Milliseconds 300; Wait
Check 'in the same folder as the other panel, Enter on the current drive goes to its root' ([W]::Text($pathL) -eq "$sysDrive\") "path='$([W]::Text($pathL))'"
Chord @(0x12) 0x70; Start-Sleep -Milliseconds 300
if ([W]::FindWindow('#32768', $null) -eq [IntPtr]::Zero) { throw 'no menu open: input not sent' }; [W]::keybd_event(0x0D, 0, 0, [UIntPtr]::Zero); [W]::keybd_event(0x0D, 0, 2, [UIntPtr]::Zero)
Start-Sleep -Milliseconds 300; Wait
Check 'elsewhere it goes to the folder of the other panel' ([W]::Text($pathL) -ieq [W]::Text($pathR)) "path='$([W]::Text($pathL))' right='$([W]::Text($pathR))'"
Chord @(0x12) 0x70; Start-Sleep -Milliseconds 300
if ([W]::FindWindow('#32768', $null) -eq [IntPtr]::Zero) { throw 'no menu open: input not sent' }; [W]::keybd_event(0x0D, 0, 0, [UIntPtr]::Zero); [W]::keybd_event(0x0D, 0, 2, [UIntPtr]::Zero)
Start-Sleep -Milliseconds 300; Wait
Check 'and back to the root' ([W]::Text($pathL) -eq "$sysDrive\") "path='$([W]::Text($pathL))'"
Chord @(0x12) 0x70; Start-Sleep -Milliseconds 300
if ([W]::FindWindow('#32768', $null) -eq [IntPtr]::Zero) { throw 'no menu open: input not sent' }; [W]::keybd_event(0x1B, 0, 0, [UIntPtr]::Zero); [W]::keybd_event(0x1B, 0, 2, [UIntPtr]::Zero)
Start-Sleep -Milliseconds 300
Check 'Esc closes the drive menu without moving' ([W]::Text($pathL) -eq "$sysDrive\" -and -not (Visible ([W]::FindWindow('#32768', $null)))) "path='$([W]::Text($pathL))'"
# Alt+F2 acts on the right panel even from the left; the letter picks the drive.
$rightBefore = [W]::Text($pathR)
Chord @(0x12) 0x71; Start-Sleep -Milliseconds 300
$letter = [byte][char]$sysDrive.Substring(0, 1)
if ([W]::FindWindow('#32768', $null) -eq [IntPtr]::Zero) { throw 'no menu open: input not sent' }; [W]::keybd_event($letter, 0, 0, [UIntPtr]::Zero); [W]::keybd_event($letter, 0, 2, [UIntPtr]::Zero)
Start-Sleep -Milliseconds 300; Wait
Check 'Alt+F2 then the letter: right panel to that drive' ([W]::Text($pathR) -eq "$sysDrive\") "right='$([W]::Text($pathR))' before='$rightBefore'"
Check 'the left panel did not move' ([W]::Text($pathL) -eq "$sysDrive\") "left='$([W]::Text($pathL))'"


# ----- Slice 3: tabs and the settings file -----
# Alt+F2 left the right panel active: Tab back to the left.
Key @(0x09) $listR; Start-Sleep -Milliseconds 100
function TabCount { [int][W]::SendMessage($tabsL, 0x1304, 0, 0) }   # TCM_GETITEMCOUNT
function TabSel { [int][W]::SendMessage($tabsL, 0x130B, 0, 0) }     # TCM_GETCURSEL
Chord @(0x11) 0x4C; PathEdit $Fixture 0x0D
Check 'one tab: no tab strip' (-not (Visible $tabsL)) "visible=$(Visible $tabsL)"
Start-Sleep -Milliseconds 1100; Char 'r'; Key @(0x2D)               # readme.md, Insert
Check 'readme.md marked, cursor on report.pdf' ((Selected) -eq 1 -and (Focused) -eq 8) "selected=$(Selected) focused=$(Focused)"
Chord @(0x11) 0x54                                                 # Ctrl+T
Check 'Ctrl+T: two tabs, strip shown, second active' ((Visible $tabsL) -and (TabCount) -eq 2 -and (TabSel) -eq 1) "visible=$(Visible $tabsL) count=$(TabCount) sel=$(TabSel)"
Check 'the new tab is a copy (rows, mark, cursor)' ((Count) -eq 9 -and (Selected) -eq 1 -and (Focused) -eq 8) "count=$(Count) selected=$(Selected) focused=$(Focused)"
Check 'the list keeps the focus' ([W]::Focus($main) -eq $listL) "focus=$([W]::Focus($main))"
Chord @(0x11) 0x4C; PathEdit 'a' 0x0D
Chord @(0x11, 0x10) 0x09; Wait                                     # Ctrl+Shift+Tab
Check 'Ctrl+Shift+Tab: first tab with its cursor and mark' ([W]::Text($pathL) -eq $Fixture -and (Focused) -eq 8 -and (Selected) -eq 1 -and (TabSel) -eq 0) "path='$([W]::Text($pathL))' focused=$(Focused) selected=$(Selected)"
Chord @(0x11) 0x09; Wait                                           # Ctrl+Tab
Check 'Ctrl+Tab: second tab in a' ([W]::Text($pathL) -eq (Join-Path $Fixture 'a') -and (TabSel) -eq 1) "path='$([W]::Text($pathL))'"
# Click the first tab.
[W]::SendMessage($tabsL, 0x201, [IntPtr]1, [IntPtr]0x000A000A) | Out-Null
[W]::SendMessage($tabsL, 0x202, [IntPtr]0, [IntPtr]0x000A000A) | Out-Null
Start-Sleep -Milliseconds 150; Wait
Check 'a click on a tab shows it, focus back in the list' ([W]::Text($pathL) -eq $Fixture -and (TabSel) -eq 0 -and [W]::Focus($main) -eq $listL) "path='$([W]::Text($pathL))' sel=$(TabSel) focus=$([W]::Focus($main))"
Chord @(0x11) 0x57; Wait                                           # Ctrl+W
Check 'Ctrl+W closes it: the other tab, strip hidden' ([W]::Text($pathL) -eq (Join-Path $Fixture 'a') -and -not (Visible $tabsL)) "path='$([W]::Text($pathL))' visible=$(Visible $tabsL)"
Chord @(0x11) 0x57; Wait
Check 'Ctrl+W keeps the last tab' ([W]::Text($pathL) -eq (Join-Path $Fixture 'a')) "path='$([W]::Text($pathL))'"

# Session for the restart: tabs [a, fixture sorted by size (active)].
Chord @(0x11) 0x54; Chord @(0x11) 0x4C; PathEdit $Fixture 0x0D
Chord @(0x11) 0x75                                                 # Ctrl+F6: size
$p.CloseMainWindow() | Out-Null
if (-not $p.WaitForExit(5000)) { Check 'exits' $false 'still running'; $p.Kill() }
$saved = Get-Content $stateFile -Raw -ErrorAction SilentlyContinue
Check 'settings saved on exit' ($saved -match "left\.tab=name asc .*\\a\r?\n" -and $saved -match "left\.tab=size asc " -and $saved -match 'left\.active_tab=1' -and $saved -match "(?m)^end\r?$") "file:`n$saved"

function Launch([string[]]$arguments) {
    $script:p = if ($arguments) { Start-Process $Exe -ArgumentList $arguments -PassThru } else { Start-Process $Exe -PassThru }
    Start-Sleep -Milliseconds 1500; $script:p.Refresh(); $script:main = $script:p.MainWindowHandle
    $script:pathL, $script:listL, $script:statusL, $script:labelL, $script:promptL, $script:pathEditL, $script:tabsL = (0..6 | ForEach-Object { Ctl $_ 0 })
    $script:pathR, $script:listR, $script:statusR = (0..2 | ForEach-Object { Ctl $_ 1 })
    Wait
}
function Quit { $script:p.CloseMainWindow() | Out-Null; if (-not $script:p.WaitForExit(5000)) { $script:p.Kill() } }

Launch @()
Check 'restart restores both tabs and the active one' ((Visible $tabsL) -and (TabCount) -eq 2 -and (TabSel) -eq 1 -and [W]::Text($pathL) -eq $Fixture) "count=$(TabCount) sel=$(TabSel) path='$([W]::Text($pathL))'"
Check 'restart restores the right panel' ([W]::Text($pathR) -eq "$sysDrive\") "right='$([W]::Text($pathR))'"
Chord @(0x11, 0x10) 0x09; Wait
Check 'the other restored tab works' ([W]::Text($pathL) -eq (Join-Path $Fixture 'a')) "path='$([W]::Text($pathL))'"
Quit

Launch @("`"$(Join-Path $Fixture 'b')`"")
Check 'a command-line location replaces the active tab only' ([W]::Text($pathL) -eq (Join-Path $Fixture 'b') -and (TabCount) -eq 2) "path='$([W]::Text($pathL))' count=$(TabCount)"
Quit

# A torn file: set aside, the backup used, and the user told.
$good = Get-Content $env:FERRUM_SETTINGS -Raw
Set-Content $env:FERRUM_SETTINGS -Value "version=1`nleft.tab=name asc $($TestRoot.TrimEnd('\'))" -NoNewline
Launch @()
$dialog = [IntPtr]::Zero; $sw = [Diagnostics.Stopwatch]::StartNew()
while ($dialog -eq [IntPtr]::Zero -and $sw.ElapsedMilliseconds -lt 3000) { $dialog = [W]::FindWindow('#32770', 'Ferrum Navigator'); Start-Sleep -Milliseconds 100 }
Check 'a damaged file is reported' ($dialog -ne [IntPtr]::Zero) 'no dialog'
Check 'and set aside' (Test-Path "$($env:FERRUM_SETTINGS).damaged") 'no .damaged file'
Check 'the backup session is restored' ((TabCount) -eq 2 -and [W]::Text($pathL) -ne '') "count=$(TabCount) path='$([W]::Text($pathL))'"
if ($dialog -ne [IntPtr]::Zero) { [W]::SendMessage($dialog, 0x0010, 0, 0) | Out-Null }   # WM_CLOSE
Start-Sleep -Milliseconds 200
Quit
Check 'a good file is written again' ((Get-Content $env:FERRUM_SETTINGS -Raw) -match "(?m)^end\r?$") 'no end line'

# ----- Slice 4: shortcuts, menu, function-key bar, palette -----
function Button([int]$index) { [W]::GetDlgItem($main, 3000 + $index) }   # Action::ALL index
. (Join-Path $PSScriptRoot 'choose.ps1')
function Command([int]$id) { [W]::SendMessage($main, 0x0111, [IntPtr]$id, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 150 }
function BkColor { [int64][W]::SendMessage($listL, 0x1000, 0, 0) }        # LVM_GETBKCOLOR
$charcoal = 0x181714; $grey = 0xECECEC
Set-Content $env:FERRUM_SETTINGS -Value "version=1`nkey.edit_path=Alt+D, Ctrl+L`ncolor=#00a000 rs`nend`n"
Remove-Item "$($env:FERRUM_SETTINGS).bak", "$stateFile*" -ErrorAction SilentlyContinue
Launch @("`"$Fixture`"")
$menu = [W]::GetMenu($main)
Check 'a menu bar with seven menus' ([W]::GetMenuItemCount($menu) -eq 7) "count=$([W]::GetMenuItemCount($menu))"
$files = [W]::GetSubMenu($menu, 0)
Check 'menu items show the remapped shortcut' ([W]::MenuText($files, 2) -eq "Go to folder`tAlt+D") "text='$([W]::MenuText($files, 2))'"
Check 'Exit shows Alt+F4' ([W]::MenuText($files, 22) -eq "Exit`tAlt+F4") "text='$([W]::MenuText($files, 22))'"
Check 'Files has Find files with Alt+F7' ([W]::MenuText($files, 4) -eq "Find files`tAlt+F7") "text='$([W]::MenuText($files, 4))'"
Check 'Files has Multi-rename with Ctrl+M' ([W]::MenuText($files, 14) -eq "Multi-rename`tCtrl+M") "text='$([W]::MenuText($files, 14))'"
Check 'Files has Pack with Alt+F5' ([W]::MenuText($files, 15) -eq "Pack files`tAlt+F5") "text='$([W]::MenuText($files, 15))'"
Check 'Files has Unpack with Alt+F9' ([W]::MenuText($files, 16) -eq "Unpack archive`tAlt+F9") "text='$([W]::MenuText($files, 16))'"
Check 'function-key bar: F3 View available, F5 Copy too' ((Visible (Button 25)) -and [W]::Text((Button 25)) -eq 'F3 View' -and [W]::IsWindowEnabled((Button 25)) -and [W]::Text((Button 27)) -eq 'F5 Copy' -and [W]::IsWindowEnabled((Button 27))) "text='$([W]::Text((Button 25)))'"
Check 'function-key bar: Alt+F4 Exit, available' ([W]::Text((Button 24)) -eq 'Alt+F4 Exit' -and [W]::IsWindowEnabled((Button 24))) "text='$([W]::Text((Button 24)))'"
Chord @(0x12) 0x44                                                  # Alt+D
Check 'the remapped Alt+D edits the path' (Visible $pathEditL) "visible=$(Visible $pathEditL)"
Key @(0x1B) $pathEditL; Start-Sleep -Milliseconds 100
$apps = (Get-ItemProperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize).AppsUseLightTheme
Check 'light or dark like Windows by default' ((BkColor) -eq $(if ($apps -eq 0) { $charcoal } else { $grey })) "bk=$('{0:X6}' -f (BkColor))"
Choose 4009
Check 'View > Light theme is light grey' ((BkColor) -eq $grey) "bk=$('{0:X6}' -f (BkColor))"
Choose 4002
Check 'View > Dark theme recolors the panels' ((BkColor) -eq $charcoal) "bk=$('{0:X6}' -f (BkColor))"
Check 'the menu gives focus back to the panel' ([W]::Focus($main) -eq $listL) "focus=$([W]::Focus($main))"
Choose 4003
Check 'the function-key bar can be hidden' (-not (Visible (Button 25))) "visible=$(Visible (Button 25))"
Choose 4003
Check '...and shown again' (Visible (Button 25)) "visible=$(Visible (Button 25))"
# Edit the file while running, then Options > Reload settings.
(Get-Content $env:FERRUM_SETTINGS -Raw) -replace "(?m)^end", "key.new_tab=Ctrl+N`nend" | Set-Content $env:FERRUM_SETTINGS -NoNewline
Command 4005
Chord @(0x11) 0x4E; Wait                                            # Ctrl+N
Check 'Reload settings applies a new shortcut' ((TabCount) -eq 2) "tabs=$(TabCount)"
Check 'the menu shows it' ([W]::MenuText([W]::GetSubMenu([W]::GetMenu($main), 4), 0) -eq "New tab`tCtrl+N") "text='$([W]::MenuText([W]::GetSubMenu([W]::GetMenu($main), 4), 0))'"
Chord @() 0x79; Start-Sleep -Milliseconds 300                       # F10
Check 'F10 opens the menu bar' (([W]::Flags($main) -band 0x4) -ne 0) "flags=$([W]::Flags($main))"
if (([W]::Flags($main) -band 0x4) -ne 0) { [W]::keybd_event(0x1B, 0, 0, [UIntPtr]::Zero); [W]::keybd_event(0x1B, 0, 2, [UIntPtr]::Zero); Start-Sleep -Milliseconds 200 }
# The Exit button closes the app and the session is saved.
[W]::PostMessage((Button 24), 0x00F5, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null   # BM_CLICK
$exited = $p.WaitForExit(5000)
Check 'the Exit button closes the app' $exited 'still running'
if (-not $exited) { $p.Kill() }
$saved = Get-Content $env:FERRUM_SETTINGS -Raw
Check 'palette and file-edited shortcuts and colors are saved' ($saved -match 'theme=dark' -and $saved -match 'key\.edit_path=Alt\+D, Ctrl\+L' -and $saved -match 'key\.new_tab=Ctrl\+N' -and $saved -match 'color=#00a000 rs') "file:`n$saved"

# "F10 quits", and a bad shortcut reported.
(Get-Content $env:FERRUM_SETTINGS -Raw) -replace "(?m)^end", "key.exit=F10`nkey.teleport=F2`nend" | Set-Content $env:FERRUM_SETTINGS -NoNewline
Launch @()
$dialog = [IntPtr]::Zero; $sw = [Diagnostics.Stopwatch]::StartNew()
while ($dialog -eq [IntPtr]::Zero -and $sw.ElapsedMilliseconds -lt 3000) { $dialog = [W]::FindWindow('#32770', 'Ferrum Navigator'); Start-Sleep -Milliseconds 100 }
Check 'an unknown shortcut action is reported' ($dialog -ne [IntPtr]::Zero) 'no dialog'
if ($dialog -ne [IntPtr]::Zero) { [W]::SendMessage($dialog, 0x0010, 0, 0) | Out-Null; Start-Sleep -Milliseconds 300 }
Check 'the palette is restored' ((BkColor) -eq $charcoal) "bk=$('{0:X6}' -f (BkColor))"
Check 'the Exit button shows F10' ([W]::Text((Button 24)) -eq 'F10 Exit') "text='$([W]::Text((Button 24)))'"
Chord @() 0x79
Check 'with key.exit=F10, F10 quits' ($p.WaitForExit(5000)) 'still running'
if (-not $p.HasExited) { $p.Kill() }

# Let the last instance finish writing its settings before cleaning up.
Start-Sleep -Milliseconds 1000
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Write-Host "$failures failure(s)"
exit $failures
