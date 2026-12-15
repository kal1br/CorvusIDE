"""Pack the existing x64 release and offline per-user installer."""
from hashlib import sha256
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile

here = Path(__file__).resolve().parent
target = here.parents[1] / 'target'
exe = target / 'x86_64-pc-windows-msvc' / 'release' / 'corvus-ide.exe'
archive = target / 'CorvusIDE-Windows-x64.zip'
with ZipFile(archive, 'w', compression=ZIP_DEFLATED) as package:
    package.write(exe, 'CorvusIDE.exe')
    package.write(here / 'Install.ps1', 'Install.ps1')
    package.writestr('SHA256.txt', sha256(exe.read_bytes()).hexdigest())
    package.writestr('README.txt', (
        'Extract all files. Close CorvusIDE. In PowerShell, run one command:\r\n'
        '.\\Install.ps1              Install or update for this user\r\n'
        '.\\Install.ps1 -Explorer    Also add Explorer context menu entries\r\n'
        '.\\Install.ps1 -Uninstall   Remove program and shortcuts, keep user settings\r\n'
        'Use -WhatIf to preview. To run without installing, open CorvusIDE.exe.\r\n'
    ))
print(archive)
