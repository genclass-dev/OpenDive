// One-shot screenshots: GDI copies the screen (scaling while it copies), the Windows Imaging
// Component encodes the JPEG.
// Invariants: runs on its own worker thread, which keeps the imaging factory; windows that ask
// to be excluded from capture (the overlay) are excluded by the system on this path too; every
// GDI object created here is released before returning, also on failure; the returned region
// is exactly the desktop area the image shows.

use opendive_core::clock;
use opendive_core::types::{Rect, Shot, ShotOpts};
use opendive_core::{Error, Result};
use windows::core::{GUID, PWSTR};
use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC,
    ReleaseDC, SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt, BITMAPINFO,
    BITMAPINFOHEADER, CAPTUREBLT, DIB_RGB_COLORS, HALFTONE, HBITMAP, HDC, HGDIOBJ, SRCCOPY,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR,
    IWICBitmapFrameEncode, IWICImagingFactory, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, IPropertyBag2, PROPBAG2,
};
use windows::Win32::System::Com::{
    CoCreateInstance, IStream, CLSCTX_INPROC_SERVER, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
};
use windows::Win32::System::Variant::{VARIANT, VT_R4};

use crate::geom::{bgrx_to_bgr, fit_size, intersect};
use crate::sys;

/// Where the time of one screenshot went, in microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShotStats {
    /// Copying (and scaling) the screen.
    pub capture_us: u32,
    /// Encoding the JPEG.
    pub encode_us: u32,
}

/// What the screenshot thread keeps between shots.
pub(crate) struct ShotState {
    factory: IWICImagingFactory,
}

impl ShotState {
    /// Must run on the worker thread, after COM is up.
    pub(crate) fn new() -> Result<Self> {
        // SAFETY: COM is initialised on this thread by the worker.
        let factory: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| sys::os_err("create the imaging factory", e))?;
        Ok(Self { factory })
    }

    /// Capture `opts.region`, or the monitor the foreground window is on.
    pub(crate) fn capture(&mut self, opts: &ShotOpts) -> Result<(Shot, ShotStats)> {
        let desktop = sys::virtual_desktop();
        let wanted = match opts.region {
            Some(r) => r,
            None => sys::foreground()
                .and_then(sys::monitor_of_window)
                .or_else(sys::primary_monitor)
                .map(|m| m.bounds)
                .unwrap_or(desktop),
        };
        let region = intersect(&wanted, &desktop);
        if region.is_empty() {
            return Err(Error::NotFound(
                "the screenshot region is not on any display".to_string(),
            ));
        }
        let (width, height) = fit_size(region.w as u32, region.h as u32, opts.max_side);
        let t0 = clock::now_us();
        let bgr = grab(region, width, height)?;
        let t1 = clock::now_us();
        let jpeg = self.encode(&bgr, width, height, opts.quality)?;
        let t2 = clock::now_us();
        let stats = ShotStats {
            capture_us: t1.saturating_sub(t0).min(u32::MAX as u64) as u32,
            encode_us: t2.saturating_sub(t1).min(u32::MAX as u64) as u32,
        };
        Ok((
            Shot {
                jpeg,
                width,
                height,
                region,
            },
            stats,
        ))
    }

    /// Encode tightly packed 24-bit BGR rows as a JPEG.
    fn encode(&self, bgr: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>> {
        // SAFETY: COM calls on objects created here; every pointer passed outlives its call.
        unsafe {
            let stream: IStream = CreateStreamOnHGlobal(HGLOBAL::default(), true)
                .map_err(|e| sys::os_err("create a memory stream", e))?;
            let encoder = self
                .factory
                .CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())
                .map_err(|e| sys::os_err("create the JPEG encoder", e))?;
            encoder
                .Initialize(&stream, WICBitmapEncoderNoCache)
                .map_err(|e| sys::os_err("start the JPEG encoder", e))?;
            let mut frame: Option<IWICBitmapFrameEncode> = None;
            let mut options: Option<IPropertyBag2> = None;
            encoder
                .CreateNewFrame(&mut frame, &mut options)
                .map_err(|e| sys::os_err("create the JPEG frame", e))?;
            let frame = frame.ok_or_else(|| Error::Os("the encoder gave no frame".to_string()))?;

            if let Some(options) = &options {
                let mut name = sys::wide("ImageQuality");
                let property = PROPBAG2 {
                    pstrName: PWSTR(name.as_mut_ptr()),
                    ..Default::default()
                };
                let mut value = VARIANT::default();
                {
                    let inner = &mut *value.Anonymous.Anonymous;
                    inner.vt = VT_R4;
                    inner.Anonymous.fltVal = quality.clamp(1, 100) as f32 / 100.0;
                }
                // A refused quality setting only means the encoder's default is used.
                let _ = options.Write(1, &property, &value);
            }
            frame
                .Initialize(options.as_ref())
                .map_err(|e| sys::os_err("start the JPEG frame", e))?;
            frame
                .SetSize(width, height)
                .map_err(|e| sys::os_err("set the image size", e))?;
            let mut format: GUID = GUID_WICPixelFormat24bppBGR;
            frame
                .SetPixelFormat(&mut format)
                .map_err(|e| sys::os_err("set the pixel format", e))?;
            if format != GUID_WICPixelFormat24bppBGR {
                return Err(Error::Os(
                    "the JPEG encoder refused 24-bit BGR pixels".to_string(),
                ));
            }
            let stride = width * 3;
            if bgr.len() < (stride as usize) * (height as usize) {
                return Err(Error::Os("the captured image is incomplete".to_string()));
            }
            frame
                .WritePixels(height, stride, bgr)
                .map_err(|e| sys::os_err("write the pixels", e))?;
            frame
                .Commit()
                .map_err(|e| sys::os_err("finish the JPEG frame", e))?;
            encoder
                .Commit()
                .map_err(|e| sys::os_err("finish the JPEG", e))?;
            read_all(&stream)
        }
    }
}

/// Everything written to a stream, from its start.
unsafe fn read_all(stream: &IStream) -> Result<Vec<u8>> {
    // SAFETY: the buffer is exactly as long as the byte counts passed with it.
    unsafe {
        let mut stat = STATSTG::default();
        stream
            .Stat(&mut stat, STATFLAG_NONAME)
            .map_err(|e| sys::os_err("stream size", e))?;
        stream
            .Seek(0, STREAM_SEEK_SET, None)
            .map_err(|e| sys::os_err("rewind the stream", e))?;
        let total = stat.cbSize as usize;
        let mut out = vec![0u8; total];
        let mut done = 0usize;
        while done < total {
            let want = (total - done).min(1 << 30) as u32;
            let mut got = 0u32;
            let hr = stream.Read(
                out.as_mut_ptr().add(done) as *mut core::ffi::c_void,
                want,
                Some(&mut got),
            );
            if hr.is_err() || got == 0 {
                break;
            }
            done += got as usize;
        }
        out.truncate(done);
        if out.is_empty() {
            return Err(Error::Os("the JPEG encoder produced nothing".to_string()));
        }
        Ok(out)
    }
}

/// Releases the GDI objects of one capture in the right order.
struct GdiCapture {
    screen: HDC,
    memory: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
}

impl Drop for GdiCapture {
    fn drop(&mut self) {
        // SAFETY: each handle was created in `grab` and is released exactly once; the bitmap
        // is deselected before it is deleted.
        unsafe {
            if !self.memory.is_invalid() {
                if !self.previous.is_invalid() {
                    SelectObject(self.memory, self.previous);
                }
                let _ = DeleteDC(self.memory);
            }
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            }
            if !self.screen.is_invalid() {
                ReleaseDC(None, self.screen);
            }
        }
    }
}

/// Copy `region` of the desktop into a `width` x `height` image and return it as tightly
/// packed 24-bit BGR rows, top row first.
fn grab(region: Rect, width: u32, height: u32) -> Result<Vec<u8>> {
    // SAFETY: GDI calls on handles owned by `capture`, which releases them when it goes out of
    // scope. The DIB's pixel memory belongs to the bitmap and is only read before that.
    unsafe {
        let mut capture = GdiCapture {
            screen: GetDC(None),
            memory: HDC::default(),
            bitmap: HBITMAP::default(),
            previous: HGDIOBJ::default(),
        };
        if capture.screen.is_invalid() {
            return Err(Error::Os("no screen device context".to_string()));
        }
        capture.memory = CreateCompatibleDC(Some(capture.screen));
        if capture.memory.is_invalid() {
            return Err(Error::Os("no memory device context".to_string()));
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                // Negative height: rows run top to bottom.
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                // BI_RGB
                biCompression: 0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        capture.bitmap = CreateDIBSection(
            Some(capture.memory),
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        )
        .map_err(|e| sys::os_err("create the capture bitmap", e))?;
        if capture.bitmap.is_invalid() || bits.is_null() {
            return Err(Error::Os("no capture bitmap".to_string()));
        }
        capture.previous = SelectObject(capture.memory, HGDIOBJ(capture.bitmap.0));

        // CAPTUREBLT includes layered windows; windows excluded from capture stay excluded.
        let rop = SRCCOPY | CAPTUREBLT;
        if width as i32 == region.w && height as i32 == region.h {
            BitBlt(
                capture.memory,
                0,
                0,
                region.w,
                region.h,
                Some(capture.screen),
                region.x,
                region.y,
                rop,
            )
            .map_err(|e| sys::os_err("copy the screen", e))?;
        } else {
            // HALFTONE averages source pixels, which keeps small text readable when scaling.
            SetStretchBltMode(capture.memory, HALFTONE);
            let _ = SetBrushOrgEx(capture.memory, 0, 0, None);
            let ok = StretchBlt(
                capture.memory,
                0,
                0,
                width as i32,
                height as i32,
                Some(capture.screen),
                region.x,
                region.y,
                region.w,
                region.h,
                rop,
            );
            if !ok.as_bool() {
                return Err(Error::Os("could not copy the screen".to_string()));
            }
        }
        let _ = GdiFlush();
        let len = width as usize * height as usize * 4;
        let pixels = std::slice::from_raw_parts(bits as *const u8, len);
        Ok(bgrx_to_bgr(pixels, width, height))
    }
}
