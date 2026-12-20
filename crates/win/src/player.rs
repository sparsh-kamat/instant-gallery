//! In-app video playback with the Media Foundation media engine
//! (`IMFMediaEngine`, the engine behind Media Player and Edge `<video>`).
//!
//! The engine runs in frame-server mode: each new video frame is copied by the
//! GPU into a BGRA texture scaled to fit the requested output size, read back,
//! and handed to the app as straight RGBA, so the UI draws the video itself and
//! can put its own controls on top. Audio goes straight to the default output.
//!
//! Threading: every [`VideoPlayer`] owns one thread ("ig-player") that is
//! initialised for the multithreaded COM apartment and owns the engine, the
//! D3D11 device and the textures. The handle's methods only post commands to
//! that thread, so they never block the UI. Engine notifications arrive on
//! Media Foundation threads and are forwarded to the player thread too, so all
//! engine calls and both app callbacks happen on the player thread.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use windows::core::{implement, Interface, BSTR, HRESULT};
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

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

/// A video being played.
///
/// Dropping it stops playback: when `drop` returns, the audio is stopped and
/// neither callback is running or will run again (their closures have been
/// dropped). The engine's own teardown then finishes on the player thread in
/// the background, because Media Foundation occasionally takes ~300 ms for it
/// (usually ~5 ms) and that must not stall the UI thread.
///
/// Frame delivery is "latest wins" and bounded: the player keeps at most one
/// undelivered frame. `on_frame_ready` is called (on a player thread) when a
/// new frame is available and the previous one has been taken; the app then
/// calls [`VideoPlayer::take_frame`] (typically from the UI thread). Frames
/// the app is too slow to take are dropped, never queued.
pub struct VideoPlayer {
    tx: Sender<Msg>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    /// Disconnected by the player thread once it has stopped the output and
    /// dropped the callbacks.
    stopped: Receiver<()>,
}

impl VideoPlayer {
    /// Open `path` and start loading it. Frames are scaled (never up) to fit
    /// within `max_w` x `max_h` physical pixels, keeping the aspect ratio.
    /// If `autoplay`, playback starts as soon as it can.
    ///
    /// Returns quickly; loading errors arrive as [`PlayerEvent::Error`].
    /// Cloud-only placeholders are downloaded by the sync provider on open,
    /// like any other player would.
    ///
    /// Commands sent right after `open` (e.g. [`VideoPlayer::set_muted`]) are
    /// applied before the file starts loading, so a player opened with
    /// `autoplay` and muted straight away never makes a sound.
    pub fn open(
        path: &Path,
        max_w: u32,
        max_h: u32,
        autoplay: bool,
        on_frame_ready: impl Fn() + Send + Sync + 'static,
        on_event: impl Fn(PlayerEvent) + Send + Sync + 'static,
    ) -> Result<VideoPlayer> {
        let (tx, rx) = crossbeam_channel::unbounded();
        let shared = Arc::new(Shared {
            slot: Mutex::new(None),
            playing: AtomicBool::new(false),
            readback_frames: AtomicU64::new(0),
            readback_ns: AtomicU64::new(0),
            convert_ns: AtomicU64::new(0),
        });
        let cfg = Config { path: path.to_path_buf(), max_w, max_h, autoplay };
        let sink = Sink { shared: shared.clone(), on_frame: Box::new(on_frame_ready), on_event: Box::new(on_event) };
        let notify_tx = tx.clone();
        let (stopped_tx, stopped) = crossbeam_channel::bounded(1);
        let thread = std::thread::Builder::new()
            .name("ig-player".into())
            .spawn(move || player_thread(cfg, notify_tx, rx, sink, stopped_tx))
            .context("spawning the player thread")?;
        Ok(VideoPlayer { tx, shared, thread: Some(thread), stopped })
    }

    /// The newest frame not yet taken, if any.
    pub fn take_frame(&self) -> Option<Rgba> {
        self.shared.slot().take()
    }

    pub fn play(&self) {
        self.send(Msg::Play)
    }

    pub fn pause(&self) {
        self.send(Msg::Pause)
    }

    /// True between [`PlayerEvent::Playing`] and the next `Paused` / `Ended`
    /// (or error).
    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Acquire)
    }

    /// Jump to `position_ms` (clamped to the duration). While paused, the
    /// frame at the new position is still delivered, so scrubbing shows
    /// where you are.
    pub fn seek(&self, position_ms: u64) {
        self.send(Msg::Seek(position_ms))
    }

    /// Volume 0.0..=1.0.
    pub fn set_volume(&self, volume: f32) {
        self.send(Msg::Volume(volume))
    }

    pub fn set_muted(&self, muted: bool) {
        self.send(Msg::Muted(muted))
    }

    pub fn set_looping(&self, looping: bool) {
        self.send(Msg::Looping(looping))
    }

    /// Playback speed (1.0 = normal). A rate the engine rejects falls back to 1.0.
    pub fn set_rate(&self, rate: f32) {
        self.send(Msg::Rate(rate))
    }

    /// The viewer was resized: scale future frames to fit the new size.
    /// While paused, the current frame is delivered again at the new size.
    pub fn set_output_size(&self, max_w: u32, max_h: u32) {
        self.send(Msg::Output(max_w, max_h))
    }

    /// Frames read back so far, the total time spent on it (GPU scale +
    /// copy + map wait + conversion, on the player thread), and the part of
    /// that spent converting BGRA to RGBA on the CPU. For benchmarks.
    #[doc(hidden)]
    pub fn readback_stats(&self) -> (u64, Duration, Duration) {
        let s = &self.shared;
        let ns = |a: &AtomicU64| Duration::from_nanos(a.load(Ordering::Relaxed));
        (s.readback_frames.load(Ordering::Relaxed), ns(&s.readback_ns), ns(&s.convert_ns))
    }

    fn send(&self, msg: Msg) {
        // The thread only goes away on drop (or if it could not start, in
        // which case an Error event was sent): ignoring is right either way.
        let _ = self.tx.send(msg);
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Shutdown);
        if let Some(t) = self.thread.take() {
            // Dropped from inside one of our own callbacks: the thread stops
            // by itself after the callback returns; waiting would deadlock.
            if t.thread().id() != std::thread::current().id() {
                // Returns when the thread drops its end (Err(Disconnected)).
                let _ = self.stopped.recv_timeout(Duration::from_secs(5));
            }
            // Detach: the engine teardown finishes in the background.
            drop(t);
        }
    }
}

impl std::fmt::Debug for VideoPlayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoPlayer").field("playing", &self.is_playing()).finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------------------
// Shared state and messages

struct Shared {
    /// The single "latest frame" slot.
    slot: Mutex<Option<Rgba>>,
    playing: AtomicBool,
    readback_frames: AtomicU64,
    readback_ns: AtomicU64,
    convert_ns: AtomicU64,
}

impl Shared {
    fn slot(&self) -> MutexGuard<'_, Option<Rgba>> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }
}

enum Msg {
    Play,
    Pause,
    Seek(u64),
    Volume(f32),
    Muted(bool),
    Looping(bool),
    Rate(f32),
    Output(u32, u32),
    Shutdown,
    /// `IMFMediaEngineNotify::EventNotify`, forwarded from a Media Foundation thread.
    Engine { event: u32, param1: usize, param2: u32 },
}

struct Config {
    path: PathBuf,
    max_w: u32,
    max_h: u32,
    autoplay: bool,
}

/// Where frames and events go.
struct Sink {
    shared: Arc<Shared>,
    on_frame: Box<dyn Fn() + Send + Sync>,
    on_event: Box<dyn Fn(PlayerEvent) + Send + Sync>,
}

impl Sink {
    fn event(&self, e: PlayerEvent) {
        (self.on_event)(e)
    }

    fn slot_full(&self) -> bool {
        self.shared.slot().is_some()
    }

    /// Put `frame` in the slot. Returns the pixel buffer of a frame that was
    /// still waiting (now replaced), for reuse.
    fn publish(&self, frame: Rgba) -> Option<Vec<u8>> {
        let old = self.shared.slot().replace(frame);
        match old {
            Some(old) => Some(old.pixels),
            None => {
                // Edge-triggered: only when the app had taken the previous one.
                (self.on_frame)();
                None
            }
        }
    }

    fn set_playing(&self, playing: bool) {
        self.shared.playing.store(playing, Ordering::Release);
    }
}

#[implement(IMFMediaEngineNotify)]
struct Notify {
    tx: Sender<Msg>,
}

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, param1: usize, param2: u32) -> windows::core::Result<()> {
        // Never call back into the engine from here: forward to the player thread.
        let _ = self.tx.send(Msg::Engine { event, param1, param2 });
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Player thread

/// Poll period for `OnVideoStreamTick` while frames are flowing. The engine
/// answers S_OK only when a new frame is due, so this just bounds latency
/// (std's sleep uses a high-resolution timer on Windows 10+).
const TICK: Duration = Duration::from_millis(4);
/// Wait while idle (paused, nothing pending); any message wakes the thread.
const IDLE_WAIT: Duration = Duration::from_millis(500);
const POSITION_EVERY: Duration = Duration::from_millis(250);
/// After a seek / first frame while paused, keep polling this long for the frame.
const PAUSED_POLL: Duration = Duration::from_millis(1500);
/// `Loaded` goes out with the first frame (the engine often corrects the
/// frame size right after LOADEDMETADATA, e.g. 1088 -> 1080 for HEVC), or
/// after this long without one.
const ANNOUNCE_WAIT: Duration = Duration::from_millis(1000);

/// MTA for the player thread; uninitialised when the thread ends (after
/// everything else on it was released).
struct MtaGuard(bool);

impl MtaGuard {
    fn new() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_err() {
            log::warn!("player: CoInitializeEx(MTA) failed: {hr:?}");
        }
        MtaGuard(hr.is_ok())
    }
}

impl Drop for MtaGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn player_thread(cfg: Config, notify_tx: Sender<Msg>, rx: Receiver<Msg>, sink: Sink, stopped: Sender<()>) {
    let _com = MtaGuard::new();
    let notify: IMFMediaEngineNotify = Notify { tx: notify_tx }.into();
    let media = match Media::new(&notify) {
        Ok(m) => m,
        Err(e) => {
            sink.event(PlayerEvent::Error(format!("Video playback is not available: {e:#}")));
            drop(sink);
            drop(stopped);
            return;
        }
    };
    drop(notify); // the engine holds its own reference until Shutdown
    let mut p = Player::new(media, sink, cfg.max_w, cfg.max_h);
    // Apply whatever the app sent right after `open` (mute, volume...) before
    // anything can start playing.
    if p.drain(&rx) {
        if let Err(e) = p.start(&cfg.path, cfg.autoplay) {
            p.fail(format!("Cannot open this video: {}", hr_text(e.code())));
        }
        p.run(&rx);
    }
    // Silence now, release the app's callbacks, then tell `drop` it may return.
    let Player { m, sink, targets, .. } = p;
    unsafe {
        let _ = m.engine.SetMuted(true);
        let _ = m.engine.Pause();
    }
    sink.set_playing(false);
    drop(sink);
    drop(stopped);
    // Engine teardown, in the background as far as the app is concerned.
    let t = Instant::now();
    unsafe {
        let _ = m.engine.Shutdown();
    }
    drop(targets);
    drop(m);
    drop(rx);
    log::debug!("player: engine teardown {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
}

/// Process-wide `MFStartup`, never balanced (players come and go; MF stays).
fn mf_startup() -> Result<()> {
    static MF: OnceLock<std::result::Result<(), String>> = OnceLock::new();
    MF.get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.map_err(|e| e.message()))
        .clone()
        .map_err(|e| anyhow!("MFStartup failed: {e}"))
}

fn create_device(driver: D3D_DRIVER_TYPE) -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut device = None;
    let mut ctx = None;
    unsafe {
        D3D11CreateDevice(
            None,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )?;
    }
    match (device, ctx) {
        (Some(d), Some(c)) => Ok((d, c)),
        _ => Err(windows::core::Error::from(windows::Win32::Foundation::E_POINTER)),
    }
}

/// The engine and the GPU objects it renders with. Lives on the player thread.
struct Media {
    engine: IMFMediaEngine,
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    _manager: IMFDXGIDeviceManager,
}

impl Media {
    fn new(notify: &IMFMediaEngineNotify) -> Result<Media> {
        mf_startup()?;
        let (device, ctx) = create_device(D3D_DRIVER_TYPE_HARDWARE)
            .or_else(|e| {
                log::warn!("player: hardware D3D11 device failed ({e}); using WARP");
                create_device(D3D_DRIVER_TYPE_WARP)
            })
            .context("creating a Direct3D 11 device")?;
        // The engine uses the device from its own threads.
        match ctx.cast::<ID3D11Multithread>().or_else(|_| device.cast::<ID3D11Multithread>()) {
            Ok(mt) => unsafe {
                let _ = mt.SetMultithreadProtected(true);
            },
            Err(e) => log::warn!("player: no ID3D11Multithread: {e}"),
        }
        unsafe {
            let mut token = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager).context("MFCreateDXGIDeviceManager")?;
            let manager = manager.context("MFCreateDXGIDeviceManager returned nothing")?;
            manager.ResetDevice(&device, token).context("IMFDXGIDeviceManager::ResetDevice")?;

            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 3)?;
            let attrs = attrs.context("MFCreateAttributes returned nothing")?;
            attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, notify)?;
            attrs.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &manager)?;
            attrs.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;

            let factory: IMFMediaEngineClassFactory =
                CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)
                    .context("creating the media engine factory")?;
            // No playback window / visual: frame-server mode.
            let engine = factory.CreateInstance(0, &attrs).context("creating the media engine")?;
            Ok(Media { engine, device, ctx, _manager: manager })
        }
    }
}

/// Render target the engine scales into, and its CPU-readable twin.
struct Targets {
    w: u32,
    h: u32,
    rt: ID3D11Texture2D,
    staging: ID3D11Texture2D,
}

struct Player {
    m: Media,
    sink: Sink,
    max_w: u32,
    max_h: u32,
    /// Display size of the video (aspect and rotation applied), once known.
    video: Option<(u32, u32)>,
    duration_ms: u64,
    targets: Option<Targets>,
    /// Pixel buffer reused between frames.
    scratch: Vec<u8>,
    /// Metadata is in (LOADEDMETADATA).
    loaded: bool,
    /// When `loaded` became true, while `Loaded` is not sent yet.
    loaded_at: Option<Instant>,
    /// `PlayerEvent::Loaded` was sent.
    announced: bool,
    playing: bool,
    buffering: bool,
    failed: bool,
    pending_seek: Option<u64>,
    /// Transfer the current frame even if the engine reports no new one
    /// (first frame / seek / resize while paused).
    force_transfer: bool,
    /// Keep polling for frames until then, even while paused.
    poll_until: Option<Instant>,
    have_frame: bool,
    last_position: Instant,
}

impl Player {
    fn new(m: Media, sink: Sink, max_w: u32, max_h: u32) -> Player {
        Player {
            m,
            sink,
            max_w,
            max_h,
            video: None,
            duration_ms: 0,
            targets: None,
            scratch: Vec::new(),
            loaded: false,
            loaded_at: None,
            announced: false,
            playing: false,
            buffering: false,
            failed: false,
            pending_seek: None,
            force_transfer: false,
            poll_until: None,
            have_frame: false,
            last_position: Instant::now(),
        }
    }

    fn start(&mut self, path: &Path, autoplay: bool) -> windows::core::Result<()> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        unsafe {
            self.m.engine.SetSource(&BSTR::from_wide(&wide))?;
            if autoplay {
                self.m.engine.Play()?;
            }
        }
        Ok(())
    }

    fn run(&mut self, rx: &Receiver<Msg>) {
        loop {
            let now = Instant::now();
            let polling = self.poll_until.is_some_and(|t| now < t);
            if !polling {
                self.poll_until = None;
            }
            if self.loaded_at.is_some_and(|t| now >= t + ANNOUNCE_WAIT) {
                // No frame came: say what we know anyway.
                self.announce();
            }
            let pending_announce = self.loaded_at.is_some();
            let active = !self.failed && (self.playing || self.force_transfer || polling || pending_announce);
            if active {
                std::thread::sleep(TICK);
            } else {
                match rx.recv_timeout(IDLE_WAIT) {
                    Ok(msg) => {
                        if !self.handle(msg) {
                            return;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            if !self.drain(rx) {
                return;
            }
            self.frame_step();
            self.position_step();
        }
    }

    /// Handle every queued message. False means shut down.
    fn drain(&mut self, rx: &Receiver<Msg>) -> bool {
        loop {
            match rx.try_recv() {
                Ok(msg) => {
                    if !self.handle(msg) {
                        return false;
                    }
                }
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => return false,
            }
        }
    }

    fn handle(&mut self, msg: Msg) -> bool {
        let e = &self.m.engine;
        let r = unsafe {
            match msg {
                Msg::Shutdown => return false,
                Msg::Engine { event, param1, param2 } => {
                    self.on_engine_event(event, param1, param2);
                    Ok(())
                }
                _ if self.failed => Ok(()),
                Msg::Play => e.Play(),
                Msg::Pause => e.Pause(),
                Msg::Seek(ms) => {
                    self.seek(ms);
                    Ok(())
                }
                Msg::Volume(v) => e.SetVolume(if v.is_finite() { v.clamp(0.0, 1.0) as f64 } else { 1.0 }),
                Msg::Muted(m) => e.SetMuted(m),
                Msg::Looping(l) => e.SetLoop(l),
                Msg::Rate(rate) => {
                    let rate = if rate.is_finite() && rate > 0.0 { rate as f64 } else { 1.0 };
                    let set = |r: f64| e.SetDefaultPlaybackRate(r).and_then(|_| e.SetPlaybackRate(r));
                    match set(rate) {
                        Ok(()) => Ok(()),
                        Err(err) => {
                            log::debug!("player: rate {rate} rejected ({err}); back to 1x");
                            set(1.0)
                        }
                    }
                }
                Msg::Output(w, h) => {
                    if (w, h) != (self.max_w, self.max_h) {
                        self.max_w = w;
                        self.max_h = h;
                        if self.have_frame && !self.playing {
                            self.force_transfer = true;
                        }
                    }
                    Ok(())
                }
            }
        };
        if let Err(err) = r {
            log::debug!("player: command failed: {err}");
        }
        true
    }

    fn seek(&mut self, ms: u64) {
        if !self.loaded {
            self.pending_seek = Some(ms);
            return;
        }
        let ms = if self.duration_ms > 0 { ms.min(self.duration_ms) } else { ms };
        if let Err(e) = unsafe { self.m.engine.SetCurrentTime(ms as f64 / 1000.0) } {
            log::debug!("player: seek failed: {e}");
            return;
        }
        if !self.playing {
            self.poll_until = Some(Instant::now() + PAUSED_POLL);
        }
    }

    fn fail(&mut self, text: String) {
        if self.failed {
            return;
        }
        self.failed = true;
        self.playing = false;
        self.sink.set_playing(false);
        self.sink.event(PlayerEvent::Error(text));
    }

    fn on_engine_event(&mut self, event: u32, param1: usize, param2: u32) {
        let ev = MF_MEDIA_ENGINE_EVENT(event as i32);
        match ev {
            MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA => self.on_loaded(),
            MF_MEDIA_ENGINE_EVENT_FORMATCHANGE => {
                if self.loaded {
                    self.video = self.display_size().or(self.video);
                }
            }
            MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY => {
                if !self.playing {
                    self.force_transfer = true;
                    self.poll_until = Some(Instant::now() + PAUSED_POLL);
                }
            }
            MF_MEDIA_ENGINE_EVENT_PLAYING => {
                self.set_buffering(false);
                if !self.playing {
                    self.playing = true;
                    self.sink.set_playing(true);
                    self.sink.event(PlayerEvent::Playing);
                    self.last_position = Instant::now();
                }
            }
            MF_MEDIA_ENGINE_EVENT_PAUSE => {
                self.set_buffering(false);
                self.stopped(PlayerEvent::Paused);
                // Show exactly where we stopped.
                self.force_transfer = self.have_frame;
            }
            MF_MEDIA_ENGINE_EVENT_ENDED => {
                self.set_buffering(false);
                if self.duration_ms > 0 {
                    self.sink.event(PlayerEvent::Position { position_ms: self.duration_ms });
                }
                self.stopped(PlayerEvent::Ended);
            }
            MF_MEDIA_ENGINE_EVENT_WAITING | MF_MEDIA_ENGINE_EVENT_BUFFERINGSTARTED => {
                if self.playing {
                    self.set_buffering(true);
                }
            }
            MF_MEDIA_ENGINE_EVENT_BUFFERINGENDED => self.set_buffering(false),
            MF_MEDIA_ENGINE_EVENT_SEEKED => {
                let position_ms = self.current_ms();
                self.sink.event(PlayerEvent::Position { position_ms });
                self.last_position = Instant::now();
                if !self.playing {
                    self.force_transfer = true;
                    self.poll_until = Some(Instant::now() + PAUSED_POLL);
                }
            }
            MF_MEDIA_ENGINE_EVENT_ERROR => {
                let text = self.error_text(param1 as i32, HRESULT(param2 as i32));
                self.fail(text);
            }
            _ => {}
        }
    }

    /// Paused or ended: send `e` if we were playing.
    fn stopped(&mut self, e: PlayerEvent) {
        let was = self.playing;
        self.playing = false;
        self.sink.set_playing(false);
        if was || matches!(e, PlayerEvent::Ended) {
            self.sink.event(e);
        }
    }

    fn set_buffering(&mut self, b: bool) {
        if self.buffering != b {
            self.buffering = b;
            self.sink.event(PlayerEvent::Buffering(b));
        }
    }

    fn on_loaded(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        let d = unsafe { self.m.engine.GetDuration() };
        self.duration_ms = if d.is_finite() && d > 0.0 { (d * 1000.0).round() as u64 } else { 0 };
        self.video = self.display_size();
        if self.video.is_some() {
            self.loaded_at = Some(Instant::now());
        } else {
            self.announce(); // audio only: no frame will come
        }
        if let Some(ms) = self.pending_seek.take() {
            self.seek(ms);
        }
    }

    /// Send `Loaded` (once), with the size as the engine reports it now.
    fn announce(&mut self) {
        if self.announced || !self.loaded || self.failed {
            return;
        }
        self.announced = true;
        self.loaded_at = None;
        self.video = self.display_size().or(self.video);
        let (width, height) = self.video.unwrap_or((0, 0));
        self.sink.event(PlayerEvent::Loaded { duration_ms: self.duration_ms, width, height });
    }

    /// Display size from the engine: native frame size with the pixel aspect
    /// ratio applied. `None` for audio-only files.
    fn display_size(&self) -> Option<(u32, u32)> {
        let e = &self.m.engine;
        unsafe {
            if !e.HasVideo().as_bool() {
                return None;
            }
            let (mut w, mut h) = (0u32, 0u32);
            e.GetNativeVideoSize(Some(&mut w), Some(&mut h)).ok()?;
            let (mut ax, mut ay) = (0u32, 0u32);
            let _ = e.GetVideoAspectRatio(Some(&mut ax), Some(&mut ay));
            log::debug!("player: native {w}x{h}, aspect {ax}:{ay}");
            let (w, h) = display_from_native(w, h, ax, ay);
            (w > 0 && h > 0).then_some((w, h))
        }
    }

    fn current_ms(&self) -> u64 {
        let t = unsafe { self.m.engine.GetCurrentTime() };
        if t.is_finite() && t > 0.0 {
            (t * 1000.0).round() as u64
        } else {
            0
        }
    }

    fn position_step(&mut self) {
        if self.playing && self.last_position.elapsed() >= POSITION_EVERY {
            self.last_position = Instant::now();
            let position_ms = self.current_ms();
            self.sink.event(PlayerEvent::Position { position_ms });
        }
    }

    fn frame_step(&mut self) {
        if !self.loaded || self.failed || self.video.is_none() {
            if self.loaded {
                self.force_transfer = false; // audio only / failed: no frame will ever come
            }
            return;
        }
        let new_frame = {
            let e = &self.m.engine;
            let mut pts = 0i64;
            // Called through the vtable: the wrapper maps S_FALSE ("no new
            // frame") to Ok as well.
            let hr = unsafe { (Interface::vtable(e).OnVideoStreamTick)(Interface::as_raw(e), &mut pts) };
            hr == HRESULT(0)
        };
        if !new_frame && !self.force_transfer {
            return;
        }
        // While playing, a frame the app has not taken yet will be replaced
        // by a newer one soon anyway: skip the readback entirely.
        if !self.force_transfer && self.playing && self.have_frame && self.sink.slot_full() {
            return;
        }
        self.announce();
        let forced = std::mem::take(&mut self.force_transfer);
        let t0 = Instant::now();
        match self.transfer() {
            Ok(frame) => {
                let shared = &self.sink.shared;
                shared.readback_ns.fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
                shared.readback_frames.fetch_add(1, Ordering::Relaxed);
                self.have_frame = true;
                if let Some(buf) = self.sink.publish(frame) {
                    self.scratch = buf;
                }
            }
            // A forced transfer before the first frame is decoded fails; the
            // engine's next tick delivers it.
            Err(e) if forced => log::debug!("player: transfer failed: {e:#}"),
            Err(e) => log::warn!("player: transfer failed: {e:#}"),
        }
    }

    fn ensure_targets(&mut self, w: u32, h: u32) -> Result<()> {
        if self.targets.as_ref().is_some_and(|t| t.w == w && t.h == h) {
            return Ok(());
        }
        self.targets = None;
        let mut desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut rt = None;
        unsafe { self.m.device.CreateTexture2D(&desc, None, Some(&mut rt)) }.context("render target")?;
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        unsafe { self.m.device.CreateTexture2D(&desc, None, Some(&mut staging)) }.context("staging texture")?;
        self.targets = Some(Targets {
            w,
            h,
            rt: rt.context("no render target")?,
            staging: staging.context("no staging texture")?,
        });
        Ok(())
    }

    /// Scale the current frame into the render target and read it back.
    fn transfer(&mut self) -> Result<Rgba> {
        let (vw, vh) = self.video.context("no video")?;
        let (w, h) = fit_even(vw, vh, self.max_w, self.max_h);
        self.ensure_targets(w, h)?;
        let t = self.targets.as_ref().context("no targets")?;
        let rect = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
        let black = MFARGB { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbAlpha: 255 };
        let mut pixels = std::mem::take(&mut self.scratch);
        unsafe {
            self.m.engine.TransferVideoFrame(&t.rt, None, &rect, Some(&black)).context("TransferVideoFrame")?;
            self.m.ctx.CopyResource(&t.staging, &t.rt);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.m.ctx.Map(&t.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).context("Map")?;
            let pitch = mapped.RowPitch as usize;
            let row = w as usize * 4;
            if mapped.pData.is_null() || pitch < row {
                self.m.ctx.Unmap(&t.staging, 0);
                return Err(anyhow!("bad mapping (pitch {pitch})"));
            }
            let len = pitch * (h as usize - 1) + row;
            let src = std::slice::from_raw_parts(mapped.pData as *const u8, len);
            let t0 = Instant::now();
            bgra_rows_to_rgba(src, pitch, w as usize, h as usize, &mut pixels);
            self.sink.shared.convert_ns.fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
            self.m.ctx.Unmap(&t.staging, 0);
        }
        Ok(Rgba { width: w, height: h, pixels })
    }

    fn error_text(&self, code: i32, hr: HRESULT) -> String {
        // Prefer the engine's own record if the event did not carry one.
        let (code, hr) = if code == 0 {
            match unsafe { self.m.engine.GetError() } {
                Ok(err) => unsafe {
                    let c = err.GetErrorCode() as i32;
                    let x = err.GetExtendedErrorCode().err().map(|e| e.code()).unwrap_or(hr);
                    (c, x)
                },
                Err(_) => (code, hr),
            }
        } else {
            (code, hr)
        };
        error_message(MF_MEDIA_ENGINE_ERR(code), hr)
    }
}

/// Human-readable text for a media engine error.
fn error_message(code: MF_MEDIA_ENGINE_ERR, hr: HRESULT) -> String {
    const MF_E_TOPO_CODEC_NOT_FOUND: HRESULT = HRESULT(0xC00D5212_u32 as i32);
    const MF_E_UNSUPPORTED_BYTESTREAM_TYPE: HRESULT = HRESULT(0xC00D36C4_u32 as i32);
    const MF_E_INVALIDMEDIATYPE: HRESULT = HRESULT(0xC00D36B4_u32 as i32);
    let what = if hr == MF_E_TOPO_CODEC_NOT_FOUND {
        "Windows has no decoder for this video's format (a codec extension from the Microsoft Store may be needed)"
    } else if hr == MF_E_UNSUPPORTED_BYTESTREAM_TYPE || hr == MF_E_INVALIDMEDIATYPE {
        "This file is not a video Windows can play"
    } else {
        match code {
            MF_MEDIA_ENGINE_ERR_ABORTED => "Loading was aborted",
            MF_MEDIA_ENGINE_ERR_NETWORK => "The file could not be read",
            MF_MEDIA_ENGINE_ERR_DECODE => "The video could not be decoded",
            MF_MEDIA_ENGINE_ERR_SRC_NOT_SUPPORTED => "This format is not supported",
            MF_MEDIA_ENGINE_ERR_ENCRYPTED => "This video is protected",
            _ => "Playback failed",
        }
    };
    if hr.is_err() {
        format!("{what} ({})", hr_text(hr))
    } else {
        what.to_string()
    }
}

fn hr_text(hr: HRESULT) -> String {
    let msg = hr.message();
    let msg = msg.trim();
    if msg.is_empty() {
        format!("0x{:08X}", hr.0 as u32)
    } else {
        format!("{msg} 0x{:08X}", hr.0 as u32)
    }
}

// ---------------------------------------------------------------------------
// Pure helpers

/// Display size from the native frame size and the engine's aspect ratio.
/// `GetVideoAspectRatio` reports the *picture* aspect ratio (e.g. 30:17 for
/// 1920x1088, 3:4 for a rotated 1440x1920 phone video); 0:0 means unknown.
/// Height is kept, width follows the ratio, so non-square pixels come out
/// right. Nonsense ratios (more than 2x off) are ignored.
pub(crate) fn display_from_native(w: u32, h: u32, ax: u32, ay: u32) -> (u32, u32) {
    if w == 0 || h == 0 || ax == 0 || ay == 0 {
        return (w, h);
    }
    let dw = (h as u64 * ax as u64 + ay as u64 / 2) / ay as u64;
    if dw == 0 || dw > 2 * w as u64 || 2 * dw < w as u64 {
        return (w, h);
    }
    (dw as u32, h)
}

/// Fit `w` x `h` within `max_w` x `max_h` (0 = no limit on that axis),
/// keeping the aspect ratio, never upscaling. Both results are even and at
/// least 2 (video surfaces want even sizes).
pub(crate) fn fit_even(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (w, h) = (w.max(1) as u64, h.max(1) as u64);
    let mw = if max_w == 0 { w } else { (max_w as u64).min(w) };
    let mh = if max_h == 0 { h } else { (max_h as u64).min(h) };
    // Scale = min(mw / w, mh / h), computed exactly in integers.
    let (dw, dh) = if mw * h <= mh * w {
        (mw, ((h * mw + w / 2) / w).max(1))
    } else {
        (((w * mh + h / 2) / h).max(1), mh)
    };
    let even = |v: u64| ((v.min(16384) as u32) & !1).max(2);
    (even(dw), even(dh))
}

/// Copy `h` rows of `w` BGRA pixels, `pitch` bytes apart in `src`, into
/// `dst` as tightly packed RGBA with opaque alpha.
pub(crate) fn bgra_rows_to_rgba(src: &[u8], pitch: usize, w: usize, h: usize, dst: &mut Vec<u8>) {
    let row = w * 4;
    dst.resize(row * h, 0);
    if row == 0 {
        return;
    }
    for (y, out) in dst.chunks_exact_mut(row).enumerate() {
        let (inp, _) = src[y * pitch..y * pitch + row].as_chunks::<4>();
        let (out, _) = out.as_chunks_mut::<4>();
        for (o, i) in out.iter_mut().zip(inp) {
            *o = [i[2], i[1], i[0], 255];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_never_upscales_and_is_even() {
        assert_eq!(fit_even(1920, 1080, 1280, 720), (1280, 720));
        assert_eq!(fit_even(1920, 1080, 4000, 4000), (1920, 1080));
        assert_eq!(fit_even(1080, 1920, 1280, 720), (404, 720)); // 405 -> even
        assert_eq!(fit_even(3840, 2160, 1000, 1000), (1000, 562));
        assert_eq!(fit_even(641, 481, 0, 0), (640, 480));
        assert_eq!(fit_even(1920, 1080, 0, 540), (960, 540));
        assert_eq!(fit_even(1920, 1080, 960, 0), (960, 540));
        assert_eq!(fit_even(4, 10000, 100, 100), (2, 100));
        assert_eq!(fit_even(0, 0, 100, 100), (2, 2));
        assert_eq!(fit_even(1, 1, 1, 1), (2, 2));
        let (w, h) = fit_even(1440, 1080, 1919, 1079);
        assert!(w <= 1440 && h <= 1079 && w % 2 == 0 && h % 2 == 0);
    }

    #[test]
    fn display_size_applies_picture_aspect() {
        // Square pixels (values the engine reported on real files).
        assert_eq!(display_from_native(1920, 1080, 16, 9), (1920, 1080));
        assert_eq!(display_from_native(1920, 1088, 30, 17), (1920, 1088));
        assert_eq!(display_from_native(1440, 1920, 3, 4), (1440, 1920));
        assert_eq!(display_from_native(1920, 1080, 0, 0), (1920, 1080));
        // Anamorphic: DVD 720x480 shown 16:9, HDV 1440x1080 shown 16:9.
        assert_eq!(display_from_native(720, 480, 16, 9), (853, 480));
        assert_eq!(display_from_native(1440, 1080, 16, 9), (1920, 1080));
        // Garbage ratio: keep the frame size.
        assert_eq!(display_from_native(1920, 1080, 1, 100), (1920, 1080));
    }

    #[test]
    fn bgra_rows_with_pitch() {
        // 2x2 image, pitch 12 (4 bytes of padding per row).
        let src = [
            1, 2, 3, 0, 4, 5, 6, 9, 0xEE, 0xEE, 0xEE, 0xEE, //
            7, 8, 9, 1, 10, 11, 12, 2, 0xEE, 0xEE, 0xEE, 0xEE,
        ];
        let mut dst = vec![0xAB; 100]; // reused buffer, wrong size
        bgra_rows_to_rgba(&src[..12 + 8], 12, 2, 2, &mut dst);
        assert_eq!(dst, vec![3, 2, 1, 255, 6, 5, 4, 255, 9, 8, 7, 255, 12, 11, 10, 255]);
        bgra_rows_to_rgba(&[], 0, 0, 0, &mut dst);
        assert!(dst.is_empty());
    }

    #[test]
    fn error_messages_are_readable() {
        let t = error_message(MF_MEDIA_ENGINE_ERR_SRC_NOT_SUPPORTED, HRESULT(0xC00D36C4_u32 as i32));
        assert!(t.starts_with("This file is not a video"), "{t}");
        assert!(t.contains("0xC00D36C4"), "{t}");
        assert_eq!(error_message(MF_MEDIA_ENGINE_ERR_DECODE, HRESULT(0)), "The video could not be decoded");
    }

    #[test]
    fn missing_file_reports_error_and_drops_cleanly() {
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let p = VideoPlayer::open(
            Path::new(r"C:\definitely\not\here\ig-missing.mp4"),
            320,
            240,
            false,
            || {},
            move |e| {
                let _ = tx.lock().unwrap().send(e);
            },
        )
        .unwrap();
        p.set_muted(true);
        p.set_volume(0.0);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut got = None;
        while Instant::now() < deadline {
            if let Ok(PlayerEvent::Error(t)) = rx.recv_timeout(Duration::from_millis(100)) {
                got = Some(t);
                break;
            }
        }
        assert!(got.is_some(), "no Error event for a missing file");
        assert!(!p.is_playing());
        assert!(p.take_frame().is_none());
        drop(p);
    }

    #[test]
    fn dropping_from_inside_a_callback_does_not_deadlock() {
        let holder: Arc<Mutex<Option<VideoPlayer>>> = Arc::new(Mutex::new(None));
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let tx = Mutex::new(tx);
        let h = holder.clone();
        let p = VideoPlayer::open(Path::new(r"C:\definitely\not\here\ig-missing.mp4"), 320, 240, false, || {}, move |e| {
            if matches!(e, PlayerEvent::Error(_)) {
                // The app drops its player from the event callback.
                let taken = h.lock().unwrap().take();
                drop(taken);
                let _ = tx.lock().unwrap().send(());
            }
        })
        .unwrap();
        p.set_muted(true);
        *holder.lock().unwrap() = Some(p);
        rx.recv_timeout(Duration::from_secs(10)).expect("callback ran and returned");
    }
}
