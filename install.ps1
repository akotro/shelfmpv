# irm https://git.akotro.dev/akotro/shelfmpv/raw/branch/main/install.ps1 | iex
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$repo = 'https://git.akotro.dev/akotro/shelfmpv'
$dir = "$env:LOCALAPPDATA\Programs\shelfmpv"
$asset = 'shelfmpv-x86_64-pc-windows-gnu.zip'

$tag = (Invoke-RestMethod 'https://git.akotro.dev/api/v1/repos/akotro/shelfmpv/releases/latest').tag_name
$tmp = New-Item -ItemType Directory (Join-Path $env:TEMP ([guid]::NewGuid()))
Invoke-WebRequest "$repo/releases/download/$tag/$asset" -OutFile "$tmp\$asset"
Invoke-WebRequest "$repo/releases/download/$tag/SHA256SUMS" -OutFile "$tmp\SHA256SUMS"
$want = (Select-String -Path "$tmp\SHA256SUMS" -Pattern " $asset$").Line.Split(' ')[0]
if ((Get-FileHash "$tmp\$asset").Hash -ne $want) { throw "Checksum mismatch for $asset" }
Expand-Archive "$tmp\$asset" $dir -Force
Remove-Item -Recurse $tmp

$path = [Environment]::GetEnvironmentVariable('Path', 'User')
if (($path -split ';') -notcontains $dir) {
    [Environment]::SetEnvironmentVariable('Path', "$path;$dir", 'User')
    $env:Path += ";$dir"
}
"Installed shelfmpv $tag to $dir"

if (Get-Command mpv -ErrorAction SilentlyContinue) { return }
$cmd = if (Get-Command scoop -ErrorAction SilentlyContinue) {
    'scoop bucket add extras; scoop install extras/mpv'
} elseif (Get-Command winget -ErrorAction SilentlyContinue) {
    'winget install -e --id shinchiro.mpv'
}
if ($cmd -and (Read-Host "shelfmpv plays in mpv, which is not installed. Run '$cmd'? [y/N]") -match '^[yY]') {
    Invoke-Expression $cmd
} else {
    'shelfmpv needs mpv to play: https://mpv.io/installation/'
}
