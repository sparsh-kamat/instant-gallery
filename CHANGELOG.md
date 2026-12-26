# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- Mosaic layout: a Grid / Mosaic switch in the gallery toolbar and in Settings > Timeline > Layout. Mosaic keeps each photo's aspect ratio and fills rows edge to edge (justified rows, like Google Photos), instead of the square-cropped tiles of the grid. The choice is remembered. Navigation, the timeline scrubber and the sticky headers work the same in both layouts.
- Sorting by file name: "Name" joins Date taken and Date modified in the toolbar and Settings. Files list A to Z, grouped by sections (A, B, C ... and a leading "#" for names starting with a digit or symbol), so the scrubber jumps by letter. "On this day" still uses the date taken.
- Opening videos in an external player: Settings > Viewer > Video playback can be set to "Open in external player", which hands a video to the system's default video player when you open it instead of playing it in the app. The in-viewer player controls and slideshows keep using the in-app player.
- Configurable mouse wheel: Settings > Viewer > Mouse wheel chooses what the wheel does in the viewer — "Previous / next item" (the default) or "Zoom in / out". Ctrl + wheel does the other action either way; Shift + wheel still pans while zoomed.
- Set as desktop background and Set as lock screen: two buttons in the viewer's top bar for photos. The wallpaper is applied through the shell's `IDesktopWallpaper` API to every monitor; the lock screen through the documented `Windows.System.UserProfile.LockScreen` API. Files are only read, never modified.

## [0.3.2] - 2026-12-20

### Changed
- License: Instant Gallery is now released under the MIT + No Claude License (MITNC-1.0), the MIT terms for everyone except Anthropic, PBC and its products and AI models. Releases up to and including 0.3.1 remain under the MIT License.

## [0.3.1] - 2026-12-20

### Added
- A Windows installer (`InstantGallery-vX.Y.Z-setup.exe`): installs for your account without admin rights and adds Instant Gallery to Open with and Default apps automatically.

### Changed
- The folder tree in the sidebar starts collapsed every time the app opens, instead of restoring every folder you ever expanded.
- Photos and videos now open in their own window instead of covering the gallery. Closing the viewer (its window button, Esc, or the back arrow) can no longer close the gallery, and the gallery stays usable behind it: click another tile and the same viewer window shows that one. The viewer's own × button is gone, since the window's close button does that job. The viewer window remembers its size, position and whether it was maximized. A file opened from File Explorer shows only the viewer; the back arrow (or Esc) brings up the gallery on that folder.

## [0.3.0] - 2026-12-20

### Added
- Slideshow: a Slideshow button in the gallery header (starts from the first item of the view you are looking at) and in the viewer (starts from the photo on screen; also F5). It runs full screen on black, fades from one photo to the next, and plays videos to the end before moving on. Move the mouse for a small control bar: previous, pause, next, 3 / 5 / 10 / 20 seconds per photo, shuffle and exit. Space pauses, Left / Right step, Esc leaves. The screen stays on while it runs, and the interval and shuffle choice are remembered.
- Timeline scrubber: on a long library, a strip of year labels appears along the right edge of the grid. Click or drag it to jump straight to a month (the month is shown next to the pointer while you drag); a marker shows where you are as you scroll. It works in every view that shows the timeline.
- Favorites: a heart button in the viewer (or press H) marks a photo or video as a favorite. Favorites show a small heart on their tile, and the new Favorites item in the sidebar lists them in the same timeline. In the gallery, H also toggles the selected tile. Favorites are saved in the library index and survive rescans.
- On this day: the new sidebar item shows photos and videos taken on today's date in earlier years, grouped by year ("2023 · 3 years ago"). When there are any, a slim banner at the top of All previews them; click it to open the view, or press × to hide it until tomorrow.
- Video playback speed: 0.25×, 0.5×, 0.75×, 1×, 1.25×, 1.5× and 2×, from a speed button in the video controls or with Shift+> / Shift+<. The speed stays while you move between videos and returns to 1× when the app restarts.
- Shuffle for videos: a Shuffle button (or S) in the video controls. When on, the next video is a random other video, both when a video ends and when you press Next. The setting is remembered.
- Repeat can also be switched with R.
- Zoom and pan videos the same way as photos: the zoom buttons, + / - / 0, Ctrl+wheel, drag to pan, and the zoom navigator in the corner.
- Zoom navigator: when a photo is zoomed in, a small map of the whole photo appears in the bottom-right corner with the visible part outlined. Click or drag in it to move around.
- Open a photo or video from File Explorer straight in the viewer, and step through the other photos and videos in the same folder with the arrow keys. Esc shows that folder's grid; choosing a sidebar item goes back to your library. Opening a file does not rescan the whole library.
- Microsoft Store version: Instant Gallery is listed in Explorer's Open with menu and under Settings > Default apps for every photo and video format it supports.
- Portable exe: Settings > Default app > Add to Open with registers Instant Gallery for the current user (nothing is written until you press it), with a button that opens Windows Settings > Default apps and one to remove it again.

### Fixed
- A photo from a removed folder could reappear in the gallery in place of a new file until the app was restarted. Files now never share an internal id, so a new file always shows its own thumbnail.

## [0.2.1] - 2026-12-19

### Fixed
- Grid thumbnails stay sharp at large tile sizes and on high-DPI screens: the thumbnail size now follows the tile size and the display scale, and visible tiles are upgraded in place without flicker.

## [0.2.0] - 2026-12-18

### Added
- Folder tree in the sidebar: every folder that holds photos or videos, to any depth, with per-folder counts. One click opens and expands a folder.
- Photo zoom and pan in the viewer: Ctrl+wheel, +/- keys or the toolbar zoom control (up to 800%), double-click to switch between fit and 100%, drag to pan. Zooming in loads the full-resolution photo.
- Grid zoom with Ctrl+wheel and clickable zoom buttons.
- Confirmation before removing a folder (your files are never touched).
- Tooltips on the collapsed sidebar icons; hover outline on tiles.
- Breadcrumb subtitle for nested folders.

### Changed
- Collapsing and expanding the sidebar is smooth: the grid is laid out once per toggle instead of on every animation frame.
- Small windows: the sidebar collapses automatically below about 1000 px and the toolbar adapts instead of being cut off.
- Settings: keyboard shortcuts moved above a more compact About section.

### Fixed
- Expanding the sidebar no longer scrolls the grid back to the top.

## [0.1.0] - 2026-12-18

First public release.

### Added
- Timeline grouped by month, mixing photos and videos, with All / Photos / Videos filters.
- Folder scanning of Pictures and Videos, plus user-added folders.
- Sort by date taken or date modified; adjustable tile size.
- Thumbnails from the Windows shell cache, including HEIC and RAW where codecs are installed.
- iCloud and OneDrive online-only files shown with a cloud icon, never downloaded in the background.
- Viewer with keyboard navigation, open file location, and delete to the Recycle Bin.
- In-app video playback through Media Foundation with hardware decoding: seek, volume, loop, full screen, auto-hiding controls.
- Mica backdrop, dark and light themes.
- SQLite index for instant startup, with background rescan.
- Settings page with an About section that includes the Slint attribution.

[0.3.2]: https://github.com/sparsh-kamat/instant-gallery/releases/tag/v0.3.2
[0.3.1]: https://github.com/sparsh-kamat/instant-gallery/releases/tag/v0.3.1
[0.3.0]: https://github.com/sparsh-kamat/instant-gallery/releases/tag/v0.3.0
[0.2.1]: https://github.com/sparsh-kamat/instant-gallery/releases/tag/v0.2.1
[0.2.0]: https://github.com/sparsh-kamat/instant-gallery/releases/tag/v0.2.0
[0.1.0]: https://github.com/sparsh-kamat/instant-gallery/releases/tag/v0.1.0
