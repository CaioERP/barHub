//! WinRT Global System Media Transport Controls (GSMTC) session service.
//!
//! Runs on a dedicated MTA background thread while the quick-settings panel is open.
//! Subscribes to GSMTC events without polling, updates a shared [`MediaView`] snapshot,
//! and notifies the UI thread via `PostMessageW`.

use std::ffi::c_void;
use std::ptr;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    CurrentSessionChangedEventArgs, GlobalSystemMediaTransportControlsSession,
    GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus, MediaPropertiesChangedEventArgs,
    PlaybackInfoChangedEventArgs, TimelinePropertiesChangedEventArgs,
};
use windows::Storage::Streams::{DataReader, IRandomAccessStreamReference};
use windows::Win32::Foundation::{HWND, LPARAM, RPC_E_CHANGED_MODE, WPARAM};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory,
    IWICPalette, WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand, WICRect,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::panel::model::{MediaView, Thumbnail};

/// Target square pixel size for decoded album art thumbnails (40 DIPs at 200% DPI).
const THUMBNAIL_SIZE: u32 = 80;

/// Maximum encoded thumbnail payload size read from a WinRT stream (4 MiB).
const MAX_THUMBNAIL_BYTES: usize = 4 * 1024 * 1024;

/// Chunk size used when reading bytes from a WinRT `DataReader`.
const READ_CHUNK_BYTES: u32 = 64 * 1024;

/// Per-operation timeout for WinRT async calls so a stalled media app cannot wedge the worker.
const ASYNC_OP_TIMEOUT: Duration = Duration::from_secs(2);

/// Playback transport commands forwarded to the active GSMTC session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaCommand {
    Prev,
    PlayPause,
    Next,
}

/// Pure constructor converting raw GSMTC metadata into a panel [`MediaView`].
///
/// - Returns `None` when `title` is empty or whitespace-only (including when no session exists).
/// - Uses `artist` as `subtitle`, falling back to `album` when `artist` is blank.
/// - Includes `position` only when `duration > Duration::ZERO`, clamping position to `duration`.
pub fn media_view(
    title: &str,
    artist: &str,
    album: &str,
    playing: bool,
    position: Duration,
    duration: Duration,
) -> Option<MediaView> {
    let title = title.trim();
    if title.is_empty() {
        return None;
    }

    let artist = artist.trim();
    let album = album.trim();
    let subtitle = if !artist.is_empty() {
        artist.to_string()
    } else {
        album.to_string()
    };

    let pos = if !duration.is_zero() {
        Some((position.min(duration), duration))
    } else {
        None
    };

    Some(MediaView {
        title: title.to_string(),
        subtitle,
        position: pos,
        playing,
        thumbnail: None,
    })
}

/// Raw snapshot fields gathered from a session before pure conversion to [`MediaView`].
#[derive(Clone, Debug)]
struct RawSessionSnapshot {
    title: String,
    artist: String,
    album: String,
    playing: bool,
    position: Duration,
    duration: Duration,
    thumbnail: Option<Thumbnail>,
}

/// Pure mapper from an optional session snapshot to an optional [`MediaView`].
fn session_to_view(raw: Option<RawSessionSnapshot>) -> Option<MediaView> {
    let raw = raw?;
    let mut view = media_view(
        &raw.title,
        &raw.artist,
        &raw.album,
        raw.playing,
        raw.position,
        raw.duration,
    )?;
    view.thumbnail = raw.thumbnail;
    Some(view)
}

/// Convert a non-negative count of 100-nanosecond WinRT `TimeSpan` ticks to a [`Duration`].
fn ticks_100ns_to_duration(ticks: i64) -> Duration {
    if ticks <= 0 {
        return Duration::ZERO;
    }
    let t = ticks as u64;
    Duration::new(t / 10_000_000, ((t % 10_000_000) * 100) as u32)
}

/// Convert GSMTC `StartTime`, `EndTime`, and `Position` (100 ns ticks) into `(position, duration)`.
fn timeline_durations(start_100ns: i64, end_100ns: i64, pos_100ns: i64) -> (Duration, Duration) {
    let dur_ticks = end_100ns.saturating_sub(start_100ns);
    if dur_ticks <= 0 {
        return (Duration::ZERO, Duration::ZERO);
    }
    let pos_ticks = pos_100ns.saturating_sub(start_100ns).max(0);
    (
        ticks_100ns_to_duration(pos_ticks),
        ticks_100ns_to_duration(dur_ticks),
    )
}

/// Cooperative stop signal shared between [`MediaService::drop`] and in-flight WinRT async waits.
#[derive(Clone)]
struct StopSignal {
    inner: Arc<(Mutex<bool>, Condvar)>,
}

impl StopSignal {
    fn new() -> Self {
        Self {
            inner: Arc::new((Mutex::new(false), Condvar::new())),
        }
    }

    fn signal(&self) {
        let mut guard = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        *guard = true;
        self.inner.1.notify_all();
    }

    fn is_stopped(&self) -> bool {
        *self.inner.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Wrapper allowing a COM/WinRT value produced on a WinRT MTA threadpool callback to be
/// transferred to our MTA worker thread (both threads share the single process MTA).
struct MtaSend<T>(T);

// SAFETY: Only used inside `await_op!` on the MTA worker thread where WinRT invokes
// completion callbacks in the same process-wide MTA apartment.
unsafe impl<T> Send for MtaSend<T> {}

/// Wait for a WinRT `IAsyncOperation<T>` using its inherent `.when(...)` callback,
/// waking immediately if `StopSignal` fires or when `timeout` expires.
macro_rules! await_op {
    ($op:expr, $stop:expr, $timeout:expr) => {{
        let op = $op;
        let stop: &StopSignal = $stop;
        let timeout: Duration = $timeout;
        if stop.is_stopped() {
            let _ = op.Cancel();
            None
        } else {
            let slot: Arc<Mutex<Option<MtaSend<_>>>> = Arc::new(Mutex::new(None));
            let slot_cb = Arc::clone(&slot);
            let stop_cb = Arc::clone(&stop.inner);
            let registered = op.when(move |res| {
                if let Ok(mut guard) = slot_cb.lock() {
                    *guard = Some(MtaSend(res));
                }
                let _lock = stop_cb.0.lock();
                stop_cb.1.notify_all();
            });
            if registered.is_err() {
                None
            } else {
                let deadline = Instant::now() + timeout;
                let mut guard = stop.inner.0.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(MtaSend(res)) =
                        slot.lock().unwrap_or_else(|e| e.into_inner()).take()
                    {
                        break res.ok();
                    }
                    if *guard {
                        let _ = op.Cancel();
                        break None;
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        let _ = op.Cancel();
                        break None;
                    }
                    let (next_guard, _) = stop
                        .inner
                        .1
                        .wait_timeout(guard, deadline.saturating_duration_since(now))
                        .unwrap_or_else(|e| e.into_inner());
                    guard = next_guard;
                }
            }
        }
    }};
}

/// RAII guard balancing `RoInitialize(RO_INIT_MULTITHREADED)` with `RoUninitialize`.
struct RoGuard {
    should_uninit: bool,
}

impl RoGuard {
    fn init_mta() -> Option<Self> {
        // SAFETY: Standard per-thread WinRT/COM MTA initialization.
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => Some(Self {
                should_uninit: true,
            }),
            Err(err) if err.code() == RPC_E_CHANGED_MODE => Some(Self {
                should_uninit: false,
            }),
            Err(err) => {
                log::warn!("media: RoInitialize(MTA) failed: {err}");
                None
            }
        }
    }
}

impl Drop for RoGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Matches a successful `RoInitialize` on this thread.
            unsafe { RoUninitialize() };
        }
    }
}

/// Messages processed by the GSMTC background worker loop.
enum WorkerMsg {
    CurrentSessionChanged,
    MediaPropertiesChanged(u64),
    PlaybackOrTimelineChanged(u64),
    Command(MediaCommand),
    Stop,
}

/// Cached metadata from the last `TryGetMediaPropertiesAsync` read for the current session.
#[derive(Clone, Default)]
struct CachedMediaProps {
    title: String,
    artist: String,
    album: String,
    thumbnail: Option<Thumbnail>,
}

/// Active GSMTC session plus its registered event tokens, unsubscribed automatically on drop.
struct AttachedSession {
    session: GlobalSystemMediaTransportControlsSession,
    media_token: Option<i64>,
    playback_token: Option<i64>,
    timeline_token: Option<i64>,
    cached_props: Option<CachedMediaProps>,
}

impl AttachedSession {
    fn attach(
        session: GlobalSystemMediaTransportControlsSession,
        gen_id: u64,
        tx: &Sender<WorkerMsg>,
    ) -> Self {
        let tx_media = tx.clone();
        let media_token = session
            .MediaPropertiesChanged(&TypedEventHandler::<
                GlobalSystemMediaTransportControlsSession,
                MediaPropertiesChangedEventArgs,
            >::new(move |_, _| {
                let _ = tx_media.send(WorkerMsg::MediaPropertiesChanged(gen_id));
                Ok(())
            }))
            .ok();

        let tx_play = tx.clone();
        let playback_token = session
            .PlaybackInfoChanged(&TypedEventHandler::<
                GlobalSystemMediaTransportControlsSession,
                PlaybackInfoChangedEventArgs,
            >::new(move |_, _| {
                let _ = tx_play.send(WorkerMsg::PlaybackOrTimelineChanged(gen_id));
                Ok(())
            }))
            .ok();

        let tx_time = tx.clone();
        let timeline_token = session
            .TimelinePropertiesChanged(&TypedEventHandler::<
                GlobalSystemMediaTransportControlsSession,
                TimelinePropertiesChangedEventArgs,
            >::new(move |_, _| {
                let _ = tx_time.send(WorkerMsg::PlaybackOrTimelineChanged(gen_id));
                Ok(())
            }))
            .ok();

        Self {
            session,
            media_token,
            playback_token,
            timeline_token,
            cached_props: None,
        }
    }
}

impl Drop for AttachedSession {
    fn drop(&mut self) {
        if let Some(tok) = self.media_token.take() {
            let _ = self.session.RemoveMediaPropertiesChanged(tok);
        }
        if let Some(tok) = self.playback_token.take() {
            let _ = self.session.RemovePlaybackInfoChanged(tok);
        }
        if let Some(tok) = self.timeline_token.take() {
            let _ = self.session.RemoveTimelinePropertiesChanged(tok);
        }
    }
}

/// GSMTC session manager plus its `CurrentSessionChanged` token, unsubscribed on drop.
struct AttachedManager {
    manager: GlobalSystemMediaTransportControlsSessionManager,
    token: Option<i64>,
}

impl AttachedManager {
    fn attach(
        manager: GlobalSystemMediaTransportControlsSessionManager,
        tx: &Sender<WorkerMsg>,
    ) -> Self {
        let tx_sess = tx.clone();
        let token = manager
            .CurrentSessionChanged(&TypedEventHandler::<
                GlobalSystemMediaTransportControlsSessionManager,
                CurrentSessionChangedEventArgs,
            >::new(move |_, _| {
                let _ = tx_sess.send(WorkerMsg::CurrentSessionChanged);
                Ok(())
            }))
            .ok();

        Self { manager, token }
    }
}

impl Drop for AttachedManager {
    fn drop(&mut self) {
        if let Some(tok) = self.token.take() {
            let _ = self.manager.RemoveCurrentSessionChanged(tok);
        }
    }
}

/// Live GSMTC media service running on a background MTA thread.
///
/// Created when the quick-settings panel opens and dropped when it closes so no
/// WinRT objects or background threads stay resident while the panel is closed.
pub struct MediaService {
    snapshot: Arc<Mutex<Option<MediaView>>>,
    tx: Option<Sender<WorkerMsg>>,
    stop: StopSignal,
    thread: Option<JoinHandle<()>>,
}

impl MediaService {
    /// Start the GSMTC background thread and post `msg` to `notify` whenever the snapshot changes.
    pub fn start(notify: HWND, msg: u32) -> MediaService {
        let snapshot = Arc::new(Mutex::new(None));
        let (tx, rx) = mpsc::channel::<WorkerMsg>();
        let stop = StopSignal::new();

        let notify_raw = notify.0 as isize;
        let worker_snapshot = Arc::clone(&snapshot);
        let worker_tx = tx.clone();
        let worker_stop = stop.clone();

        let thread = thread::Builder::new()
            .name("barhub-media".to_string())
            .spawn(move || {
                worker_main(notify_raw, msg, worker_snapshot, worker_tx, rx, worker_stop);
            })
            .ok();

        MediaService {
            snapshot,
            tx: Some(tx),
            stop,
            thread,
        }
    }

    /// Return the most recent media session snapshot (`None` when nothing is playing).
    pub fn snapshot(&self) -> Option<MediaView> {
        self.snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Queue a transport control command for the active GSMTC session without blocking.
    pub fn send(&self, cmd: MediaCommand) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(WorkerMsg::Command(cmd));
        }
    }
}

impl Drop for MediaService {
    fn drop(&mut self) {
        self.stop.signal();
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(WorkerMsg::Stop);
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// Post the notification message to the UI window handle if non-null.
fn post_notify(notify_raw: isize, msg: u32) {
    if notify_raw == 0 {
        return;
    }
    let hwnd = HWND(notify_raw as *mut c_void);
    // SAFETY: `PostMessageW` is thread-safe and ignores invalid handles safely.
    unsafe {
        let _ = PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0));
    }
}

/// Update the shared snapshot and notify the UI thread if it changed.
fn publish_snapshot(
    shared: &Mutex<Option<MediaView>>,
    notify_raw: isize,
    msg: u32,
    next: Option<MediaView>,
) {
    let changed = {
        let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
        if *guard != next {
            *guard = next;
            true
        } else {
            false
        }
    };
    if changed {
        post_notify(notify_raw, msg);
    }
}

/// Read encoded thumbnail bytes from a WinRT stream reference into memory.
fn read_thumbnail_bytes(
    thumb_ref: &IRandomAccessStreamReference,
    stop: &StopSignal,
) -> Option<Vec<u8>> {
    let open_op = thumb_ref.OpenReadAsync().ok()?;
    let stream = await_op!(open_op, stop, ASYNC_OP_TIMEOUT)?;

    let size_hint = stream.Size().ok().unwrap_or(0);
    if size_hint > MAX_THUMBNAIL_BYTES as u64 {
        let _ = stream.Close();
        return None;
    }
    let _ = stream.Seek(0);

    let reader = match DataReader::CreateDataReader(&stream) {
        Ok(r) => r,
        Err(_) => {
            let _ = stream.Close();
            return None;
        }
    };

    let mut out = Vec::with_capacity((size_hint as usize).min(MAX_THUMBNAIL_BYTES));
    let mut ok = true;
    loop {
        if stop.is_stopped() {
            ok = false;
            break;
        }
        let max_next = (MAX_THUMBNAIL_BYTES + 1).saturating_sub(out.len());
        if max_next == 0 {
            ok = false;
            break;
        }
        let to_read = (max_next as u32).min(READ_CHUNK_BYTES);
        let load_op = match reader.LoadAsync(to_read) {
            Ok(op) => op,
            Err(_) => {
                ok = false;
                break;
            }
        };
        let loaded = match await_op!(load_op, stop, ASYNC_OP_TIMEOUT) {
            Some(n) => n,
            None => {
                ok = false;
                break;
            }
        };
        if loaded == 0 {
            break;
        }
        let avail = match reader.UnconsumedBufferLength() {
            Ok(n) if n > 0 => n as usize,
            _ => break,
        };
        if out.len().saturating_add(avail) > MAX_THUMBNAIL_BYTES {
            ok = false;
            break;
        }
        let start = out.len();
        out.resize(start + avail, 0);
        if reader.ReadBytes(&mut out[start..]).is_err() {
            ok = false;
            break;
        }
    }

    let _ = reader.Close();
    let _ = stream.Close();
    if ok && !out.is_empty() {
        Some(out)
    } else {
        None
    }
}

/// Decode an encoded image payload with WIC, center-crop to a square when non-square,
/// convert to premultiplied 32bpp BGRA, and scale to 80×80 pixels.
fn decode_thumbnail_bytes(bytes: &[u8]) -> Option<Thumbnail> {
    if bytes.is_empty() {
        return None;
    }

    // SAFETY: Caller runs on a COM/WinRT-initialized thread; all WIC pointers are valid
    // COM interfaces whose lifetimes are scoped inside this function.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = factory.CreateStream().ok()?;
        stream.InitializeFromMemory(bytes).ok()?;

        let decoder = factory
            .CreateDecoderFromStream(&stream, ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;

        let mut width = 0u32;
        let mut height = 0u32;
        frame.GetSize(&mut width, &mut height).ok()?;
        if width == 0 || height == 0 {
            return None;
        }

        let mut source: IWICBitmapSource = frame.cast().ok()?;
        if width != height {
            let side = width.min(height);
            let rect = WICRect {
                X: ((width - side) / 2) as i32,
                Y: ((height - side) / 2) as i32,
                Width: side as i32,
                Height: side as i32,
            };
            let clipper = factory.CreateBitmapClipper().ok()?;
            clipper.Initialize(&source, &rect).ok()?;
            source = clipper.cast().ok()?;
        }

        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &source,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None::<&IWICPalette>,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;

        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(
                &converter,
                THUMBNAIL_SIZE,
                THUMBNAIL_SIZE,
                WICBitmapInterpolationModeFant,
            )
            .ok()?;

        let stride = THUMBNAIL_SIZE * 4;
        let mut bgra_premul = vec![0u8; (stride * THUMBNAIL_SIZE) as usize];
        scaler
            .CopyPixels(ptr::null(), stride, &mut bgra_premul)
            .ok()?;

        Some(Thumbnail {
            width: THUMBNAIL_SIZE,
            height: THUMBNAIL_SIZE,
            bgra_premul,
        })
    }
}

/// Fetch title, artist, album, and decoded 80×80 thumbnail from a GSMTC session.
fn fetch_media_props(
    session: &GlobalSystemMediaTransportControlsSession,
    stop: &StopSignal,
) -> Option<CachedMediaProps> {
    let op = session.TryGetMediaPropertiesAsync().ok()?;
    let props = await_op!(op, stop, ASYNC_OP_TIMEOUT)?;

    let title = props.Title().map(|s| s.to_string()).unwrap_or_default();
    let artist = props.Artist().map(|s| s.to_string()).unwrap_or_default();
    let album = props
        .AlbumTitle()
        .map(|s| s.to_string())
        .unwrap_or_default();

    let thumbnail = if !title.trim().is_empty() && !stop.is_stopped() {
        props
            .Thumbnail()
            .ok()
            .and_then(|thumb_ref| read_thumbnail_bytes(&thumb_ref, stop))
            .and_then(|bytes| decode_thumbnail_bytes(&bytes))
    } else {
        None
    };

    Some(CachedMediaProps {
        title,
        artist,
        album,
        thumbnail,
    })
}

/// Rebuild a snapshot for `attached`, optionally refreshing media properties & thumbnail.
fn rebuild_session_snapshot(
    attached: &mut AttachedSession,
    refresh_props: bool,
    stop: &StopSignal,
) -> Option<MediaView> {
    let needs_props = refresh_props
        || attached
            .cached_props
            .as_ref()
            .is_none_or(|p| p.title.trim().is_empty());
    if needs_props {
        attached.cached_props = fetch_media_props(&attached.session, stop);
    }

    let props = attached.cached_props.as_ref()?;

    let playing = attached
        .session
        .GetPlaybackInfo()
        .and_then(|info| info.PlaybackStatus())
        .map(|status| status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
        .unwrap_or(false);

    let (position, duration) = attached
        .session
        .GetTimelineProperties()
        .ok()
        .and_then(|tl| {
            let start = tl.StartTime().ok()?.Duration;
            let end = tl.EndTime().ok()?.Duration;
            let pos = tl.Position().ok()?.Duration;
            Some(timeline_durations(start, end, pos))
        })
        .unwrap_or((Duration::ZERO, Duration::ZERO));

    session_to_view(Some(RawSessionSnapshot {
        title: props.title.clone(),
        artist: props.artist.clone(),
        album: props.album.clone(),
        playing,
        position,
        duration,
        thumbnail: props.thumbnail.clone(),
    }))
}

/// Execute a playback command on the active GSMTC session.
fn execute_command(
    session: &GlobalSystemMediaTransportControlsSession,
    cmd: MediaCommand,
    stop: &StopSignal,
) {
    let op = match cmd {
        MediaCommand::Prev => session.TrySkipPreviousAsync(),
        MediaCommand::PlayPause => session.TryTogglePlayPauseAsync(),
        MediaCommand::Next => session.TrySkipNextAsync(),
    };
    if let Ok(op) = op {
        let _ = await_op!(op, stop, ASYNC_OP_TIMEOUT);
    }
}

/// Main loop for the dedicated GSMTC MTA worker thread.
fn worker_main(
    notify_raw: isize,
    msg: u32,
    shared: Arc<Mutex<Option<MediaView>>>,
    tx: Sender<WorkerMsg>,
    rx: Receiver<WorkerMsg>,
    stop: StopSignal,
) {
    // Declare WinRT guard first so every WinRT/COM interface drops before `RoUninitialize`.
    let Some(_ro_guard) = RoGuard::init_mta() else {
        return;
    };

    let Ok(req_op) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync() else {
        return;
    };
    let Some(manager) = await_op!(req_op, &stop, ASYNC_OP_TIMEOUT) else {
        return;
    };

    let attached_manager = AttachedManager::attach(manager, &tx);
    let mut gen_counter: u64 = 0;
    let mut current: Option<AttachedSession> = None;

    // Attach to any existing session at startup and publish the initial snapshot.
    if let Ok(session) = attached_manager.manager.GetCurrentSession() {
        gen_counter += 1;
        let mut attached = AttachedSession::attach(session, gen_counter, &tx);
        let view = rebuild_session_snapshot(&mut attached, true, &stop);
        current = Some(attached);
        if !stop.is_stopped() {
            publish_snapshot(&shared, notify_raw, msg, view);
        }
    }

    // Event-driven loop: blocks on `rx.recv()` with zero polling.
    while !stop.is_stopped() {
        let first = match rx.recv() {
            Ok(m) => m,
            Err(_) => break,
        };

        let mut session_changed = false;
        let mut props_changed = false;
        let mut state_changed = false;
        let mut commands = Vec::new();

        let mut ingest = |ev: WorkerMsg, cur_gen: u64| -> bool {
            match ev {
                WorkerMsg::Stop => return true,
                WorkerMsg::CurrentSessionChanged => session_changed = true,
                WorkerMsg::MediaPropertiesChanged(g) if g == cur_gen => props_changed = true,
                WorkerMsg::PlaybackOrTimelineChanged(g) if g == cur_gen => state_changed = true,
                WorkerMsg::MediaPropertiesChanged(_) | WorkerMsg::PlaybackOrTimelineChanged(_) => {}
                WorkerMsg::Command(cmd) => commands.push(cmd),
            }
            false
        };

        if ingest(first, gen_counter) {
            break;
        }
        // Coalesce bursty events already queued while processing the previous batch.
        let mut should_stop = false;
        while let Ok(ev) = rx.try_recv() {
            if ingest(ev, gen_counter) {
                should_stop = true;
                break;
            }
        }
        if should_stop {
            break;
        }

        if session_changed {
            // Unsubscribe old session before attaching to the new one.
            current = None;
            if let Ok(session) = attached_manager.manager.GetCurrentSession() {
                gen_counter += 1;
                let mut attached = AttachedSession::attach(session, gen_counter, &tx);
                let view = rebuild_session_snapshot(&mut attached, true, &stop);
                current = Some(attached);
                if !stop.is_stopped() {
                    publish_snapshot(&shared, notify_raw, msg, view);
                }
            } else if !stop.is_stopped() {
                publish_snapshot(&shared, notify_raw, msg, session_to_view(None));
            }
        } else if props_changed || state_changed {
            if let Some(attached) = current.as_mut() {
                let view = rebuild_session_snapshot(attached, props_changed, &stop);
                if !stop.is_stopped() {
                    publish_snapshot(&shared, notify_raw, msg, view);
                }
            }
        }

        for cmd in commands {
            if stop.is_stopped() {
                break;
            }
            if let Some(attached) = current.as_ref() {
                execute_command(&attached.session, cmd, &stop);
            }
        }
    }

    // Explicitly drop session before manager, and both before `_ro_guard`.
    drop(current);
    drop(attached_manager);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_session_maps_to_none() {
        assert_eq!(session_to_view(None), None);
        assert_eq!(
            media_view("", "", "", false, Duration::ZERO, Duration::ZERO),
            None
        );
        assert_eq!(
            media_view(
                "   ",
                "Artist",
                "Album",
                true,
                Duration::from_secs(10),
                Duration::from_secs(180)
            ),
            None
        );
    }

    #[test]
    fn media_view_subtitle_fallback_and_position() {
        // Artist present -> subtitle is artist; duration > 0 -> position is Some.
        let v = media_view(
            "Lofi beats",
            "Nujabes",
            "Modal Soul",
            true,
            Duration::from_secs(80),
            Duration::from_secs(185),
        )
        .expect("non-empty title must produce MediaView");
        assert_eq!(v.title, "Lofi beats");
        assert_eq!(v.subtitle, "Nujabes");
        assert!(v.playing);
        assert_eq!(
            v.position,
            Some((Duration::from_secs(80), Duration::from_secs(185)))
        );
        assert_eq!(v.thumbnail, None);

        // Artist blank -> subtitle falls back to album.
        let v_album = media_view(
            "Track 2",
            "   ",
            "Playlist de foco",
            false,
            Duration::from_secs(10),
            Duration::from_secs(60),
        )
        .expect("non-empty title must produce MediaView");
        assert_eq!(v_album.subtitle, "Playlist de foco");
        assert!(!v_album.playing);

        // Both artist and album empty -> empty subtitle.
        let v_empty_sub = media_view(
            "Stream",
            "",
            "",
            true,
            Duration::ZERO,
            Duration::from_secs(30),
        )
        .expect("non-empty title must produce MediaView");
        assert_eq!(v_empty_sub.subtitle, "");
    }

    #[test]
    fn media_view_zero_duration_has_no_position() {
        let v = media_view(
            "Live Radio",
            "Station",
            "Live",
            true,
            Duration::from_secs(42),
            Duration::ZERO,
        )
        .expect("non-empty title must produce MediaView");
        assert_eq!(v.position, None);

        // Position past duration is clamped to duration.
        let clamped = media_view(
            "Song",
            "Artist",
            "",
            true,
            Duration::from_secs(200),
            Duration::from_secs(180),
        )
        .expect("non-empty title must produce MediaView");
        assert_eq!(
            clamped.position,
            Some((Duration::from_secs(180), Duration::from_secs(180)))
        );
    }

    #[test]
    fn timeline_100ns_conversion() {
        // 10_000_000 ticks = 1 second.
        assert_eq!(
            timeline_durations(0, 185 * 10_000_000, 80 * 10_000_000),
            (Duration::from_secs(80), Duration::from_secs(185))
        );
        // Non-zero start offset.
        assert_eq!(
            timeline_durations(10 * 10_000_000, 70 * 10_000_000, 25 * 10_000_000),
            (Duration::from_secs(15), Duration::from_secs(60))
        );
        // End <= Start -> zero duration.
        assert_eq!(
            timeline_durations(50 * 10_000_000, 50 * 10_000_000, 50 * 10_000_000),
            (Duration::ZERO, Duration::ZERO)
        );
        // Position before Start -> clamped to zero.
        assert_eq!(
            timeline_durations(20 * 10_000_000, 80 * 10_000_000, 10 * 10_000_000),
            (Duration::ZERO, Duration::from_secs(60))
        );
    }

    /// Build a minimal valid 24-bit uncompressed BMP filled with a solid `(b, g, r)` color.
    fn make_solid_bmp(width: u32, height: u32, bgr: [u8; 3]) -> Vec<u8> {
        let row_bytes = (width * 3).div_ceil(4) * 4;
        let pixel_bytes = row_bytes * height;
        let file_size = 54 + pixel_bytes;

        let mut buf = Vec::with_capacity(file_size as usize);
        // BITMAPFILEHEADER (14 bytes)
        buf.extend_from_slice(b"BM");
        buf.extend_from_slice(&file_size.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&54u32.to_le_bytes());
        // BITMAPINFOHEADER (40 bytes)
        buf.extend_from_slice(&40u32.to_le_bytes());
        buf.extend_from_slice(&(width as i32).to_le_bytes());
        buf.extend_from_slice(&(height as i32).to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // planes
        buf.extend_from_slice(&24u16.to_le_bytes()); // bpp
        buf.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
        buf.extend_from_slice(&pixel_bytes.to_le_bytes());
        buf.extend_from_slice(&2835u32.to_le_bytes());
        buf.extend_from_slice(&2835u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());

        for _ in 0..height {
            for _ in 0..width {
                buf.extend_from_slice(&bgr);
            }
            for _ in (width * 3)..row_bytes {
                buf.push(0);
            }
        }
        buf
    }

    #[test]
    fn wic_decodes_and_scales_thumbnail_to_80x80_pbgra() {
        let _ro = RoGuard::init_mta().expect("RoInitialize(MTA) must succeed");

        // Invalid payloads map cleanly to None.
        assert_eq!(decode_thumbnail_bytes(&[]), None);
        assert_eq!(decode_thumbnail_bytes(b"not an image"), None);

        // Non-square 4x2 solid-red BMP (BGR = [0, 0, 255]) -> center-cropped & scaled 80x80 PBGRA.
        let bmp = make_solid_bmp(4, 2, [0, 0, 255]);
        let thumb = decode_thumbnail_bytes(&bmp).expect("WIC must decode valid BMP");
        assert_eq!(thumb.width, THUMBNAIL_SIZE);
        assert_eq!(thumb.height, THUMBNAIL_SIZE);
        assert_eq!(
            thumb.bgra_premul.len(),
            (THUMBNAIL_SIZE * THUMBNAIL_SIZE * 4) as usize
        );
        // Every pixel should be opaque red in BGRA: [0, 0, 255, 255].
        assert_eq!(&thumb.bgra_premul[0..4], &[0, 0, 255, 255]);
        let last = thumb.bgra_premul.len() - 4;
        assert_eq!(&thumb.bgra_premul[last..], &[0, 0, 255, 255]);
    }

    #[test]
    #[ignore = "Live Windows GSMTC smoke test; run manually with --ignored --nocapture"]
    fn smoke_media_service_5s() {
        let service = MediaService::start(HWND::default(), crate::services::WM_APP_MEDIA);
        let mut last: Option<Option<MediaView>> = None;

        for tick in 0..10 {
            thread::sleep(Duration::from_millis(500));
            let snap = service.snapshot();
            if last.as_ref() != Some(&snap) || tick == 0 || tick == 9 {
                match &snap {
                    Some(v) => println!(
                        "[t={:.1}s] playing={} title={:?} subtitle={:?} position={:?} thumb={:?}",
                        (tick + 1) as f32 * 0.5,
                        v.playing,
                        v.title,
                        v.subtitle,
                        v.position,
                        v.thumbnail
                            .as_ref()
                            .map(|t| (t.width, t.height, t.bgra_premul.len()))
                    ),
                    None => println!("[t={:.1}s] None (no active media session)", (tick + 1) as f32 * 0.5),
                }
                last = Some(snap);
            }
        }

        let drop_start = Instant::now();
        drop(service);
        let drop_elapsed = drop_start.elapsed();
        println!("MediaService::drop completed in {:?}", drop_elapsed);
        assert!(
            drop_elapsed < Duration::from_secs(2),
            "Drop took too long: {drop_elapsed:?}"
        );
    }
}
