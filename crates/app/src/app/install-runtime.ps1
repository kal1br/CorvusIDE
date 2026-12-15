$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$tmp = Join-Path $env:TEMP ([guid]::NewGuid().ToString())
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    if ($tool -eq 'go') {
        $releases = Invoke-RestMethod 'https://go.dev/dl/?mode=json'
        $latest = $releases | Where-Object stable | Select-Object -First 1
        $asset = $latest.files | Where-Object { $_.os -eq 'windows' -and $_.arch -eq 'amd64' -and $_.kind -eq 'installer' }
        $file = Join-Path $tmp 'go.msi'
        Write-Output "Downloading $($asset.filename)..."
        Invoke-WebRequest -UseBasicParsing -Uri ("https://go.dev/dl/" + $asset.filename) -OutFile $file
        if ((Get-FileHash $file -Algorithm SHA256).Hash -ne $asset.sha256) { throw 'Go checksum mismatch' }
        $process = Start-Process -FilePath $file -Wait -PassThru
    } elseif ($tool -eq 'composer') {
        $file = Join-Path $tmp 'Composer-Setup.exe'
        Write-Output 'Downloading Composer...'
        Invoke-WebRequest -UseBasicParsing -Uri 'https://getcomposer.org/Composer-Setup.exe' -OutFile $file
        $signature = Get-AuthenticodeSignature $file
        if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notlike '*Open Source Developer, John Stevenson*') {
            throw 'Invalid Composer installer signature'
        }
        $process = Start-Process -FilePath $file -Wait -PassThru
    } else {
        $file = Join-Path $tmp 'python.exe'
        Write-Output 'Downloading Python...'
        Invoke-WebRequest -UseBasicParsing -Uri 'https://www.python.org/ftp/python/3.14.9/python-3.14.9-amd64.exe' -OutFile $file
        $signature = Get-AuthenticodeSignature $file
        if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notlike '*Python Software Foundation*') {
            throw 'Invalid Python installer signature'
        }
        $process = Start-Process -FilePath $file -ArgumentList 'PrependPath=1' -Wait -PassThru
    }
    Write-Output "Installer exit code: $($process.ExitCode)"
} finally {
    Remove-Item -LiteralPath $tmp -Recurse -Force
}
