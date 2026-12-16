// Screen-change events from DXGI Desktop Duplication.
// Invariants: one thread per output, each blocked in AcquireNextFrame so a change is reported
// within the frame it happens in; only the frame's metadata (dirty and move rectangles) is
// read, never its pixels, and the frame is released at once; a lost duplication (mode change,
// desktop switch, display added or removed) tears every output down and rebuilds them all;
// after the guard is dropped the sink is never called again.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::Duration;

use opendive_core::clock;
use opendive_core::platform::Guard;
use opendive_core::types::{Rect, ScreenChange};
use opendive_core::{Error, Result};
use parking_lot::ReentrantMutex;
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    IDXGIResource, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT,
};

use crate::geom::{intersect, rect_ltrb};
use crate::sys::{self, DpiScope};

/// How long one AcquireNextFrame waits before the thread looks at its stop flag again.
const FRAME_TIMEOUT_MS: u32 = 100;
/// First pause before rebuilding lost duplications; doubles up to `MAX_BACKOFF`.
const MIN_BACKOFF: Duration = Duration::from_millis(50);
const MAX_BACKOFF: Duration = Duration::from_millis(1000);
/// How long `watch` waits for the outputs to open before reporting failure.
const OPEN_WAIT: Duration = Duration::from_secs(3);

/// Lets a watch call its sink only while the watch is alive. Closing waits for a sink call in
/// progress on another thread; closing from inside the sink is allowed.
pub(crate) struct Gate(ReentrantMutex<Cell<bool>>);

impl Gate {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self(ReentrantMutex::new(Cell::new(true))))
    }

    /// Run `f` unless the gate is closed.
    pub(crate) fn run(&self, f: impl FnOnce()) {
        let open = self.0.lock();
        if open.get() {
            f();
        }
    }

    pub(crate) fn close(&self) {
        self.0.lock().set(false);
    }
}

struct ScreenWatch {
    stop: Arc<AtomicBool>,
    gate: Arc<Gate>,
    supervisor: Option<JoinHandle<()>>,
}

impl Drop for ScreenWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // No sink call starts after this returns. The threads notice the flag within one
        // frame timeout and end on their own; waiting for them here would only add latency.
        self.gate.close();
        drop(self.supervisor.take());
    }
}

/// Start reporting screen changes to `sink`. Fails when no output can be duplicated (for
/// example in a session without a desktop compositor).
pub(crate) fn watch(sink: Arc<dyn Fn(ScreenChange) + Send + Sync>) -> Result<Guard> {
    let stop = Arc::new(AtomicBool::new(false));
    let gate = Gate::new();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<()>>(1);
    let supervisor = {
        let stop = stop.clone();
        let gate = gate.clone();
        std::thread::Builder::new()
            .name("opendive-capture".to_string())
            .spawn(move || supervise(sink, gate, stop, ready_tx))
            .map_err(|e| Error::Os(format!("could not start the capture thread: {e}")))?
    };
    let watch = ScreenWatch {
        stop,
        gate,
        supervisor: Some(supervisor),
    };
    match ready_rx.recv_timeout(OPEN_WAIT) {
        Ok(Ok(())) => Ok(Box::new(watch)),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(Error::Timeout(
            "desktop duplication did not start".to_string(),
        )),
    }
}

/// Position of one output in DXGI's enumeration.
#[derive(Clone, Copy)]
struct OutputIndex {
    adapter: u32,
    output: u32,
}

/// Every output that is part of the desktop.
fn list_outputs() -> Result<Vec<OutputIndex>> {
    // SAFETY: plain DXGI enumeration; an index past the end comes back as an error.
    unsafe {
        let factory: IDXGIFactory1 =
            CreateDXGIFactory1().map_err(|e| sys::os_err("create DXGI factory", e))?;
        let mut out = Vec::new();
        for a in 0..16u32 {
            let Ok(adapter) = factory.EnumAdapters1(a) else {
                break;
            };
            for o in 0..16u32 {
                let Ok(output) = adapter.EnumOutputs(o) else {
                    break;
                };
                if let Ok(desc) = output.GetDesc() {
                    if desc.AttachedToDesktop.as_bool() {
                        out.push(OutputIndex {
                            adapter: a,
                            output: o,
                        });
                    }
                }
            }
        }
        Ok(out)
    }
}

struct Duplication {
    dup: IDXGIOutputDuplication,
    /// The output's area of the virtual desktop.
    bounds: Rect,
    /// True when the output is rotated: its rectangles are then in the panel's own orientation
    /// and are reported as the whole output instead.
    rotated: bool,
    // Kept alive for as long as the duplication is used.
    _device: ID3D11Device,
}

fn open(index: OutputIndex) -> Result<Duplication> {
    // SAFETY: plain DXGI and Direct3D calls; out parameters outlive the calls.
    unsafe {
        let factory: IDXGIFactory1 =
            CreateDXGIFactory1().map_err(|e| sys::os_err("create DXGI factory", e))?;
        let adapter: IDXGIAdapter1 = factory
            .EnumAdapters1(index.adapter)
            .map_err(|e| sys::os_err("adapter", e))?;
        let mut device: Option<ID3D11Device> = None;
        // The device must be on the adapter that drives the output.
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
        .map_err(|e| sys::os_err("create Direct3D device", e))?;
        let device = device.ok_or_else(|| Error::Os("Direct3D returned no device".to_string()))?;
        let output = adapter
            .EnumOutputs(index.output)
            .map_err(|e| sys::os_err("output", e))?;
        let desc = output
            .GetDesc()
            .map_err(|e| sys::os_err("output description", e))?;
        let output1: IDXGIOutput1 = output.cast().map_err(|e| sys::os_err("IDXGIOutput1", e))?;
        let dup = output1
            .DuplicateOutput(&device)
            .map_err(|e| sys::os_err("duplicate output", e))?;
        let r = desc.DesktopCoordinates;
        Ok(Duplication {
            dup,
            bounds: rect_ltrb(r.left, r.top, r.right, r.bottom),
            rotated: desc.Rotation != DXGI_MODE_ROTATION_IDENTITY
                && desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED,
            _device: device,
        })
    }
}

/// Owns the per-output threads; rebuilds all of them whenever one loses its duplication.
fn supervise(
    sink: Arc<dyn Fn(ScreenChange) + Send + Sync>,
    gate: Arc<Gate>,
    stop: Arc<AtomicBool>,
    ready_tx: mpsc::SyncSender<Result<()>>,
) {
    let _dpi = DpiScope::enter();
    let mut ready = Some(ready_tx);
    let mut backoff = MIN_BACKOFF;
    let mut generation = 0u32;
    while !stop.load(Ordering::SeqCst) {
        let outputs = match list_outputs() {
            Ok(v) => v,
            Err(e) => {
                if let Some(tx) = ready.take() {
                    let _ = tx.send(Err(e));
                    return;
                }
                Vec::new()
            }
        };
        let lost = Arc::new(AtomicBool::new(false));
        let (open_tx, open_rx) = mpsc::channel::<Result<()>>();
        let mut workers = Vec::with_capacity(outputs.len());
        for index in &outputs {
            let (index, sink, gate, stop, lost, open_tx) = (
                *index,
                sink.clone(),
                gate.clone(),
                stop.clone(),
                lost.clone(),
                open_tx.clone(),
            );
            let spawned = std::thread::Builder::new()
                .name("opendive-capture-output".to_string())
                .spawn(move || output_loop(index, sink, gate, stop, lost, open_tx));
            if let Ok(handle) = spawned {
                workers.push(handle);
            }
        }
        drop(open_tx);

        // Every worker reports once whether its duplication opened.
        let mut opened = 0usize;
        let mut first_error = None;
        for result in open_rx.iter() {
            match result {
                Ok(()) => opened += 1,
                Err(e) => {
                    if first_error.is_none() {
                        first_error = Some(e);
                    }
                }
            }
        }
        if let Some(tx) = ready.take() {
            if opened == 0 {
                let _ = tx.send(Err(first_error
                    .unwrap_or(Error::Unsupported("no display output can be duplicated"))));
                lost.store(true, Ordering::SeqCst);
                for w in workers {
                    let _ = w.join();
                }
                return;
            }
            let _ = tx.send(Ok(()));
        }
        if opened > 0 {
            backoff = MIN_BACKOFF;
            if generation > 0 {
                // Whatever caused the rebuild (mode change, desktop switch) may have changed
                // everything on screen.
                gate.run(|| {
                    sink(ScreenChange {
                        ts_ms: clock::now_ms(),
                        dirty: None,
                    })
                });
            }
        }
        for w in workers {
            let _ = w.join();
        }
        generation = generation.wrapping_add(1).max(1);
        if stop.load(Ordering::SeqCst) {
            break;
        }
        // Something was lost (or nothing opened, as on the secure desktop): wait, then rebuild.
        sleep_unless(&stop, backoff);
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

/// Sleep for `total` in small steps, returning early when `stop` is set.
fn sleep_unless(stop: &AtomicBool, total: Duration) {
    let step = Duration::from_millis(25);
    let mut left = total;
    while !left.is_zero() && !stop.load(Ordering::SeqCst) {
        let d = left.min(step);
        std::thread::sleep(d);
        left -= d;
    }
}

fn output_loop(
    index: OutputIndex,
    sink: Arc<dyn Fn(ScreenChange) + Send + Sync>,
    gate: Arc<Gate>,
    stop: Arc<AtomicBool>,
    lost: Arc<AtomicBool>,
    open_tx: mpsc::Sender<Result<()>>,
) {
    let _dpi = DpiScope::enter();
    let d = match open(index) {
        Ok(d) => {
            let _ = open_tx.send(Ok(()));
            d
        }
        Err(e) => {
            let _ = open_tx.send(Err(e));
            lost.store(true, Ordering::SeqCst);
            return;
        }
    };
    drop(open_tx);

    let mut dirty_buf: Vec<RECT> = Vec::new();
    let mut move_buf: Vec<DXGI_OUTDUPL_MOVE_RECT> = Vec::new();
    // The first frame after DuplicateOutput is the desktop as it already was, not a change.
    let mut first = true;
    while !stop.load(Ordering::SeqCst) && !lost.load(Ordering::SeqCst) {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: both out parameters outlive the call.
        let acquired = unsafe {
            d.dup
                .AcquireNextFrame(FRAME_TIMEOUT_MS, &mut info, &mut resource)
        };
        match acquired {
            Ok(()) => {
                // A zero present time means only the pointer moved: not a screen change.
                let change = if info.LastPresentTime != 0 {
                    read_change(&d, &info, &mut dirty_buf, &mut move_buf)
                } else {
                    Change::Nothing
                };
                drop(resource);
                // SAFETY: releases the frame acquired above; nothing of it is used afterwards.
                let _ = unsafe { d.dup.ReleaseFrame() };
                if first {
                    first = false;
                    continue;
                }
                let dirty = match change {
                    Change::Nothing => continue,
                    Change::Area(r) => Some(r),
                    Change::Unknown => None,
                };
                gate.run(|| {
                    sink(ScreenChange {
                        ts_ms: clock::now_ms(),
                        dirty,
                    })
                });
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {}
            Err(_) => {
                // DXGI_ERROR_ACCESS_LOST and anything else that ends this duplication.
                lost.store(true, Ordering::SeqCst);
            }
        }
    }
}

enum Change {
    /// The frame carried no dirty or move rectangle.
    Nothing,
    /// The union of what changed, in virtual-desktop pixels.
    Area(Rect),
    /// Something changed but the rectangles could not be read.
    Unknown,
}

/// Union of a frame's dirty and move rectangles.
fn read_change(
    d: &Duplication,
    info: &DXGI_OUTDUPL_FRAME_INFO,
    dirty_buf: &mut Vec<RECT>,
    move_buf: &mut Vec<DXGI_OUTDUPL_MOVE_RECT>,
) -> Change {
    let bytes = info.TotalMetadataBufferSize as usize;
    if bytes == 0 {
        return Change::Nothing;
    }
    let move_size = std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>();
    let rect_size = std::mem::size_of::<RECT>();
    // The metadata size is the total for both kinds, so it bounds each of them.
    move_buf.resize(bytes / move_size + 1, DXGI_OUTDUPL_MOVE_RECT::default());
    dirty_buf.resize(bytes / rect_size + 1, RECT::default());

    let mut union = Rect::default();
    let mut used = 0u32;
    // SAFETY: each buffer is at least as large as the byte size passed with it, and `used`
    // (bytes written) is clamped to the buffer before it is read.
    unsafe {
        if d.dup
            .GetFrameMoveRects(
                (move_buf.len() * move_size) as u32,
                move_buf.as_mut_ptr(),
                &mut used,
            )
            .is_err()
        {
            return Change::Unknown;
        }
        let n = (used as usize / move_size).min(move_buf.len());
        for m in &move_buf[..n] {
            let dst = m.DestinationRect;
            let dst = rect_ltrb(dst.left, dst.top, dst.right, dst.bottom);
            let src = Rect::new(m.SourcePoint.x, m.SourcePoint.y, dst.w, dst.h);
            union = union.union(&dst).union(&src);
        }
        used = 0;
        if d.dup
            .GetFrameDirtyRects(
                (dirty_buf.len() * rect_size) as u32,
                dirty_buf.as_mut_ptr(),
                &mut used,
            )
            .is_err()
        {
            return Change::Unknown;
        }
        let n = (used as usize / rect_size).min(dirty_buf.len());
        for r in &dirty_buf[..n] {
            union = union.union(&rect_ltrb(r.left, r.top, r.right, r.bottom));
        }
    }
    if union.is_empty() {
        return Change::Nothing;
    }
    if d.rotated {
        return Change::Area(d.bounds);
    }
    // Frame rectangles are relative to the output; move them onto the virtual desktop.
    let on_desktop = Rect::new(union.x + d.bounds.x, union.y + d.bounds.y, union.w, union.h);
    let clipped = intersect(&on_desktop, &d.bounds);
    Change::Area(if clipped.is_empty() {
        d.bounds
    } else {
        clipped
    })
}
