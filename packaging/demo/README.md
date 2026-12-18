# Demo library, screenshots and trailer

Used to make the Microsoft Store screenshots and trailer from free-licensed sample photos (credits in `../store-screenshots/CREDITS.md`).

1. `python build_library.py --work <dir> --ffmpeg <ffmpeg.exe>` downloads the photos, builds a demo library with back-dated files and our own derived clips, and seeds `<dir>\demo.db` so its only roots are `<dir>\library\Pictures` and `<dir>\library\Videos`.
2. `pwsh drive.ps1 -Exe instant-gallery.exe -DemoDb <dir>\demo.db -OutDir out -Steps "..." -ArgStr "--dark"` drives the app (sets `IG_DB`, so your real folders are never scanned) and takes 1920x1080 client-area screenshots or records the window. See the header of the script for the steps.
3. `record_trailer.example.sh N` records a trailer take; `make_trailer.py` adds the title and end cards.

Check `<OutDir>\log.txt` and the `media` table in `demo.db` before publishing anything: every path must be under the demo library.
