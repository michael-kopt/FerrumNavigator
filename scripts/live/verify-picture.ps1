# Pictures in the viewer (F3) and in the quick view (Ctrl+Q). Run it in the
# virtual machine (run-vm.ps1 -Names picture).
param([string]$Exe, [string]$Root)
$heic = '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AwAAAwJKAAAPwAAaYADMAAmgAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAFrAGqY/84n//qH2Xtr9zsOsE8f+OnyPpS8v78wbIOOByWXqKptAAAADAAAR4AAAWwAAhIAEEAA4Gt7oAAADAAADAAADAAADAAADAAAoeR34AAADAAADAAADAAADAAADAAQ6R3qgAAADAAADAAADAAADAAADAQrR1hgAAAMAAAMAAAMAAAMAAAMCOhqmP/ggfX+z5//DpzsOsHi129EXuwWABJgAAAMAAAkoAAA/AABpgAMwACaAAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAkYapj/zif/+ofZe2v3Ow6weLXb0Re7BYAEmAAADAAADAkoAAA/AABpgAMwACaAAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMACagapj/zif/+ofZe2v3Ow6weLXb0Re7BYAEmAAADAAADAkoAAA/AABpgAMwACaAAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMAAAMACagapj/zif/+ofZe2v3Ow6wTx/46fI+lLy/vzBsg44HJZeoqm0AAAAMAABHgAABbAACEgAQQADga3ugAAAMAAAMAAAMAAAMAAAMAACh5HfgAAAMAAAMAAAMAAAMAAAMABDpHeqAAAAMAAAMAAAMAAAMAAAMBFyIWAAADAAADAAADAAB7QBqmP/ggfX+z5//DpzsOsHi129EXuwWABJgAAAMAAAkoAAA/AABpgAMwACaAAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAADAAAGlAAAAABJSSoACAAAAAMAGgEFAAEAAAAyAAAAGwEFAAEAAAA6AAAAKAEDAAEAAAACAAAAAAAAAGAAAAABAAAAYAAAAAEAAAA='
$jxl = '/wrLBgAliAIA0Aa1nyAAABUqo4wbvJzr+fJDh8W0jesMbbVtYQljs70wSJgAMMPaYXGCbaB2G9kcmFwe4AOtqPaTrpDpgPu4n3AmfHOT8IuXIUEPgiJ3jAwpAY6HngvKYjQ8VBzRn3dIHMfQ/0akG9SB0bDx+aZmkFQYKA54kKv+Y5bAjQRuZAYiN9Al8IDrSN2koD7SaUP1yzAORA3AAPY+mBruCBbskURrxYRKYbX0Wvcxs4gkHPACfb24Trls3dYVuq4BS1v3AkBCKbMGfQR9BH0IKZCJVi15YjIzmTM5McY4YzkEi3OBw5RHB8HgDA6//yHsLeVQ/Ds+OfV/c7pZrFk3x23Xfy+08T8KhIOowp5nyaTflP9DB5SvogG10RAQDd848YVOUom/YzktPeIkGhRcFuWUiZ539Af+5yHtrbc+XlevQKHYPpwZRUZlaMi2x2T/713/yc+HAUthnsjiLMhPD8/nm2XCS7JirVezsRjw2iXURQqFxZRUYkunM02CPYRoxYFw43bbLUsZpS22QF2fL3Pu4O+PMFBhdkxSP+u/IMJ8iNr13wtt/A8DcSDqq+f/e9d/9DNggEAA'
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
Add-Type -AssemblyName System.Drawing, System.IO.Compression
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 'picture-fixture'; $out = Join-Path $TestRoot 'out'
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
foreach ($d in "$fx\a", "$fx\b") { [void][IO.Directory]::CreateDirectory($d) }
# Left red, right blue, with a white corner at the top left.
function Draw([int]$w, [int]$h) { $b = [Drawing.Bitmap]::new($w, $h, 'Format24bppRgb'); $g = [Drawing.Graphics]::FromImage($b); $g.Clear('Red'); $g.FillRectangle([Drawing.Brushes]::Blue, $w / 2, 0, $w / 2, $h); $g.FillRectangle([Drawing.Brushes]::White, 0, 0, $w / 4, $h / 4); $g.Dispose(); $b }
$b = Draw 1600 1200; $b.Save("$fx\a\aplain.png")
$item = [Runtime.CompilerServices.RuntimeHelpers]::GetUninitializedObject([Drawing.Imaging.PropertyItem]); $item.Id = 274; $item.Type = 3; $item.Len = 2; $item.Value = [byte[]](6, 0)
$b.SetPropertyItem($item); $b.Save("$fx\a\bturned.jpg", [Drawing.Imaging.ImageFormat]::Jpeg); $b.Dispose()
$png = [IO.File]::ReadAllBytes("$fx\a\aplain.png"); [IO.File]::WriteAllBytes("$fx\a\cbroken.png", $png[0..60])
[IO.File]::WriteAllBytes("$fx\a\dphoto.heic", [Convert]::FromBase64String($heic))
$b = Draw 12000 9000; $b.Save("$fx\a\ebig.jpg", [Drawing.Imaging.ImageFormat]::Jpeg); $b.Dispose()
[IO.File]::WriteAllBytes("$fx\a\hneeds.jxl", [Convert]::FromBase64String($jxl))
[IO.File]::WriteAllText("$fx\a\ftext.txt", 'no picture')
$file = [IO.File]::Create("$fx\a\gpack.zip"); $zip = [IO.Compression.ZipArchive]::new($file, 'Create')
$s = $zip.CreateEntry('inside.png').Open(); $s.Write($png, 0, $png.Length); $s.Dispose(); $zip.Dispose(); $file.Dispose()
$ini = "$fx\fn.ini"; $oldFile = $env:FERRUM_SETTINGS; $env:FERRUM_SETTINGS = $ini
[IO.File]::WriteAllText($ini, "version=1`ntheme=dark`nend`n")
function Viewer { [V]::FindWindowW('FerrumViewer', [IntPtr]::Zero) }
function Quick { [W]::GetDlgItem($main, 190) }
function Info($part, $h = (Viewer)) { [V]::Part([W]::GetDlgItem($h, 10), $part) }
function VKey([int[]]$keys, $h = (Viewer)) { foreach ($k in $keys) { [void][W]::SendMessage($h, 0x100, [IntPtr]$k, [IntPtr]1) }; Start-Sleep -Milliseconds 60 }
function Ready($h = (Viewer)) { [void](WaitFor { (Info 1 $h) -match '×|Hex|Text' -and (Info 0 $h) -notmatch 'Loading' } 10000) }
function Title { [V]::Title((Viewer)) }
# What the window shows, as a picture of it.
function Grab($h, $name) { $r = New-Object F+RECT; [void][F]::GetWindowRect($h, [ref]$r); $b = [Drawing.Bitmap]::new($r.R - $r.L, $r.B - $r.T); $g = [Drawing.Graphics]::FromImage($b); $dc = $g.GetHdc(); [void][F]::PrintWindow($h, $dc, 2); $g.ReleaseHdc($dc); $g.Dispose(); if ($name) { $b.Save("$out\picture-$name.png") }; $b }
# The share of a color among all pixels, in percent.
function Share($b, [string]$color) { $c = [Drawing.Color]::FromName($color); $n = 0; $all = 0; for ($y = 2; $y -lt $b.Height; $y += 7) { for ($x = 2; $x -lt $b.Width; $x += 7) { $all++; $p = $b.GetPixel($x, $y); if ([Math]::Abs($p.R - $c.R) + [Math]::Abs($p.G - $c.G) + [Math]::Abs($p.B - $c.B) -lt 60) { $n++ } } }; 100 * $n / $all }
# Where a color begins and ends across the middle, from top to bottom and side to side.
function Box($b, [string]$color) { $c = [Drawing.Color]::FromName($color); $l = 99999; $t = 99999; $r = -1; $d = -1; for ($y = 2; $y -lt $b.Height; $y += 8) { for ($x = 2; $x -lt $b.Width; $x += 8) { $p = $b.GetPixel($x, $y); if ([Math]::Abs($p.R - $c.R) + [Math]::Abs($p.G - $c.G) + [Math]::Abs($p.B - $c.B) -lt 60) { $l = [Math]::Min($l, $x); $t = [Math]::Min($t, $y); $r = [Math]::Max($r, $x); $d = [Math]::Max($d, $y) } } }; [pscustomobject]@{ L = $l; T = $t; R = $r; B = $d } }
$ErrorActionPreference = 'Stop'
try {
Launch @("`"$fx\a`"", "`"$fx\b`"")
Goto 'aplain'; Key @(0x72); Ready
Check 'F3 shows a picture with its size' ((Info 1) -eq 'PNG · 1,600 × 1,200' -and (Title) -like '*aplain.png - Viewer') "$(Info 1) / $(Title)"
$b = Grab (Viewer) 'plain'; $red = Box $b Red; $blue = Box $b Blue; $wide = $blue.R - $red.L; $high = $blue.B - $blue.T
Check 'whole and in its shape: red left, blue right' ($red.R -lt $blue.L + 12 -and [Math]::Abs($wide / $high - 4 / 3) -lt 0.04) "red $red blue $blue"
$fit = Info 2
Check 'made smaller to fit' ([double]($fit -replace '%') -lt 100) $fit
VKey @(0x0D); [void](WaitFor { (Info 0) -notmatch 'Loading' }); Check 'Enter shows it in its true size' ((Info 2) -eq '100%') (Info 2)
VKey @(0x6B); Check '+ zooms in' ((Info 2) -eq '125%') (Info 2)
VKey @(0x6D, 0x6D, 0x6D, 0x6D, 0x6D, 0x6D); Check '- goes back to the whole picture' ((Info 2) -eq $fit) "$(Info 2), was $fit"
VKey @(0x52); Ready; $b = Grab (Viewer) 'right'; $red = Box $b Red; $blue = Box $b Blue
Check 'R turns it to the right: red above blue' ((Info 1) -eq 'PNG · 1,200 × 1,600' -and $red.B -lt $blue.T + 12) "$(Info 1) red $red blue $blue"
VKey @(0x4C); Ready
VKey @(0x48); Check 'H shows the bytes' ((Info 1) -like 'Hex*') (Info 1)
VKey @(0x48); Ready; Check 'and H the picture again' ((Info 1) -like 'PNG*') (Info 1)
VKey @(0x31); $as = Info 1; VKey @(0x34); Ready; Check '1 is text, 4 the picture' ($as -like 'Text*' -and (Info 1) -like 'PNG*') "$as / $(Info 1)"
[void][W]::SendMessage((Viewer), 0x20A, [IntPtr](120 -shl 16), [IntPtr]0); Check 'the wheel zooms' ((Info 2) -ne $fit) (Info 2)

# From one to the next
VKey @(0x22); Ready; $b = Grab (Viewer) 'turned'; $red = Box $b Red; $blue = Box $b Blue
Check 'Page Down goes to the next, which stands upright' ((Title) -match 'bturned' -and (Info 1) -eq 'JPEG · 1,200 × 1,600' -and $red.B -lt $blue.T + 12) "$(Title) $(Info 1) red $red blue $blue"
VKey @(0x22); [void](WaitFor { (Info 1) -like 'Hex*' }); $b = Grab (Viewer) 'broken'
Check 'a broken one is shown in hex' ((Title) -match 'cbroken' -and (Info 1) -like 'Hex*') "$(Title) $(Info 1)"
$c = [Drawing.Color]::Empty; $orange = 0; for ($x = 10; $x -lt 500; $x++) { for ($y = 30; $y -lt 130; $y++) { $c = $b.GetPixel($x, $y); if ($c.R -gt 220 -and $c.G -gt 130 -and $c.G -lt 200 -and $c.B -lt 110) { $orange++ } } }
Check 'with a strip at the top that says why' ($orange -gt 100) "$orange orange pixels"
VKey @(0x4E); [void](WaitFor { (Info 1) -like 'HEIC*×*' -or (Info 1) -like 'Hex*' } 10000); Ready; $b = Grab (Viewer) 'heic'
Write-Host "HEIC here: $(Info 1)"
$red = Box $b Red; $blue = Box $b Blue
Check 'N goes on from there, to a HEIC or what it needs' ((Title) -match 'dphoto' -and ((Info 1) -like 'Hex*' -or ((Info 1) -eq 'HEIC · 1,200 × 1,600' -and $red.B -lt $blue.T + 12))) "$(Title) $(Info 1) red $red blue $blue"
$sw = [Diagnostics.Stopwatch]::StartNew(); VKey @(0x4E); [void](WaitFor { (Info 1) -like 'JPEG*12,000*' -and (Info 0) -notmatch 'Loading' } 10000); $ms = $sw.ElapsedMilliseconds
Check "108 megapixels are there quickly ($ms ms)" ((Info 1) -eq 'JPEG · 12,000 × 9,000' -and $ms -lt 1500) (Info 1)
$sw.Restart(); VKey @(0x0D); $answered = $sw.ElapsedMilliseconds; [void](WaitFor { (Info 0) -notmatch 'Loading' } 10000)
Check "and in the true size ($($sw.ElapsedMilliseconds) ms), without a wait for the window" ((Info 2) -eq '100%' -and $answered -lt 400) "$(Info 2), $answered ms"
VKey @(0x4E); [void](WaitFor { (Info 1) -like "Hex*" -or (Info 1) -like "JPEG XL*×*" }); (Grab (Viewer) "missing").Dispose()
Write-Host "JPEG XL here: $(Info 1)"; Check "JPEG XL, or what it needs" ((Title) -match "hneeds" -and (Info 1) -match "^Hex|^JPEG XL") "$(Title) $(Info 1)"
VKey @(0x4E); Check 'the last one says so' ((Info 0) -eq 'This is the last picture') (Info 0)
VKey @(0x50, 0x50, 0x50, 0x50, 0x50); Ready; Check 'P goes back to the first' ((Title) -match 'aplain') (Title)
VKey @(0x1B); [void](WaitFor { (Viewer) -eq [IntPtr]::Zero }); Check 'Esc closes it' ((Viewer) -eq [IntPtr]::Zero) 'open'
$ok = $true; try { [IO.File]::Move("$fx\a\ebig.jpg", "$fx\a\elarge.jpg") } catch { $ok = $false }
Check 'the files are free' $ok 'refused'; Wait

# The quick view
Goto 'aplain'; Chord @(0x11) 0x51; [void](WaitFor { (Info 1 (Quick)) -like 'PNG*×*' })
$b = Grab (Quick) 'quick'; Check 'the quick view shows a picture' ((Info 1 (Quick)) -eq 'PNG · 1,600 × 1,200' -and (Share $b Red) -gt 10 -and (Share $b Blue) -gt 10) "$(Info 1 (Quick)) red $(Share $b Red)"
Check 'the panel keeps the focus' ([W]::Focus($main) -eq $listL) "focus=$([W]::Focus($main))"
Key @(0x28); [void](WaitFor { (Info 1 (Quick)) -like 'JPEG*×*' }); Check 'it follows to the next' ((Info 1 (Quick)) -eq 'JPEG · 1,200 × 1,600') (Info 1 (Quick))
Key @(0x28); [void](WaitFor { (Info 1 (Quick)) -like 'Hex*' }); (Grab (Quick) 'quick-broken').Dispose(); Check 'a broken one in hex' ((Info 1 (Quick)) -like 'Hex*') (Info 1 (Quick))
Goto 'ftext'; [void](WaitFor { (Info 1 (Quick)) -like 'Text*' }); Check 'text as before' ((Info 1 (Quick)) -like 'Text*' -and (Info 0 (Quick)) -match '^10 bytes') "$(Info 0 (Quick)) $(Info 1 (Quick))"
Goto 'gpack'; Key @(0x0D); Wait; Key @(0x24, 0x28); [void](WaitFor { (Info 1 (Quick)) -like 'PNG*×*' }); Check 'a picture in an archive' ((Info 1 (Quick)) -eq 'PNG · 1,600 × 1,200') (Info 1 (Quick))
Key @(0x24, 0x0D); Wait; Goto 'aplain'; [void](WaitFor { (Info 1 (Quick)) -like 'PNG*×*' }); Ready (Quick); $before = Info 2 (Quick)
Chord @() 0x09; Chord @() 0x6B; Check 'Tab goes in, + zooms' ((Info 2 (Quick)) -ne $before) "$(Info 2 (Quick)), was $before"
Chord @() 0x1B; Check 'Esc comes back' ([W]::Focus($main) -eq $listL) "focus=$([W]::Focus($main))"
foreach ($i in 1..15) { Key @(0x28, 0x28, 0x26, 0x26) }; Start-Sleep -Milliseconds 400; Goto 'bturned'; [void](WaitFor { (Info 1 (Quick)) -like 'JPEG*×*' }); Check 'going up and down quickly' ((Info 1 (Quick)) -eq 'JPEG · 1,200 × 1,600') (Info 1 (Quick))
Quit
Check 'closing the program' ($p.HasExited -and $p.ExitCode -eq 0) "exit=$($p.ExitCode)"
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }; $env:FERRUM_SETTINGS = $oldFile }
$ErrorActionPreference = 'Continue'
Start-Sleep -Milliseconds 300
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
Write-Host "$failures failure(s)"
exit $failures
