# What the menus had until 1.1 and the settings window has now: written to the file, then read again.
function Choose([int]$id) {
    $file = $env:FERRUM_SETTINGS; $text = if (Test-Path $file) { [IO.File]::ReadAllText($file) } else { "version=1`nend`n" }
    $key, $value = switch ($id) { 4001 { 'theme', 'system' } 4002 { 'theme', 'dark' } 4009 { 'theme', 'light' } 4003 { 'function_keys', '1' } 4006 { 'update_check', '0' } 4010 { 'programs_first', '0' } 4011 { 'full_names', '0' } 4012 { 'fit_columns', '0' } 4013 { 'folder_brackets', '1' } }
    if ($key -ne 'theme') { if ($text -match "(?m)^$key=(\d)") { $value = $Matches[1] }; $value = 1 - [int]$value }
    $text = [regex]::Replace($text, "(?m)^$key=[^\r\n]*\r?\n", '')
    [IO.File]::WriteAllText($file, [regex]::Replace($text, '(?m)^end\r?$', "$key=$value`nend"))
    [void][W]::SendMessage($script:main, 0x111, [IntPtr]4005, [IntPtr]::Zero); Start-Sleep -Milliseconds 350
}
