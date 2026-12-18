"""Build the demo library used for the Microsoft Store screenshots and trailer.

Downloads free-licensed sample photos (Lorem Picsum / Unsplash License),
makes a few derived clips with ffmpeg, lays everything out as a believable
photo library with back-dated file times and EXIF dates, writes CREDITS.md,
and pre-seeds a private index DB whose ONLY root is the demo library, so the
app never scans real user folders.

    python build_library.py --work <dir> [--ffmpeg <ffmpeg.exe>] [--credits <CREDITS.md>]

Needs: Python 3.9+, Pillow (`pip install pillow`), ffmpeg, Windows.
Outputs <work>\\raw (downloads), <work>\\library (the demo library),
<work>\\demo.db (seeded index). Run the app with IG_DB=<work>\\demo.db.
"""
import argparse, ctypes, datetime as dt, json, os, random, shutil, sqlite3, subprocess, sys, urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from PIL import Image

# Picsum ids (looked at by hand: landscapes, cities, food, animals, no faces/logos).
# A trailing "p" means portrait (2000x3000), otherwise landscape (3000x2000).
FOLDERS = {
    r"Pictures\Trips\Goa 2026": ("2026-03-12", "2026-03-18", "12 13 16 92 108 244 124 179 50"),
    r"Pictures\Trips\Manali 2025": ("2025-10-04", "2025-10-09", "29 235 296 260p 256 66 191 243"),
    r"Pictures\Trips\Paris 2025": ("2025-11-20", "2025-11-26", "234 43 122 257 193 288 308 212 195p"),
    r"Pictures\Pets": ("2025-10-15", "2026-11-20", "40 169 237 200 275 219"),
    r"Pictures\Food": ("2025-10-20", "2026-12-10", "102 42 225 292 312 63 75p 113"),
    r"Pictures\Wallpapers": ("2025-11-01", "2026-12-05", "10 11 17 28 46 62 71 83 110 116 128 204 206 261 287"),
    r"Pictures\Camera Roll\2025": ("2025-10-12", "2025-12-30", "15 19 54 58 68 70 76 78p 82 84 93 95"),
    r"Pictures\Camera Roll\2026": ("2026-01-05", "2026-12-16", "104 106 107 111 152 162 168 174 182 184 187 203 215 217 57p 156p"),
}
# folder -> [(photo ids crossfaded in one clip, seconds, "YYYY-MM-DD HH:MM:SS")]
CLIPS = {
    r"Videos\Trips": [("92 244 124", 12, "2026-03-15 10:15:00"), ("29 235 296", 12, "2025-10-06 16:40:12"),
                      ("234 122 257", 12, "2025-11-22 21:05:33"), ("12 13 16", 10, "2026-03-17 18:30:41")],
    r"Videos\Home": [("40 169 237", 9, "2025-12-24 11:20:09"), ("102 42 292", 8, "2026-02-14 19:48:50"),
                     ("15 19 82", 10, "2026-05-09 08:12:27"), ("260p 57p 195p", 8, "2026-11-13 10:06:43")],
}


def get_json(url):
    with urllib.request.urlopen(url, timeout=60) as r:
        return json.load(r)


def fetch(pid, raw):
    portrait = pid.endswith("p")
    n = pid.rstrip("p")
    f = raw / f"{n}.jpg"
    if not f.exists():
        size = "2000/3000" if portrait else "3000/2000"
        urllib.request.urlretrieve(f"https://picsum.photos/id/{n}/{size}", f)
    return f


def set_times(path, when):
    """Set creation, access and write time (Windows)."""
    ts = int((when.timestamp() + 11644473600) * 10_000_000)
    ft = ctypes.c_ulonglong(ts)
    k = ctypes.windll.kernel32
    k.CreateFileW.restype = ctypes.c_void_p
    h = k.CreateFileW(str(path), 0x100, 0, None, 3, 0x80, None)  # FILE_WRITE_ATTRIBUTES, OPEN_EXISTING
    if h in (None, ctypes.c_void_p(-1).value):
        raise OSError(f"cannot open {path}")
    k.SetFileTime(ctypes.c_void_p(h), ctypes.byref(ft), ctypes.byref(ft), ctypes.byref(ft))
    k.CloseHandle(ctypes.c_void_p(h))


def spread(a, b, n, rng):
    """n random timestamps between dates a and b, sorted, daytime hours."""
    a = dt.datetime.fromisoformat(a); b = dt.datetime.fromisoformat(b) + dt.timedelta(days=1)
    span = (b - a).total_seconds()
    out = []
    for _ in range(n):
        t = a + dt.timedelta(seconds=rng.random() * span)
        t = t.replace(hour=rng.randint(8, 20), minute=rng.randint(0, 59), second=rng.randint(0, 59))
        out.append(min(t, dt.datetime(2026, 12, 17, 20, 0)))
    return sorted(out)


def write_jpeg(src, dst, when):
    exif = Image.Exif()
    stamp = when.strftime("%Y:%m:%d %H:%M:%S")
    exif[0x0132] = stamp  # DateTime
    exif_ifd = exif.get_ifd(0x8769)
    exif_ifd[0x9003] = stamp  # DateTimeOriginal
    exif_ifd[0x9004] = stamp
    with Image.open(src) as im:
        im.convert("RGB").save(dst, "JPEG", quality=92, exif=exif)


def make_clip(ffmpeg, photos, secs, dst, when, portrait, rng):
    w, h = (1080, 1920) if portrait else (1920, 1080)
    fps = 30
    per = secs / len(photos) + 1.0  # each photo shown for per seconds, 1 s overlaps
    inputs, filt = [], []
    for i, p in enumerate(photos):
        inputs += ["-loop", "1", "-t", f"{per:.2f}", "-i", str(p)]
        frames = int(per * fps)
        zin = i % 2 == 0
        z = f"min(zoom+0.0007,1.25)" if zin else f"if(eq(on,0),1.25,max(zoom-0.0007,1.0))"
        x = "iw/2-(iw/zoom/2)" if i % 3 == 0 else ("(iw-iw/zoom)*on/%d" % frames if i % 3 == 1 else "(iw-iw/zoom)*(1-on/%d)" % frames)
        filt.append(
            f"[{i}:v]scale={w*2}:{h*2}:force_original_aspect_ratio=increase,crop={w*2}:{h*2},"
            f"zoompan=z='{z}':x='{x}':y='ih/2-(ih/zoom/2)':d={frames}:s={w}x{h}:fps={fps},setsar=1,format=yuv420p[v{i}]"
        )
    last = "v0"
    off = 0.0
    for i in range(1, len(photos)):
        off += per - 1.0
        filt.append(f"[{last}][v{i}]xfade=transition=fade:duration=1:offset={off:.2f}[x{i}]")
        last = f"x{i}"
    total = off + per
    cmd = [ffmpeg, "-y", "-v", "error", *inputs, "-f", "lavfi", "-t", f"{total:.2f}", "-i", "anullsrc=r=48000:cl=stereo",
           "-filter_complex", ";".join(filt), "-map", f"[{last}]", "-map", f"{len(photos)}:a",
           "-c:v", "libx264", "-profile:v", "high", "-preset", "medium", "-crf", "20", "-pix_fmt", "yuv420p",
           "-c:a", "aac", "-b:a", "96k", "-t", f"{total:.2f}", "-movflags", "+faststart",
           "-metadata", "creation_time=" + when.astimezone(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000000Z"), str(dst)]
    subprocess.run(cmd, check=True)


def seed_db(db, roots):
    if db.exists():
        db.unlink()
    con = sqlite3.connect(db)
    con.executescript(
        """CREATE TABLE media (id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, kind INTEGER NOT NULL,
             size INTEGER NOT NULL, modified INTEGER NOT NULL, created INTEGER NOT NULL, taken INTEGER,
             width INTEGER, height INTEGER, duration_ms INTEGER);
           CREATE TABLE settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL) WITHOUT ROWID;
           PRAGMA user_version = 1;"""
    )
    con.execute("INSERT INTO settings VALUES ('roots', ?)", ("\n".join(str(r) for r in roots),))
    con.commit(); con.close()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--work", required=True)
    ap.add_argument("--ffmpeg", default="ffmpeg")
    ap.add_argument("--credits", default=str(Path(__file__).resolve().parent.parent / "store-screenshots" / "CREDITS.md"))
    a = ap.parse_args()
    work = Path(a.work); raw = work / "raw"; lib = work / "library"
    raw.mkdir(parents=True, exist_ok=True)
    rng = random.Random(2026)

    # 1. downloads
    ids = sorted({p for _, _, s in FOLDERS.values() for p in s.split()} | {p for cl in CLIPS.values() for c, _, _ in cl for p in c.split()})
    with ThreadPoolExecutor(8) as ex:
        files = dict(zip(ids, ex.map(lambda p: fetch(p, raw), ids)))
    meta = {}
    for page in (1, 2, 3):
        for x in get_json(f"https://picsum.photos/v2/list?page={page}&limit=100"):
            meta[x["id"]] = x
    # 2. credits
    used = sorted({int(p.rstrip("p")) for p in ids})
    lines = ["# Photo credits", "",
             "The sample photos in the Microsoft Store screenshots and trailer come from Lorem Picsum, "
             "which serves photos from Unsplash. All are under the [Unsplash License](https://unsplash.com/license) "
             "(free to use, including commercial use, no attribution required; credited here anyway). "
             "The sample videos are clips we made ourselves from these photos.", "",
             "| Picsum id | Photographer | Source | License |", "|---|---|---|---|"]
    for i in used:
        m = meta[str(i)]
        lines.append(f"| {i} | {m['author']} | {m['url']} | Unsplash License |")
    Path(a.credits).write_text("\n".join(lines) + "\n", encoding="utf-8")

    # 3. library
    if lib.exists():
        shutil.rmtree(lib)
    n_files = 0
    for folder, (d0, d1, spec) in FOLDERS.items():
        out = lib / folder; out.mkdir(parents=True)
        pids = spec.split()
        for pid, when in zip(pids, spread(d0, d1, len(pids), rng)):
            dst = out / f"IMG_{when:%Y%m%d_%H%M%S}.jpg"
            write_jpeg(files[pid], dst, when); set_times(dst, when); n_files += 1
    for folder, clips in CLIPS.items():
        out = lib / folder; out.mkdir(parents=True)
        for spec, secs, stamp in clips:
            when = dt.datetime.fromisoformat(stamp)
            pids = spec.split()
            dst = out / f"VID_{when:%Y%m%d_%H%M%S}.mp4"
            make_clip(a.ffmpeg, [files[p] for p in pids], secs, dst, when, pids[0].endswith("p"), rng)
            set_times(dst, when); n_files += 1
    # folders last so nothing re-touches them
    seed_db(work / "demo.db", [lib / "Pictures", lib / "Videos"])
    print(f"{n_files} files in {lib}; index seeded at {work / 'demo.db'} (roots: {lib}\\Pictures and {lib}\\Videos)")


if __name__ == "__main__":
    sys.exit(main())
