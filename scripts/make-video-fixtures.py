"""Small deterministic, local fixtures for native video/track/subtitle acceptance."""
from pathlib import Path
import json
import subprocess
ROOT=Path(__file__).resolve().parents[1]
OUT=ROOT/"artifacts/video-rewrite-20261021/fixtures"
OUT.mkdir(parents=True,exist_ok=True)
FF=ROOT/"tools/media/ffmpeg.exe"
(OUT/"external.srt").write_text("1\n00:00:00,000 --> 00:00:30,000\nExternal SRT subtitle\n", "utf-8")
(OUT/"external.ass").write_text("""[Script Info]
ScriptType: v4.00+
PlayResX: 1280
PlayResY: 720
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Arial,40,&H0000FFFF,&H0000FFFF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,1,2,20,20,35,1
[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:00.00,0:00:30.00,Default,,0,0,0,,{\\an8}ASS TOP POSITION\\NEmbedded subtitle
""", "utf-8")
def run(args):
    subprocess.run([str(FF),"-nostdin","-hide_banner","-v","error","-y",*args],check=True)
if not (OUT/"multi.mkv").is_file():
    run(["-f","lavfi","-i","testsrc2=size=1280x720:rate=30:duration=30","-f","lavfi","-i","sine=frequency=440:duration=30","-f","lavfi","-i","sine=frequency=880:duration=30","-i",str(OUT/"external.ass"),"-map","0:v","-map","1:a","-map","2:a","-map","3:s","-c:v","libx264","-preset","ultrafast","-crf","28","-pix_fmt","yuv420p","-c:a","aac","-c:s","ass","-metadata:s:a:0","language=zho","-metadata:s:a:0","title=Mandarin 440Hz","-metadata:s:a:1","language=eng","-metadata:s:a:1","title=English 880Hz","-metadata:s:s:0","language=eng",str(OUT/"multi.mkv")])
if not (OUT/"plain.mp4").is_file():
    run(["-i",str(OUT/"multi.mkv"),"-map","0:v","-map","0:a:0","-c","copy","-movflags","+faststart",str(OUT/"plain.mp4")])
if not (OUT/"song.wav").is_file():
    run(["-f","lavfi","-i","sine=frequency=220:duration=45","-ac","2","-ar","48000",str(OUT/"song.wav")])
print(json.dumps({p.name:p.stat().st_size for p in OUT.iterdir()}))
