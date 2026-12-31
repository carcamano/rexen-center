//! The Console tab (`VNCTabView` / `XSVNCScreen` in the original): the
//! remote screen drawn from the backend's framebuffer, keyboard and mouse
//! input, the cursor, Send Ctrl+Alt+Del, Scale, Undock (its own window) and
//! Fullscreen, clipboard text both ways, and the power-state messages when
//! the VM does not run.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use egui::{
    Button, Color32, ColorImage, Context, CursorIcon, Event, EventFilter, Id, Pos2, Rect, RichText,
    Sense, TextureHandle, TextureOptions, Ui, Vec2, ViewportBuilder, ViewportCommand, ViewportId,
};
use xapi::{VmOperations, VmPowerState};
use xen_core::console::{self, ConsoleEvent, ConsoleHandle, ConsoleStatus, ConsoleTarget};
use xen_core::consoles::{self, DEFAULT_SSH_USER, SshState};
use xen_core::{BackendHandle, Command, ConnectionId, ConnectionView, VmAction};
use xen_vnc::{Cursor, GuestLayout, Input, KeyCode};

use crate::console_keys::{self, Keyboard, LocalKey, Shortcut};
use crate::console_paste::{self, Plan, Target, Typing};
use crate::controls::{ButtonRole, dialog_buttons};
use crate::i18n::fill;
use crate::tab_strings::tab_strings;
use crate::window_frame::WindowFrame;

/// Which console: a connection's VM or host.
pub type ConsoleKey = (ConnectionId, ConsoleTarget);

/// Maps a point of the drawn console to a framebuffer pixel (the mouse
/// position the guest gets). `image` is where the framebuffer
/// (`fb_width` × `fb_height`) is drawn, at any scale.
pub fn framebuffer_point(pos: Pos2, image: Rect, fb_width: u16, fb_height: u16) -> (u16, u16) {
    let fx = ((pos.x - image.min.x) / image.width() * f32::from(fb_width)).floor();
    let fy = ((pos.y - image.min.y) / image.height() * f32::from(fb_height)).floor();
    let clamp = |v: f32, max: u16| v.clamp(0.0, f32::from(max.saturating_sub(1))) as u16;
    (clamp(fx, fb_width), clamp(fy, fb_height))
}

/// Where a `fb` framebuffer goes inside `available`: scaled to fit (keeping
/// the aspect ratio, centred) or at one framebuffer pixel per screen pixel.
pub fn image_rect(available: Rect, fb: Vec2, scale: bool, pixels_per_point: f32) -> Rect {
    let size = if scale {
        let factor = (available.width() / fb.x).min(available.height() / fb.y);
        fb * factor.max(0.01)
    } else {
        fb / pixels_per_point
    };
    let offset = ((available.size() - size) * 0.5).max(Vec2::ZERO);
    Rect::from_min_size(available.min + offset, size)
}

/// Mouse buttons as RFB numbers them.
fn button_mask(ui: &Ui) -> u8 {
    ui.input(|i| {
        u8::from(i.pointer.primary_down())
            | u8::from(i.pointer.middle_down()) << 1
            | u8::from(i.pointer.secondary_down()) << 2
    })
}

/// What the user asked of the console while drawing it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Requests {
    pub fullscreen: bool,
    pub dock: bool,
}

/// One open console and its drawing state.
pub struct ConsoleView {
    pub handle: ConsoleHandle,
    /// The console widget's id (stable while the console is open).
    pub id: Id,
    texture: Option<TextureHandle>,
    texture_smooth: bool,
    generation: u64,
    cursor: Option<(u64, TextureHandle, Arc<Cursor>)>,
    keyboard: Keyboard,
    buttons: u8,
    last_pointer: Option<(u16, u16)>,
    focused: bool,
    /// Where the framebuffer was drawn last (screen points).
    pub image: Option<Rect>,
    /// Wheel movement not yet sent (points).
    wheel: f32,
    /// The egui pass it was last drawn in (drawn once per pass, even when
    /// it moves between its window and the tab during one).
    drawn_pass: Option<u64>,
    /// View > Console Statistics: the session's numbers in the corner.
    pub statistics: bool,
    /// The statistics' lines and when they were read.
    statistics_text: Option<(std::time::Instant, Vec<String>)>,
    /// The guest's keyboard layout; none: the same as the local one, keys
    /// go by position.
    layout: Option<GuestLayout>,
    /// Drawn since [`Consoles::release_hidden`] last looked.
    drawn: bool,
    /// The session the keys were sent in.
    session: u64,
    /// Something to tell the user over the console, and since when it
    /// shows.
    note: Option<(Option<std::time::Instant>, &'static str)>,
    /// Paste as Keystrokes, from the click until the last key.
    paste: Option<Paste>,
    /// The guest's layout answered in its question, offered again.
    paste_layout: Option<GuestLayout>,
    /// Take the keyboard once the click that asked for it is handled: a
    /// click outside the console takes it away.
    take_focus: bool,
}

/// Where a Paste as Keystrokes stands.
enum Paste {
    /// The system was asked for the clipboard then.
    Asked(std::time::Instant),
    /// The user is asked first. `ask_layout`: the guest's layout is not
    /// known, and there is no plan until it is chosen.
    Question {
        text: String,
        ask_layout: bool,
        plan: Option<Plan>,
    },
    Typing(Typing),
}

/// How long the clipboard has to answer: nothing comes when it is empty.
const CLIPBOARD_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// From how many characters on the progress shows.
const SHOW_PROGRESS: usize = 40;

/// How many characters that cannot be typed the question lists.
const LISTED: usize = 20;

/// How long a [`ConsoleView`]'s note shows.
const NOTE_FOR: std::time::Duration = std::time::Duration::from_secs(5);

/// The Paste as Keystrokes button; whether it was clicked.
fn paste_button(ui: &mut Ui, enabled: bool) -> bool {
    let t = tab_strings();
    ui.add_enabled(enabled, Button::new(t.con_paste_keys))
        .on_hover_text(t.con_paste_hint)
        .clicked()
}

/// The name of a guest's keyboard layout.
pub fn layout_name(layout: Option<GuestLayout>) -> &'static str {
    let t = tab_strings();
    match layout {
        None => t.con_keyboard_same,
        Some(GuestLayout::Us) => t.con_keyboard_us,
        Some(GuestLayout::Abnt2) => t.con_keyboard_abnt2,
    }
}

/// How often the statistics in the corner are read again.
const STATISTICS_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

/// The lines of View > Console Statistics for `stats`.
pub fn statistics_lines(stats: &xen_vnc::Snapshot) -> Vec<String> {
    let t = tab_strings();
    if stats.updates == 0 {
        return vec![t.con_stats_waiting.to_owned()];
    }
    let millis = |d: Option<std::time::Duration>| match d {
        Some(d) => format!("{:.0}", d.as_secs_f64() * 1000.0),
        None => "-".to_owned(),
    };
    let per_update =
        |d: std::time::Duration| format!("{:.1}", d.as_secs_f64() * 1000.0 / stats.updates as f64);
    let mut lines = vec![
        fill(
            t.con_stats_rate,
            &[
                ("updates", &format!("{:.0}", stats.updates_per_second)),
                (
                    "kilobytes",
                    &format!("{:.0}", stats.bytes_per_second / 1000.0),
                ),
            ],
        ),
        fill(
            t.con_stats_interval,
            &[
                ("median", &millis(stats.interval_median)),
                ("p95", &millis(stats.interval_p95)),
            ],
        ),
        fill(
            t.con_stats_times,
            &[
                ("decode", &per_update(stats.decode_time)),
                ("upload", &per_update(stats.upload_time)),
            ],
        ),
    ];
    if let Some(e) = stats.main_encoding() {
        lines.push(fill(t.con_stats_encoding, &[("encoding", &e.name())]));
    }
    lines
}

/// Points of wheel movement per wheel "click" sent to the guest.
const WHEEL_STEP: f32 = 40.0;

impl ConsoleView {
    pub fn new(handle: ConsoleHandle) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self {
            handle,
            id: Id::unique(("vnc-console", n)),
            texture: None,
            texture_smooth: false,
            generation: u64::MAX,
            cursor: None,
            keyboard: Keyboard::default(),
            buttons: 0,
            last_pointer: None,
            focused: false,
            image: None,
            wheel: 0.0,
            drawn_pass: None,
            statistics: false,
            statistics_text: None,
            layout: None,
            drawn: false,
            session: 0,
            note: None,
            paste: None,
            paste_layout: None,
            take_focus: false,
        }
    }

    fn tell(&mut self, note: &'static str) {
        self.note = Some((None, note));
    }

    fn typing(&self) -> bool {
        matches!(self.paste, Some(Paste::Typing(_)))
    }

    /// Gives up a paste that is under way: the console went away, or is
    /// not looked at.
    fn abandon_paste(&mut self) {
        if self.typing() {
            self.tell(tab_strings().con_paste_stopped);
        }
        self.paste = None;
    }

    /// Whether Paste as Keystrokes can start.
    fn can_paste(&self) -> bool {
        self.paste.is_none() && matches!(self.handle.status(), ConsoleStatus::Connected { .. })
    }

    /// Starts Paste as Keystrokes: asks the system for the clipboard, which
    /// answers to the window drawn now.
    fn ask_clipboard(&mut self, ctx: &Context) {
        self.paste = Some(Paste::Asked(std::time::Instant::now()));
        self.note = None;
        self.take_focus = true;
        ctx.send_viewport_cmd(ViewportCommand::RequestPaste);
    }

    /// The clipboard's text arrived: types it, or asks first.
    fn paste_text(&mut self, text: &str) {
        let text = console_paste::normalize(text);
        let scancodes = self.handle.screen().lock().scancodes;
        let target = if scancodes {
            // Same as Mine: this computer's layout, if it says which.
            let layout = self.layout.or_else(console_paste::local_layout);
            layout.map(Target::Layout)
        } else {
            Some(Target::Keysyms)
        };
        let ask_layout = target.is_none();
        let target = target.or(self.paste_layout.map(Target::Layout));
        match target.map(|target| Plan::new(&text, target)) {
            Some(plan) if !ask_layout && !plan.needs_question() => self.type_plan(plan),
            plan => {
                self.paste = Some(Paste::Question {
                    text,
                    ask_layout,
                    plan,
                });
            }
        }
    }

    fn type_plan(&mut self, plan: Plan) {
        // Nothing held here goes with the keys typed.
        self.release_input();
        let typing = Typing::new(plan, std::time::Instant::now());
        self.paste = Some(Paste::Typing(typing));
    }

    /// Takes a paste one frame further.
    fn paste_frame(&mut self, ui: &mut Ui) {
        let connected = matches!(self.handle.status(), ConsoleStatus::Connected { .. });
        if self.paste.is_some() && !connected {
            self.abandon_paste();
        }
        let now = std::time::Instant::now();
        match &mut self.paste {
            None => {}
            Some(Paste::Asked(since)) => {
                let waited = since.elapsed();
                // Taken out, so that nothing else pastes it as well.
                let mut answer = None;
                ui.input_mut(|i| {
                    i.events.retain(|e| match e {
                        Event::Paste(text) => {
                            answer = Some(text.clone());
                            false
                        }
                        Event::PasteImage(_) => {
                            answer = Some(String::new());
                            false
                        }
                        _ => true,
                    });
                });
                match answer {
                    Some(text) if !text.is_empty() => {
                        self.paste_text(&text);
                        ui.ctx().request_repaint();
                    }
                    None if waited < CLIPBOARD_WAIT => {
                        ui.ctx().request_repaint_after(CLIPBOARD_WAIT - waited);
                    }
                    _ => {
                        self.paste = None;
                        self.tell(tab_strings().con_paste_empty);
                    }
                }
            }
            Some(Paste::Question { .. }) => self.paste_question(ui.ctx()),
            Some(Paste::Typing(typing)) => {
                for input in typing.due(now) {
                    self.handle.send(input);
                }
                if typing.is_done() {
                    self.paste = None;
                } else {
                    ui.ctx().request_repaint_after(typing.wait(now));
                    // A covered window is not drawn, and would stop typing.
                    let draw = ViewportCommand::RequestPaintWhileHidden;
                    ui.ctx().send_viewport_cmd_to(ViewportId::ROOT, draw);
                }
            }
        }
    }

    /// The question before typing: the guest's layout when it is not
    /// known, the line ends, and what cannot be typed.
    fn paste_question(&mut self, ctx: &Context) {
        let t = tab_strings();
        let Some(Paste::Question {
            text,
            ask_layout,
            plan,
        }) = &mut self.paste
        else {
            return;
        };
        // The keys are the question's, not the guest's.
        ctx.memory_mut(|m| m.surrender_focus(self.id));
        let (mut ok, mut cancel) = (false, ctx.input(|i| i.key_pressed(egui::Key::Escape)));
        crate::window_frame::dialog_window(t.con_paste_keys)
            .id(self.id.with("paste-question"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_width(420.0);
                if *ask_layout {
                    ui.label(t.con_paste_which);
                    for layout in GuestLayout::ALL.iter().copied() {
                        let chosen = self.paste_layout == Some(layout);
                        let name = layout_name(Some(layout));
                        if ui.radio(chosen, name).clicked() {
                            self.paste_layout = Some(layout);
                            *plan = Some(Plan::new(text, Target::Layout(layout)));
                        }
                    }
                    ui.add_space(6.0);
                }
                if let Some(plan) = plan {
                    match plan.line_ends {
                        0 => {}
                        1 => {
                            ui.label(t.con_paste_one_line_end);
                        }
                        n => {
                            let n = n.to_string();
                            ui.label(fill(t.con_paste_line_ends, &[("count", &n)]));
                        }
                    }
                    if !plan.missing.is_empty() {
                        ui.colored_label(ui.visuals().warn_fg_color, t.con_paste_missing);
                        let listed = plan.missing.iter().take(LISTED);
                        let mut list: Vec<String> =
                            listed.map(|c| console_paste::describe(*c)).collect();
                        if let Some(more @ 1..) = plan.missing.len().checked_sub(LISTED) {
                            list.push(fill(t.con_paste_more, &[("count", &more.to_string())]));
                        }
                        ui.label(list.join(", "));
                    }
                    ui.label(fill(
                        t.con_paste_size,
                        &[
                            ("count", &plan.len().to_string()),
                            (
                                "seconds",
                                &plan.duration.as_secs_f32().ceil().max(1.0).to_string(),
                            ),
                        ],
                    ));
                }
                let some = plan.as_ref().is_some_and(|p| p.len() > 0);
                let text = match plan {
                    Some(plan) if !plan.missing.is_empty() => t.con_paste_type_without,
                    _ => t.con_paste_type,
                };
                // A row of its own for each text: the buttons' places come
                // from the widths of the frame before, and a longer text in
                // them would leave the window wider for good.
                ui.push_id(text, |ui| {
                    dialog_buttons(ui, |row| {
                        ok = row
                            .add_enabled(ButtonRole::Primary, some, Button::new(text))
                            .clicked();
                        cancel |= row.button(ButtonRole::Cancel, t.con_paste_cancel).clicked();
                    });
                });
            });
        if ok && let Some(plan) = plan.take() {
            self.type_plan(plan);
        } else if cancel {
            self.paste = None;
        } else {
            return;
        }
        self.take_focus = true;
        ctx.request_repaint();
    }

    /// Lets go of every key and mouse button in the guest.
    fn release_input(&mut self) {
        for input in self.keyboard.release_all() {
            self.handle.send(input);
        }
        if self.buttons != 0 {
            self.buttons = 0;
            if let Some((x, y)) = self.last_pointer {
                self.handle.send(Input::Pointer { buttons: 0, x, y });
            }
        }
    }

    /// The guest's keyboard layout from now on.
    fn set_layout(&mut self, layout: Option<GuestLayout>) {
        if self.layout != layout {
            self.release_input();
            self.layout = layout;
        }
    }

    /// The line over the console, while there is something to tell.
    fn status_row(&mut self, ui: &mut Ui) {
        if let Some(Paste::Typing(typing)) = &self.paste
            && typing.total() >= SHOW_PROGRESS
        {
            let t = tab_strings();
            let mut stop = false;
            ui.horizontal(|ui| {
                ui.label(fill(
                    t.con_paste_progress,
                    &[
                        ("typed", &typing.typed().to_string()),
                        ("total", &typing.total().to_string()),
                    ],
                ));
                stop = ui.button(t.con_paste_stop).clicked();
            });
            if stop {
                self.paste = None;
                ui.ctx().request_repaint();
            }
        }
        if let Some((since, note)) = &mut self.note {
            let since = since.get_or_insert_with(std::time::Instant::now);
            match NOTE_FOR.checked_sub(since.elapsed()) {
                Some(left) => {
                    ui.label(*note);
                    ui.ctx().request_repaint_after(left);
                }
                None => self.note = None,
            }
        }
    }

    /// Uploads what changed in the framebuffer; returns the texture and the
    /// framebuffer size.
    ///
    /// The screen's lock is held only to copy the changed pixels out (the
    /// decoder waits for it); they become a texture after it is released.
    /// The framebuffer's pixels are opaque, so they are already what a
    /// texture takes (premultiplied RGBA) and are not converted again.
    fn upload(&mut self, ctx: &Context, smooth: bool) -> Option<(egui::TextureId, Vec2)> {
        let started = std::time::Instant::now();
        let screen = self.handle.screen().clone();
        let options = if smooth {
            TextureOptions::LINEAR
        } else {
            TextureOptions::NEAREST
        };
        // What to upload: the whole screen, or the changed rectangles.
        let mut whole: Option<Vec<u8>> = None;
        let mut parts: Vec<(xen_vnc::Rect, Vec<u8>)> = Vec::new();
        let (w, h) = {
            let mut state = screen.lock();
            let fb = &mut state.framebuffer;
            let (w, h) = (usize::from(fb.width()), usize::from(fb.height()));
            if w == 0 || h == 0 {
                return None;
            }
            let size_changed = self.texture.as_ref().is_none_or(|t| t.size() != [w, h]);
            if size_changed || smooth != self.texture_smooth {
                fb.take_dirty_rects();
                whole = Some(fb.rgba().to_vec());
            } else if fb.generation() != self.generation {
                for dirty in fb.take_dirty_rects() {
                    let mut pixels = Vec::new();
                    let rect = fb.region_into(dirty, &mut pixels);
                    if !rect.is_empty() {
                        parts.push((rect, pixels));
                    }
                }
            }
            self.generation = fb.generation();
            // The cursor shape.
            let generation = state.cursor_generation;
            match &state.cursor {
                Some(c) if self.cursor.as_ref().is_none_or(|(g, ..)| *g != generation) => {
                    let image = ColorImage::from_rgba_unmultiplied(
                        [usize::from(c.width), usize::from(c.height)],
                        &c.rgba,
                    );
                    let texture = ctx.load_texture("vnc-cursor", image, TextureOptions::NEAREST);
                    self.cursor = Some((generation, texture, c.clone()));
                }
                None => self.cursor = None,
                _ => {}
            }
            (w, h)
        };
        let uploaded = whole.is_some() || !parts.is_empty();
        if let Some(pixels) = whole {
            let image = ColorImage::from_rgba_premultiplied([w, h], &pixels);
            match &mut self.texture {
                Some(t) => t.set(image, options),
                None => self.texture = Some(ctx.load_texture("vnc-console", image, options)),
            }
            self.texture_smooth = smooth;
        }
        if let Some(t) = &mut self.texture {
            for (rect, pixels) in parts {
                let image = ColorImage::from_rgba_premultiplied(
                    [usize::from(rect.width), usize::from(rect.height)],
                    &pixels,
                );
                t.set_partial([usize::from(rect.x), usize::from(rect.y)], image, options);
            }
        }
        if uploaded {
            screen.stats().uploaded(started.elapsed());
        }
        let size = Vec2::new(w as f32, h as f32);
        self.texture.as_ref().map(|t| (t.id(), size))
    }

    /// The session's numbers in the console's top right corner.
    fn draw_statistics(&mut self, painter: &egui::Painter, rect: Rect) {
        let fresh = self
            .statistics_text
            .as_ref()
            .is_some_and(|(at, _)| at.elapsed() < STATISTICS_EVERY);
        if !fresh {
            let lines = statistics_lines(&self.handle.stats());
            self.statistics_text = Some((std::time::Instant::now(), lines));
        }
        let Some((_, lines)) = &self.statistics_text else {
            return;
        };
        let font = egui::FontId::monospace(12.0);
        let galley = painter.layout_no_wrap(lines.join("\n"), font, Color32::WHITE);
        let pad = Vec2::splat(6.0);
        let size = galley.size() + pad * 2.0;
        let corner = Pos2::new(rect.max.x - size.x - 6.0, rect.min.y + 6.0);
        let back = Rect::from_min_size(corner, size);
        // Light text on a dark plate in both themes: it lies on the
        // guest's screen, not on the window.
        painter.rect_filled(back, 4.0, Color32::from_rgba_unmultiplied(24, 24, 28, 240));
        painter.rect_stroke(
            back,
            4.0,
            egui::Stroke::new(1.0, Color32::from_gray(140)),
            egui::StrokeKind::Inside,
        );
        painter.galley(corner + pad, galley, Color32::WHITE);
    }

    /// Draws the console in `ui`'s remaining space and handles its input.
    pub fn show(&mut self, ui: &mut Ui, scale: bool) -> Requests {
        let mut requests = Requests::default();
        let pass = ui.ctx().cumulative_pass_nr();
        if self.drawn_pass == Some(pass) {
            ui.allocate_rect(ui.available_rect_before_wrap(), Sense::hover());
            return requests;
        }
        self.drawn_pass = Some(pass);
        self.drawn = true;
        let session = self.handle.sessions();
        if self.session != session {
            // Another session: the guest saw none of the releases that came
            // in between.
            self.session = session;
            self.release_input();
            self.abandon_paste();
        }
        self.paste_frame(ui);
        self.status_row(ui);
        let available = ui.available_rect_before_wrap();
        // The session asks for updates at its fastest only while drawn.
        self.handle.screen().mark_drawn();
        let ppp = ui.ctx().pixels_per_point();
        let Some((texture, fb_size)) = self.upload(ui.ctx(), scale) else {
            ui.allocate_rect(available, Sense::hover());
            self.image = None;
            return requests;
        };
        let rect = image_rect(available, fb_size, scale, ppp);
        let id = self.id;
        let response = ui.interact(rect, id, Sense::click_and_drag());
        ui.allocate_rect(available, Sense::hover());
        let painter = ui.painter_at(available);
        // A grey surround and a thin border, so a black screen (a text
        // console) does not run into the letterbox around it.
        let visuals = ui.visuals();
        painter.rect_filled(available, 0.0, crate::theme::console_surround(visuals));
        painter.rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(1.0, crate::theme::console_border(visuals)),
            egui::StrokeKind::Outside,
        );
        painter.image(
            texture,
            rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
        self.image = Some(rect);
        if self.statistics {
            self.draw_statistics(&painter, rect.intersect(available));
        }
        let pressed_on = response.is_pointer_button_down_on();
        if pressed_on || response.clicked() || std::mem::take(&mut self.take_focus) {
            response.request_focus();
        }
        let focused = response.has_focus();
        if focused {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    id,
                    EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                );
            });
            painter.rect_stroke(
                rect.expand(1.0),
                0.0,
                egui::Stroke::new(1.0, ui.visuals().selection.stroke.color),
                egui::StrokeKind::Outside,
            );
        }
        if self.focused && !focused {
            // Focus lost: let go of every key and button in the guest.
            self.release_input();
        }
        self.focused = focused;
        // Keyboard zoom (Ctrl +/-) would eat keys meant for the guest.
        ui.ctx().options_mut(|o| o.zoom_with_keyboard = !focused);

        let (fb_w, fb_h) = (fb_size.x as u16, fb_size.y as u16);
        if focused {
            requests = self.keyboard_input(ui);
        }

        // Mouse: while over the console (or dragging from it).
        let pointer = ui.input(|i| i.pointer.latest_pos());
        let over = pointer.is_some_and(|p| rect.contains(p));
        if let Some(pos) = pointer
            && (over || response.dragged())
            && (focused || pressed_on || response.clicked())
        {
            let (x, y) = framebuffer_point(pos, rect, fb_w, fb_h);
            let buttons = button_mask(ui);
            if buttons != 0 {
                // Alt with a click means something to the guest.
                for input in self.keyboard.send_waiting() {
                    self.handle.send(input);
                }
            }
            if self.last_pointer != Some((x, y)) || self.buttons != buttons {
                self.handle.send(Input::Pointer { buttons, x, y });
                self.last_pointer = Some((x, y));
                self.buttons = buttons;
            }
            // The wheel: one button 4/5 press and release per step.
            let delta = ui.input(|i| {
                i.events
                    .iter()
                    .filter_map(|e| match e {
                        Event::MouseWheel { unit, delta, .. } => Some(match unit {
                            egui::MouseWheelUnit::Point => delta.y,
                            egui::MouseWheelUnit::Line => delta.y * WHEEL_STEP,
                            egui::MouseWheelUnit::Page => delta.y * WHEEL_STEP * 10.0,
                        }),
                        _ => None,
                    })
                    .sum::<f32>()
            });
            self.wheel += delta;
            while self.wheel.abs() >= WHEEL_STEP {
                let up = self.wheel > 0.0;
                let bit = if up { 1 << 3 } else { 1 << 4 };
                self.handle.send(Input::Pointer {
                    buttons: buttons | bit,
                    x,
                    y,
                });
                self.handle.send(Input::Pointer { buttons, x, y });
                self.wheel -= if up { WHEEL_STEP } else { -WHEEL_STEP };
            }
        }

        // The guest's cursor, drawn at the mouse (the server does not draw
        // it into the framebuffer once it sends a shape).
        if let Some(pos) = pointer
            && over
        {
            if let Some((_, tex, shape)) = &self.cursor {
                ui.ctx().set_cursor_icon(CursorIcon::None);
                let k = rect.width() / fb_size.x;
                let size = Vec2::new(f32::from(shape.width), f32::from(shape.height)) * k;
                let hot = Vec2::new(f32::from(shape.hotspot_x), f32::from(shape.hotspot_y)) * k;
                painter.image(
                    tex.id(),
                    Rect::from_min_size(pos - hot, size),
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else {
                ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
            }
        }

        // Clipboard text from the guest goes to the local clipboard.
        for event in self.handle.take_events() {
            if let ConsoleEvent::CutText(text) = event {
                ui.ctx().copy_text(text);
            }
        }
        requests
    }

    fn keyboard_input(&mut self, ui: &Ui) -> Requests {
        let mut requests = Requests::default();
        let scancodes = self.handle.screen().lock().scancodes;
        let (events, modifiers) = ui.input(|i| (i.events.clone(), i.modifiers));
        // A layout chosen for a guest that takes scancodes: what is typed
        // here goes, not where the keys are.
        let layout = self.layout.filter(|_| scancodes);
        if layout.is_some() && cfg!(target_os = "macos") {
            // AppKit composes dead keys (`~`, `é`) only for a text input;
            // the other systems do it for every window.
            ui.output_mut(|o| {
                o.ime = Some(egui::output::IMEOutput {
                    purpose: egui::IMEPurpose::Terminal,
                    rect: ui.max_rect(),
                    cursor_rect: ui.max_rect(),
                    should_interrupt_composition: false,
                });
            });
        }
        if self.typing() {
            // Keys pressed meanwhile would end up between those typed.
            let escape = |e: &Event| {
                matches!(
                    e,
                    Event::Key {
                        key: egui::Key::Escape,
                        pressed: true,
                        ..
                    }
                )
            };
            if events.iter().any(escape) {
                self.paste = None;
                ui.ctx().request_repaint();
            }
            return requests;
        }
        let mut events = events.into_iter().peekable();
        while let Some(event) = events.next() {
            match &event {
                Event::Key {
                    key: egui::Key::V,
                    pressed: true,
                    ..
                } => self.keyboard.v_pressed(false),
                Event::Paste(_) | Event::PasteImage(_) => self.keyboard.v_pressed(true),
                Event::Key {
                    key: egui::Key::V,
                    physical_key,
                    ..
                } => {
                    let code = console_keys::key_code(egui::Key::V, *physical_key);
                    for input in self.keyboard.v_released(code.unwrap_or(KeyCode::KeyV)) {
                        self.handle.send(input);
                    }
                }
                _ => {}
            }
            if let Some(layout) = layout {
                // egui gives a key and the text it types as two events, one
                // right after the other.
                let text;
                let (key, pressed, modifiers, typed) = match &event {
                    Event::Key {
                        key,
                        physical_key,
                        pressed,
                        modifiers,
                        ..
                    } => {
                        text = events.next_if(|e| *pressed && matches!(e, Event::Text(_)));
                        let typed = match &text {
                            Some(Event::Text(t)) => Some(t),
                            _ => None,
                        };
                        (Some((*key, *physical_key)), *pressed, *modifiers, typed)
                    }
                    Event::Text(t) => (None, true, modifiers, Some(t)),
                    Event::Ime(egui::ImeEvent::Commit(t)) => {
                        (None, true, egui::Modifiers::NONE, Some(t))
                    }
                    _ => (None, false, modifiers, None),
                };
                if key.is_some() || typed.is_some() {
                    let local = LocalKey {
                        key,
                        pressed,
                        modifiers,
                        text: typed.map(String::as_str),
                    };
                    let mac = cfg!(target_os = "macos");
                    let result = self.keyboard.key_for_layout(layout, local, mac);
                    for input in result.inputs {
                        self.handle.send(input);
                    }
                    if result.cannot_type {
                        self.tell(tab_strings().con_cannot_type);
                    }
                    self.shortcut(ui, result.shortcut, &mut requests);
                    continue;
                }
            }
            match event {
                Event::Key {
                    key,
                    physical_key,
                    pressed,
                    ..
                } => {
                    let Some(code) = console_keys::key_code(key, physical_key) else {
                        continue;
                    };
                    if !scancodes && pressed && !self.keyboard.send_in_keysym_mode(code) {
                        // The character comes with the text event.
                        continue;
                    }
                    let (inputs, shortcut) = self.keyboard.key(code, pressed);
                    for input in inputs {
                        self.handle.send(input);
                    }
                    self.shortcut(ui, shortcut, &mut requests);
                }
                // The window went to the back: the releases go elsewhere.
                Event::WindowFocused(false) => self.release_input(),
                Event::Text(text) if !scancodes => {
                    for c in text.chars() {
                        let keysym = console_keys::char_keysym(c);
                        for down in [true, false] {
                            self.handle.send(Input::Key {
                                down,
                                scancode: 0,
                                keysym,
                            });
                        }
                    }
                }
                // egui turns Ctrl+C / Ctrl+X / Ctrl+V into these instead of
                // key events; the guest gets the key (Ctrl is already down).
                Event::Copy => self.tap(KeyCode::KeyC),
                Event::Cut => self.tap(KeyCode::KeyX),
                Event::Paste(text) => {
                    // The local clipboard also goes to the guest's.
                    self.handle.send(Input::CutText(text));
                    self.tap(KeyCode::KeyV);
                }
                // An image has no way to the guest; the key has.
                Event::PasteImage(_) => self.tap(KeyCode::KeyV),
                _ => {}
            }
        }
        requests
    }

    fn shortcut(&self, ui: &Ui, shortcut: Option<Shortcut>, requests: &mut Requests) {
        match shortcut {
            Some(Shortcut::CtrlAltDel) => self.handle.send_ctrl_alt_del(),
            Some(Shortcut::Fullscreen) => requests.fullscreen = true,
            Some(Shortcut::Dock) => requests.dock = true,
            Some(Shortcut::Release) => {
                ui.ctx().memory_mut(|m| m.surrender_focus(self.id));
            }
            None => {}
        }
    }

    fn tap(&mut self, code: KeyCode) {
        for pressed in [true, false] {
            let (inputs, _) = self.keyboard.key(code, pressed);
            for input in inputs {
                self.handle.send(input);
            }
        }
    }
}

/// Every open console of the window, and the console options.
#[derive(Default)]
pub struct Consoles {
    views: HashMap<ConsoleKey, ConsoleView>,
    /// Scale to fit (the original's "Scale" box).
    pub scale: bool,
    /// Consoles in their own window.
    pub undocked: BTreeSet<ConsoleKeyOrd>,
    /// The console shown full screen.
    pub fullscreen: Option<ConsoleKey>,
    /// View > Console Statistics.
    statistics: bool,
}

/// A [`ConsoleKey`] that sorts (connection, then the target's reference).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleKeyOrd(pub ConsoleKey);

impl PartialOrd for ConsoleKeyOrd {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ConsoleKeyOrd {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let k = |c: &ConsoleKeyOrd| {
            let (id, t) = &c.0;
            let (kind, r) = match t {
                ConsoleTarget::Vm(r) => (0, r.as_str().to_owned()),
                ConsoleTarget::Host(r) => (1, r.as_str().to_owned()),
            };
            (*id, kind, r)
        };
        k(self).cmp(&k(other))
    }
}

/// What the Console tab asks the window to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabAction {
    /// Start or resume the VM ("Click here to start it").
    Vm(VmAction),
    /// Open In > System Terminal: SSH to this address.
    Terminal(String),
    /// Open In > SSH User.
    SshUser,
    /// The guest's keyboard layout (none: the same as the local one).
    Keyboard(Option<GuestLayout>),
}

/// The choice of the guest's keyboard layout. `scancodes`: the console
/// takes them; the others follow the local layout by themselves.
fn keyboard_menu(ui: &mut Ui, layout: Option<GuestLayout>, scancodes: bool) -> Option<TabAction> {
    let t = tab_strings();
    let mut action = None;
    let text = match layout {
        None => t.con_keyboard.to_owned(),
        Some(_) => fill(t.con_keyboard_chosen, &[("layout", layout_name(layout))]),
    };
    let button = ui
        .add_enabled_ui(scancodes, |ui| crate::controls::pull_down_button(ui, text))
        .inner
        .on_hover_text(t.con_keyboard_hint)
        .on_disabled_hover_text(t.con_keyboard_keysyms);
    crate::controls::menu_popup(&button).show(|ui| {
        let layouts = GuestLayout::ALL.iter().copied().map(Some);
        for choice in std::iter::once(None).chain(layouts) {
            if ui.radio(layout == choice, layout_name(choice)).clicked() {
                action = Some(TabAction::Keyboard(choice));
                ui.close();
            }
        }
    });
    action
}

/// The menu next to Undock: the other places to have this console in.
/// `user` is the VM's SSH user (none for a server's console, always root).
fn open_in_menu(
    ui: &mut Ui,
    ssh: &SshState,
    user: Option<&str>,
    undocked: bool,
    requests: &mut Requests,
) -> Option<TabAction> {
    let t = tab_strings();
    let mut action = None;
    let button = crate::controls::pull_down_button(ui, t.con_open_in);
    crate::controls::menu_popup(&button).show(|ui| {
        if ui
            .add_enabled(!undocked, Button::new(t.con_new_window))
            .clicked()
        {
            requests.dock = true;
        }
        let terminal = ui.add_enabled(ssh.address.is_some(), Button::new(t.con_system_terminal));
        if terminal.clicked() {
            action = ssh.address.clone().map(TabAction::Terminal);
        }
        if let Some(why) = ssh.unavailable {
            // In the menu itself: a disabled item's tooltip is easy to miss.
            ui.horizontal(|ui| {
                ui.add_space(ui.spacing().button_padding.x);
                ui.label(RichText::new(crate::dev_strings::ssh_unavailable_text(why)).weak());
            });
        }
        if let Some(user) = user {
            ui.separator();
            let user = if user.is_empty() {
                DEFAULT_SSH_USER
            } else {
                user
            };
            if ui.button(fill(t.con_ssh_user, &[("user", user)])).clicked() {
                action = Some(TabAction::SshUser);
            }
        }
    });
    action
}

impl Consoles {
    pub fn new() -> Self {
        Self {
            scale: true,
            ..Self::default()
        }
    }

    /// Shows or hides the session's numbers on every console.
    pub fn set_statistics(&mut self, on: bool) {
        self.statistics = on;
        for view in self.views.values_mut() {
            view.statistics = on;
        }
    }

    /// Gives every console its guest's keyboard layout.
    pub fn set_layouts(&mut self, layout: impl Fn(&ConsoleKey) -> Option<GuestLayout>) {
        for (key, view) in &mut self.views {
            view.set_layout(layout(key));
        }
    }

    /// Lets go of the keys held in consoles that are open but were not
    /// drawn in the last frame (another tab is shown): their releases
    /// would not be seen. A paste stops there too.
    pub fn release_hidden(&mut self) {
        for view in self.views.values_mut() {
            if !std::mem::take(&mut view.drawn) {
                view.release_input();
                view.abandon_paste();
            }
        }
    }

    /// The console of `key`, opened if needed.
    pub fn open(&mut self, backend: &BackendHandle, key: &ConsoleKey) -> &mut ConsoleView {
        let statistics = self.statistics;
        self.views.entry(key.clone()).or_insert_with(|| {
            let (handle, link) = console::pair();
            backend.send(Command::OpenConsole {
                connection: key.0,
                target: key.1.clone(),
                link,
            });
            let mut view = ConsoleView::new(handle);
            view.statistics = statistics;
            view
        })
    }

    /// The open console of `key`.
    #[cfg(test)]
    pub fn get(&self, key: &ConsoleKey) -> Option<&ConsoleView> {
        self.views.get(key)
    }

    /// Closes the consoles not shown: only `selected` (the console of the
    /// selected object) and the undocked ones stay open.
    pub fn retain(&mut self, selected: Option<&ConsoleKey>, live: impl Fn(ConnectionId) -> bool) {
        self.undocked.retain(|k| live(k.0.0));
        if self.fullscreen.as_ref().is_some_and(|k| !live(k.0)) {
            self.fullscreen = None;
        }
        let undocked: Vec<ConsoleKey> = self.undocked.iter().map(|k| k.0.clone()).collect();
        let full = self.fullscreen.clone();
        self.views
            .retain(|k, _| Some(k) == selected || undocked.contains(k) || full.as_ref() == Some(k));
    }

    pub fn is_undocked(&self, key: &ConsoleKey) -> bool {
        self.undocked.contains(&ConsoleKeyOrd(key.clone()))
    }

    fn toggle_dock(&mut self, key: &ConsoleKey) {
        let k = ConsoleKeyOrd(key.clone());
        if !self.undocked.remove(&k) {
            self.undocked.insert(k);
        }
    }

    fn toggle_fullscreen(&mut self, ctx: &Context, key: &ConsoleKey) {
        let on = self.fullscreen.as_ref() != Some(key);
        self.fullscreen = on.then(|| key.clone());
        ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Fullscreen(on));
    }

    /// The Console tab's buttons for the keyboard: Paste as Keystrokes and
    /// the guest's layout, beside those of the external consoles.
    pub fn keyboard_buttons(
        &mut self,
        ui: &mut Ui,
        backend: &BackendHandle,
        key: &ConsoleKey,
    ) -> Option<TabAction> {
        let undocked = self.is_undocked(key);
        let view = self.open(backend, key);
        // Not from here while the console is in another window: the
        // clipboard answers to the one that asks.
        if paste_button(ui, view.can_paste() && !undocked) {
            view.ask_clipboard(ui.ctx());
        }
        let ConsoleTarget::Vm(_) = &key.1 else {
            return None;
        };
        let keysyms = view.handle.status() == ConsoleStatus::Connected { scancodes: false };
        keyboard_menu(ui, view.layout, !keysyms)
    }

    /// The Console tab of the selected VM or host. `ssh_user`: the one
    /// chosen for the VM (empty: the default).
    pub fn tab(
        &mut self,
        ui: &mut Ui,
        backend: &BackendHandle,
        conn: &ConnectionView,
        key: &ConsoleKey,
        title: &str,
        ssh_user: &str,
    ) -> Option<TabAction> {
        let t = tab_strings();
        let mut action = None;
        let model = &conn.model;
        let undocked = self.is_undocked(key);
        let scale = self.scale;
        let view = self.open(backend, key);
        let status = view.handle.status();
        let connected = matches!(status, ConsoleStatus::Connected { .. });
        let mut requests = Requests::default();
        // The power-state line, clickable when the VM can be started or
        // resumed, as the original: centred in the console's place when
        // there is no screen to show, or on a line of its own over the last
        // screen while it reconnects.
        let status_line = |ui: &mut Ui, action: &mut Option<TabAction>| {
            let vm = match &key.1 {
                ConsoleTarget::Vm(r) => model.get(r),
                ConsoleTarget::Host(_) => None,
            };
            match (&status, vm) {
                (ConsoleStatus::NotRunning(VmPowerState::Halted), Some(vm)) => {
                    if vm.allowed_operations.contains(&VmOperations::Start) {
                        if ui.link(t.con_halted_start).clicked() {
                            *action = Some(TabAction::Vm(VmAction::Start));
                        }
                    } else {
                        ui.label(t.con_halted);
                    }
                }
                (ConsoleStatus::NotRunning(VmPowerState::Suspended), Some(vm)) => {
                    if vm.allowed_operations.contains(&VmOperations::Resume) {
                        if ui.link(t.con_suspended_resume).clicked() {
                            *action = Some(TabAction::Vm(VmAction::Resume));
                        }
                    } else {
                        ui.label(t.con_suspended);
                    }
                }
                (ConsoleStatus::NotRunning(VmPowerState::Paused), _) => {
                    ui.label(t.con_paused);
                }
                (ConsoleStatus::NotRunning(_), _) => {
                    ui.label(t.con_halted);
                }
                (ConsoleStatus::HostDown, _) => {
                    ui.label(t.con_host_dead);
                }
                (ConsoleStatus::Connecting, _) => {
                    ui.spinner();
                    ui.label(t.con_looking);
                }
                (ConsoleStatus::Retrying { error }, _) => {
                    ui.spinner();
                    ui.label(fill(t.con_retrying, &[("error", error)]));
                }
                (ConsoleStatus::Disconnected, _) => {
                    ui.label(t.con_disconnected);
                }
                (ConsoleStatus::Gone, _) => {
                    ui.label(t.con_gone);
                }
                (ConsoleStatus::Connected { .. }, _) => {}
            }
        };
        // The toolbar: the host's name, then the console's controls at the
        // right end. The console's state is not on this row: with the
        // controls at the right a long line ran under them.
        ui.horizontal(|ui| {
            if let ConsoleTarget::Host(_) = &key.1 {
                ui.label(RichText::new(fill(t.con_host, &[("name", title)])).strong());
            }
            // In a small window what does not fit goes to a second row.
            let right = egui::Layout::right_to_left(egui::Align::Center).with_main_wrap(true);
            ui.with_layout(right, |ui| {
                if ui.button(t.con_fullscreen).clicked() {
                    requests.fullscreen = true;
                }
                let dock = if undocked { t.con_redock } else { t.con_undock };
                if ui.button(dock).clicked() {
                    requests.dock = true;
                }
                let (ssh, user) = match &key.1 {
                    ConsoleTarget::Vm(r) => (
                        model.get(r).map(|vm| consoles::vm_ssh(model, vm)),
                        Some(ssh_user),
                    ),
                    ConsoleTarget::Host(r) => (Some(consoles::host_ssh(model, r)), None),
                };
                if let Some(ssh) = ssh
                    && let Some(chosen) = open_in_menu(ui, &ssh, user, undocked, &mut requests)
                {
                    action = Some(chosen);
                }
                let mut scale_box = scale;
                if ui.checkbox(&mut scale_box, t.con_scale).changed() {
                    self.scale = scale_box;
                }
                if ui
                    .add_enabled(connected, Button::new(t.con_send_cad))
                    .clicked()
                {
                    self.views[key].handle.send_ctrl_alt_del();
                }
            });
        });
        ui.separator();
        let view = self.views.get_mut(key).expect("opened above");
        if undocked {
            ui.centered_and_justified(|ui| ui.label(t.con_undocked_here));
        } else if connected
            || matches!(
                status,
                ConsoleStatus::Retrying { .. } | ConsoleStatus::Connecting
            ) && view.handle.sessions() > 0
        {
            // While reconnecting (a reboot), the last screen stays, as in
            // the original, under the state's line.
            if !connected {
                ui.horizontal_wrapped(|ui| status_line(ui, &mut action));
            }
            let view = self.views.get_mut(key).expect("opened above");
            let r = view.show(ui, self.scale);
            requests.fullscreen |= r.fullscreen;
            requests.dock |= r.dock;
        } else {
            // No screen: the state, in the middle of the console's place.
            let rect = ui.available_rect_before_wrap();
            ui.allocate_rect(rect, Sense::hover());
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(rect)
                    .layout(egui::Layout::top_down(egui::Align::Center)),
                |ui| {
                    ui.add_space((rect.height() / 2.0 - 30.0).max(0.0));
                    status_line(ui, &mut action);
                },
            );
        }
        if requests.dock {
            self.toggle_dock(key);
        }
        if requests.fullscreen {
            self.toggle_fullscreen(ui.ctx(), key);
        }
        // Keep drawing while the guest's screen changes.
        if connected {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(250));
        }
        action
    }

    /// The undocked consoles' windows, with the app's own title bar when
    /// `frame` is given (Windows, GNOME, KDE Plasma): Redock and Send
    /// Ctrl+Alt+Del then sit in it.
    pub fn windows(
        &mut self,
        ctx: &Context,
        titles: impl Fn(&ConsoleKey) -> String,
        mut frame: Option<&mut WindowFrame>,
    ) {
        let t = tab_strings();
        let keys: Vec<ConsoleKey> = self.undocked.iter().map(|k| k.0.clone()).collect();
        for key in keys {
            let Some(view) = self.views.get_mut(&key) else {
                continue;
            };
            let scale = self.scale;
            let title = fill(t.con_window_title, &[("name", &titles(&key))]);
            let (w, h) = {
                let state = view.handle.screen().lock();
                (
                    state.framebuffer.width().max(640),
                    state.framebuffer.height().max(400),
                )
            };
            let id = ViewportId::from_hash_of(("console", key.0, format!("{:?}", key.1)));
            let mut redock = false;
            let mut requests = Requests::default();
            let own_frame = frame.is_some();
            let transparent = frame.as_deref().is_some_and(WindowFrame::transparent);
            let builder = ViewportBuilder::default()
                .with_title(title.clone())
                .with_inner_size([f32::from(w), f32::from(h) + 36.0])
                .with_decorations(!own_frame)
                .with_transparent(transparent);
            ctx.show_viewport_immediate(id, builder, |ui, _class| {
                if ui.input(|i| i.viewport().close_requested()) {
                    redock = true;
                }
                let (mut cad, mut paste) = (false, false);
                let can_paste = view.can_paste();
                let mut buttons = |ui: &mut Ui| {
                    if ui.button(t.con_redock).clicked() {
                        redock = true;
                    }
                    if ui.button(t.con_send_cad).clicked() {
                        cad = true;
                    }
                    paste |= paste_button(ui, can_paste);
                };
                let mut central = egui::CentralPanel::default();
                if let Some(frame) = frame.as_deref_mut() {
                    egui::Panel::top(("console-title-bar", id))
                        .frame(frame.top_panel_frame(ui))
                        .show(ui, |ui| frame.title_bar(ui, &title, &mut buttons));
                    let fill = egui::Frame::central_panel(ui.style());
                    central = central.frame(frame.bottom_corners(ui, fill));
                }
                central.show(ui, |ui| {
                    if !own_frame {
                        ui.horizontal(&mut buttons);
                    }
                    let r = view.show(ui, scale);
                    requests.dock |= r.dock;
                    requests.fullscreen |= r.fullscreen;
                });
                if cad {
                    view.handle.send_ctrl_alt_del();
                }
                if paste {
                    view.ask_clipboard(ui.ctx());
                }
                if let Some(frame) = frame.as_deref() {
                    frame.edges(ui.ctx());
                }
            });
            if redock || requests.dock {
                self.undocked.remove(&ConsoleKeyOrd(key.clone()));
            }
            if requests.fullscreen {
                self.toggle_fullscreen(ctx, &key);
            }
        }
    }

    /// Full screen: only the console, with a thin bar to leave. Returns
    /// whether a console is full screen (then nothing else is drawn).
    pub fn fullscreen_ui(&mut self, ui: &mut Ui) -> bool {
        let t = tab_strings();
        let Some(key) = self.fullscreen.clone() else {
            return false;
        };
        let Some(view) = self.views.get_mut(&key) else {
            self.fullscreen = None;
            ui.ctx()
                .send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Fullscreen(false));
            return false;
        };
        let mut leave = false;
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Color32::BLACK))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.button(t.con_exit_fullscreen).clicked() {
                        leave = true;
                    }
                    if ui.button(t.con_send_cad).clicked() {
                        view.handle.send_ctrl_alt_del();
                    }
                    if paste_button(ui, view.can_paste()) {
                        view.ask_clipboard(ui.ctx());
                    }
                });
                // Full screen always fits the console to the screen.
                let r = view.show(ui, true);
                leave |= r.fullscreen;
            });
        if leave {
            self.fullscreen = None;
            ui.ctx()
                .send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Fullscreen(false));
        }
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(250));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mouse_lands_on_the_pixel_under_it_at_any_scale() {
        // 800x600 drawn at half size at (100, 50).
        let image = Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(400.0, 300.0));
        assert_eq!(
            framebuffer_point(Pos2::new(100.0, 50.0), image, 800, 600),
            (0, 0)
        );
        assert_eq!(
            framebuffer_point(Pos2::new(300.0, 200.0), image, 800, 600),
            (400, 300)
        );
        assert_eq!(
            framebuffer_point(Pos2::new(499.9, 349.9), image, 800, 600),
            (799, 599)
        );
        // Outside: clamped to the edge, as the original's PointerEvent.
        assert_eq!(
            framebuffer_point(Pos2::new(0.0, 900.0), image, 800, 600),
            (0, 599)
        );
        // Scaled up 2x: two points per pixel.
        let image = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 768.0));
        assert_eq!(
            framebuffer_point(Pos2::new(3.0, 3.0), image, 640, 384),
            (1, 1)
        );
        assert_eq!(
            framebuffer_point(Pos2::new(1279.0, 767.0), image, 640, 384),
            (639, 383)
        );
    }

    #[test]
    fn scaling_fits_and_centres_or_keeps_pixels() {
        let available = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(1000.0, 500.0));
        let fb = Vec2::new(800.0, 600.0);
        let r = image_rect(available, fb, true, 1.0);
        assert!((r.width() - 500.0 * 800.0 / 600.0).abs() < 0.01, "{r:?}");
        assert!((r.height() - 500.0).abs() < 0.01, "{r:?}");
        assert!((r.center().x - available.center().x).abs() < 0.01);
        // 1:1 on a 2x display: 400x300 points (800x600 screen pixels).
        let r = image_rect(available, fb, false, 2.0);
        assert_eq!(r.size(), Vec2::new(400.0, 300.0));
    }
}
