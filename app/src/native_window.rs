//! Only the host sees the list of local windows. A remote command never
//! supplies a handle, class, process id or window title to this module.
//! One exception is the host's own standing choice, [`OpenAccess`]: then the
//! titles of the host's windows go to the guests, who choose among them by
//! a number that the host made.
#[path = "window_launch.rs"]
mod launch;
use crate::theme::{self, icons};
use crate::{
    config::Lang,
    theme::{regular, semibold, Look},
    widgets::*,
};
use egui::{pos2, vec2, Align2, Context, CursorIcon, Rect, Sense, Ui};
use egui_phosphor::regular as icon;
use launch::{Plan, Ticket};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use vitro_core::{
    msg::clean_name,
    room::{Factory, ProgramFactory, Room, Snapshot, MAX_PROGRAMS},
    session::{ClipboardPort, InputSink, Platform, ScreenSource},
};
use windows::{
    core::w,
    Win32::{
        Foundation::{CloseHandle, BOOL, HANDLE, HWND, LPARAM, RECT, WPARAM},
        Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED},
        Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY},
        System::{
            Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED},
            Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
        },
        UI::WindowsAndMessaging::*,
    },
};

/// The program ends. The windows made for guests get time to close, and
/// browsers may save power again.
pub(crate) fn drain() {
    launch::drain();
    crate::window_awake::end();
}

// A window may disappear and Windows may reuse its HWND long before
// a room ends. The property is tied to the actual window lifetime.
const MARK: windows::core::PCWSTR = w!("Vitro.Team.ExplicitWindow.v1");
static NEXT: AtomicUsize = AtomicUsize::new(1);
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Candidate {
    handle: isize,
    pid: u32,
    tid: u32,
    class: String,
    pub(crate) title: String,
}
#[cfg(test)]
impl Candidate {
    pub(crate) fn hwnd(&self) -> HWND {
        HWND(self.handle as _)
    }
}
/// Wine reports every process as elevated and has no cloaked windows. The
/// tests that send messages to their own expendable windows run there too.
/// A test sets the switch itself, or the person who runs the tests under
/// Wine sets the variable `VITRO_TEST_LENIENT` for all of them.
#[cfg(test)]
pub(crate) static LENIENT: AtomicBool = AtomicBool::new(false);
fn lenient() -> bool {
    #[cfg(test)]
    {
        static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        return LENIENT.load(Ordering::Relaxed) || *ASKED.get_or_init(|| std::env::var_os("VITRO_TEST_LENIENT").is_some());
    }
    #[cfg(not(test))]
    false
}
fn ordinary_process(pid: u32) -> bool {
    if lenient() {
        return true;
    }
    unsafe {
        let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut token = HANDLE::default();
        let ok = OpenProcessToken(proc, TOKEN_QUERY, &mut token).is_ok();
        let _ = CloseHandle(proc);
        if !ok {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of_val(&elevation) as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated == 0
    }
}

fn available(hwnd: HWND) -> bool {
    shown(hwnd, false)
}
// A minimized window has no picture. It can be named in a list all the same.
fn shown(hwnd: HWND, minimized: bool) -> bool {
    unsafe {
        let mut hidden = 0u32;
        IsWindowVisible(hwnd).as_bool()
            && (minimized || !IsIconic(hwnd).as_bool())
            && (lenient() || (DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut hidden as *mut u32).cast(), 4).is_ok() && hidden == 0))
    }
}
pub(crate) fn describe(hwnd: HWND) -> Option<Candidate> {
    inspect(hwnd, false)
}
fn inspect(hwnd: HWND, minimized: bool) -> Option<Candidate> {
    unsafe {
        let mut pid = 0;
        let tid = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if tid == 0
            || pid == 0
            || pid == std::process::id()
            || hwnd == GetShellWindow()
            || GetAncestor(hwnd, GA_ROOT) != hwnd
            || !shown(hwnd, minimized)
            || GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0
            || GetWindow(hwnd, GW_OWNER).is_ok()
            || IsHungAppWindow(hwnd).as_bool()
        {
            return None;
        }
        let mut buf = [0u16; 512];
        let n = GetClassNameW(hwnd, &mut buf);
        if n <= 0 {
            return None;
        }
        let class = String::from_utf16_lossy(&buf[..n as usize]);
        if matches!(
            class.as_str(),
            "Progman"
                | "WorkerW"
                | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "#32770"
                | "Windows.UI.Core.CoreWindow"
                | "tooltips_class32"
                | "MultitaskingViewFrame"
        ) {
            return None;
        }
        let n = GetWindowTextW(hwnd, &mut buf);
        if n <= 0 {
            return None;
        }
        let title = clean_name(&String::from_utf16_lossy(&buf[..n as usize]), 120);
        if title.is_empty() || title == "Vitro" || title.ends_with(" · Vitro") || !ordinary_process(pid) {
            return None;
        }
        Some(Candidate { handle: hwnd.0 as isize, pid, tid, class, title })
    }
}
pub(crate) fn choices() -> Vec<Candidate> {
    windows(false)
}
// The windows of ordinary programs, from the front one to the back one.
fn windows(minimized: bool) -> Vec<Candidate> {
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
        unsafe {
            let (list, minimized) = &mut *(data.0 as *mut (Vec<Candidate>, bool));
            if let Some(item) = inspect(hwnd, *minimized) {
                list.push(item);
            }
        }
        BOOL(1)
    }
    let mut found = (Vec::new(), minimized);
    let _ = unsafe { EnumWindows(Some(collect), LPARAM((&mut found as *mut (Vec<Candidate>, bool)) as isize)) };
    found.0
}

pub(crate) struct Target {
    window: Candidate,
    mark: usize,
    active: AtomicBool,
}
impl Target {
    pub(crate) fn register(window: Candidate) -> io::Result<Arc<Self>> {
        let hwnd = HWND(window.handle as *mut _);
        if describe(hwnd).as_ref() != Some(&window) {
            return Err(io::Error::other("Window changed"));
        }
        let mark = NEXT.fetch_add(1, Ordering::Relaxed);
        if mark == 0 {
            return Err(io::Error::other("Window registration exhausted"));
        }
        unsafe {
            if !GetPropW(hwnd, MARK).is_invalid() {
                return Err(io::Error::other("Window already assigned"));
            }
            SetPropW(hwnd, MARK, HANDLE(mark as *mut _)).map_err(io::Error::other)?;
        }
        let target = Arc::new(Self { window, mark, active: AtomicBool::new(true) });
        if !target.valid() || describe(hwnd).as_ref() != Some(&target.window) {
            return Err(io::Error::other("Window unavailable"));
        }
        Ok(target)
    }
    pub(crate) fn hwnd(&self) -> HWND {
        HWND(self.window.handle as *mut _)
    }
    pub(crate) fn valid(&self) -> bool {
        if !self.active.load(Ordering::Acquire) {
            return false;
        }
        self.same_window()
    }
    fn same_window(&self) -> bool {
        let hwnd = self.hwnd();
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid)) == self.window.tid
                && pid == self.window.pid
                && GetPropW(hwnd, MARK).0 as usize == self.mark
                && GetAncestor(hwnd, GA_ROOT) == hwnd
        }
    }
    pub(crate) fn client_size(&self) -> Option<(usize, usize)> {
        let hwnd = self.hwnd();
        if !self.valid() || !available(hwnd) {
            return None;
        }
        let mut rect = RECT::default();
        unsafe {
            GetClientRect(hwnd, &mut rect).ok()?;
        }
        (rect.right > 0 && rect.bottom > 0).then_some((rect.right as usize, rect.bottom as usize))
    }
    pub(crate) fn revoke(&self) {
        self.release(false);
    }
    fn close_created(&self) {
        self.release(true);
    }
    fn release(&self, close: bool) {
        if !self.active.swap(false, Ordering::AcqRel) || !self.same_window() {
            return;
        }
        unsafe {
            if close {
                // Allow the application to show its save dialog. No process is killed.
                let _ = PostMessageW(self.hwnd(), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            if self.same_window() {
                let _ = RemovePropW(self.hwnd(), MARK);
            }
        }
    }
}
impl Drop for Target {
    fn drop(&mut self) {
        self.revoke();
    }
}

struct Selected(Arc<Target>);
impl Platform for Selected {
    fn open_screen(&self) -> io::Result<Box<dyn ScreenSource>> {
        crate::window_capture::open(self.0.clone())
    }
    fn open_input(&self) -> io::Result<Box<dyn InputSink>> {
        crate::window_input::open(self.0.clone())
    }
    fn open_clipboard(&self) -> Option<Box<dyn ClipboardPort>> {
        None
    }
}

struct Automatic {
    plan: Plan,
    // Closed slots stay occupied until the person leaves. No launch loop after
    // Close, a failed launch, a revoked grant, or an application closing itself.
    slots: BTreeMap<u64, Option<Arc<Ticket>>>,
}
impl Drop for Automatic {
    fn drop(&mut self) {
        for job in self.slots.values().flatten() {
            job.cancel();
        }
    }
}
#[derive(Default)]
pub(crate) struct Windows {
    automatic: Option<Automatic>,
    prepared: Option<Plan>,
    manual: bool,
    catalog: bool,
    revoke: Option<(u64, u64)>,
    alternative: bool,
    #[cfg(test)]
    next_single: bool,
    confirm_stop: bool,
    targets: BTreeMap<u64, Arc<Target>>,
    entries: Vec<Candidate>,
    recipient: Option<u64>,
    chosen: Option<Candidate>,
    message: Option<&'static str>,
    picker: bool,
}
impl Drop for Windows {
    fn drop(&mut self) {
        for w in self.targets.values() {
            w.revoke();
        }
    }
}
impl Windows {
    #[cfg(test)]
    pub(crate) fn assigned(&self, id: u64) -> Option<&Candidate> {
        if let Some(t) = self.targets.get(&id) {
            return Some(&t.window);
        }
        let t = self.automatic.as_ref()?.slots.get(&id)?.as_ref()?.target.get()?;
        t.valid().then_some(&t.window)
    }
    #[cfg(test)]
    pub(crate) fn pending_tag(&self, id: u64) -> Option<String> {
        let ticket = self.automatic.as_ref()?.slots.get(&id)?.as_ref()?;
        ticket.target.get().is_none().then(|| ticket.tag.clone())
    }
    pub(crate) fn program(&self) -> Option<&str> {
        if !self.targets.contains_key(&1) {
            return None;
        }
        self.automatic.as_ref().map(|auto| auto.plan.name())
    }
    pub(crate) fn automatic(&self) -> bool {
        self.automatic.is_some()
    }
    fn allow(&self, room: &Room, id: u64, window: Candidate) -> io::Result<()> {
        let plan = Plan::for_window(&window)?;
        if self.automatic()
            || self.targets.contains_key(&id)
            || !self.prepared.as_ref().is_some_and(|selected| selected.same_program(&plan))
            || room.programs(id).iter().any(|p| !p.window && p.name.eq_ignore_ascii_case(&clean_name(plan.name(), 96)))
        {
            return Err(io::Error::other("Unavailable program"));
        }
        // Capture the locally verified image, never the original window. Each
        // launch gets its own ticket whose lease ends on close or revocation.
        let name = plan.name().to_owned();
        room.allow_program(id, &name, Arc::new(move || Ticket::new().factory(plan.clone()))).ok_or_else(|| io::Error::other("Guest unavailable"))?;
        Ok(())
    }
    pub(crate) fn start_auto(&mut self, room: &Room, owner_window: Candidate) -> io::Result<()> {
        if self.automatic.is_some()
            || !self.targets.is_empty()
            || room.snapshot(room.owner()).is_none_or(|s| s.people.iter().any(|p| !room.programs(p.id).is_empty()))
        {
            return Err(io::Error::other("Windows already assigned"));
        }
        let plan = Plan::for_window(&owner_window)?;
        if let Some(preview) = &self.prepared {
            if !plan.same_program(preview) {
                return Err(io::Error::other("Application changed"));
            }
        }
        self.assign(room, room.owner(), owner_window)?;
        self.automatic = Some(Automatic { plan, slots: BTreeMap::new() });
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn simulate_single_instance(&mut self) {
        self.next_single = true;
    }
    fn empty_slot(&self, id: u64) -> bool {
        self.automatic.as_ref().is_some_and(|a| matches!(a.slots.get(&id), Some(None))) && !self.targets.contains_key(&id)
    }
    // A replacement always needs a new, local selection. Never fall back to
    // the owner's live window or reuse authority over a working guest.
    pub(crate) fn open_other(&mut self, room: &Room, id: u64, window: Candidate) -> io::Result<()> {
        if !self.empty_slot(id) || id == room.owner() {
            return Err(io::Error::other("Guest unavailable"));
        }
        let plan = Plan::for_window(&window)?;
        if self.prepared.as_ref().is_some_and(|p| !p.same_program(&plan)) {
            return Err(io::Error::other("Application changed"));
        }
        let ticket = Ticket::new();
        if !room.assign_automatic(id, &ticket.title(&plan), ticket.factory(plan)) {
            return Err(io::Error::other("Guest unavailable"));
        }
        self.automatic.as_mut().unwrap().slots.insert(id, Some(ticket));
        Ok(())
    }
    fn stop_auto(&mut self, room: &Room) {
        if let Some(a) = self.automatic.take() {
            for (&id, slot) in &a.slots {
                if slot.is_some() {
                    room.unassign(id);
                }
            }
            // Detach existing host-selected windows without closing them.
            for (id, target) in std::mem::take(&mut self.targets) {
                room.unassign(id);
                target.revoke();
            }
        }
        self.confirm_stop = false;
    }
    pub(crate) fn assign(&mut self, room: &Room, id: u64, window: Candidate) -> io::Result<()> {
        if self.automatic.is_some()
            && (!self.empty_slot(id)
                || id == room.owner()
                || room.snapshot(room.owner()).is_none_or(|s| !s.people.iter().any(|p| p.id == id && !p.assigned)))
        {
            return Err(io::Error::other("Guest unavailable"));
        }
        let target = Target::register(window)?;
        let t = target.clone();
        if !room.assign(
            id,
            &target.window.title,
            Arc::new(move |_| {
                if !t.valid() {
                    return Err(io::Error::other("Window released"));
                }
                Ok(Arc::new(Selected(t.clone())))
            }),
        ) {
            return Err(io::Error::other("Participant unavailable"));
        }
        if let Some(old) = self.targets.insert(id, target) {
            old.revoke();
        }
        Ok(())
    }
    pub(crate) fn sync(&mut self, r: &Room, s: &Snapshot, lang: Lang) {
        let t = |ru, en| if lang == Lang::Ru { ru } else { en };
        if self.catalog && !self.picker && self.recipient.is_some_and(|id| !s.people.iter().any(|p| p.id == id)) {
            self.recipient = None;
        }
        if let Some(a) = self.automatic.as_mut() {
            a.slots.retain(|id, slot| {
                let Some(p) = s.people.iter().find(|p| p.id == *id) else {
                    if let Some(ticket) = slot.take() {
                        ticket.cancel();
                    }
                    return false;
                };
                if slot.is_some() && (!p.assigned || slot.as_ref().and_then(|j| j.target.get()).is_some_and(|w| !w.valid())) {
                    if p.assigned {
                        r.unassign(*id);
                    }
                    if let Some(ticket) = slot.take() {
                        ticket.cancel();
                        if r.snapshot(*id).is_some_and(|s| s.error) {
                            self.message = Some(t(
                                "Новое окно недоступно. Нажмите «Окна гостей» → «Другая программа».",
                                "No separate window available. Choose Guest windows → Other app.",
                            ));
                        }
                    }
                }
                true
            });
            if self.targets.get(&r.owner()).is_some_and(|w| w.valid()) && s.people.iter().any(|p| p.id == r.owner() && p.assigned) {
                for p in s.people.iter().filter(|p| p.id != r.owner() && !p.assigned) {
                    if let std::collections::btree_map::Entry::Vacant(v) = a.slots.entry(p.id) {
                        let job = Ticket::new();
                        #[cfg(test)]
                        if std::mem::take(&mut self.next_single) {
                            job.single_instance.store(true, Ordering::Release);
                        }
                        if r.assign_automatic(p.id, &job.title(&a.plan), job.factory(a.plan.clone())) {
                            v.insert(Some(job));
                        }
                    }
                }
            }
        }
        self.targets.retain(|id, w| {
            if !s.people.iter().any(|p| p.id == *id && p.assigned) || !w.valid() {
                w.revoke();
                r.unassign(*id);
                self.message = Some(if lang == Lang::Ru {
                    "Окно отключено. Если захват недоступен, проверьте окно и версию Windows."
                } else {
                    "Window released. If capture failed, check the app and Windows version."
                });
                false
            } else {
                true
            }
        });
    }
    pub(crate) fn notice(&mut self, ui: &mut Ui, l: &Look) {
        if let Some(m) = self.message {
            ui.horizontal_wrapped(|ui| {
                label(ui, m, regular(12.5), l.pal.warn);
                if small_button(ui, l, None, "OK").clicked() {
                    self.message = None;
                }
            });
        }
    }
    pub(crate) fn active(&self) -> bool {
        self.picker
    }
    pub(crate) fn show(&mut self, recipient: u64) {
        self.catalog &= !self.automatic() && recipient == 1;
        self.revoke = None;
        self.manual = !self.catalog && (!self.targets.is_empty() || recipient != 1);
        self.alternative = false;
        self.prepared = None;
        self.confirm_stop = false;
        if !self.catalog || self.recipient.is_none() {
            self.recipient = Some(recipient);
        }
        self.entries = if self.automatic.is_some() { Vec::new() } else { choices() };
        self.chosen = None;
        self.message = None;
        self.picker = true;
    }

    pub(crate) fn draw(&mut self, ctx: &Context, l: &Look, r: &Room, s: &Snapshot, lang: Lang) {
        if !self.picker {
            return;
        }
        let frame = egui::Frame::NONE
            .inner_margin(20)
            .corner_radius(theme::cr(CARD_RADIUS))
            .fill(l.pal.popup)
            .stroke(egui::Stroke::new(1.0_f32, l.pal.rim))
            .shadow(egui::epaint::Shadow { offset: [0, 12], blur: 40, spread: 0, color: l.pal.shadow });
        let modal = egui::Modal::new(egui::Id::new("native-assign"))
            .frame(frame)
            .backdrop_color(egui::Color32::from_black_alpha(if l.pal.dark > 0.5 { 122 } else { 60 }))
            .show(ctx, |ui| {
                ui.set_width((ctx.screen_rect().width() - 85.).clamp(315., 525.));
                egui::ScrollArea::vertical()
                    .id_salt("picker-body")
                    .min_scrolled_height((ctx.screen_rect().height() - 90.).max(145.))
                    .max_height((ctx.screen_rect().height() - 90.).max(145.))
                    .auto_shrink([false, true])
                    .show(ui, |ui| self.picker_body(ui, l, r, s, lang));
            });
        if modal.should_close() {
            self.picker = false;
        }
        if !self.picker {
            self.entries.clear();
            self.chosen = None;
            self.prepared = None;
        }
    }
    fn picker_body(&mut self, ui: &mut Ui, l: &Look, r: &Room, s: &Snapshot, lang: Lang) {
        let t = |ru: &'static str, en: &'static str| if lang == Lang::Ru { ru } else { en };
        let Some(mut recipient) = self.recipient.filter(|id| s.people.iter().any(|p| p.id == *id)) else {
            self.recipient = None;
            self.picker = false;
            return;
        };
        let display = |id: u64| s.people.iter().find(|p| p.id == id).map(|p| format!("{}  ·  #{}", p.name, id)).unwrap_or_default();
        let managing = self.automatic.is_some() && !self.alternative;
        let title = if managing {
            t("Окна гостей", "Guest windows")
        } else if self.alternative {
            t("Другая программа", "Other app")
        } else {
            t("Окна Windows", "Windows apps")
        };
        ui.horizontal(|ui| {
            label(ui, icon::BROWSERS, icons(22.), l.pal.accent);
            label(ui, title, semibold(19.), l.pal.text);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_button(ui, l, icon::X, 32., t("Отмена", "Cancel"), true).clicked() {
                    self.picker = false;
                }
            });
        });
        ui.add_space(14.);
        if managing {
            let auto = self.automatic.as_ref().unwrap();
            let owner_ready = self.targets.contains_key(&s.me);
            let mut retry = None;
            let mut other = None;
            label(ui, &format!("{}  ·  {}", auto.plan.name(), t("Основная программа", "Main application")), semibold(14.), l.pal.text2);
            ui.add_space(10.);
            if s.people.len() == 1 {
                label(ui, t("Гости появятся здесь после подключения.", "Guests will appear here after joining."), regular(14.), l.pal.text2);
            }
            for p in s.people.iter().filter(|p| p.id != s.me) {
                let slot = auto.slots.get(&p.id);
                let existing = self.targets.contains_key(&p.id);
                let ended = matches!(slot, Some(None)) && !existing;
                let (status, ink) = match slot {
                    _ if existing => (t("Подключено", "Connected"), l.pal.ok),
                    Some(Some(job)) if job.target.get().is_some() => (t("Открыто", "Open"), l.pal.ok),
                    Some(None) => (t("Нет окна", "No window"), l.pal.text2),
                    None if !owner_ready => (t("Нет окна", "No window"), l.pal.text2),
                    _ => (t("Открываем…", "Starting…"), l.pal.accent),
                };
                ui.push_id(("guest-row", p.id), |ui| {
                    divider(ui, l);
                    ui.add_space(6.);
                    ui.horizontal_wrapped(|ui| {
                        let (light, _) = ui.allocate_exact_size(vec2(16., 21.), Sense::hover());
                        dot(ui.painter(), light.center(), ink);
                        label(ui, &display(p.id), semibold(14.), l.pal.text);
                        label(ui, status, regular(13.), l.pal.text2);
                    });
                    if ended {
                        ui.add_space(5.);
                        ui.horizontal_wrapped(|ui| {
                            if small_button(ui, l, Some(icon::APP_WINDOW), t("Другая программа", "Other app")).clicked() {
                                other = Some(p.id);
                            }
                            if owner_ready && small_button(ui, l, Some(icon::ARROW_CLOCKWISE), t("Открыть заново", "Reopen")).clicked() {
                                retry = Some(p.id);
                            }
                        });
                    }
                    ui.add_space(7.);
                });
            }
            if let Some(id) = retry {
                self.automatic.as_mut().unwrap().slots.remove(&id);
            }
            if let Some(id) = other {
                self.recipient = Some(id);
                self.alternative = true;
                self.manual = false;
                self.confirm_stop = false;
                self.chosen = None;
                self.prepared = None;
                self.message = None;
                self.entries = choices();
                return;
            }
            divider(ui, l);
            ui.add_space(12.);
            label(
                ui,
                t(
                    "Сохраните работу перед закрытием. Исходные окна останутся открытыми.",
                    "Save work before closing. Original windows will stay open.",
                ),
                regular(13.),
                l.pal.text2,
            );
            if !owner_ready {
                label(
                    ui,
                    t("Для смены основной программы сначала закройте окна гостей.", "Close guest windows before changing the main app."),
                    regular(13.),
                    l.pal.warn,
                );
            }
            ui.add_space(14.);
            let button = if self.confirm_stop {
                t("Да, закрыть окна гостей", "Yes, close guest windows")
            } else {
                t("Закрыть окна гостей", "Close guest windows")
            };
            if glass_button(ui, l, Some(icon::X), button, Tone::Danger).clicked() {
                if self.confirm_stop {
                    self.stop_auto(r);
                    self.picker = false;
                } else {
                    self.confirm_stop = true;
                }
            }
            self.notice(ui, l);
            return;
        }
        if self.alternative {
            if !self.empty_slot(recipient) || !s.people.iter().any(|p| p.id == recipient && !p.assigned) {
                self.picker = false;
                return;
            }
            ui.horizontal_wrapped(|ui| {
                if icon_button(ui, l, icon::ARROW_LEFT, 28., t("Назад", "Back"), false).clicked() {
                    self.show(s.me);
                    return;
                }
                label(ui, &display(recipient), semibold(14.), l.pal.text);
            });
            if !self.alternative {
                return;
            }
            ui.add_space(8.);
        }
        let auto_available = self.targets.is_empty() && !s.people.iter().any(|p| !r.programs(p.id).is_empty());
        if !auto_available && !self.alternative && !self.manual {
            self.catalog = true;
        }
        let automatic = t("Автоматически", "Automatic");
        let manual = t("Вручную", "Manual");
        let catalog = t("По списку", "Allow list");
        let labels: &[&str] = if self.alternative {
            &[t("Новое окно", "New window"), t("Открытое окно", "Existing window")]
        } else if auto_available {
            &[automatic, manual, catalog]
        } else {
            &[manual, catalog]
        };
        let mut mode = if self.catalog { labels.len() - 1 } else { usize::from(self.manual && (auto_available || self.alternative)) };
        if segmented(ui, l, "window-mode", &mut mode, labels, ui.available_width()) {
            self.catalog = !self.alternative && mode == labels.len() - 1;
            self.manual = mode == usize::from(auto_available || self.alternative);
            if !self.alternative && !self.catalog {
                recipient = s.me;
                self.recipient = Some(s.me);
            }
            self.chosen = None;
            self.prepared = None;
            self.revoke = None;
            self.message = None;
        }
        ui.add_space(12.);
        if self.catalog {
            let guests: Vec<_> = s.people.iter().filter(|p| p.id != s.me).collect();
            let Some(first) = guests.first() else {
                label(
                    ui,
                    t("Когда гость войдёт в комнату, выберите для него программы.", "Choose apps for a guest once they join the room."),
                    regular(14.),
                    l.pal.text2,
                );
                return;
            };
            if recipient == s.me {
                recipient = first.id;
            }
            ui.horizontal(|ui| {
                label(ui, t("Доступ для", "Access for"), regular(14.), l.pal.text2);
                let names: Vec<_> = guests.iter().map(|p| display(p.id)).collect();
                let items: Vec<_> = names.iter().map(String::as_str).collect();
                let index = guests.iter().position(|p| p.id == recipient);
                if let Some(i) = glass_select(ui, l, "guest-catalog", &display(recipient), &items, index, ui.available_width().min(340.), 36.) {
                    recipient = guests[i].id;
                }
            });
            if self.recipient != Some(recipient) {
                self.recipient = Some(recipient);
                self.chosen = None;
                self.prepared = None;
                self.revoke = None;
                self.message = None;
            }
            ui.add_space(8.);
            if self.targets.contains_key(&recipient) {
                label(
                    ui,
                    t("Сначала отключите окно этого гостя на вкладке «Вручную».", "Release this guest’s window under Manual first."),
                    regular(14.),
                    l.pal.text2,
                );
                return;
            }
            label(
                ui,
                t(
                    "Гость сам открывает отдельные окна и переключается между ними до выхода из комнаты.",
                    "Until they leave, this guest can open and switch between their own windows.",
                ),
                regular(13.),
                l.pal.text2,
            );
            // The windows that full access lists are not part of this list.
            let programs: Vec<_> = r.programs(recipient).into_iter().filter(|p| !p.window).collect();
            if !programs.is_empty() {
                ui.add_space(8.);
                caption(ui, l, &format!("{}   {} / {}", t("Разрешено", "Allowed"), programs.len(), MAX_PROGRAMS));
                for p in &programs {
                    ui.push_id(("allowed", p.id), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            let (light, _) = ui.allocate_exact_size(vec2(16., 26.), Sense::hover());
                            dot(ui.painter(), light.center(), if p.running { l.pal.ok } else { l.pal.text3 });
                            label(ui, &p.name, semibold(14.), l.pal.text);
                            if p.running {
                                label(ui, if p.active { t("На экране", "In use") } else { t("В фоне", "In background") }, regular(12.), l.pal.text2);
                            }
                            if self.revoke == Some((recipient, p.id)) {
                                if small_button(ui, l, None, t("Отозвать доступ", "Revoke access")).clicked() {
                                    r.revoke_program(recipient, p.id);
                                    self.revoke = None;
                                }
                                if small_button(ui, l, None, t("Отмена", "Cancel")).clicked() {
                                    self.revoke = None;
                                }
                            } else if icon_button(
                                ui,
                                l,
                                icon::X,
                                28.,
                                t("Отозвать доступ и закрыть гостевое окно", "Revoke and close guest window"),
                                true,
                            )
                            .clicked()
                            {
                                self.revoke = Some((recipient, p.id));
                            }
                        });
                    });
                }
                ui.add_space(6.);
                divider(ui, l);
                if programs.len() >= MAX_PROGRAMS {
                    return;
                }
            }
        } else if !self.manual {
            let hint = if self.alternative {
                t(
                    "Vitro откроет новое окно только для этого гостя. Остальные продолжат работу.",
                    "Only this guest gets a new window. Everyone else keeps working.",
                )
            } else {
                t(
                    "Выберите своё окно. Каждый гость получит отдельное окно той же программы при входе.",
                    "Choose your window. Each guest gets a separate window of the same app on joining.",
                )
            };
            label(ui, hint, regular(14.), l.pal.text2);
        } else if !self.alternative {
            ui.horizontal(|ui| {
                label(ui, t("Кому", "Participant"), regular(14.), l.pal.text2);
                let names: Vec<_> = s.people.iter().map(|p| display(p.id)).collect();
                let items: Vec<_> = names.iter().map(String::as_str).collect();
                let index = s.people.iter().position(|p| p.id == recipient);
                if let Some(i) = glass_select(ui, l, "recipient", &display(recipient), &items, index, ui.available_width().min(330.), 36.) {
                    recipient = s.people[i].id;
                }
            });
            if self.recipient != Some(recipient) {
                self.recipient = Some(recipient);
                self.chosen = None;
                self.prepared = None;
            }
            let listed = r.programs(recipient);
            if !listed.is_empty() {
                ui.add_space(9.);
                label(
                    ui,
                    if listed.iter().all(|p| p.window) {
                        t(
                            "У гостя полный доступ: он сам выбирает окно. Чтобы назначить одно окно, выключите полный доступ.",
                            "This guest has full access and chooses a window alone. Switch full access off to assign one window.",
                        )
                    } else {
                        t(
                            "У гостя есть список программ. Для назначения одного окна сначала отзовите доступ на вкладке «По списку».",
                            "Revoke this guest’s allowed apps before assigning one window.",
                        )
                    },
                    regular(14.),
                    l.pal.text2,
                );
                return;
            }
            if let Some(w) = self.targets.get(&recipient) {
                ui.add_space(9.);
                label(ui, &w.window.title, semibold(14.), l.pal.accent);
                if small_button(ui, l, Some(icon::X), t("Отключить окно", "Revoke window")).clicked() {
                    w.revoke();
                    r.unassign(recipient);
                    self.targets.remove(&recipient);
                    self.picker = false;
                    return;
                }
            }
        } else {
            label(
                ui,
                t(
                    "Участник получит выбранное окно. При выходе оно останется на ПК.",
                    "This guest will use the selected window. It will stay open when they leave.",
                ),
                regular(14.),
                l.pal.text2,
            );
        }
        ui.add_space(12.);
        ui.horizontal(|ui| {
            caption(
                ui,
                l,
                if self.catalog {
                    t("Добавить из открытых окон", "Add from open windows")
                } else {
                    t("Открытые окна", "Open windows")
                },
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_button(ui, l, icon::ARROWS_CLOCKWISE, 30., t("Обновить", "Refresh"), true).clicked() {
                    self.entries = choices();
                    self.chosen = None;
                    self.prepared = None;
                }
            });
        });
        ui.add_space(6.);
        let available = (ui.ctx().screen_rect().height() - 445.).clamp(92., 214.);
        egui::ScrollArea::vertical().id_salt("native-list").max_height(available).auto_shrink([false, true]).show(ui, |ui| {
            if self.entries.is_empty() {
                label(
                    ui,
                    t("Разверните окно без прав администратора и обновите список.", "Restore a non-elevated window and refresh."),
                    regular(14.),
                    l.pal.text2,
                );
            }
            for w in &self.entries {
                let assigned = self.targets.iter().find(|(_, t)| t.window.handle == w.handle).map(|(id, _)| *id).or_else(|| {
                    self.automatic
                        .as_ref()?
                        .slots
                        .iter()
                        .find_map(|(&id, job)| job.as_ref()?.target.get().filter(|t| t.window.handle == w.handle).map(|_| id))
                });
                let title = if let Some(id) = assigned { format!("{}  ·  {}", w.title, display(id)) } else { w.title.clone() };
                let selected = Some(w) == self.chosen.as_ref();
                let clicked = ui
                    .push_id(("window-option", w.handle), |ui| {
                        window_row(
                            ui,
                            l,
                            &title,
                            selected,
                            if self.catalog {
                                assigned == Some(s.me) || unsafe { GetPropW(HWND(w.handle as _), MARK).is_invalid() }
                            } else {
                                assigned.is_none() && unsafe { GetPropW(HWND(w.handle as _), MARK).is_invalid() }
                            },
                        )
                    })
                    .inner;
                if clicked {
                    self.prepared = if self.manual { None } else { Plan::for_window(w).ok() };
                    self.chosen = Some(w.clone());
                    self.message = None;
                }
                ui.add_space(4.);
            }
        });
        ui.add_space(10.);
        if !self.manual {
            if let Some(plan) = &self.prepared {
                label(ui, &plan.path.to_string_lossy(), semibold(13.), l.pal.text);
                let note = if plan.fresh_profile() {
                    t("Гость получит временный профиль без ваших вкладок и входов.", "Guests get a temporary profile without your tabs or logins.")
                } else {
                    t("Программа может восстановить ваши документы и вход в аккаунт.", "The app may restore your documents and account.")
                };
                label(ui, note, regular(13.), l.pal.text2);
                ui.add_space(6.);
            } else if self.chosen.is_some() {
                label(
                    ui,
                    t(
                        "Автозапуск недоступен. Выберите другую программу или готовое окно.",
                        "Automatic launch unavailable. Choose a different app or an existing window.",
                    ),
                    regular(13.),
                    l.pal.warn,
                );
            }
            label(
                ui,
                t(
                    "Только для доверенных людей. Гости смогут открывать файлы от вашего имени.",
                    "Only grant access to trusted guests. They can open files as you.",
                ),
                regular(13.),
                l.pal.warn,
            );
            ui.add_space(14.);
            let duplicate = self.catalog
                && self
                    .prepared
                    .as_ref()
                    .is_some_and(|plan| r.programs(recipient).iter().any(|p| !p.window && p.name.eq_ignore_ascii_case(&clean_name(plan.name(), 96))));
            let confirm = if duplicate {
                t("Уже в списке", "Already allowed")
            } else if self.catalog {
                t("Разрешить программу", "Allow app")
            } else if self.alternative {
                t("Открыть для гостя", "Open for guest")
            } else {
                t("Открыть для команды", "Open for team")
            };
            if primary_button(ui, l, confirm, vec2(ui.available_width(), 44.), !duplicate && self.chosen.is_some() && self.prepared.is_some())
                .clicked()
            {
                let window = self.chosen.take().unwrap();
                let result = if self.catalog {
                    self.allow(r, recipient, window)
                } else if self.alternative {
                    self.open_other(r, recipient, window)
                } else {
                    self.start_auto(r, window)
                };
                if result.is_ok() {
                    self.prepared = None;
                    self.picker = self.catalog;
                    self.message = None;
                } else {
                    self.entries = choices();
                    self.prepared = None;
                    self.message =
                        Some(t("Программа изменилась или недоступна. Выберите её заново.", "App changed or unavailable. Select it again."));
                }
            }
        } else {
            if let Some(w) = &self.chosen {
                label(ui, &format!("{}   →   {}", w.title, display(recipient)), semibold(14.), l.pal.text);
            }
            let warning = if recipient == s.me {
                t(
                    "Пока вы не нажмёте «Показать всем», окно видно только вам в Vitro.",
                    "Only you can view this window in Vitro until you select Share with all.",
                )
            } else {
                t(
                    "Участник сможет действовать от вашего имени, показывать окно и разрешать управление другим.",
                    "This person can act as you, share this window and grant control to others.",
                )
            };
            label(ui, warning, regular(13.), l.pal.warn);
            ui.add_space(14.);
            let confirm = if recipient == s.me {
                t("Открыть у себя", "Use this window")
            } else {
                t("Разрешить работу в окне", "Allow access to this window")
            };
            if primary_button(ui, l, confirm, vec2(ui.available_width(), 44.), self.chosen.is_some()).clicked() {
                let w = self.chosen.take().unwrap();
                if self.assign(r, recipient, w).is_ok() {
                    self.picker = false;
                    self.message = None;
                } else {
                    self.entries = choices();
                    self.message = Some(t("Окно изменилось или недоступно. Выберите его заново.", "Window changed or unavailable. Select it again."));
                }
            }
        }
        self.notice(ui, l);
    }
}

/// The standing permission of the host: a guest works in any window that
/// the host has open and chooses it without a question to the host. A
/// thread of its own keeps the list of each guest equal to the open windows,
/// also while the window of Vitro is minimized.
pub(crate) struct OpenAccess {
    on: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    // Guests that the host took out of the permission.
    barred: Arc<Mutex<BTreeSet<u64>>>,
}

impl OpenAccess {
    // The list follows a new window or another title within this time.
    const ROUND: Duration = Duration::from_millis(700);

    pub(crate) fn start(room: Arc<Room>, on: bool) -> Self {
        let access = Self { on: Arc::new(AtomicBool::new(on)), stop: Arc::new(AtomicBool::new(false)), barred: Arc::default() };
        let (on, stop, barred) = (access.on.clone(), access.stop.clone(), access.barred.clone());
        let _ = std::thread::Builder::new().name("vitro-open-access".into()).spawn(move || {
            let mut given = Given::default();
            let mut lit = Lit(false);
            while !stop.load(Ordering::Acquire) && !room.stopped() {
                lit.set(room.snapshot(room.owner()).is_some_and(|s| s.people.len() > 1));
                let barred = barred.lock().unwrap_or_else(|e| e.into_inner()).clone();
                given.round(&room, on.load(Ordering::Acquire), &barred);
                let until = Instant::now() + Self::ROUND;
                // A change of the permission takes effect at once.
                let was = on.load(Ordering::Acquire);
                while Instant::now() < until && !stop.load(Ordering::Acquire) && on.load(Ordering::Acquire) == was {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            given.round(&room, false, &BTreeSet::new());
        });
        access
    }

    pub(crate) fn enabled(&self) -> bool {
        self.on.load(Ordering::Acquire)
    }

    pub(crate) fn set(&self, on: bool) {
        self.on.store(on, Ordering::Release);
    }

    pub(crate) fn barred(&self, guest: u64) -> bool {
        self.barred.lock().unwrap_or_else(|e| e.into_inner()).contains(&guest)
    }

    pub(crate) fn bar(&self, guest: u64, barred: bool) {
        let mut list = self.barred.lock().unwrap_or_else(|e| e.into_inner());
        if barred {
            list.insert(guest);
        } else {
            list.remove(&guest);
        }
    }
}

impl Drop for OpenAccess {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

/// The work of a guest reaches the windows as messages, which Windows does
/// not count as activity. While a guest is in the room the display of the
/// host therefore stays on and the computer awake. Otherwise browsers stop
/// drawing when the display goes dark, and the room ends when the computer
/// goes to sleep. The request belongs to the thread that makes it.
struct Lit(bool);

impl Lit {
    fn set(&mut self, on: bool) {
        if self.0 != on {
            self.0 = on;
            let state = if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED } else { ES_CONTINUOUS };
            unsafe { SetThreadExecutionState(state) };
        }
    }
}

impl Drop for Lit {
    fn drop(&mut self) {
        self.set(false);
    }
}

// What the permission has put into the lists: per guest and window, the
// number of the entry and the window as it was seen last.
#[derive(Default)]
struct Given(BTreeMap<u64, BTreeMap<isize, (u64, Candidate)>>);

impl Given {
    fn round(&mut self, room: &Room, on: bool, barred: &BTreeSet<u64>) {
        let guests: Vec<u64> = if on {
            room.snapshot(room.owner())
                .map(|s| s.people.iter().map(|p| p.id).filter(|id| *id != room.owner() && !barred.contains(id)).collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        // The permission ended, for all or for one guest: the windows go
        // back to the host. An entry of a guest that left died with it.
        self.0.retain(|guest, entries| {
            if !guests.contains(guest) {
                for (program, _) in entries.values() {
                    room.revoke_program(*guest, *program);
                }
            }
            guests.contains(guest)
        });
        if guests.is_empty() {
            return;
        }
        let open = windows(true);
        for guest in guests {
            let entries = self.0.entry(guest).or_default();
            // The host can take a single entry away by hand.
            let listed: BTreeSet<u64> = room.programs(guest).iter().filter(|p| p.window).map(|p| p.id).collect();
            entries.retain(|_, (program, window)| {
                let stays = listed.contains(program) && open_still(window);
                if !stays {
                    room.revoke_program(guest, *program);
                }
                stays
            });
            for window in &open {
                match entries.get_mut(&window.handle) {
                    Some((program, seen)) => {
                        if seen.title != window.title && same(seen, window) {
                            room.rename_program(guest, *program, &window.title);
                            seen.title = window.title.clone();
                        }
                    }
                    // A window that someone works in already is not offered anew.
                    None if unsafe { GetPropW(HWND(window.handle as _), MARK).is_invalid() } => {
                        if let Some(program) = room.allow_window(guest, &window.title, standing(window.clone())) {
                            entries.insert(window.handle, (program, window.clone()));
                        }
                    }
                    None => {}
                }
            }
        }
    }
}

fn same(a: &Candidate, b: &Candidate) -> bool {
    (a.handle, a.pid, a.tid) == (b.handle, b.pid, b.tid) && a.class == b.class
}

// True while the window is the one that was listed and has not been closed
// or hidden. A minimized window stays in the list.
fn open_still(window: &Candidate) -> bool {
    let hwnd = HWND(window.handle as _);
    let mut pid = 0;
    unsafe {
        IsWindow(hwnd).as_bool()
            && IsWindowVisible(hwnd).as_bool()
            && GetWindowThreadProcessId(hwnd, Some(&mut pid)) == window.tid
            && pid == window.pid
            && GetAncestor(hwnd, GA_ROOT) == hwnd
    }
}

// Binds a list entry to one window of the host. The window is taken only
// when the guest chooses the entry, and is free again when the guest
// chooses another. The title may have changed since the list was made (a
// browser shows another tab), the window itself may not.
fn standing(window: Candidate) -> ProgramFactory {
    Arc::new(move || {
        let window = window.clone();
        let open: Factory = Arc::new(move |_| {
            let hwnd = HWND(window.handle as _);
            if !open_still(&window) {
                return Err(io::Error::other("Window closed"));
            }
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    // Bring it back without taking the keyboard from the host.
                    let _ = ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE);
                    let until = Instant::now() + Duration::from_millis(1500);
                    while IsIconic(hwnd).as_bool() && Instant::now() < until {
                        std::thread::sleep(Duration::from_millis(40));
                    }
                }
            }
            let now = describe(hwnd).filter(|now| same(now, &window)).ok_or_else(|| io::Error::other("Window unavailable"))?;
            Ok(Arc::new(Selected(Target::register(now)?)) as Arc<dyn Platform>)
        });
        open
    })
}

fn window_row(ui: &mut Ui, l: &Look, title: &str, selected: bool, enabled: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.), if enabled { Sense::click() } else { Sense::hover() });
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let hover = ui.ctx().animate_bool_with_time(resp.id.with("hover"), enabled && resp.hovered(), 0.12);
        let bg = if selected { theme::fade(l.pal.accent, 0.16) } else { theme::mix(l.pal.field, l.pal.glass_hover, hover) };
        p.rect_filled(rect, theme::cr(11.), bg);
        let outline = if selected { l.pal.accent } else { l.pal.field_rim };
        p.rect_stroke(rect, theme::cr(11.), egui::Stroke::new(1.0_f32, outline), egui::StrokeKind::Inside);
        let ink = if enabled { l.pal.text } else { l.pal.text3 };
        p.text(
            rect.left_center() + vec2(19., 0.),
            Align2::CENTER_CENTER,
            icon::APP_WINDOW,
            icons(18.),
            if selected { l.pal.accent } else { l.pal.text2 },
        );
        let inner = Rect::from_min_max(pos2(rect.left() + 37., rect.top()), pos2(rect.right() - 33., rect.bottom()));
        let mut job = egui::text::LayoutJob::simple_singleline(title.to_owned(), if selected { semibold(14.) } else { regular(14.) }, ink);
        job.wrap = egui::text::TextWrapping::truncate_at_width(inner.width());
        let text = p.layout_job(job);
        p.galley(pos2(inner.left(), inner.center().y - text.size().y * 0.5), text, ink);
        if selected {
            p.text(rect.right_center() - vec2(17., 0.), Align2::CENTER_CENTER, icon::CHECK, icons(17.), l.pal.accent);
        }
    }
    let resp = resp.on_hover_text(title);
    enabled && resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        team_test::{wait_frame, Fixture},
        theme,
    };
    use egui::{Event, Pos2, Rect};
    #[test]
    #[ignore = "Runs the local egui picker on two synthetic Windows controls"]
    fn picker_needs_confirmation_and_can_withdraw() {
        let fixture = Fixture::new();
        let room = Room::native("Host");
        let host = room.owner();
        let guest = room.join("Guest").unwrap();
        let ctx = Context::default();
        theme::install_fonts(&ctx);
        let look = Look { pal: theme::Pal::blend(1.), tex: theme::Tex::new(&ctx) };
        theme::apply_visuals(&ctx, &look.pal);
        let mut panel = Windows::default();
        let draw = |p: &mut Windows, events| {
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900., 640.))), events, ..Default::default() };
            ctx.run(input, |ctx| {
                p.draw(ctx, &look, &room, &room.snapshot(host).unwrap(), Lang::Ru);
            })
        };
        let click = |p: &mut Windows, title: &str| {
            for _ in 0..3 {
                draw(p, vec![]);
            }
            let frame = draw(p, vec![]);
            let pos = frame
                .shapes
                .iter()
                .find_map(|item| match &item.shape {
                    egui::Shape::Text(t) if t.galley.text() == title => Some(t.pos + t.galley.size() * 0.5),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("Missing {title}"));
            draw(p, vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                draw(p, vec![Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
            }
        };
        panel.show(guest);
        panel.entries = fixture.windows.clone();
        let title = &fixture.windows[0].title;
        click(&mut panel, title);
        assert!(panel.chosen.is_some());
        assert!(room.snapshot(guest).unwrap().window.is_none());
        click(&mut panel, "Разрешить работу в окне");
        assert!(!panel.active());
        wait_frame(&room, guest);
        assert_eq!(room.snapshot(guest).unwrap().window.as_ref(), Some(title));
        assert!(room.snapshot(host).unwrap().window.is_none());
        panel.show(guest);
        panel.entries = fixture.windows.clone();
        click(&mut panel, "Отключить окно");
        assert!(room.snapshot(guest).unwrap().window.is_none());
        assert!(panel.targets.is_empty());
        panel.show(host);
        panel.entries = fixture.windows.clone();
        click(&mut panel, title);
        assert!(!panel.manual);
        assert!(panel.prepared.is_some());
        assert!(room.snapshot(host).unwrap().app.is_none());
        click(&mut panel, "Открыть для команды");
        assert!(panel.automatic() && !panel.active());
        panel.sync(&room, &room.snapshot(host).unwrap(), Lang::Ru);
        wait_frame(&room, guest);
        assert!(room.snapshot(guest).unwrap().automatic);
        // After closing just the guest's app, choose one existing window
        // instead. Ending auto mode releases that window without closing it.
        room.command(guest, vitro_core::room::Command::Close);
        panel.sync(&room, &room.snapshot(host).unwrap(), Lang::Ru);
        panel.show(host);
        click(&mut panel, "Другая программа");
        assert!(panel.alternative);
        panel.entries = fixture.windows.clone();
        click(&mut panel, "Открытое окно");
        assert!(panel.manual);
        click(&mut panel, &fixture.windows[1].title);
        click(&mut panel, "Разрешить работу в окне");
        assert!(!panel.active());
        wait_frame(&room, guest);
        assert!(!room.snapshot(guest).unwrap().automatic);
        assert_eq!(panel.assigned(guest), Some(&fixture.windows[1]));
        assert_eq!(panel.assigned(host), Some(&fixture.windows[0]));
        panel.show(host);
        click(&mut panel, "Закрыть окна гостей");
        assert!(panel.automatic() && room.snapshot(guest).unwrap().window.is_some());
        click(&mut panel, "Да, закрыть окна гостей");
        assert!(!panel.automatic() && !panel.active());
        assert!(room.snapshot(host).unwrap().window.is_none());
        assert!(room.snapshot(guest).unwrap().window.is_none());
        assert!(describe(fixture.windows[0].hwnd()).is_some());
        assert!(describe(fixture.windows[1].hwnd()).is_some());
        panel.show(host);
        panel.entries = fixture.windows.clone();
        click(&mut panel, "По списку");
        assert!(panel.catalog);
        click(&mut panel, title);
        assert!(room.programs(guest).is_empty());
        click(&mut panel, "Разрешить программу");
        let granted = room.snapshot(guest).unwrap().programs;
        assert_eq!(granted.len(), 1);
        assert!(!granted[0].running);
        assert!(room.programs(host).is_empty());
        assert!(panel.start_auto(&room, fixture.windows[0].clone()).is_err());
        room.command(guest, vitro_core::room::Command::UseProgram(granted[0].id));
        wait_frame(&room, guest);
        assert!(room.programs(guest)[0].active);
        room.revoke_program(guest, granted[0].id);
        assert!(room.programs(guest).is_empty());
        assert!(room.snapshot(guest).unwrap().window.is_none());
        assert!(describe(fixture.windows[0].hwnd()).is_some());
        room.stop();
    }
}

// Runs under Wine too: it needs only windows of a helper process, no capture.
#[cfg(test)]
mod access_tests {
    use super::*;
    use std::process::{Child, Command};
    use vitro_core::room::Command as Act;
    use windows::core::{w, HSTRING};

    struct Helper {
        child: Child,
        hwnd: HWND,
    }

    impl Helper {
        fn new(title: &str) -> Self {
            let mut proc = Command::new(std::env::current_exe().unwrap());
            proc.args(["--ignored", "--exact", "window_input::tests::fixture_process"]).env("VITRO_INPUT_WINDOW", title);
            use std::os::windows::process::CommandExt;
            proc.creation_flags(0x08000000);
            let child = proc.spawn().unwrap();
            let end = Instant::now() + Duration::from_secs(20);
            loop {
                if let Ok(hwnd) = unsafe { FindWindowW(w!("VitroInputProbe"), &HSTRING::from(title)) } {
                    if describe(hwnd).is_some() {
                        return Self { child, hwnd };
                    }
                }
                assert!(Instant::now() < end, "test window did not appear");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        fn handle(&self) -> isize {
            self.hwnd.0 as isize
        }
        fn marked(&self) -> bool {
            unsafe { !GetPropW(self.hwnd, MARK).is_invalid() }
        }
    }

    impl Drop for Helper {
        fn drop(&mut self) {
            unsafe {
                let _ = PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(8);
        while !done() {
            assert!(Instant::now() < end, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    #[test]
    #[ignore = "Temporary Win32 test windows only"]
    fn full_access_lists_the_open_windows_follows_them_and_binds_one_at_a_time() {
        LENIENT.store(true, Ordering::Relaxed);
        let tag = std::process::id();
        let (first, second) = (format!("Vitro access {tag} A"), format!("Vitro access {tag} B"));
        let a = Helper::new(&first);
        let b = Helper::new(&second);
        let room = Room::native("host");
        let guest = room.join("guest").unwrap();
        room.command(guest, Act::Hello(u32::MAX));
        let titles = |id: u64| -> Vec<String> { room.programs(id).into_iter().filter(|p| p.window).map(|p| p.name).collect() };
        let nobody = BTreeSet::new();
        let mut given = Given::default();

        // Without the permission nothing is listed.
        given.round(&room, false, &nobody);
        assert!(titles(guest).is_empty());
        given.round(&room, true, &nobody);
        assert!(titles(guest).contains(&first) && titles(guest).contains(&second), "{:?}", titles(guest));
        let entry = |given: &Given, id: u64, window: &Helper| given.0[&id][&window.handle()].clone();
        let (number, _) = entry(&given, guest, &a);
        // A second look adds nothing twice.
        let count = titles(guest).len();
        given.round(&room, true, &nobody);
        assert_eq!(titles(guest).len(), count);

        // Another title (another tab): the same entry, renamed.
        let renamed = format!("Vitro access {tag} A, tab 2");
        unsafe { SetWindowTextW(a.hwnd, &HSTRING::from(&renamed)) }.unwrap();
        until("the new title is there", || describe(a.hwnd).is_some_and(|c| c.title == renamed));
        given.round(&room, true, &nobody);
        assert!(titles(guest).contains(&renamed) && !titles(guest).contains(&first));
        assert_eq!(entry(&given, guest, &a).0, number);

        // The entry is bound to the window as it is now, though the list
        // was made under the old title. Only one can work in it at a time.
        let stale = Candidate { title: first.clone(), ..entry(&given, guest, &a).1 };
        let held = standing(stale.clone())()(false);
        assert!(held.is_ok() && a.marked());
        assert!(standing(stale.clone())()(false).is_err());
        // A window in use is not offered to someone new, and comes later.
        let late = room.join("late").unwrap();
        room.command(late, Act::Hello(u32::MAX));
        given.round(&room, true, &nobody);
        assert!(titles(late).contains(&second) && !titles(late).contains(&renamed));
        drop(held);
        assert!(!a.marked());
        given.round(&room, true, &nobody);
        assert!(titles(late).contains(&renamed));

        // A minimized window stays in the list and comes back when chosen,
        // without becoming the active window of the host.
        unsafe {
            let _ = ShowWindowAsync(b.hwnd, SW_MINIMIZE);
        }
        until("the window is minimized", || unsafe { IsIconic(b.hwnd).as_bool() });
        given.round(&room, true, &nobody);
        assert!(titles(guest).contains(&second));
        let restored = standing(entry(&given, guest, &b).1)()(false);
        assert!(restored.is_ok() && b.marked() && unsafe { !IsIconic(b.hwnd).as_bool() });
        drop(restored);

        // One guest is taken out: only that list empties.
        given.round(&room, true, &BTreeSet::from([late]));
        assert!(titles(late).is_empty() && titles(guest).contains(&second));
        // An entry that the host removed by hand is not kept as if it were there.
        room.revoke_program(guest, number);
        given.round(&room, true, &BTreeSet::from([late]));
        assert!(!given.0[&guest].values().any(|(program, _)| *program == number));

        // A closed window leaves the list.
        unsafe {
            let _ = PostMessageW(b.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        until("the window is closed", || unsafe { !IsWindow(b.hwnd).as_bool() });
        given.round(&room, true, &nobody);
        assert!(!titles(guest).contains(&second) && !titles(late).contains(&second));
        // The permission ends: every window goes back to the host.
        given.round(&room, false, &nobody);
        assert!(titles(guest).is_empty() && titles(late).is_empty() && given.0.is_empty());
    }
}
