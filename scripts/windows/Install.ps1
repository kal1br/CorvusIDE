# Per-user offline install. Run again from a newer archive to update.
[CmdletBinding(SupportsShouldProcess)]
param([switch]$Uninstall, [switch]$Explorer)
$ErrorActionPreference = 'Stop'
$folder = Join-Path $env:LOCALAPPDATA 'Programs\CorvusIDE'
$exe = Join-Path $folder 'CorvusIDE.exe'
$programs = [Environment]::GetFolderPath('Programs')
if (!$programs) { $programs = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs' }
$link = Join-Path $programs 'CorvusIDE.lnk'
$verbs = @('Directory', 'Directory\Background', '*')
$base = 'HKCU:\Software\Classes'
if ($Uninstall) {
    if (!$PSCmdlet.ShouldProcess($folder, 'Remove CorvusIDE, Start shortcut and Explorer actions')) { return }
    if (Test-Path -LiteralPath $exe) { Remove-Item -LiteralPath $exe }
    foreach ($verb in $verbs) {
        $key = "$base\$verb\shell\CorvusIDE"
        if (Test-Path -LiteralPath $key) { Remove-Item -LiteralPath $key -Recurse }
    }
    if (Test-Path -LiteralPath $link) { Remove-Item -LiteralPath $link }
    if ((Test-Path -LiteralPath $folder) -and !(Get-ChildItem -LiteralPath $folder -Force)) {
        Remove-Item -LiteralPath $folder
    }
    return
}
$source = Join-Path $PSScriptRoot 'CorvusIDE.exe'
$expected = (Get-Content -LiteralPath (Join-Path $PSScriptRoot 'SHA256.txt') -Raw).Trim()
if ((Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash -ne $expected) {
    throw 'Archive is damaged. Extract all files from the same package.'
}
if (!$PSCmdlet.ShouldProcess($exe, "Install CorvusIDE and Start shortcut (Explorer actions: $Explorer)")) { return }
[IO.Directory]::CreateDirectory($folder) | Out-Null
$tmp = Join-Path $folder ([guid]::NewGuid().ToString())
try {
    Copy-Item -LiteralPath $source -Destination $tmp
    if (Test-Path -LiteralPath $exe) {
        [IO.File]::Replace($tmp, $exe, "$tmp.bak")
        Remove-Item -LiteralPath "$tmp.bak"
    } else {
        Move-Item -LiteralPath $tmp -Destination $exe
    }
} finally {
    if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp }
}
[IO.Directory]::CreateDirectory($programs) | Out-Null
$shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($link)
$shortcut.TargetPath = $exe
$shortcut.WorkingDirectory = $folder
$shortcut.Save()
if ($Explorer) {
    foreach ($verb in $verbs) {
        $key = "$base\$verb\shell\CorvusIDE"
        $arg = if ($verb -eq 'Directory\Background') { '%V' } else { '%1' }
        [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey("Software\Classes\$verb\shell\CorvusIDE\command").Close()
        Set-Item -LiteralPath $key -Value 'Open with CorvusIDE'
        Set-ItemProperty -LiteralPath $key -Name Icon -Value $exe
        Set-Item -LiteralPath "$key\command" -Value ('"{0}" "{1}"' -f $exe, $arg)
    }
}
Write-Output "Installed $exe"
