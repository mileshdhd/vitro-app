//! Windows Graphics Capture bound to exactly one selected HWND. We never
//! capture a monitor, disable the capture border or include secondary windows.
use crate::native_window::Target;
use std::{
    io,
    mem::size_of,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};
use vitro_core::session::{Frame, ScreenSource};
use windows::{
    core::{factory, Interface},
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::{HMODULE, POINT, RECT},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP},
            Direct3D11::*,
            Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
            Dxgi::{Common::DXGI_FORMAT_B8G8R8A8_UNORM, IDXGIDevice, DXGI_ERROR_WAS_STILL_DRAWING},
            Gdi::ClientToScreen,
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
            RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED,
        },
        UI::{
            HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2},
            WindowsAndMessaging::GetWindowRect,
        },
    },
};

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
const BUFFERS: i32 = 2;
type Size = (usize, usize);

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "The selected window is no longer available")
}

fn scaled((w, h): Size) -> Size {
    if w <= 1920 && h <= 1200 {
        (w, h)
    } else if w * 1200 >= h * 1920 {
        (1920, ((h * 1920 + w / 2) / w).max(1))
    } else {
        (((w * 1200 + h / 2) / h).max(1), 1200)
    }
}

fn check_size(size: SizeInt32) -> io::Result<SizeInt32> {
    let (w, h) = (size.Width, size.Height);
    if w <= 0 || h <= 0 || w > 16384 || h > 16384 || i64::from(w) * i64::from(h) > 36_000_000 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Unsupported window dimensions"));
    }
    Ok(size)
}

// Query geometry in physical pixels on the capture thread. Some windows
// include an invisible resize margin, others match the DWM visible bounds.
// Never guess an offset or copy the whole frame when geometry is changing.
fn crop(window: &Target, size: SizeInt32) -> Option<D3D11_BOX> {
    let (w, h) = window.client_size()?;
    let hwnd = window.hwnd();
    let mut origin = POINT::default();
    let mut dwm = RECT::default();
    let mut outer = RECT::default();
    unsafe {
        if !ClientToScreen(hwnd, &mut origin).as_bool() {
            return None;
        }
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, (&mut dwm as *mut RECT).cast(), size_of::<RECT>() as u32);
        let _ = GetWindowRect(hwnd, &mut outer);
    }
    let r = [dwm, outer].into_iter().find(|r| r.right - r.left == size.Width && r.bottom - r.top == size.Height)?;
    let left = u32::try_from(origin.x - r.left).ok()?;
    let top = u32::try_from(origin.y - r.top).ok()?;
    let right = left.checked_add(u32::try_from(w).ok()?)?;
    let bottom = top.checked_add(u32::try_from(h).ok()?)?;
    (w > 0 && h > 0 && right <= size.Width as u32 && bottom <= size.Height as u32).then_some(D3D11_BOX {
        left,
        top,
        right,
        bottom,
        front: 0,
        back: 1,
    })
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

struct Capture {
    item: GraphicsCaptureItem,
    closed_event: windows::Foundation::EventRegistrationToken,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    interop: IDirect3DDevice,
    staging: Option<(Size, ID3D11Texture2D)>,
    stopped: Arc<AtomicBool>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.item.RemoveClosed(self.closed_event);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

impl Capture {
    fn start(window: &Target, stopped: Arc<AtomicBool>) -> io::Result<Self> {
        if !GraphicsCaptureSession::IsSupported()? {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "Windows Graphics Capture unavailable"));
        }
        let factory = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        if !window.valid() {
            return Err(closed());
        }
        let item: GraphicsCaptureItem = unsafe { factory.CreateForWindow(window.hwnd())? };
        let flag = stopped.clone();
        let closed_event = item.Closed(&TypedEventHandler::new(move |_, _| {
            flag.store(true, Ordering::Release);
            Ok(())
        }))?;
        let size = check_size(item.Size()?)?;
        let make = |driver| -> windows::core::Result<_> {
            let (mut device, mut context) = (None, None);
            unsafe {
                D3D11CreateDevice(
                    None,
                    driver,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )?;
            }
            Ok((device, context))
        };
        let (device, context) = make(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| make(D3D_DRIVER_TYPE_WARP))?;
        let device = device.ok_or_else(closed)?;
        let context = context.ok_or_else(closed)?;
        let interop: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)?.cast()? };
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&interop, FORMAT, BUFFERS, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        // Only Vitro's colored pointers belong in the stream. The visible
        // system capture indicator retains Windows' default behavior.
        // Older builds with capture support lack this optional property.
        let _ = session.SetIsCursorCaptureEnabled(false);
        if !window.valid() || stopped.load(Ordering::Acquire) {
            return Err(closed());
        }
        session.StartCapture()?;
        Ok(Self { item, closed_event, pool, session, size, device, context, interop, staging: None, stopped })
    }

    fn resize(&mut self, size: SizeInt32) -> io::Result<()> {
        self.size = check_size(size)?;
        self.staging = None;
        self.pool.Recreate(&self.interop, FORMAT, BUFFERS, self.size)?;
        Ok(())
    }

    fn next(&mut self, window: &Target, out: &mut Vec<u8>, reset: bool) -> io::Result<Update> {
        if !window.valid() || self.stopped.load(Ordering::Acquire) {
            return Err(closed());
        }
        if window.client_size().is_none() {
            return Ok(Update::Blank);
        }
        if reset {
            // During the restore animation the item can still report 0x0.
            // Flush the old pool at its known-good dimensions in that case.
            let current = self.item.Size()?;
            self.resize(if current.Width > 0 && current.Height > 0 { current } else { self.size })?;
        }
        // Pull at the room's cadence. Only the latest of the two buffered
        // frames is useful. A successful null WinRT result means no update.
        let mut latest: Option<Direct3D11CaptureFrame> = None;
        for _ in 0..BUFFERS {
            match self.pool.TryGetNextFrame() {
                Ok(frame) => {
                    if let Some(old) = latest.replace(frame) {
                        old.Close()?;
                    }
                }
                Err(e) if e.code().is_ok() => break,
                Err(e) => return Err(e.into()),
            }
        }
        let Some(frame) = latest else { return Ok(Update::Idle) };
        let content = frame.ContentSize()?;
        if content != self.size {
            frame.Close()?;
            drop(frame);
            if content.Width > 0 && content.Height > 0 {
                self.resize(content)?;
            }
            return Ok(Update::Blank);
        }
        let Some(area) = crop(window, content) else {
            frame.Close()?;
            return Ok(Update::Blank);
        };
        let result = self.copy(&frame, &area, out);
        frame.Close()?;
        let size = result?;
        if crop(window, content).as_ref() != Some(&area) {
            return Ok(Update::Blank);
        }
        Ok(Update::Pixels(size))
    }

    fn copy(&mut self, frame: &Direct3D11CaptureFrame, area: &D3D11_BOX, out: &mut Vec<u8>) -> io::Result<Size> {
        let (w, h) = ((area.right - area.left) as usize, (area.bottom - area.top) as usize);
        unsafe {
            let surface = frame.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?;
            let src: ID3D11Texture2D = surface.GetInterface()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            src.GetDesc(&mut desc);
            if desc.Width < area.right || desc.Height < area.bottom || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || desc.SampleDesc.Count != 1 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "Unexpected WGC texture"));
            }
            if self.staging.as_ref().is_none_or(|(size, _)| *size != (w, h)) {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w as u32,
                    Height: h as u32,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: desc.Format,
                    SampleDesc: desc.SampleDesc,
                    Usage: D3D11_USAGE_STAGING,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    ..Default::default()
                };
                let mut staging = None;
                self.device.CreateTexture2D(&desc, None, Some(&mut staging))?;
                self.staging = Some(((w, h), staging.ok_or_else(closed)?));
            }
            let dst = &self.staging.as_ref().unwrap().1;
            self.context.CopySubresourceRegion(dst, 0, 0, 0, 0, &src, 0, Some(area));
            self.context.Flush();
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            let until = Instant::now() + Duration::from_millis(250);
            loop {
                match self.context.Map(dst, 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32, Some(&mut map)) {
                    Ok(()) => break,
                    Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING && Instant::now() < until => thread::sleep(Duration::from_millis(1)),
                    Err(e) => return Err(e.into()),
                }
            }
            let result = pack(&map, (w, h), out);
            self.context.Unmap(dst, 0);
            result
        }
    }
}

// Safety: the texture remains mapped for the entire copy. Read exactly
// the client pixels, never the padding at the end of a D3D row.
unsafe fn pack(map: &D3D11_MAPPED_SUBRESOURCE, (w, h): Size, out: &mut Vec<u8>) -> io::Result<Size> {
    let pitch = map.RowPitch as usize;
    let src = map.pData.cast::<u8>();
    if src.is_null() || pitch < w * 4 || pitch > isize::MAX as usize / h {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Invalid WGC row pitch"));
    }
    let (ow, oh) = scaled((w, h));
    out.resize(ow * oh * 4, 0);
    let offsets: Vec<usize> = if ow == w { Vec::new() } else { (0..ow).map(|x| (2 * x + 1) * w / (2 * ow)).collect() };
    for (y, row) in out.chunks_exact_mut(ow * 4).enumerate() {
        let y = (2 * y + 1) * h / (2 * oh);
        let line = std::slice::from_raw_parts(src.add(y * pitch), w * 4);
        if ow == w {
            row.copy_from_slice(line);
        } else {
            let input = line.as_chunks::<4>().0;
            for (dst, &x) in row.as_chunks_mut::<4>().0.iter_mut().zip(&offsets) {
                *dst = input[x];
            }
        }
    }
    Ok((ow, oh))
}

enum Update {
    Idle,
    Blank,
    Pixels(Size),
}

struct Source {
    window: Arc<Target>,
    stopped: Arc<AtomicBool>,
    request: mpsc::SyncSender<(Vec<u8>, bool)>,
    response: mpsc::Receiver<io::Result<(Vec<u8>, Update)>>,
    pending: Option<Instant>,
    waiting_for_pixels: Option<Instant>,
    last_poll: Option<Instant>,
    blank: bool,
    reset: bool,
    data: Vec<u8>,
    size: Size,
}

impl Drop for Source {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}

impl Source {
    fn frame(&self) -> Frame<'_> {
        Frame { data: &self.data, width: self.size.0, height: self.size.1 }
    }
    fn clear(&mut self) -> Option<Frame<'_>> {
        if self.blank {
            return None;
        }
        self.blank = true;
        self.data.resize(self.size.0 * self.size.1 * 4, 0);
        for px in self.data.as_chunks_mut::<4>().0 {
            *px = [0, 0, 0, 255];
        }
        Some(self.frame())
    }
}

impl ScreenSource for Source {
    fn capture(&mut self, wait: Duration) -> io::Result<Option<Frame<'_>>> {
        if !self.window.valid() || self.stopped.load(Ordering::Acquire) {
            return Err(closed());
        }
        // Target::client_size also checks for minimization, visibility and
        // DWM cloaking. Reject any readback queued before going off screen.
        if self.window.client_size().is_none() {
            self.reset = true;
            self.waiting_for_pixels = None;
            return Ok(self.clear());
        }
        let now = Instant::now();
        if self.last_poll.replace(now).is_some_and(|last| now.duration_since(last) > Duration::from_secs(1)) {
            // The room itself was hidden. Discard stale pool contents.
            self.reset = true;
            self.waiting_for_pixels = None;
        }
        if self.waiting_for_pixels.is_some_and(|start| now.duration_since(start) > Duration::from_secs(10)) {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "No matching client frame from Windows Graphics Capture"));
        }
        if self.reset || self.blank || self.data.is_empty() && self.pending.is_none() {
            self.waiting_for_pixels.get_or_insert(now);
        }
        if self.pending.is_none() {
            self.request.try_send((std::mem::take(&mut self.data), std::mem::take(&mut self.reset))).map_err(|_| closed())?;
            self.pending = Some(Instant::now());
        }
        let (data, update) = match self.response.recv_timeout(wait.min(Duration::from_millis(50))) {
            Ok(v) => v?,
            Err(mpsc::RecvTimeoutError::Timeout) if self.pending.unwrap().elapsed() < Duration::from_secs(4) => return Ok(None),
            Err(_) => return Err(closed()),
        };
        self.pending = None;
        self.data = data;
        if !self.window.valid() || self.stopped.load(Ordering::Acquire) {
            return Err(closed());
        }
        if self.reset || self.window.client_size().is_none() {
            self.reset = true;
            return Ok(self.clear());
        }
        match update {
            Update::Idle => Ok(None),
            Update::Blank => Ok(self.clear()),
            Update::Pixels(size) => {
                self.size = size;
                self.blank = false;
                self.waiting_for_pixels = None;
                Ok(Some(self.frame()))
            }
        }
    }
}

// A single outstanding request bounds memory and prevents an idle room
// from doing GPU readbacks. All WinRT and D3D objects live on one MTA
// thread, even when callers move or drop the ScreenSource on another one.
pub(crate) fn open(window: Arc<Target>) -> io::Result<Box<dyn ScreenSource>> {
    if !window.valid() {
        return Err(closed());
    }
    // windows-rs caches agile WinRT factories for the life of the
    // process. Retain one matching process-wide MTA reference. Otherwise
    // closing the last capture can tear down the apartment before the next
    // room reuses those factories. Worker threads still pair their own
    // RoInitialize and RoUninitialize calls.
    static MTA: std::sync::OnceLock<Result<usize, windows::core::HRESULT>> = std::sync::OnceLock::new();
    if let Err(hr) =
        MTA.get_or_init(|| unsafe { windows::Win32::System::Com::CoIncrementMTAUsage().map(|cookie| cookie.0 as usize).map_err(|e| e.code()) })
    {
        return Err(io::Error::other(format!("Cannot initialize the capture apartment: {hr:?}")));
    }
    let (request, rx) = mpsc::sync_channel::<(Vec<u8>, bool)>(1);
    let (tx, response) = mpsc::sync_channel(1);
    let (ready, started) = mpsc::sync_channel(1);
    let stopped = Arc::new(AtomicBool::new(false));
    let source = Source {
        window: window.clone(),
        stopped: stopped.clone(),
        request,
        response,
        pending: None,
        waiting_for_pixels: None,
        last_poll: None,
        blank: false,
        reset: false,
        data: Vec::new(),
        size: (640, 360),
    };
    thread::Builder::new().name("Vitro WGC".into()).spawn(move || {
        let result = (|| -> io::Result<()> {
            unsafe {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                RoInitialize(RO_INIT_MULTITHREADED)?;
            }
            let _apartment = Apartment;
            let mut capture = Capture::start(&window, stopped.clone())?;
            ready.send(Ok(())).map_err(|_| closed())?;
            while let Ok((mut data, reset)) = rx.recv() {
                let result = capture.next(&window, &mut data, reset);
                let failed = result.is_err();
                if tx.try_send(result.map(|update| (data, update))).is_err() || failed {
                    break;
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            let _ = ready.try_send(Err(e));
        }
    })?;
    started.recv_timeout(Duration::from_secs(10)).map_err(|_| closed())??;
    Ok(Box::new(source))
}

#[test]
fn client_pixels_skip_row_padding_and_keep_aspect_ratio() {
    assert_eq!(scaled((3840, 2160)), (1920, 1080));
    assert_eq!(scaled((1440, 2560)), (675, 1200));
    assert_eq!(scaled((2880, 1800)), (1920, 1200));
    let mut data = [1u8, 2, 3, 4, 5, 6, 7, 8, 255, 255, 255, 255, 9, 10, 11, 12, 13, 14, 15, 16, 255, 255, 255, 255];
    let mut mapped = D3D11_MAPPED_SUBRESOURCE { pData: data.as_mut_ptr().cast(), RowPitch: 12, DepthPitch: 24 };
    let mut out = Vec::new();
    // No window or device is opened. The buffer above provides two padded rows.
    assert_eq!(unsafe { pack(&mapped, (2, 2), &mut out) }.unwrap(), (2, 2));
    assert_eq!(out, (1..=16u8).collect::<Vec<_>>());
    mapped.RowPitch = 7;
    assert!(unsafe { pack(&mapped, (2, 2), &mut out) }.is_err());
}
