$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$dir = Join-Path $env:USERPROFILE '.opencode\bin'
New-Item -ItemType Directory -Force -Path $dir | Out-Null
$tmp = Join-Path $dir ([guid]::NewGuid().ToString())
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    $release = Invoke-RestMethod 'https://api.github.com/repos/anomalyco/opencode/releases/latest'
    $asset = $release.assets | Where-Object name -eq 'opencode-windows-x64.zip'
    if (!$asset.digest) { throw 'No SHA256 digest for OpenCode' }
    Write-Output "Downloading OpenCode $($release.tag_name)..."
    $zip = Join-Path $tmp 'opencode.zip'
    Invoke-WebRequest -UseBasicParsing -Uri $asset.browser_download_url -OutFile $zip
    if ('sha256:' + (Get-FileHash $zip -Algorithm SHA256).Hash -ne $asset.digest) {
        throw 'OpenCode checksum mismatch'
    }
    Expand-Archive -LiteralPath $zip -DestinationPath $tmp
    $exe = Join-Path $tmp 'opencode.exe'
    $target = Join-Path $dir 'opencode.exe'
    if (Test-Path -LiteralPath $target) {
        [System.IO.File]::Replace($exe, $target, (Join-Path $tmp 'previous.exe'))
    } else {
        Move-Item -LiteralPath $exe -Destination $dir
    }
    Write-Output "Installed OpenCode in $dir"
} finally {
    Remove-Item -LiteralPath $tmp -Recurse -Force
}
