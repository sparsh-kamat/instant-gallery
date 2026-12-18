#!/bin/bash
# Records one trailer take (usage: record_trailer.example.sh N) -> $IG_DEMO_WORK/takeN.mkv.
# Coordinates assume the 1920x1080 client area and the demo library layout.
M=${IG_DEMO_WORK:?set IG_DEMO_WORK to the build_library.py work dir}
R=${IG_REPO:-$(git rev-parse --show-toplevel)}
EXE=${IG_EXE:?path to instant-gallery.exe}
FFMPEG=${IG_FFMPEG:-ffmpeg}
python -c "
import sqlite3;c=sqlite3.connect('$M/demo.db');c.execute(\"delete from settings where key in ('folders_expanded','tile_size')\");c.commit()"
STEPS="csize:1920,1080;top:;wait:5000;park:;rec:$M/take$1.mkv;wait:2500;\
scroll:0.6,0.5,-60,100,22;wait:1200;scroll:0.6,0.5,60,100,10;wait:800;\
mc:0.0354,0.1398;wait:2500;mc:0.0286,0.0694;wait:1800;\
mc:0.0099,0.2167;wait:900;mc:0.0161,0.3574;wait:900;mc:0.0578,0.3926;wait:2200;\
mc:0.409,0.21;wait:2200;vk:0x27;wait:2000;vk:0x6B;wait:450;vk:0x6B;wait:450;vk:0x6B;wait:1200;mdrag:0.7,0.45,0.45,0.62;wait:1500;vk:0x1B;wait:700;vk:0x1B;wait:1800;\
mc:0.0099,0.5333;wait:900;mc:0.0438,0.6037;wait:2000;mc:0.197,0.21;wait:6000;recstop:"
pwsh -NoProfile -File "$R/packaging/demo/drive.ps1" -Exe "$EXE" -DemoDb "$M/demo.db" -OutDir "$M/t$1" -Steps "$STEPS" -ArgStr "--dark" -Ffmpeg "$FFMPEG"
