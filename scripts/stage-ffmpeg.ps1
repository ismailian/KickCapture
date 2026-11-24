# Copies an FFmpeg build into target/ffmpeg-bundle, which the desktop
# installer ships beside kickcapture-app.exe (in <install dir>\ffmpeg).
#   powershell -File scripts/stage-ffmpeg.ps1 [-Ffmpeg C:\path\to\ffmpeg.exe]
# Without -Ffmpeg, the ffmpeg.exe found on PATH is used.
param([string]$Ffmpeg = "")
$ErrorActionPreference = "Stop"
if (-not $Ffmpeg) { $Ffmpeg = (Get-Command ffmpeg.exe).Source }
$out = Join-Path $PSScriptRoot "..\target\ffmpeg-bundle"
New-Item -ItemType Directory -Force $out | Out-Null
Copy-Item $Ffmpeg (Join-Path $out "ffmpeg.exe") -Force
$version = (& $Ffmpeg -hide_banner -version | Select-Object -First 1)
@"
FFmpeg is a separate program, shipped unmodified beside KickCapture, which
runs it as an external process (previews, clip playback, rendering).

$version

FFmpeg is free software under the GNU GPL / LGPL; this build's license and
source are available from its publisher (for gyan.dev builds:
https://www.gyan.dev/ffmpeg/builds/) and from https://ffmpeg.org/.
"@ | Set-Content -Encoding utf8 (Join-Path $out "README-FFMPEG.txt")
Write-Output "staged $version -> $out"
