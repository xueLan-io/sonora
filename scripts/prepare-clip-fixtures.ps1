# Final verification only. FFmpeg creates synthetic test inputs; application clipping is native Rust.
param([string]$Encoder='D:/ComfyUI_windows_portable/python_embeded/Lib/site-packages/imageio_ffmpeg/binaries/ffmpeg-win-x86_64-v7.1.exe')
$ErrorActionPreference='Stop'
$fixtureRoot=Join-Path $PSScriptRoot '../src-tauri/tests/fixtures'
New-Item -ItemType Directory -Force -Path $fixtureRoot | Out-Null
$signal='aevalsrc=0.3*sin(2*PI*440*t)|0.3*sin(2*PI*997*t):s=44100:d=3'
& $Encoder -nostdin -hide_banner -loglevel error -f lavfi -i $signal -c:a libmp3lame -b:a 128k -metadata title='Native clipping synthetic CBR' -y (Join-Path $fixtureRoot 'clip-cbr.mp3')
if($LASTEXITCODE -ne 0){throw 'MP3 CBR fixture generation failed'}
& $Encoder -nostdin -hide_banner -loglevel error -f lavfi -i $signal -c:a libmp3lame -q:a 3 -metadata title='Native clipping synthetic VBR' -y (Join-Path $fixtureRoot 'clip-vbr.mp3')
if($LASTEXITCODE -ne 0){throw 'MP3 VBR fixture generation failed'}
& $Encoder -nostdin -hide_banner -loglevel error -f lavfi -i $signal -c:a aac -profile:a aac_low -b:a 128k -f adts -y (Join-Path $fixtureRoot 'clip-lc.aac')
if($LASTEXITCODE -ne 0){throw 'AAC fixture generation failed'}
