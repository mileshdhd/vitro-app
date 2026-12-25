//! Windows shows the lock screen and its permission prompts on a desktop of
//! their own. A program a person started cannot look at that desktop or type
//! into it; the helper of the service can, by moving its threads over.
use super::from_wide;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{GENERIC_ALL, HANDLE};
use windows::Win32::System::StationsAndDesktops::*;

/// The desktop people work on.
const USER_DESKTOP: &str = "Default";

fn name_of(desk: HDESK) -> Option<String> {
    let mut buf = [0u16; 128];
    let mut needed = 0u32;
    unsafe {
        GetUserObjectInformationW(HANDLE(desk.0), UOI_NAME, Some(buf.as_mut_ptr() as *mut _), (buf.len() * 2) as u32, Some(&mut needed)).ok()?;
    }
    Some(from_wide(&buf))
}

/// The name of the desktop that is on the screen right now. `None` when this
/// program may not even ask, which is the case for an ordinary program while
/// the computer is locked or asks for permission.
pub fn input_desktop_name() -> Option<String> {
    unsafe {
        let desk = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS).ok()?;
        let name = name_of(desk);
        let _ = CloseDesktop(desk);
        name
    }
}

/// True while the desktop people work on is the one on the screen: not the
/// lock screen, not a permission prompt, not the screen saver. The answer is
/// kept for a quarter of a second.
pub fn at_the_user_desktop() -> bool {
    static SEEN: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut seen = SEEN.lock().unwrap();
    if let Some((at, answer)) = *seen {
        if at.elapsed() < Duration::from_millis(250) {
            return answer;
        }
    }
    let answer = input_desktop_name().is_some_and(|n| n.eq_ignore_ascii_case(USER_DESKTOP));
    *seen = Some((Instant::now(), answer));
    answer
}

/// Keeps a thread of the service's helper on whichever desktop is on the
/// screen. An ordinary program has no use for it and it does nothing there.
pub struct Follow {
    agent: bool,
    /// The desktop this thread was moved to, and its name.
    current: Option<(HDESK, String)>,
    checked: Option<Instant>,
    /// The last look found a desktop the thread could not move to.
    lost: bool,
}

// The handle is used by the one thread that owns the value.
unsafe impl Send for Follow {}

impl Follow {
    pub fn new(agent: bool) -> Follow {
        Follow { agent, current: None, checked: None, lost: false }
    }

    /// True when the thread could not get onto the desktop that is shown.
    pub fn lost(&self) -> bool {
        self.lost
    }

    /// Looks which desktop is on the screen, at most every tenth of a second
    /// unless `now` is set. If it is not the one this thread is on, `before`
    /// lets go of whatever belongs to the old desktop and the thread moves
    /// over. True if it moved.
    pub fn follow(&mut self, now: bool, before: impl FnOnce()) -> bool {
        if !self.agent {
            return false;
        }
        if !now && self.checked.is_some_and(|t| t.elapsed() < Duration::from_millis(100)) {
            return false;
        }
        self.checked = Some(Instant::now());
        unsafe {
            let Ok(desk) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(GENERIC_ALL.0)) else {
                self.lost = true;
                return false;
            };
            let name = name_of(desk).unwrap_or_default();
            if self.current.as_ref().is_some_and(|(_, n)| *n == name) && !self.lost {
                let _ = CloseDesktop(desk);
                return false;
            }
            before();
            if SetThreadDesktop(desk).is_err() {
                let _ = CloseDesktop(desk);
                self.lost = true;
                return false;
            }
            if let Some((old, _)) = self.current.replace((desk, name)) {
                let _ = CloseDesktop(old);
            }
            self.lost = false;
            true
        }
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        // The thread ends with the value; the handle only has to be given back.
        if let Some((desk, _)) = self.current.take() {
            unsafe {
                let _ = CloseDesktop(desk);
            }
        }
    }
}
