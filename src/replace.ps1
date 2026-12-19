$ErrorActionPreference = 'Stop'
$exe = $env:KODEX_EXE
$dir = $env:KODEX_DIR
$next = [IO.Path]::Combine($dir, 'new.exe')
$backup = [IO.Path]::Combine($dir, 'previous.exe')
$swapped = $false
try {
    $parent = Get-Process -Id $env:KODEX_PID -ErrorAction SilentlyContinue
    if ($parent -and !$parent.WaitForExit(30000)) { throw 'Close the installer and retry.' }
    $sha = [Security.Cryptography.SHA256]::Create()
    try { $actual = [BitConverter]::ToString($sha.ComputeHash([IO.File]::ReadAllBytes($next))).Replace('-', '') }
    finally { $sha.Dispose() }
    if ($actual -ne $env:KODEX_HASH) {
        throw 'SHA-256 mismatch.'
    }
    [IO.File]::Replace($next, $exe, $backup)
    $swapped = $true
    $child = Start-Process -FilePath $exe -WorkingDirectory ([IO.Path]::GetDirectoryName($exe)) -PassThru
    if ($child.WaitForExit(4000) -and $child.ExitCode -ne 0) { throw 'Startup failed.' }
    $swapped = $false
    [IO.File]::Delete($backup)
} catch {
    $message = $_.Exception.Message
    if ($swapped -and [IO.File]::Exists($backup)) {
        try { [IO.File]::Replace($backup, $exe, $next) }
        catch { $message += " Backup: $backup" }
    }
    if ($env:KODEX_TEST -eq "1") { throw $message }
    Add-Type -AssemblyName System.Windows.Forms
    [void][Windows.Forms.MessageBox]::Show($message, 'KodexEgeInstaller - Update failed')
} finally {
    [IO.File]::Delete($next)
    if (![IO.File]::Exists($backup)) { [IO.Directory]::Delete($dir, $false) }
}
