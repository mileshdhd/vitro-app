//! The sign on the screen: a small strip that stays above every window while
//! someone is connected to this computer or asks to be. It does not depend
//! on the main window, which may be minimized or closed. It can be dragged
//! out of the way but not off the screen, and it does not close.
use crate::platform::{Sign, SignAct};
use std::cell::RefCell;
use std::mem::size_of;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

/// A sign that has only just appeared does not take clicks yet: a click
/// meant for whatever was under it must not answer a question nobody read.
const GRACE: Duration = Duration::from_millis(700);

struct SignState {
    content: Box<dyn Fn() -> Option<Sign>>,
    act: Box<dyn Fn(SignAct)>,
    shown: Option<Sign>,
    /// When the buttons that are shown now appeared.
    since: Instant,
    /// The buttons take clicks.
    live: bool,
    /// Places of the buttons inside the window, in the order of `shown.buttons`.
    buttons: Vec<RECT>,
    text: RECT,
    font: HFONT,
    scale: f32,
    /// The button the mouse went down on.
    pressed: Option<usize>,
    /// Where inside the window the mouse took hold of it.
    drag: Option<POINT>,
    /// The person put the sign somewhere: leave it there.
    moved: bool,
}

thread_local! {
    static SIGN: RefCell<Option<SignState>> = const { RefCell::new(None) };
}

/// Text for the calls that take its length along.
fn units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

fn px(scale: f32, v: f32) -> i32 {
    (v * scale).round() as i32
}

fn lparam_point(lp: LPARAM) -> POINT {
    POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 }
}

fn inside(r: &RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

/// What the buttons of a sign do, without their words.
fn acts(sign: &Option<Sign>) -> Vec<SignAct> {
    sign.as_ref().map(|s| s.buttons.iter().map(|b| b.1).collect()).unwrap_or_default()
}

/// Where a new sign appears: at the top of the main screen, in the middle.
unsafe fn home_place(width: i32, scale: f32) -> (i32, i32) {
    ((GetSystemMetrics(SM_CXSCREEN) - width) / 2, px(scale, 10.0))
}

/// What `sign_refresh` decided, to be carried out once the state is no
/// longer borrowed: these calls send messages back to the window.
enum Change {
    Nothing,
    KeepOnTop { repaint: bool, home: Option<(i32, i32)> },
    Hide,
    Show { size: (i32, i32), place: Option<(i32, i32)>, radius: i32 },
}

unsafe fn sign_measure(hwnd: HWND, st: &mut SignState, sign: &Sign) -> (i32, i32) {
    let s = st.scale;
    let hdc = GetDC(hwnd);
    let old = SelectObject(hdc, st.font);
    let width = |text: &str| {
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(hdc, &units(text), &mut size);
        size.cx
    };
    let widths: Vec<i32> = sign.buttons.iter().map(|(label, _)| width(label) + px(s, 28.0)).collect();
    // A device that showed its code gets two lines: the code to compare and
    // what the answers mean stay visible together, for as far as the screen
    // is wide enough for them and the buttons.
    let two = sign.text.contains('\n');
    let h = px(s, if two { 58.0 } else { 40.0 });
    let most = if two {
        let buttons: i32 = widths.iter().map(|w| w + px(s, 6.0)).sum();
        (GetSystemMetrics(SM_CXSCREEN) - buttons - px(s, 34.0 + 16.0 + 16.0)).max(px(s, 240.0))
    } else {
        px(s, 520.0)
    };
    let text_w = sign.text.lines().map(width).max().unwrap_or(0).min(most);
    let mut x = px(s, 34.0);
    st.text = RECT { left: x, top: 0, right: x + text_w, bottom: h };
    x += text_w + px(s, 16.0);
    st.buttons.clear();
    let button_y = (h - px(s, 28.0)) / 2;
    for w in widths {
        st.buttons.push(RECT { left: x, top: button_y, right: x + w, bottom: h - button_y });
        x += w + px(s, 6.0);
    }
    SelectObject(hdc, old);
    ReleaseDC(hwnd, hdc);
    (x, h)
}

unsafe fn sign_refresh(hwnd: HWND) {
    let change = SIGN.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else { return Change::Nothing };
        let Some(st) = guard.as_mut() else { return Change::Nothing };
        let now = (st.content)();
        if now == st.shown {
            if now.is_none() {
                return Change::Nothing;
            }
            let live = st.since.elapsed() >= GRACE;
            let repaint = live != st.live;
            st.live = live;
            // A sign that ended up where no monitor shows it comes back.
            let mut rc = RECT::default();
            let lost = st.drag.is_none() && GetWindowRect(hwnd, &mut rc).is_ok() && {
                let middle = POINT { x: (rc.left + rc.right) / 2, y: (rc.top + rc.bottom) / 2 };
                MonitorFromPoint(middle, MONITOR_DEFAULTTONULL).is_invalid()
            };
            if lost {
                st.moved = false;
            }
            return Change::KeepOnTop { repaint, home: lost.then(|| home_place(rc.right - rc.left, st.scale)) };
        }
        let change = match &now {
            None => {
                st.moved = false;
                st.drag = None;
                st.pressed = None;
                Change::Hide
            }
            Some(sign) => {
                let size = sign_measure(hwnd, st, sign);
                // A new sign appears at its usual place; one that only
                // changes its words stays where it was put.
                let place = if st.shown.is_some() && st.moved { None } else { Some(home_place(size.0, st.scale)) };
                Change::Show { size, place, radius: px(st.scale, 12.0) }
            }
        };
        // Other buttons than a moment ago: nothing counts as pressed, and
        // the new ones wait before they take a click.
        if acts(&now) != acts(&st.shown) {
            st.since = Instant::now();
            st.live = false;
            st.pressed = None;
        }
        st.shown = now;
        change
    });
    match change {
        Change::Nothing => {}
        Change::KeepOnTop { repaint, home } => {
            // Shown again as well, should something have hidden it.
            let (x, y, place) = match home {
                Some((x, y)) => (x, y, SET_WINDOW_POS_FLAGS(0)),
                None => (0, 0, SWP_NOMOVE),
            };
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, 0, 0, place | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            if repaint {
                let _ = InvalidateRect(hwnd, None, false);
            }
        }
        Change::Hide => {
            let _ = ReleaseCapture();
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        Change::Show { size, place, radius } => {
            let region = CreateRoundRectRgn(0, 0, size.0 + 1, size.1 + 1, radius * 2, radius * 2);
            // The system owns the region from here on.
            SetWindowRgn(hwnd, region, true);
            let (x, y, flags) = match place {
                Some((x, y)) => (x, y, SWP_NOACTIVATE | SWP_SHOWWINDOW),
                None => (0, 0, SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOMOVE),
            };
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, size.0, size.1, flags);
            let _ = InvalidateRect(hwnd, None, true);
        }
    }
}

unsafe fn sign_paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    SIGN.with(|cell| {
        let Ok(guard) = cell.try_borrow() else { return };
        let Some(st) = guard.as_ref() else { return };
        let Some(sign) = &st.shown else { return };
        let s = st.scale;
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);

        let fill = |r: &RECT, color: COLORREF, edge: COLORREF, radius: i32| {
            let brush = CreateSolidBrush(color);
            let pen = CreatePen(PS_SOLID, 1, edge);
            let (old_brush, old_pen) = (SelectObject(hdc, brush), SelectObject(hdc, pen));
            let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, radius * 2, radius * 2);
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(brush);
            let _ = DeleteObject(pen);
        };
        // The body: dark, with a lighter edge, whatever the theme.
        let back = CreateSolidBrush(rgb(22, 24, 30));
        FillRect(hdc, &rc, back);
        let _ = DeleteObject(back);
        fill(&rc, rgb(22, 24, 30), rgb(78, 84, 100), px(s, 12.0));

        // The light: amber while connected, blue while asking.
        let asking = sign.buttons.len() > 1;
        let light = if asking { rgb(108, 150, 255) } else { rgb(245, 166, 35) };
        let c = POINT { x: px(s, 20.0), y: rc.bottom / 2 };
        let r = px(s, 4.5);
        let brush = CreateSolidBrush(light);
        let pen = CreatePen(PS_SOLID, 1, light);
        let (old_brush, old_pen) = (SelectObject(hdc, brush), SelectObject(hdc, pen));
        let _ = Ellipse(hdc, c.x - r, c.y - r, c.x + r + 1, c.y + r + 1);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(brush);
        let _ = DeleteObject(pen);

        let old_font = SelectObject(hdc, st.font);
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, rgb(236, 238, 244));
        let line = |text: &str, mut rect: RECT| {
            DrawTextW(hdc, &mut units(text), &mut rect, DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_END_ELLIPSIS | DT_NOPREFIX);
        };
        if let Some((code, explanation)) = sign.text.split_once('\n') {
            let middle = (st.text.top + st.text.bottom) / 2;
            line(code, RECT { top: px(s, 6.0), bottom: middle, ..st.text });
            SetTextColor(hdc, rgb(196, 205, 222));
            line(explanation, RECT { top: middle, bottom: st.text.bottom - px(s, 6.0), ..st.text });
        } else {
            line(&sign.text, st.text);
        }

        // "Always" stands back where there is also a yes for this one time.
        let once = sign.buttons.iter().any(|(_, act)| matches!(act, SignAct::Allow(_)));
        for (i, (label, act)) in sign.buttons.iter().enumerate() {
            let Some(r) = st.buttons.get(i) else { break };
            let down = st.pressed == Some(i);
            let (body, edge, ink) = match act {
                // Buttons that do not take clicks yet look the part.
                _ if !st.live => (rgb(34, 36, 44), rgb(60, 64, 76), rgb(128, 132, 146)),
                SignAct::Decline(_) => (if down { rgb(58, 62, 74) } else { rgb(40, 43, 52) }, rgb(84, 90, 106), rgb(236, 238, 244)),
                SignAct::Trust(_) if once => (if down { rgb(44, 62, 104) } else { rgb(32, 46, 80) }, rgb(108, 150, 255), rgb(214, 226, 255)),
                SignAct::Allow(_) | SignAct::Trust(_) => {
                    (if down { rgb(214, 218, 230) } else { rgb(240, 242, 248) }, rgb(240, 242, 248), rgb(16, 18, 24))
                }
                SignAct::End => (if down { rgb(74, 34, 38) } else { rgb(56, 30, 34) }, rgb(120, 54, 60), rgb(255, 128, 128)),
            };
            fill(r, body, edge, px(s, 8.0));
            SetTextColor(hdc, ink);
            let mut label = units(label);
            let mut label_rc = *r;
            DrawTextW(hdc, &mut label, &mut label_rc, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX);
        }
        SelectObject(hdc, old_font);
    });
    let _ = EndPaint(hwnd, &ps);
}

/// Keeps the whole sign on the desktop when it is dragged.
unsafe fn on_the_desktop(hwnd: HWND, x: i32, y: i32) -> (i32, i32) {
    let mut rc = RECT::default();
    if GetWindowRect(hwnd, &mut rc).is_err() {
        return (x, y);
    }
    let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
    let (left, top) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
    let (right, bottom) = (left + GetSystemMetrics(SM_CXVIRTUALSCREEN), top + GetSystemMetrics(SM_CYVIRTUALSCREEN));
    (x.min(right - w).max(left), y.min(bottom - h).max(top))
}

/// The mouse on the sign: buttons are pressed, the rest of it is a handle to
/// drag the sign by.
unsafe fn sign_mouse(hwnd: HWND, msg: u32, lp: LPARAM) {
    let p = lparam_point(lp);
    let mut repaint = false;
    let mut capture = None;
    let mut move_to = None;
    let mut action = None;
    SIGN.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else { return };
        let Some(st) = guard.as_mut() else { return };
        let live = st.since.elapsed() >= GRACE;
        let hit = st.buttons.iter().position(|r| inside(r, p));
        match msg {
            WM_LBUTTONDOWN => {
                st.pressed = hit.filter(|_| live);
                st.drag = if hit.is_none() { Some(p) } else { None };
                capture = Some(true);
                repaint = st.pressed.is_some();
            }
            WM_MOUSEMOVE => {
                if let Some(grip) = st.drag {
                    let mut at = POINT::default();
                    if GetCursorPos(&mut at).is_ok() {
                        move_to = Some((at.x - grip.x, at.y - grip.y));
                        st.moved = true;
                    }
                }
            }
            _ => {
                // The button counts when the mouse is released on the one it pressed.
                if let Some(i) = st.pressed.take() {
                    repaint = true;
                    if hit == Some(i) && live {
                        action = st.shown.as_ref().and_then(|s| s.buttons.get(i)).map(|b| b.1);
                    }
                }
                st.drag = None;
                capture = Some(false);
            }
        }
    });
    match capture {
        Some(true) => {
            SetCapture(hwnd);
        }
        Some(false) => {
            let _ = ReleaseCapture();
        }
        None => {}
    }
    if let Some((x, y)) = move_to {
        let (x, y) = on_the_desktop(hwnd, x, y);
        let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
    if repaint {
        let _ = InvalidateRect(hwnd, None, false);
    }
    if let Some(act) = action {
        // Outside the borrow: the answer changes what the sign shows.
        SIGN.with(|cell| {
            if let Ok(guard) = cell.try_borrow() {
                if let Some(st) = guard.as_ref() {
                    (st.act)(act);
                }
            }
        });
        sign_refresh(hwnd);
    }
}

unsafe extern "system" fn sign_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // A panic must not cross into the system's code; the sign simply stops.
    let handled = std::panic::catch_unwind(|| match msg {
        WM_TIMER => {
            sign_refresh(hwnd);
            true
        }
        WM_PAINT => {
            sign_paint(hwnd);
            true
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEMOVE => {
            sign_mouse(hwnd, msg, lp);
            true
        }
        // Nothing closes the sign but the end of what it tells about.
        WM_CLOSE => true,
        _ => false,
    });
    match (handled, msg) {
        (Ok(true), _) => LRESULT(0),
        (_, WM_ERASEBKGND) => LRESULT(1),
        // A click on the sign must not take the keyboard away from the
        // program the person is working in.
        (_, WM_MOUSEACTIVATE) => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn sign_thread(content: Box<dyn Fn() -> Option<Sign>>, act: Box<dyn Fn(SignAct)>) -> windows::core::Result<()> {
    let instance = GetModuleHandleW(None)?;
    let class = w!("VitroSign");
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(sign_proc),
        hInstance: instance.into(),
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        lpszClassName: class,
        ..Default::default()
    };
    if RegisterClassExW(&wc) == 0 {
        return Err(windows::core::Error::from_win32());
    }
    let hwnd =
        CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class, w!("Vitro"), WS_POPUP, 0, 0, 10, 10, None, None, instance, None)?;
    // Sizes follow the scale of the main screen.
    let hdc = GetDC(hwnd);
    let dpi = GetDeviceCaps(hdc, LOGPIXELSY);
    ReleaseDC(hwnd, hdc);
    let scale = if dpi >= 48 { dpi as f32 / 96.0 } else { 1.0 };
    let font = CreateFontW(
        -px(scale, 14.0),
        0,
        0,
        0,
        FW_NORMAL.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        CLEARTYPE_QUALITY.0 as u32,
        0,
        w!("Segoe UI"),
    );
    SIGN.with(|cell| {
        *cell.borrow_mut() = Some(SignState {
            content,
            act,
            shown: None,
            since: Instant::now(),
            live: false,
            buttons: Vec::new(),
            text: RECT::default(),
            font,
            scale,
            pressed: None,
            drag: None,
            moved: false,
        });
    });
    if SetTimer(hwnd, 1, 250, None) == 0 {
        return Err(windows::core::Error::from_win32());
    }
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    Ok(())
}

/// Starts the sign. `content` is asked a few times a second what to show;
/// `act` is told which button was pressed. Both run on the sign's own thread.
pub fn start(content: Box<dyn Fn() -> Option<Sign> + Send>, act: Box<dyn Fn(SignAct) + Send>) {
    let started = std::thread::Builder::new().name("sign".into()).spawn(move || {
        let (content, act): (Box<dyn Fn() -> Option<Sign>>, Box<dyn Fn(SignAct)>) = (content, act);
        let run = std::panic::AssertUnwindSafe(|| unsafe { sign_thread(content, act) });
        match std::panic::catch_unwind(run) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => crate::log(format!("the on-screen sign could not be shown: {e}")),
            Err(_) => crate::log("the on-screen sign stopped with an internal error".into()),
        }
    });
    if started.is_err() {
        crate::log("the on-screen sign could not be started".into());
    }
}
