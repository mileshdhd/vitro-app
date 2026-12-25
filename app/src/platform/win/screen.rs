//! The screen: Desktop Duplication (GDI when that is not available), the
//! monitors and the pointer.
use super::desktop::{self, Follow};
use super::misc::Lit;
use super::win_err;
use std::io;
use std::mem::size_of;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use vitro_core::msg::{MonitorInfo, MAX_CURSOR, MAX_MONITORS};
use vitro_core::session::{CursorImage, Frame, Pointer, ScreenSource};
use windows::core::Interface;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// The monitor that is shown and takes the mouse: left, top, width, height
/// in the coordinates of the whole desktop. For the thread that moves the
/// pointer.
static VIEW: Mutex<(i32, i32, i32, i32)> = Mutex::new((0, 0, 0, 0));

pub fn view() -> (i32, i32, i32, i32) {
    *VIEW.lock().unwrap()
}

fn set_view(r: &RECT) {
    *VIEW.lock().unwrap() = (r.left, r.top, r.right - r.left, r.bottom - r.top);
}

// ───────────────────────────── monitors ─────────────────────────────

#[derive(Clone, Copy, PartialEq)]
struct Mon {
    rect: RECT,
    primary: bool,
}

/// The monitors that make up the desktop: the main one first, the others
/// from left to right.
fn list_monitors() -> Vec<Mon> {
    unsafe extern "system" fn each(mon: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = &mut *(data.0 as *mut Vec<Mon>);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(mon, &mut info).as_bool() && info.rcMonitor.right > info.rcMonitor.left && info.rcMonitor.bottom > info.rcMonitor.top {
            list.push(Mon { rect: info.rcMonitor, primary: info.dwFlags & MONITORINFOF_PRIMARY != 0 });
        }
        BOOL(1)
    }
    let mut list: Vec<Mon> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(HDC::default(), None, Some(each), LPARAM(&mut list as *mut Vec<Mon> as isize));
        if list.is_empty() {
            let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            if w > 0 && h > 0 {
                list.push(Mon { rect: RECT { left: 0, top: 0, right: w, bottom: h }, primary: true });
            }
        }
    }
    list.sort_by_key(|m| (!m.primary, m.rect.left, m.rect.top));
    list.truncate(MAX_MONITORS);
    list
}

// ───────────────────────── Desktop Duplication ─────────────────────────

struct Dxgi {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    first: bool,
}

// The objects are created and used by one session thread at a time.
unsafe impl Send for Dxgi {}

enum Grab {
    Frame(usize, usize),
    Nothing,
}

impl Dxgi {
    /// Opens the monitor that covers `rect`, on whichever graphics adapter
    /// drives it.
    fn new(rect: &RECT) -> windows::core::Result<Dxgi> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let middle = POINT { x: (rect.left + rect.right) / 2, y: (rect.top + rect.bottom) / 2 };
            let mut exact: Option<(IDXGIAdapter1, IDXGIOutput)> = None;
            let mut around: Option<(IDXGIAdapter1, IDXGIOutput)> = None;
            let mut a = 0;
            'adapters: while let Ok(adapter) = factory.EnumAdapters1(a) {
                a += 1;
                let mut o = 0;
                while let Ok(output) = adapter.EnumOutputs(o) {
                    o += 1;
                    let Ok(desc) = output.GetDesc() else { continue };
                    if !desc.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let c = desc.DesktopCoordinates;
                    if c == *rect {
                        exact = Some((adapter.clone(), output));
                        break 'adapters;
                    }
                    if around.is_none() && middle.x >= c.left && middle.x < c.right && middle.y >= c.top && middle.y < c.bottom {
                        around = Some((adapter.clone(), output));
                    }
                }
            }
            let (adapter, output) = exact.or(around).ok_or_else(|| windows::core::Error::new(E_FAIL, "no such monitor"))?;
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device = device.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            let context = context.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            let output1: IDXGIOutput1 = output.cast()?;
            let dup = output1.DuplicateOutput(&device)?;
            // A turned monitor arrives unturned here; GDI shows it the right way up.
            let turn = dup.GetDesc().Rotation;
            if turn != DXGI_MODE_ROTATION_IDENTITY && turn != DXGI_MODE_ROTATION_UNSPECIFIED {
                return Err(windows::core::Error::new(E_NOTIMPL, "the monitor is rotated"));
            }
            Ok(Dxgi { device, context, dup, staging: None, first: true })
        }
    }

    /// Takes the next picture, waiting up to `wait` for the screen to change.
    fn grab(&mut self, buf: &mut Vec<u8>, wait: Duration) -> windows::core::Result<Grab> {
        let until = Instant::now() + wait;
        loop {
            let left = until.saturating_duration_since(Instant::now()).as_millis() as u32;
            unsafe {
                let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut resource: Option<IDXGIResource> = None;
                match self.dup.AcquireNextFrame(left, &mut info, &mut resource) {
                    Ok(()) => {}
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Grab::Nothing),
                    Err(e) => return Err(e),
                }
                let result = self.copy(&info, resource, buf);
                let _ = self.dup.ReleaseFrame();
                match result {
                    // Only the pointer moved: the wait for a picture goes on.
                    Ok(Grab::Nothing) if Instant::now() < until => {}
                    other => return other,
                }
            }
        }
    }

    unsafe fn copy(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO, resource: Option<IDXGIResource>, buf: &mut Vec<u8>) -> windows::core::Result<Grab> {
        // A zero present time means only the pointer moved: no new picture.
        if info.LastPresentTime == 0 && !self.first {
            return Ok(Grab::Nothing);
        }
        let texture: ID3D11Texture2D = resource.ok_or_else(|| windows::core::Error::from(E_FAIL))?.cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        let fits = matches!(&self.staging, Some((_, w, h)) if *w == desc.Width && *h == desc.Height);
        if !fits {
            let mut sdesc = desc;
            sdesc.Usage = D3D11_USAGE_STAGING;
            sdesc.BindFlags = 0;
            sdesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            sdesc.MiscFlags = 0;
            sdesc.MipLevels = 1;
            sdesc.ArraySize = 1;
            sdesc.SampleDesc.Count = 1;
            sdesc.SampleDesc.Quality = 0;
            let mut staging = None;
            self.device.CreateTexture2D(&sdesc, None, Some(&mut staging))?;
            let staging = staging.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            self.staging = Some((staging, desc.Width, desc.Height));
        }
        let staging = &self.staging.as_ref().unwrap().0;
        self.context.CopyResource(staging, &texture);
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
        let (w, h) = (desc.Width as usize, desc.Height as usize);
        let pitch = map.RowPitch as usize;
        let src = map.pData as *const u8;
        if src.is_null() || pitch < w * 4 {
            self.context.Unmap(staging, 0);
            return Err(windows::core::Error::from(E_FAIL));
        }
        buf.resize(w * h * 4, 0);
        for y in 0..h {
            std::ptr::copy_nonoverlapping(src.add(y * pitch), buf.as_mut_ptr().add(y * w * 4), w * 4);
        }
        self.context.Unmap(staging, 0);
        self.first = false;
        Ok(Grab::Frame(w, h))
    }
}

// ─────────────────────────────── GDI ───────────────────────────────

struct Gdi {
    screen: HDC,
    mem: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

unsafe impl Send for Gdi {}

impl Gdi {
    fn new(rect: &RECT) -> io::Result<Gdi> {
        unsafe {
            let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
            if w <= 0 || h <= 0 {
                return Err(io::Error::other("no screen"));
            }
            let screen = GetDC(HWND::default());
            if screen.is_invalid() {
                return Err(io::Error::other("no screen device context"));
            }
            let mem = CreateCompatibleDC(screen);
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = w;
            info.bmiHeader.biHeight = -h; // top-down rows
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB.0;
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(mem, &info, DIB_RGB_COLORS, &mut bits, HANDLE::default(), 0) {
                Ok(b) if !bits.is_null() => b,
                _ => {
                    let _ = DeleteDC(mem);
                    ReleaseDC(HWND::default(), screen);
                    return Err(io::Error::other("cannot create a screen bitmap"));
                }
            };
            let old = SelectObject(mem, bitmap);
            Ok(Gdi { screen, mem, bitmap, old, bits: bits as *mut u8, x: rect.left, y: rect.top, w, h })
        }
    }

    fn grab(&mut self, buf: &mut Vec<u8>) -> io::Result<(usize, usize)> {
        unsafe {
            BitBlt(self.mem, 0, 0, self.w, self.h, self.screen, self.x, self.y, SRCCOPY | CAPTUREBLT).map_err(win_err)?;
            let n = self.w as usize * self.h as usize * 4;
            buf.resize(n, 0);
            std::ptr::copy_nonoverlapping(self.bits, buf.as_mut_ptr(), n);
            Ok((self.w as usize, self.h as usize))
        }
    }
}

impl Drop for Gdi {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem, self.old);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem);
            ReleaseDC(HWND::default(), self.screen);
        }
    }
}

// ───────────────────────────── the pointer ─────────────────────────────

/// The pixels of a bitmap, top row first, as 0xAARRGGBB.
unsafe fn bitmap_bits(dc: HDC, bitmap: HBITMAP, w: i32, h: i32) -> Option<Vec<u32>> {
    let mut info = BITMAPINFO::default();
    info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = w;
    info.bmiHeader.biHeight = -h;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB.0;
    let mut bits = vec![0u32; w as usize * h as usize];
    let got = GetDIBits(dc, bitmap, 0, h as u32, Some(bits.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
    (got == h).then_some(bits)
}

/// The picture of a pointer as the other computer can draw it.
unsafe fn cursor_image(cursor: HICON) -> Option<CursorImage> {
    let mut info = ICONINFO::default();
    GetIconInfo(cursor, &mut info).ok()?;
    let image = read_cursor(&info);
    // The bitmaps are copies made for this call.
    if !info.hbmMask.is_invalid() {
        let _ = DeleteObject(info.hbmMask);
    }
    if !info.hbmColor.is_invalid() {
        let _ = DeleteObject(info.hbmColor);
    }
    image
}

unsafe fn read_cursor(info: &ICONINFO) -> Option<CursorImage> {
    let mut bm = BITMAP::default();
    if info.hbmMask.is_invalid() || GetObjectW(info.hbmMask, size_of::<BITMAP>() as i32, Some(&mut bm as *mut BITMAP as *mut _)) == 0 {
        return None;
    }
    // A pointer without colours keeps two masks in one bitmap, one above the other.
    let coloured = !info.hbmColor.is_invalid();
    let (w, mask_h) = (bm.bmWidth, bm.bmHeight);
    let h = if coloured { mask_h } else { mask_h / 2 };
    if w <= 0 || h <= 0 || w as usize > MAX_CURSOR || h as usize > MAX_CURSOR {
        return None;
    }
    let dc = GetDC(HWND::default());
    let mask = bitmap_bits(dc, info.hbmMask, w, mask_h);
    let colours = if coloured { bitmap_bits(dc, info.hbmColor, w, h) } else { None };
    ReleaseDC(HWND::default(), dc);
    let mask = mask?;
    if coloured && colours.is_none() {
        return None;
    }
    let n = w as usize * h as usize;
    let set = |v: u32| v & 0x00FF_FFFF != 0;
    let mut rgba = vec![0u8; n * 4];
    // Pixels that turn whatever is under them inside out, as the text
    // pointer does. They cannot be sent as a picture: they become black
    // with a white edge, which shows on any background.
    let mut inverting = vec![false; n];
    let has_alpha = colours.as_ref().is_some_and(|c| c.iter().any(|p| p >> 24 != 0));
    for i in 0..n {
        let (r, g, b, a) = match &colours {
            Some(c) => {
                let (r, g, b) = ((c[i] >> 16) as u8, (c[i] >> 8) as u8, c[i] as u8);
                if has_alpha {
                    (r, g, b, (c[i] >> 24) as u8)
                } else if !set(mask[i]) {
                    (r, g, b, 255)
                } else if set(c[i]) {
                    inverting[i] = true;
                    (0, 0, 0, 255)
                } else {
                    (0, 0, 0, 0)
                }
            }
            None => match (set(mask[i]), set(mask[n + i])) {
                (false, false) => (0, 0, 0, 255),
                (false, true) => (255, 255, 255, 255),
                (true, false) => (0, 0, 0, 0),
                (true, true) => {
                    inverting[i] = true;
                    (0, 0, 0, 255)
                }
            },
        };
        rgba[i * 4..i * 4 + 4].copy_from_slice(&[r, g, b, a]);
    }
    if inverting.iter().any(|v| *v) {
        let (w, h) = (w as usize, h as usize);
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                if rgba[i * 4 + 3] != 0 {
                    continue;
                }
                let beside =
                    (x > 0 && inverting[i - 1]) || (x + 1 < w && inverting[i + 1]) || (y > 0 && inverting[i - w]) || (y + 1 < h && inverting[i + w]);
                if beside {
                    rgba[i * 4..i * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
                }
            }
        }
    }
    Some(CursorImage {
        width: w as u16,
        height: h as u16,
        hot_x: info.xHotspot.min(w as u32 - 1) as u16,
        hot_y: info.yHotspot.min(h as u32 - 1) as u16,
        rgba,
    })
}

// ───────────────────────────── the screen ─────────────────────────────

const FIRST_PAUSE: Duration = Duration::from_millis(500);
const LONGEST_PAUSE: Duration = Duration::from_secs(30);

pub struct WinScreen {
    agent: bool,
    follow: Follow,
    mons: Vec<Mon>,
    /// Which of them is shown.
    current: usize,
    /// The part of the desktop the tools below were made for.
    target: RECT,
    dxgi: Option<Dxgi>,
    gdi: Option<Gdi>,
    buf: Vec<u8>,
    size: (usize, usize),
    /// Windows shows the lock screen or a prompt on its own desktop, which a
    /// program started by the user cannot look at.
    away: bool,
    /// The last attempt to take a picture failed.
    failing: bool,
    look_at: Instant,
    /// Pause before Desktop Duplication is tried again; doubles with every failure.
    pause: Duration,
    retry_at: Instant,
    gdi_at: Instant,
    losses: u32,
    /// Why Desktop Duplication could not be had has been written down.
    explained: bool,
    cursor: Option<(u64, Option<CursorImage>)>,
    /// A viewer who only watches does not count as activity. Without this
    /// the computer would go to sleep in the middle of a session.
    _lit: Lit,
}

/// Nothing is opened here: the thread that takes the pictures does that, so
/// that it is the one that gets moved between desktops. The same thread has
/// to call this, because the request to stay awake is tied to it.
pub fn open(agent: bool) -> io::Result<Box<dyn ScreenSource>> {
    let mons = list_monitors();
    let target = mons.first().map(|m| m.rect).ok_or_else(|| io::Error::other("no screen"))?;
    set_view(&target);
    let mut lit = Lit::default();
    lit.set(true);
    let now = Instant::now();
    Ok(Box::new(WinScreen {
        agent,
        follow: Follow::new(agent),
        mons,
        current: 0,
        target,
        dxgi: None,
        gdi: None,
        buf: Vec::new(),
        size: (0, 0),
        away: false,
        failing: false,
        look_at: now,
        pause: FIRST_PAUSE,
        retry_at: now,
        gdi_at: now,
        losses: 0,
        explained: false,
        cursor: None,
        _lit: lit,
    }))
}

impl WinScreen {
    /// Checks which desktop is on the screen and, for the helper of the
    /// service, goes after it.
    fn look(&mut self, now: Instant) {
        self.look_at = now + Duration::from_millis(250);
        let was_away = self.away;
        let mut back = false;
        if self.agent {
            let (dxgi, gdi) = (&mut self.dxgi, &mut self.gdi);
            back = self.follow.follow(true, || {
                // What was made for the old desktop does not work on the new one.
                *dxgi = None;
                *gdi = None;
            });
            self.away = self.follow.lost();
        } else {
            self.away = !desktop::at_the_user_desktop();
        }
        if self.away != was_away {
            if self.away {
                crate::log("the screen is taken by the lock screen or a system prompt".into());
            } else {
                crate::log("the screen is back".into());
                back = true;
            }
        }
        if back {
            // Desktop Duplication can be had again right away.
            self.pause = FIRST_PAUSE;
            self.retry_at = now;
        }
        if self.dxgi.is_none() {
            self.refresh_monitors();
        }
    }

    fn put_off(&mut self, now: Instant) {
        self.retry_at = now + self.pause;
        self.pause = (self.pause * 2).min(LONGEST_PAUSE);
    }

    fn refresh_monitors(&mut self) {
        let list = list_monitors();
        if list.is_empty() || list == self.mons {
            return;
        }
        // The monitor that was shown stays shown if it is still there.
        let shown = self.mons.get(self.current).map(|m| m.rect);
        self.mons = list;
        self.current = shown.and_then(|r| self.mons.iter().position(|m| m.rect == r)).unwrap_or(0);
        self.retarget();
    }

    /// Points the tools at the monitor that is to be shown.
    fn retarget(&mut self) {
        let Some(rect) = self.mons.get(self.current).map(|m| m.rect) else { return };
        set_view(&rect);
        if rect != self.target {
            self.target = rect;
            self.dxgi = None;
            self.gdi = None;
            self.pause = FIRST_PAUSE;
            self.retry_at = Instant::now();
        }
    }

    /// Puts a new picture into `buf`; false when there is none right now.
    fn fill(&mut self, wait: Duration) -> bool {
        let now = Instant::now();
        if now >= self.look_at {
            self.look(now);
        }
        if let Some(d) = &mut self.dxgi {
            match d.grab(&mut self.buf, wait) {
                Ok(Grab::Frame(w, h)) => {
                    self.size = (w, h);
                    self.pause = FIRST_PAUSE;
                    self.failing = false;
                    return true;
                }
                Ok(Grab::Nothing) => return false,
                Err(e) => {
                    // Lost on a resolution change, a full-screen switch, the
                    // lock screen or a system prompt. GDI fills the gap while
                    // the desktop is in view.
                    self.losses += 1;
                    if self.losses <= 5 {
                        crate::log(format!("Desktop Duplication was lost ({e})"));
                    }
                    self.dxgi = None;
                    self.pause = FIRST_PAUSE;
                    self.put_off(now);
                    self.look(now);
                }
            }
        }
        if self.dxgi.is_none() && now >= self.retry_at && !self.away {
            match Dxgi::new(&self.target) {
                Ok(d) => {
                    self.dxgi = Some(d);
                    self.gdi = None;
                    return false;
                }
                Err(e) => {
                    if !self.explained {
                        self.explained = true;
                        crate::log(format!("Desktop Duplication is not available ({e}); using GDI"));
                    }
                    self.put_off(now);
                }
            }
        }
        // GDI is slower: no more than about 20 pictures a second.
        if self.away || now < self.gdi_at {
            return false;
        }
        self.gdi_at = now + Duration::from_millis(50);
        if self.gdi.is_none() {
            self.gdi = Gdi::new(&self.target).ok();
        }
        let grabbed = match &mut self.gdi {
            Some(g) => g.grab(&mut self.buf).ok(),
            None => None,
        };
        match grabbed {
            Some((w, h)) => {
                self.size = (w, h);
                self.failing = false;
                true
            }
            None => {
                self.gdi = None;
                self.failing = true;
                false
            }
        }
    }
}

impl ScreenSource for WinScreen {
    fn capture(&mut self, wait: Duration) -> io::Result<Option<Frame<'_>>> {
        if !self.fill(wait) {
            return Ok(None);
        }
        let (w, h) = self.size;
        Ok(Some(Frame { data: &self.buf[..w * h * 4], width: w, height: h }))
    }

    fn waits(&self) -> bool {
        self.dxgi.is_some()
    }

    fn hidden(&self) -> bool {
        self.dxgi.is_none() && (self.away || self.failing)
    }

    fn monitors(&mut self) -> Vec<MonitorInfo> {
        self.refresh_monitors();
        self.mons
            .iter()
            .map(|m| MonitorInfo { width: (m.rect.right - m.rect.left) as u32, height: (m.rect.bottom - m.rect.top) as u32, primary: m.primary })
            .collect()
    }

    fn monitor(&self) -> usize {
        self.current
    }

    fn select_monitor(&mut self, index: usize) {
        if index < self.mons.len() {
            self.current = index;
            self.retarget();
        }
    }

    fn pointer(&mut self) -> Option<Pointer> {
        let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        unsafe {
            GetCursorInfo(&mut info).ok()?;
        }
        let shape = if info.flags.0 & CURSOR_SHOWING.0 != 0 { info.hCursor.0 as usize as u64 } else { 0 };
        let r = self.target;
        let across = |v: i32, from: i32, len: i32| ((v - from).clamp(0, len - 1) as i64 * 65535 / (len.max(2) as i64 - 1)) as u16;
        Some(Pointer { shape, x: across(info.ptScreenPos.x, r.left, r.right - r.left), y: across(info.ptScreenPos.y, r.top, r.bottom - r.top) })
    }

    fn pointer_image(&mut self, shape: u64) -> Option<CursorImage> {
        if let Some((known, image)) = &self.cursor {
            if *known == shape {
                return image.clone();
            }
        }
        let image = unsafe { cursor_image(HICON(shape as usize as *mut _)) };
        self.cursor = Some((shape, image.clone()));
        image
    }
}

#[test]
fn the_computer_stays_awake_for_a_viewer() {
    use windows::Win32::System::Power::*;
    let on = ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED;
    // Each call tells what this thread had asked for before it.
    let source = open(false).expect("monitor");
    assert_eq!(unsafe { SetThreadExecutionState(on) }, on);
    drop(source);
    assert_eq!(unsafe { SetThreadExecutionState(ES_CONTINUOUS) }, ES_CONTINUOUS);
}

/// Verify native Windows capture locally. Do not save pixels or open any
/// connection; only report size and the backend selected by the platform.
#[test]
#[ignore = "requires an unlocked, interactive Windows desktop"]
fn a_native_frame_is_available() {
    let mut source = open(false).expect("monitor");
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(4) {
        if let Some(frame) = source.capture(Duration::from_millis(30)).unwrap() {
            assert!(frame.width > 0 && frame.height > 0);
            assert_eq!(frame.data.len(), frame.width * frame.height * 4);
            let size = (frame.width, frame.height);
            println!("Native frame {size:?}, DXGI = {}", source.waits());
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("no frame available, hidden = {}", source.hidden());
}
