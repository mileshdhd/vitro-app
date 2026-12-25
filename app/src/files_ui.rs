//! The panel beside the remote screen: files on their way in either
//! direction, and the folders of the other computer to take files from.
use crate::i18n::{self, Tr};
use crate::platform;
use crate::theme::{cr, fade, icons, regular, semibold, Look};
use crate::widgets::*;
use egui::{pos2, vec2, Align, Align2, Context, CursorIcon, Id, Layout, Rect, Sense, Stroke, Ui, UiBuilder};
use egui_phosphor::regular as icon;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use vitro_core::msg::{FsEntry, Msg};
use vitro_core::session::{Transfer, TransferState, ViewerSession};

pub struct FilesPanel {
    pub open: bool,
    /// Which list is shown: 0 = files on their way, 1 = the other computer.
    pub tab: usize,
    ctx: Context,
    /// Files chosen in the dialog that the session has not taken yet.
    picked: Arc<Mutex<Vec<PathBuf>>>,
    /// The dialog is open.
    picking: Arc<AtomicBool>,
    /// The folder of the other computer on show; empty = its starting points.
    path: String,
    parent: String,
    entries: Vec<FsEntry>,
    /// A folder was asked for and the answer has not come yet.
    waiting: bool,
    /// The folder asked for last could not be read.
    failed: bool,
    /// Something has been listed already.
    listed: bool,
}

/// The folder a file lies in, whichever computer the path is from.
fn folder_of(path: &str) -> &str {
    match path.rfind(['\\', '/']) {
        Some(0) => &path[..1],
        Some(at) => &path[..at],
        None => path,
    }
}

/// The last part of a path, whichever computer it is from.
fn last_part(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['\\', '/']);
    match trimmed.rfind(['\\', '/']) {
        Some(at) => &trimmed[at + 1..],
        None if trimmed.is_empty() => path,
        None => trimmed,
    }
}

impl FilesPanel {
    pub fn new(ctx: Context) -> FilesPanel {
        FilesPanel {
            open: false,
            tab: 0,
            ctx,
            picked: Arc::new(Mutex::new(Vec::new())),
            picking: Arc::new(AtomicBool::new(false)),
            path: String::new(),
            parent: String::new(),
            entries: Vec::new(),
            waiting: false,
            failed: false,
            listed: false,
        }
    }

    /// The other computer answered a request for a folder.
    pub fn listing(&mut self, path: String, parent: String, ok: bool, entries: Vec<FsEntry>) {
        self.waiting = false;
        self.failed = !ok;
        if ok {
            (self.path, self.parent, self.entries, self.listed) = (path, parent, entries, true);
        }
    }

    /// Files the person chose in the dialog since the last call.
    pub fn take_picked(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut *self.picked.lock().unwrap())
    }

    fn ask(&mut self, v: &ViewerSession, path: &str) {
        v.send(Msg::FsList { path: path.to_string() });
        self.waiting = true;
        self.failed = false;
    }

    fn pick(&self, tr: &Tr) {
        if self.picking.swap(true, Ordering::SeqCst) {
            return;
        }
        let (picked, picking, ctx) = (self.picked.clone(), self.picking.clone(), self.ctx.clone());
        platform::pick_files(
            tr.files_send.trim_end_matches('…').to_string(),
            Box::new(move |files| {
                picked.lock().unwrap().extend(files);
                picking.store(false, Ordering::SeqCst);
                ctx.request_repaint();
            }),
        );
    }

    pub fn show(&mut self, ui: &mut Ui, l: &Look, tr: &Tr, v: &ViewerSession, allowed: bool) {
        let rect = ui.max_rect();
        ui.painter().vline(rect.left() + 0.5, rect.y_range(), Stroke::new(1.0_f32, l.pal.hairline));
        let inner = Rect::from_min_max(pos2(rect.left() + 16.0, rect.top()), pos2(rect.right() - 12.0, rect.bottom() - 10.0));
        let mut child = ui.new_child(UiBuilder::new().id_salt("files-inner").max_rect(inner).layout(Layout::top_down(Align::Min)));
        let ui = &mut child;
        let width = inner.width();

        ui.add_space(9.0);
        let (head, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
        ui.painter().text(head.left_center(), Align2::LEFT_CENTER, tr.files_title, semibold(16.0), l.pal.text);
        let close = Rect::from_min_size(pos2(head.right() - 30.0, head.top() + 1.0), vec2(30.0, 30.0));
        if icon_button_at(ui, l, close, Id::new("files-close"), icon::X, "", false).clicked() {
            self.open = false;
        }
        ui.add_space(10.0);

        if !allowed {
            label(ui, tr.files_off, regular(13.5), l.pal.text2);
            return;
        }

        if platform::can_pick_files() {
            if glass_button(ui, l, Some(icon::UPLOAD_SIMPLE), tr.files_send, Tone::Normal).clicked() {
                self.pick(tr);
            }
            ui.add_space(8.0);
        }
        label(ui, tr.files_drop_hint, regular(12.5), l.pal.text3);
        ui.add_space(14.0);
        segmented(ui, l, "files-tab", &mut self.tab, &[tr.files_tab_transfers, tr.files_tab_remote], width);
        ui.add_space(12.0);
        ui.spacing_mut().item_spacing.y = 0.0;

        if self.tab == 0 {
            self.transfers(ui, l, tr, v, width);
        } else {
            self.remote(ui, l, tr, v, width);
        }
    }

    fn transfers(&mut self, ui: &mut Ui, l: &Look, tr: &Tr, v: &ViewerSession, width: f32) {
        let (_, list) = v.transfers();
        let footer = 38.0;
        let height = (ui.available_height() - footer).max(60.0);
        if list.is_empty() {
            let (area, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
            ui.painter().text(area.left_top() + vec2(0.0, 10.0), Align2::LEFT_CENTER, tr.files_none, regular(13.5), l.pal.text3);
        } else {
            egui::ScrollArea::vertical().id_salt("transfers").max_height(height).auto_shrink([false, false]).show(ui, |ui| {
                // The newest on top.
                for t in list.iter().rev() {
                    self.transfer_row(ui, l, tr, v, t, width - 10.0);
                }
            });
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 18.0;
            if link(ui, l, tr.files_open_downloads, None, l.pal.text2).clicked() {
                platform::open_folder(&platform::downloads_dir());
            }
            if list.iter().any(|t| t.state != TransferState::Running) && link(ui, l, tr.files_clear, None, l.pal.text2).clicked() {
                v.forget_finished();
            }
        });
    }

    fn transfer_row(&self, ui: &mut Ui, l: &Look, tr: &Tr, v: &ViewerSession, t: &Transfer, width: f32) {
        let (row, resp) = ui.allocate_exact_size(vec2(width, 58.0), Sense::hover());
        if !ui.is_rect_visible(row) {
            return;
        }
        let id = Id::new(("transfer", t.up, t.id));
        let glyph = if t.up { icon::ARROW_UP } else { icon::ARROW_DOWN };
        let tint = match t.state {
            TransferState::Running => l.pal.accent,
            TransferState::Saved(_) => l.pal.ok,
            TransferState::Failed => l.pal.bad,
        };
        ui.painter().text(pos2(row.left() + 9.0, row.top() + 17.0), Align2::CENTER_CENTER, glyph, icons(16.0), tint);

        let text_left = row.left() + 26.0;
        let button = Rect::from_min_size(pos2(row.right() - 28.0, row.top() + 3.0), vec2(28.0, 28.0));
        let mut text_right = row.right();
        let mut full = String::new();
        let second = match &t.state {
            TransferState::Running => {
                text_right = button.left() - 6.0;
                if icon_button_at(ui, l, button, id.with("cancel"), icon::X, tr.files_cancel, false).clicked() {
                    v.cancel(t.id, t.up);
                }
                let part = if t.size == 0 { 0.0 } else { (t.done as f64 / t.size as f64) as f32 };
                let bar = Rect::from_min_size(pos2(text_left, row.top() + 49.0), vec2(row.right() - text_left, 4.0));
                ui.painter().rect_filled(bar, cr(2.0), l.pal.trough);
                let done = Rect::from_min_size(bar.min, vec2(bar.width() * part.clamp(0.0, 1.0), bar.height()));
                ui.painter().rect_filled(done, cr(2.0), l.pal.accent);
                (tr.files_progress.replacen("{}", &i18n::size_text(tr, t.done), 1).replacen("{}", &i18n::size_text(tr, t.size), 1), l.pal.text3)
            }
            TransferState::Saved(path) => {
                full = path.clone();
                if t.up {
                    (tr.files_saved_there.replace("{}", folder_of(path)), l.pal.text3)
                } else {
                    text_right = button.left() - 6.0;
                    if icon_button_at(ui, l, button, id.with("show"), icon::FOLDER_OPEN, tr.files_show, false).clicked() {
                        platform::reveal(Path::new(path));
                    }
                    (tr.files_saved_here.replace("{}", folder_of(path)), l.pal.text3)
                }
            }
            TransferState::Failed => (tr.files_failed.to_string(), l.pal.bad),
        };
        let clip = Rect::from_min_max(pos2(text_left, row.top()), pos2(text_right, row.bottom()));
        let p = ui.painter().with_clip_rect(clip);
        p.text(pos2(text_left, row.top() + 17.0), Align2::LEFT_CENTER, &t.name, regular(13.5), l.pal.text);
        p.text(pos2(text_left, row.top() + 36.0), Align2::LEFT_CENTER, second.0, regular(12.0), second.1);
        let hint = if full.is_empty() { t.name.clone() } else { full };
        resp.on_hover_text(hint);
    }

    fn remote(&mut self, ui: &mut Ui, l: &Look, tr: &Tr, v: &ViewerSession, width: f32) {
        if !self.listed && !self.waiting && !self.failed {
            self.ask(v, "");
        }
        // Where we are, with the way up and a button to read it again.
        let (head, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
        let mut text_left = head.left();
        if !self.path.is_empty() {
            let up = Rect::from_min_size(head.min + vec2(0.0, 2.0), vec2(28.0, 28.0));
            if icon_button_at(ui, l, up, Id::new("files-up"), icon::ARROW_UP, tr.files_up, false).clicked() {
                let parent = self.parent.clone();
                self.ask(v, &parent);
            }
            text_left = up.right() + 8.0;
        }
        let again = Rect::from_min_size(pos2(head.right() - 28.0, head.top() + 2.0), vec2(28.0, 28.0));
        if self.waiting {
            spinner(ui, again.center(), 7.0, l.pal.text3);
        } else if icon_button_at(ui, l, again, Id::new("files-again"), icon::ARROWS_CLOCKWISE, "", false).clicked() {
            let path = self.path.clone();
            self.ask(v, &path);
        }
        let name = if self.path.is_empty() { tr.files_places } else { last_part(&self.path) };
        let clip = Rect::from_min_max(pos2(text_left, head.top()), pos2(again.left() - 6.0, head.bottom()));
        ui.painter().with_clip_rect(clip).text(pos2(text_left, head.center().y), Align2::LEFT_CENTER, name, semibold(14.0), l.pal.text);
        if !self.path.is_empty() {
            ui.interact(clip, Id::new("files-where"), Sense::hover()).on_hover_text(&self.path);
        }
        ui.add_space(6.0);

        if self.failed {
            label(ui, tr.files_cant_list, regular(13.0), l.pal.warn);
            ui.add_space(8.0);
        }
        if !self.listed {
            if self.waiting {
                label(ui, tr.files_loading, regular(13.5), l.pal.text3);
            }
            return;
        }
        if self.entries.is_empty() {
            label(ui, tr.files_empty_dir, regular(13.5), l.pal.text3);
            return;
        }

        let row_h = 34.0;
        let mut open: Option<usize> = None;
        let count = self.entries.len();
        egui::ScrollArea::vertical().id_salt("remote-files").auto_shrink([false, false]).show_rows(ui, row_h, count, |ui, range| {
            for i in range {
                let e = &self.entries[i];
                let (row, resp) = ui.allocate_exact_size(vec2(width - 10.0, row_h), Sense::click());
                let hover = ui.ctx().animate_bool_with_time(resp.id.with("hover"), resp.hovered(), 0.1);
                if hover > 0.0 {
                    ui.painter().rect_filled(row, cr(9.0), fade(l.pal.glass_hover, hover));
                }
                let (glyph, ink) = if e.dir { (icon::FOLDER_SIMPLE, l.pal.accent) } else { (icon::FILE, l.pal.text3) };
                ui.painter().text(pos2(row.left() + 15.0, row.center().y), Align2::CENTER_CENTER, glyph, icons(17.0), ink);
                let mut text_right = row.right() - 8.0;
                if !e.dir {
                    // The size gives way to the word of what a click does.
                    let size = i18n::size_text(tr, e.size);
                    let at = pos2(row.right() - 8.0, row.center().y);
                    let shown = ui.painter().text(at, Align2::RIGHT_CENTER, size, regular(12.0), fade(l.pal.text3, 1.0 - hover));
                    if hover > 0.0 {
                        ui.painter().text(at, Align2::RIGHT_CENTER, icon::DOWNLOAD_SIMPLE, icons(16.0), fade(l.pal.text, hover));
                    }
                    text_right = shown.left() - 8.0;
                }
                let clip = Rect::from_min_max(pos2(row.left() + 32.0, row.top()), pos2(text_right, row.bottom()));
                ui.painter().with_clip_rect(clip).text(pos2(clip.left(), row.center().y), Align2::LEFT_CENTER, &e.name, regular(13.5), l.pal.text);
                let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                let resp = if e.dir { resp } else { resp.on_hover_text(format!("{}: {}", tr.files_download, e.name)) };
                if resp.clicked() {
                    open = Some(i);
                }
            }
        });
        if let Some(i) = open {
            let e = self.entries[i].clone();
            if e.dir {
                self.ask(v, &e.path);
            } else {
                v.download(e.path, e.name, e.size);
                self.tab = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_of_either_system_are_taken_apart() {
        assert_eq!(folder_of("C:\\Users\\me\\Downloads\\Vitro\\a.txt"), "C:\\Users\\me\\Downloads\\Vitro");
        assert_eq!(folder_of("/home/me/a.txt"), "/home/me");
        assert_eq!(folder_of("/a.txt"), "/");
        assert_eq!(folder_of("a.txt"), "a.txt");
        assert_eq!(last_part("C:\\Users\\me"), "me");
        assert_eq!(last_part("C:\\"), "C:");
        assert_eq!(last_part("/home/me/"), "me");
        assert_eq!(last_part("/"), "/");
        assert_eq!(last_part("D:"), "D:");
    }
}
