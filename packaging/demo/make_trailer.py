"""Assemble the Store trailer: title card + screen recording + end card.

    python make_trailer.py --rec take3.mkv --out InstantGallery-trailer.mp4 --thumb thumb.png [--ffmpeg ffmpeg]

1920x1080, 30 fps, H.264 High yuv420p, silent AAC stereo, faststart.
"""
import argparse, subprocess

BG = "0x202020"
FONT = "C\\:/Windows/Fonts/segoeui.ttf"
FONT_B = "C\\:/Windows/Fonts/segoeuib.ttf"


def card(i, secs, lines):
    f = f"color=c={BG}:s=1920x1080:r=30:d={secs},format=yuv420p"
    for text, size, y, color, font in lines:
        f += (f",drawtext=fontfile='{font}':text='{text}':fontsize={size}:fontcolor={color}"
              f":x=(w-text_w)/2:y={y}")
    f += f",fade=t=in:st=0:d=0.4,fade=t=out:st={secs-0.4}:d=0.4"
    return f"{f}[c{i}]"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rec", required=True); ap.add_argument("--out", required=True); ap.add_argument("--thumb", required=True)
    ap.add_argument("--ffmpeg", default="ffmpeg"); ap.add_argument("--start", type=float, default=1.5)
    ap.add_argument("--length", type=float, default=38.5)
    a = ap.parse_args()
    title = card(0, 2, [("Instant Gallery", 120, 400, "white", FONT_B),
                        ("Your photos and videos. One fast\\, private gallery.", 46, 570, "0xB8B8B8", FONT)])
    end = card(1, 3, [("Free and open source  ·  No account  ·  No telemetry", 54, 480, "white", FONT)])
    fc = (f"{title};{end};[0:v]trim=start={a.start}:duration={a.length},setpts=PTS-STARTPTS,fps=30,format=yuv420p,"
          f"fade=t=in:st=0:d=0.4,fade=t=out:st={a.length-0.4}:d=0.4[r];[c0][r][c1]concat=n=3:v=1:a=0[v]")
    subprocess.run([a.ffmpeg, "-y", "-v", "error", "-i", a.rec, "-f", "lavfi", "-t", "50", "-i", "anullsrc=r=48000:cl=stereo",
                    "-filter_complex", fc, "-map", "[v]", "-map", "1:a", "-shortest",
                    "-c:v", "libx264", "-profile:v", "high", "-preset", "slow", "-crf", "18", "-pix_fmt", "yuv420p", "-r", "30",
                    "-c:a", "aac", "-b:a", "96k", "-movflags", "+faststart", a.out], check=True)
    # thumbnail: the title card at full brightness
    subprocess.run([a.ffmpeg, "-y", "-v", "error", "-i", a.out, "-ss", "1.0", "-frames:v", "1", a.thumb], check=True)


main()
