# Makes the folder that the suite "docker" needs in the virtual machine: the
# stand-in for docker.exe, and a few programs of Git for Windows for it.
param([Parameter(Mandatory)][string]$To)
$ErrorActionPreference = 'Stop'
$git = Join-Path (Get-Command git.exe -All | ForEach-Object { Split-Path (Split-Path $_.Source) } | Where-Object { Test-Path "$_\usr\bin\sh.exe" } | Select-Object -First 1) 'usr\bin'
if ([IO.Directory]::Exists($To)) { [IO.Directory]::Delete($To, $true) }
foreach ($d in 'box\usr\bin', 'box\work\sub', 'box\tmp', 'box\etc', 'box\usr\local\bin') { [void][IO.Directory]::CreateDirectory("$To\$d") }
foreach ($p in 'sh', 'stat', 'cat', 'head', 'tail', 'mv', 'rm', 'mkdir', 'rmdir', 'chmod', 'chown', 'touch', 'df', 'find', 'readlink', 'env', 'id', 'ls', 'cp', 'cmp', 'sleep') { Copy-Item "$git\$p.exe" "$To\box\usr\bin" }
foreach ($d in 'msys-2.0', 'msys-iconv-2', 'msys-intl-8', 'msys-gcc_s-seh-1', 'msys-ncursesw6', 'msys-readline8') { Copy-Item "$git\$d.dll" "$To\box\usr\bin" }
foreach ($p in @('docker', 'stand-in'), @('shell', 'shell')) { rustc --edition 2024 -O -o "$To\$($p[0]).exe" "$PSScriptRoot\$($p[1]).rs"; if ($LASTEXITCODE) { throw 'rustc' } }
# On the server Docker is where only terminals look.
[IO.File]::WriteAllText("$To\box\usr\local\bin\docker", "#!/bin/sh`nexec C:/FerrumNavigator/docker/docker.exe `"`$@`"`n")
[IO.File]::WriteAllText("$To\box\work\index.html", 'hello'); [IO.File]::WriteAllText("$To\box\work\sub\deep.txt", 'deep')

# Plays sudo: the password is right-Root1, and what it runs can tell by FN_ROOT.
[IO.File]::WriteAllText("$To\box\usr\local\bin\sudo", @'
#!/bin/sh
if [ "$1" = -- ]; then shift; FN_ROOT=1 exec "$@"; fi
prompt=$3; shift 4
for i in 1 2 3; do
  printf %s "$prompt" >&2; IFS= read -r word
  if [ "$word" = right-Root1 ]; then FN_ROOT=1; export FN_ROOT; exec "$@"; fi
  echo 'Sorry, try again.' >&2
done
echo 'sudo: 3 incorrect password attempts' >&2; exit 1
'@.Replace("`r", ''))
Remove-Item "$To\*.pdb"
