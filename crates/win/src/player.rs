//! In-app video playback with the Media Foundation media engine
//! (`IMFMediaEngine`, the engine behind Media Player and Edge `<video>`).
//!
//! The engine runs in frame-server mode: each new video frame is copied by the
//! GPU into a BGRA texture scaled to fit the requested output size, read back,
//! and handed to the app as straight RGBA, so the UI draws the video itself and
//! can put its own controls on top. Audio goes straight to the default output.

use std::path::Path;

use anyhow::Result;

use crate::Rgba;

/// Something that happened in the player. Delivered on a player thread; the
/// UI must marshal to its own thread.
#[derive(Debug, Clone, PartialEq)]
pub enum PlayerEvent {
    /// Metadata is known. Sent once, before the first frame.
    /// `width`/`height` are the display size (rotation and aspect applied).
    Loaded { duration_ms: u64, width: u32, height: u32 },
    Playing,
    Paused,
    /// Reached the end (not sent when looping).
    Ended,
    /// Current position: about 4x per second while playing, and once after
    /// every seek completes.
    Position { position_ms: u64 },
    /// Waiting for data (true) / resumed (false).
    Buffering(bool),
    /// Fatal for this file (unsupported codec, unreadable file...). Human readable.
    Error(String),
}

/// A video being played. Dropping it stops playback and joins its thread.
///
/// Frame delivery is "latest wins" and bounded: the player keeps at most one
/// undelivered frame. `on_frame_ready` is called (on a player thread) when a
/// new frame is available and the previous one has been taken; the app then
/// calls [`VideoPlayer::take_frame`] (typically from the UI thread). Frames
/// the app is too slow to take are dropped, never queued.
pub struct VideoPlayer {
    _private: (),
}

impl VideoPlayer {
    /// Open `path` and start loading it. Frames are scaled (never up) to fit
    /// within `max_w` x `max_h` physical pixels, keeping the aspect ratio.
    /// If `autoplay`, playback starts as soon as it can.
    ///
    /// Returns quickly; loading errors arrive as [`PlayerEvent::Error`].
    /// Cloud-only placeholders are downloaded by the sync provider on open,
    /// like any other player would.
    pub fn open(
        path: &Path,
        max_w: u32,
        max_h: u32,
        autoplay: bool,
        on_frame_ready: impl Fn() + Send + Sync + 'static,
        on_event: impl Fn(PlayerEvent) + Send + Sync + 'static,
    ) -> Result<VideoPlayer> {
        let _ = (path, max_w, max_h, autoplay, on_frame_ready, on_event);
        todo!("reel-win: VideoPlayer::open")
    }

    /// The newest frame not yet taken, if any.
    pub fn take_frame(&self) -> Option<Rgba> {
        todo!("reel-win: VideoPlayer::take_frame")
    }

    pub fn play(&self) {
        todo!("reel-win: VideoPlayer::play")
    }

    pub fn pause(&self) {
        todo!("reel-win: VideoPlayer::pause")
    }

    pub fn is_playing(&self) -> bool {
        todo!("reel-win: VideoPlayer::is_playing")
    }

    /// Jump to `position_ms` (clamped to the duration). While paused, the
    /// frame at the new position is still delivered, so scrubbing shows
    /// where you are.
    pub fn seek(&self, position_ms: u64) {
        let _ = position_ms;
        todo!("reel-win: VideoPlayer::seek")
    }

    /// Volume 0.0..=1.0.
    pub fn set_volume(&self, volume: f32) {
        let _ = volume;
        todo!("reel-win: VideoPlayer::set_volume")
    }

    pub fn set_muted(&self, muted: bool) {
        let _ = muted;
        todo!("reel-win: VideoPlayer::set_muted")
    }

    pub fn set_looping(&self, looping: bool) {
        let _ = looping;
        todo!("reel-win: VideoPlayer::set_looping")
    }

    /// The viewer was resized: scale future frames to fit the new size.
    pub fn set_output_size(&self, max_w: u32, max_h: u32) {
        let _ = (max_w, max_h);
        todo!("reel-win: VideoPlayer::set_output_size")
    }
}
