# Helpers for the synchronize window. Dot-source after common-copy.ps1, with
# $fx, $dirL and $dirR set.
$shell = New-Object -ComObject Shell.Application
function Recycled { @($shell.Namespace(10).Items() | Where-Object { "$($_.ExtendedProperty('System.Recycle.DeletedFrom'))\".StartsWith("$fx\") }) }
$t = [DateTime]::new(2024, 7, 15, 10, 30, 20)
function Put([string]$path, [string]$text, [int]$seconds = 0) { [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path)); [IO.File]::WriteAllText($path, $text); [IO.File]::SetLastWriteTime($path, $t.AddSeconds($seconds)) }
function SW { [V]::FindWindowW('FerrumSync', [IntPtr]::Zero) }
function At([int]$id) { [W]::GetDlgItem((SW), $id) }
function SetF([int]$id, [string]$text) { [W]::SetText((At $id), 0x0C, [IntPtr]::Zero, $text) | Out-Null }
function Tick([int]$id, [bool]$on) { [W]::SendMessage((At $id), 0xF1, [IntPtr][int]$on, [IntPtr]::Zero) | Out-Null }
function Cmd([int]$id) { [W]::PostMessage((SW), 0x111, [IntPtr]$id, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 100 }
function SStatus { [V]::Part((At 131), 0) }
function Rows2 { [int][W]::SendMessage((At 130), 0x1004, 0, 0) }
function Lines { if ((Rows2) -gt 0) { @(0..((Rows2) - 1) | ForEach-Object { $i = $_; $c = @(0, 3, 6, 7 | ForEach-Object { [F]::Item((At 130), $i, $_) }); ("$(if ($c[0]) { $c[0] } else { $c[2] }): $(if ($c[1] -eq '=') { '=' } else { ($c[3] -split ': ')[0] })" -replace '[^\x20-\x7E]', '' -replace '\s+', ' ').Trim() }) } }
# As before the window showed equal files too
function Hide-Same { Tick 107 $false; Cmd 107 }
function Done-Scan { WaitFor { (SStatus) -match 'Proposed|Nothing was' } 20000 }
function Mode([int]$i) { [W]::SendMessage((At 106), 0x14E, [IntPtr]$i, [IntPtr]::Zero) | Out-Null; [W]::SendMessage((SW), 0x111, [IntPtr](0x10000 + 106), (At 106)) | Out-Null }
function Has($lines, [string[]]$want) { @($want | Where-Object { $lines -notcontains $_ }).Count -eq 0 }
function Select-Row([string]$name) { $all = Lines; for ($i = 0; $i -lt $all.Count; $i++) { if ($all[$i].StartsWith("${name}:")) { Key @(0x24) (At 130); Key (@(0x28) * $i) (At 130); return } }; throw "no row $name" }
function Ask { [void](WaitFor { $script:d = [W]::FindWindow('#32770', 'Synchronize folders'); $script:d -ne [IntPtr]::Zero -and (Visible $script:d) }); if ($script:d -eq [IntPtr]::Zero) { '' } else { [W]::Text([W]::GetDlgItem($script:d, 0xFFFF)) } }
function Answer([int]$id) { [W]::PostMessage($script:d, 0x111, [IntPtr]$id, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 200 }
# Posted, because Windows ignores a simulated click in a window that is not active.
function Press([int]$id) { [W]::PostMessage((Win), 0x111, [IntPtr]$id, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 150 }
$YES = 6; $NO = 7
function Enabled([int]$id) { [W]::IsWindowEnabled((At $id)) }
# Everything below a side: path, kind, date and hash; links are not entered.
function Tree([string]$side) {
    $found = @{}
    foreach ($item in Get-ChildItem $side -Recurse -Force) {
        $name = $item.FullName.Substring($side.Length + 1)
        $found[$name] = if ($item.LinkType) { "link $($item.Target)" } elseif ($item.PSIsContainer) { 'folder' } else { "$($item.LastWriteTimeUtc.Ticks) $((Get-FileHash $item.FullName).Hash)" }
    }
    $found
}
function Differ([string[]]$except = @()) {
    $a = Tree $dirL; $b = Tree $dirR
    @(@($a.Keys) + @($b.Keys) | Sort-Object -Unique | Where-Object { $a[$_] -ne $b[$_] -and $except -notcontains $_ })
}
function SyncShot([string]$name) { if (-not $Shots) { return }; Assert-TestPath $Shots; $r = New-Object F+RECT; [void][F]::GetWindowRect((SW), [ref]$r); $b = New-Object Drawing.Bitmap ($r.R - $r.L), ($r.B - $r.T); $g = [Drawing.Graphics]::FromImage($b); $dc = $g.GetHdc(); [void][F]::PrintWindow((SW), $dc, 2); $g.ReleaseHdc($dc); $b.Save("$Shots\sync-$name.png"); $g.Dispose(); $b.Dispose() }
function Clean-Memory { if (Test-Path "$TestWork\sync") { Remove-Item "$TestWork\sync" -Recurse } }
