# M8: what screen readers get, through UI Automation. Run with pwsh -STA.
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type @"
using System; using System.Collections.Generic; using System.Runtime.InteropServices;
[ComImport, Guid("352ffba8-0973-437c-a61f-f64cafd81df9"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)] public interface ICond { }
[ComImport, Guid("14314595-b4bc-4055-95f2-58f2e42c9855"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)] public interface IArr { int Length(); IEl Get(int i); }
[ComImport, Guid("d22108aa-8ac5-49a5-837b-37bbb3d7591e"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)] public interface IEl {
    void SetFocus(); void a2(); void a3(); IArr FindAll(int scope, ICond c); void a5(); void a6(); void a7();
    [return: MarshalAs(UnmanagedType.Struct)] object Prop(int id); }
[ComImport, Guid("30cbe57d-d9d0-452a-ab13-7ac5ac4825ee"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)] public interface IUia {
    void a1(); void a2(); void a3(); IEl FromHandle(IntPtr h); void a5(); IEl Focused();
    void a7(); void a8(); void a9(); void a10(); void a11(); void a12(); void a13(); void a14(); void a15(); void a16(); void a17(); void a18(); ICond True(); }
// The interface of Windows that Narrator uses
public class El { public string Name, Id; public int Kind; public bool Focusable, Focused, Selected; }
public static class U {
    static readonly IUia uia = (IUia)Activator.CreateInstance(Type.GetTypeFromCLSID(new Guid("ff48dba4-60ef-4201-aa87-54103eef594e")));
    static El Make(IEl e) { return new El { Name = e.Prop(30005) as string ?? "", Id = e.Prop(30011) as string ?? "", Kind = (int)e.Prop(30003), Focusable = (e.Prop(30009) as bool?) == true, Focused = (e.Prop(30008) as bool?) == true, Selected = (e.Prop(30079) as bool?) == true }; }
    public static El Focus() { return Make(uia.Focused()); }
    public static El Of(IntPtr h) { return Make(uia.FromHandle(h)); }
    public static List<El> Below(IntPtr h, bool children) { var found = uia.FromHandle(h).FindAll(children ? 2 : 4, uia.True()); var all = new List<El>(); for (int i = 0; i < found.Length(); i++) all.Add(Make(found.Get(i))); return all; }
}
"@
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'access-fixture'
$env:FERRUM_SETTINGS = Join-Path $TestWork "ferrum-access-$PID.ini"
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$fx\left\folder", "$fx\right" -Force | Out-Null
foreach ($n in 'alpha.txt', 'beta.txt', 'gamma.txt') { [IO.File]::WriteAllText("$fx\left\$n", $n) }
# 50037 title bar, 50017 status bar, 50007 list row, 50033 pane, 50027 thumb, 50014 scroll bar, 50035 column, 50020 text
function Act([int]$a) { [W]::PostMessage($script:main, 0x111, [IntPtr](3000 + $a), [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 300 }
function FocusedName { [U]::Focus().Name }
# Controls a keyboard can reach that say nothing about themselves
function Nameless($h) { @([U]::Below($h, $false) | Where-Object { $_.Focusable -and -not $_.Name -and $_.Kind -notin 50037, 50017, 50007, 50033, 50027, 50014, 50035, 50020 } | ForEach-Object { "$($_.Kind)#$($_.Id)" }) }
$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx\left`"", "`"$fx\right`"")
[void][W]::Front($main); Start-Sleep -Milliseconds 400
$lists = [U]::Of($listL), [U]::Of((Ctl 1 1))
Check 'the panels are lists with names of their own' ($lists[0].Name -and $lists[1].Name -and $lists[0].Name -ne $lists[1].Name) "names='$($lists[0].Name)' '$($lists[1].Name)'"
Goto 'beta'
Check 'the focused element is the row of the cursor' ((FocusedName) -match '^beta') "focused='$(FocusedName)' kind=$([U]::Focus().Kind)"
$marked = { @([U]::Below($listL, $true) | Where-Object { $_.Kind -eq 50007 -and $_.Selected } | ForEach-Object Name) -join ',' }
Check 'no row is reported as selected at first' ((& $marked) -eq '') "selected='$(& $marked)'"
Key @(0x2D)
Check 'a marked row is reported as selected, the cursor row not' ((& $marked) -match '^beta' -and (FocusedName) -match '^gamma') "selected='$(& $marked)' focused='$(FocusedName)'"
$n = @(Nameless $main)
Check 'everything in the main window has a name' ($n.Count -eq 0) ($n -join ', ')
Act 2
Check 'Tab moves the focus to the other list' ([W]::Focus($main) -eq (Ctl 1 1)) 'elsewhere'
Write-Host "INFO focus after Tab: '$(FocusedName)'"
Act 2
# The windows
foreach ($w in @(@(27, 'FerrumTransfer', 'copy'), @(37, 'FerrumRename', 'multi-rename'), @(32, 'FerrumFind', 'find'), @(42, 'FerrumSync', 'synchronize'), @(25, 'FerrumViewer', 'viewer'))) {
    [void][W]::Front($main); Start-Sleep -Milliseconds 300; Goto 'beta'; Act $w[0]
    $ok = WaitFor { [V]::FindWindowW($w[1], [IntPtr]::Zero) -ne [IntPtr]::Zero -and (Visible ([V]::FindWindowW($w[1], [IntPtr]::Zero))) }
    $h = [V]::FindWindowW($w[1], [IntPtr]::Zero); Start-Sleep -Milliseconds 500
    $n = @(Nameless $h)
    Check "everything in the $($w[2]) window has a name" ($ok -and $n.Count -eq 0) ($n -join ', ')
    Write-Host "INFO $($w[2]): title '$([V]::Title($h))', focus on '$(FocusedName)' kind $([U]::Focus().Kind), in front: $([W]::GetForegroundWindow() -eq $h)"
    [W]::PostMessage($h, 0x10, 0, 0) | Out-Null; [void](WaitFor { $x = [V]::FindWindowW($w[1], [IntPtr]::Zero); $x -eq [IntPtr]::Zero -or -not (Visible $x) })
}
foreach ($w in @(@(12, 'quick filter', 'Filter:'), @(13, 'path', 'Path'), @(34, 'rename', 'Rename:'))) {
    Act $w[0]; $f = [U]::Focus()
    Check "the $($w[1]) field says what it is" ($f.Kind -eq 50004 -and $f.Name.Trim() -eq $w[2]) "kind=$($f.Kind) name='$($f.Name)'"
    Write-Host "INFO $($w[1]): '$($f.Name)'"
    [W]::SendMessage([W]::Focus($main), 0x100, [IntPtr]0x1B, [IntPtr]1) | Out-Null; Start-Sleep -Milliseconds 200
}
Act 29; $d = [W]::FindWindow('#32770', 'New folder'); $f = [U]::Focus(); $n = @(Nameless $d)
Check 'the new folder window says what it is' ($d -ne [IntPtr]::Zero -and $f.Name -match 'New folder' -and $n.Count -eq 0) "name='$($f.Name)' nameless=$($n -join ', ')"
[W]::PostMessage($d, 0x111, [IntPtr]2, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 300
Quit
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
$ErrorActionPreference = 'Continue'
Remove-Item "$($env:FERRUM_SETTINGS -replace '\.ini$')*" -ErrorAction SilentlyContinue
Remove-Item $fx -Recurse -Force -ErrorAction SilentlyContinue
Write-Host "$failures failure(s)"
exit $failures
