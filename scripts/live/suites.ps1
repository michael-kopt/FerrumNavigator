# The live suites in the order they run, and what each needs besides -Exe.
$Suites = @('m1', 'm2', 'watch', 'viewer', 'picture', 'editor', 'find', 'ops', 'copy', 'faults', 'keep', 'branch', 'rename', 'zip', 'unpack', 'pack', 'rar', 'tar', 'compare', 'sync', 'syncrun', 'synctwo', 'syncarchive', 'update', 'scenario', 'access', 'paths', 'dpi', 'shell', 'mouse', 'tabs', 'queue', 'scale', 'look', 'settings', 'menus', 'quick', 'dialogs', 'return', 'device', 'phonelink', 'server', 'webdav', 's3', 'docker')

function Get-SuiteArguments([string]$Name, [string]$Root, [string]$WinRar) {
    switch ($Name) {
        'm1' { '-Fixture', "$Root\fixtures\fixture-100k" }
        'm2' { '-Fixture', "$Root\fixtures\m2" }
        default { '-Root', "$Root\work" }
    }
    if ($WinRar -and $Name -in 'rar', 'syncarchive', 'look', 'settings') { '-WinRar', $WinRar }
}
