//! Mouse and keyboard through SendInput.
use super::desktop::Follow;
use super::screen;
use crate::platform::desktop_position;
use std::mem::size_of;
use vitro_core::msg::*;
use vitro_core::session::InputSink;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN};

pub struct WinInput {
    /// The helper of the service types on whichever desktop is shown.
    follow: Follow,
    held_keys: Vec<u16>,
    held_buttons: Vec<u8>,
}

impl WinInput {
    pub fn new(agent: bool) -> WinInput {
        WinInput { follow: Follow::new(agent), held_keys: Vec::new(), held_buttons: Vec::new() }
    }

    fn send(&mut self, inputs: &[INPUT]) {
        self.follow.follow(false, || {});
        unsafe {
            if SendInput(inputs, size_of::<INPUT>() as i32) == 0 && self.follow.follow(true, || {}) {
                // The desktop changed under the first try.
                SendInput(inputs, size_of::<INPUT>() as i32);
            }
        }
    }
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

fn is_extended(vk: u16) -> bool {
    matches!(vk, 0x21..=0x28 | 0x2C | 0x2D | 0x2E | 0x5B | 0x5C | 0x5D | 0x6F | 0x90 | 0xA3 | 0xA5)
}

fn key(vk: u16, down: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    if is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn unicode(unit: u16, down: bool) -> INPUT {
    let flags = if down { KEYEVENTF_UNICODE } else { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: unit, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn button_flags(button: u8, down: bool) -> (MOUSE_EVENT_FLAGS, i32) {
    match (button, down) {
        (BTN_LEFT, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (BTN_LEFT, false) => (MOUSEEVENTF_LEFTUP, 0),
        (BTN_RIGHT, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (BTN_RIGHT, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (BTN_MIDDLE, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (BTN_MIDDLE, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (BTN_BACK, true) => (MOUSEEVENTF_XDOWN, 1),
        (BTN_BACK, false) => (MOUSEEVENTF_XUP, 1),
        (_, true) => (MOUSEEVENTF_XDOWN, 2),
        (_, false) => (MOUSEEVENTF_XUP, 2),
    }
}

impl InputSink for WinInput {
    fn mouse_move(&mut self, x: u16, y: u16) {
        let whole = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        let view = match screen::view() {
            (_, _, 0, _) | (_, _, _, 0) => whole,
            v => v,
        };
        let (dx, dy) = desktop_position(x, y, view, whole);
        self.send(&[mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, dx, dy, 0)]);
    }
    fn button(&mut self, button: u8, down: bool) {
        let button = button.min(BTN_FORWARD);
        self.held_buttons.retain(|b| *b != button);
        if down {
            self.held_buttons.push(button);
        }
        let (flags, data) = button_flags(button, down);
        self.send(&[mouse(flags, 0, 0, data)]);
    }
    fn wheel(&mut self, dx: i16, dy: i16) {
        if dy != 0 {
            self.send(&[mouse(MOUSEEVENTF_WHEEL, 0, 0, dy as i32)]);
        }
        if dx != 0 {
            self.send(&[mouse(MOUSEEVENTF_HWHEEL, 0, 0, dx as i32)]);
        }
    }
    fn key(&mut self, code: u16, down: bool) {
        if code == 0 || code > 0xFE {
            return;
        }
        self.held_keys.retain(|k| *k != code);
        if down {
            self.held_keys.push(code);
        }
        self.send(&[key(code, down)]);
    }
    fn text(&mut self, text: &str) {
        let mut inputs = Vec::new();
        for ch in text.chars() {
            match ch {
                '\r' => {}
                '\n' => inputs.extend([key(0x0D, true), key(0x0D, false)]),
                '\t' => inputs.extend([key(0x09, true), key(0x09, false)]),
                c => {
                    let mut units = [0u16; 2];
                    for u in c.encode_utf16(&mut units) {
                        inputs.push(unicode(*u, true));
                        inputs.push(unicode(*u, false));
                    }
                }
            }
        }
        if !inputs.is_empty() {
            self.send(&inputs);
        }
    }
    fn release_all(&mut self) {
        let mut inputs: Vec<INPUT> = std::mem::take(&mut self.held_keys).into_iter().map(|k| key(k, false)).collect();
        for b in std::mem::take(&mut self.held_buttons) {
            let (flags, data) = button_flags(b, false);
            inputs.push(mouse(flags, 0, 0, data));
        }
        if !inputs.is_empty() {
            self.send(&inputs);
        }
    }
}
