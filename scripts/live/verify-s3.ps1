# S3: the connection window with the profiles of the AWS CLI, copying, renaming,
# deleting, the editor, the list of buckets. The server is SeaweedFS on 127.0.0.1;
# it and the AWS CLI are in the folder s3-tools, see run-vm.ps1.
param([string]$Exe, [string]$Root)
. (Join-Path $PSScriptRoot 'guard.ps1')
Assert-TestPath $Root
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'common-copy.ps1')
$tools = Join-Path $TestRoot 's3-tools'
if (-not [IO.File]::Exists("$tools\weed.exe")) { 'SKIP no s3-tools'; exit 0 }
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
[void][F]::SetThreadDpiAwarenessContext([IntPtr]-4)
$fx = Join-Path $Root 's3-fixture'; $out = Join-Path $TestRoot 'out'
if ([IO.Directory]::Exists($fx)) { [IO.Directory]::Delete($fx, $true) }
foreach ($d in "$fx\left\tree\empty", "$fx\right", "$fx\temp", "$fx\data", "$fx\home") { [void][IO.Directory]::CreateDirectory($d) }
$ini = "$fx\fn.ini"; $env:FERRUM_SETTINGS = $ini; $env:TEMP = "$fx\temp"; $env:TMP = $env:TEMP
[IO.File]::WriteAllText($ini, "version=1`ntheme=dark`nend`n"); [IO.File]::WriteAllText("$fx\left\tree\one.txt", 'first'); [IO.File]::WriteAllText("$fx\left\note & more #1.txt", 'one')
$bytes = [byte[]]::new(70MB); [Random]::new(7).NextBytes($bytes); [IO.File]::WriteAllBytes("$fx\left\big.bin", $bytes); $bytes = $null
$own = "region = us-east-1`nendpoint_url = http://127.0.0.1:8333`naws_access_key_id = fntestann`n"
[IO.File]::WriteAllText("$fx\config", ''); $config = "[profile test]`n${own}aws_secret_access_key = protects/nothing+1`n[profile wrong]`n${own}aws_secret_access_key = no`n[profile sso]`nsso_session = corp`nsso_account_id = 111122223333`nsso_role_name = Reader`n[sso-session corp]`nsso_region = us-east-1`nsso_start_url = https://example.awsapps.com/start`n"
$env:AWS_CONFIG_FILE = "$fx\config"; $env:AWS_SHARED_CREDENTIALS_FILE = "$fx\none"; $env:AWS_EC2_METADATA_DISABLED = 'true'
$path = $env:PATH; $env:PATH = "$tools\aws;$path"
$weed = Start-Process "$tools\weed.exe" 'server', "-dir=$fx\data", '-s3', '-ip=127.0.0.1', '-ip.bind=127.0.0.1', '-master.volumeSizeLimitMB=256', '-master.telemetry=false' -PassThru -WindowStyle Hidden -RedirectStandardError "$out\s3-server.log"
$users = "s3.configure -user ann -access_key fntestann -secret_key protects/nothing+1 -actions Admin,Read,Write,List,Tagging -apply`ns3.bucket.create -name photos`ns3.bucket.create -name other`n"
$said = foreach ($i in 1..8) { $t = $users | & "$tools\weed.exe" shell '-master=127.0.0.1:9333' 2>&1 | Out-String; $t; if ($t -match 'bucket other') { break }; Start-Sleep 1 }
function Path { [W]::Text($pathL) }
function Names { @(0..((Count) - 1) | ForEach-Object { [F]::Item($listL, $_, 0) }) }
function Say($d) { [W]::Text([W]::GetDlgItem($d, 0xFFFF)) }
function Push($d, [int]$id) { [void][W]::PostMessage([W]::GetDlgItem($d, $id), 0x00F5, 0, 0); Start-Sleep -Milliseconds 300 }
function Picture($name) { Start-Sleep -Milliseconds 300; $s = [Windows.Forms.Screen]::PrimaryScreen.Bounds; $b = [Drawing.Bitmap]::new($s.Width, $s.Height); $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen(0, 0, 0, 0, $b.Size); $g.Dispose(); $b.Save("$out\s3-$name.png"); $b.Dispose() }
function Type-Path([string]$to) { Chord @(0x11) 0x4C; $edit = [W]::Focus($main); [void][W]::SetText($edit, 0x0C, [IntPtr]::Zero, $to); Chord @() 0x0D; Start-Sleep -Milliseconds 400; Wait }
function Titled([string]$title, [int]$ms = 8000) { $script:found = [IntPtr]::Zero; [void](WaitFor { $h = [W]::FindWindow('#32770', $title); if ($h -ne [IntPtr]::Zero -and (Visible $h)) { $script:found = $h }; $script:found -ne [IntPtr]::Zero } $ms); $script:found }
function Refused([int[]]$mods, [int]$key) { Chord $mods $key; $d = Dialog; $said = if ($d -ne [IntPtr]::Zero) { Say $d } else { '(nothing)' }; if ($d -ne [IntPtr]::Zero) { [void][W]::PostMessage($d, 0x111, [IntPtr]2, 0); [void](WaitFor { -not (Visible $d) }) }; $said }
function Field([int]$id) { [W]::Text([W]::GetDlgItem($d, $id)) }
function Fill([int]$id, [string]$text) { [void][W]::SetText([W]::GetDlgItem($d, $id), 0x0C, [IntPtr]::Zero, $text) }
function Protocol([int]$row) { $c = [W]::GetDlgItem($d, 108); [void][W]::SendMessage($c, 0x14E, $row, 0); [void][W]::PostMessage($d, 0x111, [IntPtr](108 + 0x10000), $c); Start-Sleep -Milliseconds 300 }
function To([string]$text) { [void][W]::SetText((C 101), 0x0C, [IntPtr]::Zero, $text) }
function Hash($f) { if ([IO.File]::Exists($f)) { (Get-FileHash $f).Hash } }
Add-Type 'using System;using System.Runtime.InteropServices;public static class M{[DllImport("user32.dll")]public static extern IntPtr SendMessageW(IntPtr h,uint m,IntPtr w,IntPtr l);[DllImport("user32.dll")]public static extern bool IsWindowEnabled(IntPtr h);[DllImport("user32.dll")]public static extern uint GetMenuItemID(IntPtr m,int p);}'
# What the server has, not through S3: the text of a file, or nothing.
function There([string]$name) { try { $r = Invoke-WebRequest "http://127.0.0.1:8888/buckets/$name" -UseBasicParsing -TimeoutSec 5; $c = $r.Content; if ($c -is [byte[]]) { [Text.Encoding]::UTF8.GetString($c) } else { $c } } catch { $null } }
function Profile([string]$name) { [void][W]::SetText([W]::GetDlgItem($d, 120), 0x0C, [IntPtr]::Zero, $name) }
function Told { $q = Titled 'Ferrum Navigator' 20000; $script:said = Say $q; if ($args) { Picture $args[0] }; Push $q 2; [void](WaitFor { -not (Visible $q) }) }
$ErrorActionPreference = 'Stop'
try {
Check 'the test server is ready' ("$said" -match 'bucket other') "$said"
Launch @("`"$fx\left`"", "`"$fx\right`"")

# The window
Chord @(0x11) 0x46; $d = Titled 'Connections'; Push $d 102; Protocol 3
Check 'S3 has a bucket and a profile' ("$(Field 131)|$(Field 132)" -eq '&Bucket:|&AWS profile:' -and (Visible ([W]::GetDlgItem($d, 120))) -and -not (Visible ([W]::GetDlgItem($d, 112)))) "$(Field 131)|$(Field 132)"
Check 'and no port or key' (-not [M]::IsWindowEnabled([W]::GetDlgItem($d, 113)) -and -not [M]::IsWindowEnabled([W]::GetDlgItem($d, 114))) 'on'
Check 'without a profile it says how to make one' (WaitFor { (Field 107) -match 'no profile yet.*aws login' } 15000) (Field 107)
Picture 'none'; [IO.File]::WriteAllText("$fx\config", $config)
Check 'the profiles appear once they are made' (WaitFor { [int][W]::SendMessage([W]::GetDlgItem($d, 120), 0x146, 0, 0) -eq 3 } 15000) "$([int][W]::SendMessage([W]::GetDlgItem($d, 120), 0x146, 0, 0))"
Check 'and the note is the usual one again' (WaitFor { (Field 107) -match 'Keys are never saved' }) (Field 107)
Fill 110 'Photos'; Picture 'cue'; Fill 111 's3://photos/'; Profile 'sso'; Picture 'window'; Push $d 106; Told 'sso'
Check 'who is not signed in reads what to do' ($said -match 'aws sso login --profile sso') $said
Check 'a pasted address leaves its bucket' ((Field 111) -eq 'photos') (Field 111)
Profile 'wrong'; Push $d 106; Told; Check 'wrong keys are not accepted' ($said -match 'does not accept the access key') $said
Profile 'nobody'; Push $d 106; Told; Check 'a profile that is not there says so' ($said -match 'no profile called nobody') $said
Profile 'test'; Fill 111 'nowhere'; Push $d 106; Told; Check 'and a bucket, too' ($said -match 'no bucket called nowhere') $said
Fill 111 'photos'; Fill 115 ''; Push $d 106; Told 'works'; Check 'the test says that it works' ($said -match 'The connection to Photos works') $said
Protocol 0; Check 'other protocols have a user again' ((Field 132) -eq '&User:' -and (Visible ([W]::GetDlgItem($d, 112)))) (Field 132); Protocol 3
Push $d 104; [void](WaitFor { (Path) -like 's3://Photos*' } 15000); Wait
Check 'Connect opens the bucket' ((Path) -eq 's3://Photos/photos' -and "$(Names)" -eq '..') "$(Path): $(Names)"
$remote = [IO.File]::ReadAllText("$fx\fn-remote.ini"); Check 'the connection is in fn-remote.ini' ($remote -match '(?m)^s3=Photos \| photos \| test\r?$') $remote
Check 'the keys are in no file' (@(Get-ChildItem $fx -Filter '*.ini*' | Where-Object { [IO.File]::ReadAllText($_.FullName) -match 'fntestann|protects' }).Count -eq 0) 'found'

# Files
$home2 = 's3://Photos/photos'
Type-Path "$fx\left"; foreach ($n in 'tree', 'note', 'big') { Open $n 0x74; To "$home2/"; Click 1; [void](WaitFor { (Win) -eq [IntPtr]::Zero } 60000) }
Check 'a folder goes there' ((There 'photos/tree/one.txt') -eq 'first' -and $null -ne (There 'photos/tree/empty/')) (There 'photos/tree/one.txt')
Check 'and a file with an odd name' ((There 'photos/note%20%26%20more%20%231.txt') -eq 'one') (There 'photos/note%20%26%20more%20%231.txt')
[IO.File]::WriteAllText("$fx\left\tree\one.txt", 'second'); Open 'tree' 0x74; To "$home2/"; Click 1; [void](WaitFor { Shown 104 })
Check 'what is there already is asked about' (Shown 104) 'no question'
Click 110; Start-Sleep -Milliseconds 200; if (Shown 104) { Click 1 }; [void](Closed)
Check 'and replaced' (WaitFor { (There 'photos/tree/one.txt') -eq 'second' }) (There 'photos/tree/one.txt')
Type-Path $home2; Picture 'panel'; Check 'all are listed, and nothing else' ("$(@(Names) -join '|')" -match '^(\.\.\|)?\[?tree\]?\|big\|note & more #1$') "$(@(Names) -join '|')"
Open 'big' 0x74; To "$fx\right\"; Click 1; [void](WaitFor { (Win) -eq [IntPtr]::Zero } 60000)
Check 'a large file comes back whole' ((Hash "$fx\right\big.bin") -eq (Hash "$fx\left\big.bin")) 'differs'
Open 'note' 0x74; To "$home2/tree/"; Click 1; [void](Closed)
Check 'F5 copies there' (WaitFor { (There 'photos/tree/note%20%26%20more%20%231.txt') -eq 'one' }) 'missing'
Chord @() 0x76; $d = Titled 'New folder'; Fill 101 'made'; Push $d 1; Check 'F7 makes a folder' (WaitFor { @(Names) -contains 'made' }) "$(Names)"
Open 'tree' 0x75; To "$home2/made/"; Click 1; [void](WaitFor { (Win) -eq [IntPtr]::Zero } 20000)
Check 'F6 moves there' ((WaitFor { (There 'photos/made/tree/one.txt') -eq 'second' }) -and $null -eq (There 'photos/tree/one.txt')) (There 'photos/made/tree/one.txt')
Goto 'made'; Chord @(0x10) 0x75; [void][W]::SetText((Ctl 4 0), 0x0C, [IntPtr]::Zero, 'named'); Chord @() 0x0D; Wait
Check 'Shift+F6 renames a folder' ((WaitFor { (There 'photos/named/tree/one.txt') -eq 'second' } 10000) -and (WaitFor { @(Names) -contains 'named' -and @(Names) -notcontains 'made' })) "$(Names)"
Goto 'named'; Chord @() 0x77; $q = Dialog; $said = Say $q; Push $q 6
Check 'F8 deletes a folder for good' ((WaitFor { $null -eq (There 'photos/named/tree/one.txt') -and @(Names) -notcontains 'named' } 10000) -and $said -match 'cannot be undone') $said
function Ed { [V]::FindWindowW('FerrumEditor', [IntPtr]::Zero) }
Goto 'note'; Chord @() 0x73; [void](WaitFor { (Ed) -ne [IntPtr]::Zero } 8000); [void][M]::SendMessageW((Ed), 0x102, [IntPtr]120, [IntPtr]1); [void][W]::PostMessage((Ed), 0x111, [IntPtr]100, 0)
Check 'F4 saves there' (WaitFor { (There 'photos/note%20%26%20more%20%231.txt') -eq 'xone' } 10000) (There 'photos/note%20%26%20more%20%231.txt')
[void][W]::PostMessage((Ed), 0x10, 0, 0); [void](WaitFor { (Ed) -eq [IntPtr]::Zero })

# The buckets
Key @(0x08); Start-Sleep -Milliseconds 400; Wait; Picture 'buckets'
Check 'above a bucket are all of them' ((Path).TrimEnd('/') -eq 's3://Photos' -and "$(Names)" -match 'other.*photos') "$(Path): $(Names)"
Chord @() 0x76; $d = Titled 'New folder'; Fill 101 'mine'; Push $d 1; $q = [IntPtr]::Zero; [void](WaitFor { $script:q2 = [W]::FindWindow('#32770', 'Ferrum Navigator'); $script:q2 -ne [IntPtr]::Zero } 5000); $said = if ($q2 -ne [IntPtr]::Zero) { Say $q2 } else { "$([W]::Text($statusL)) $(try { Field 103 } catch {})" }
Check 'none is made here' ($said -match 'Buckets are made') $said
if ($q2 -ne [IntPtr]::Zero) { [void][W]::PostMessage($q2, 0x111, [IntPtr]2, 0); Start-Sleep -Milliseconds 400 }; if (Visible $d) { [void][W]::PostMessage($d, 0x111, [IntPtr]2, 0); Start-Sleep -Milliseconds 400 }

# The next start, and without the AWS CLI
Type-Path $home2; Quit; Launch @(); Check 'the next start asks nothing' (WaitFor { (Path) -eq $home2 -and "$(Names)" -match 'note' } 15000) "$(Path): $(Names)"
Quit; $env:PATH = $path; Launch @("`"$fx\left`"", "`"$fx\right`""); Chord @(0x11) 0x46; $d = Titled 'Connections'
Check 'without the AWS CLI the window says so' (WaitFor { (Field 107) -match 'aws\.amazon\.com/cli' } 8000) (Field 107)
Push $d 106; Told 'missing'; Check 'and so does the test' ($said -match 'AWS CLI is not installed') $said
Push $d 2; [void](WaitFor { -not (Visible $d) })
Quit; Check 'the program ends' ($p.HasExited -and $p.ExitCode -eq 0) "exit=$($p.ExitCode)"
} catch { Check 'the script ran to its end' $false "$_ at line $($_.InvocationInfo.ScriptLineNumber)" }
finally { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() }; if (-not $weed.HasExited) { $weed.Kill(); $weed.WaitForExit() } }
[IO.Directory]::Delete($fx, $true)
"failures: $failures"
exit $failures
