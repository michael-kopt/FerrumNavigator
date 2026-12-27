# Makes the folders the live suites browse, in local\fixtures. Leaves alone
# what is there already.
#   pwsh -File scripts\live\make-fixtures.ps1
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'guard.ps1')
foreach ($d in $TestWork, "${TestRoot}tmp", "${TestRoot}out") { [void][IO.Directory]::CreateDirectory($d) }
function Make([string]$Name, [string[]]$Folders, [hashtable]$Files) {
    $to = "$TestFixtures\$Name"
    if (Test-Path $to) { return "$Name is there" }
    foreach ($d in $Folders) { [void][IO.Directory]::CreateDirectory("$to\$d") }
    foreach ($f in $Files.Keys) { [IO.File]::WriteAllText("$to\$f", $Files[$f]) }
    "$Name made"
}
Make 'm2' 'a', 'b' @{ 'Cargo.toml' = 'x'; 'lib.rs' = 'x'; 'main.rs' = 'x'; 'notes.bak' = 'x'; 'readme.md' = 'x'; 'report.pdf' = 'x' }
Make 'right' 'docs', 'src' @{ 'data.csv' = 'data.csv'; 'notes.txt' = 'notes.txt'; 'todo.md' = 'todo.md' }
$many = "$TestFixtures\fixture-100k"
if (Test-Path $many) { return 'fixture-100k is there' }
foreach ($i in 1..20) { [void][IO.Directory]::CreateDirectory("$many\folder$i") }
$types = 'txt', 'jpg', 'pdf', 'rs', 'log'
for ($i = 0; $i -lt 100000; $i++) { [IO.File]::WriteAllBytes(("$many\file{0:d6}.{1}" -f $i, $types[$i % 5]), [byte[]]::new($i % 97)) }
'fixture-100k made'
