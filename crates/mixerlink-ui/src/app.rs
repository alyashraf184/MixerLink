//! The window: top bar, navigation, messages, and the current screen.

use crate::brand::{self, Rings};
use crate::dialogs::{self, Dialogs};
use crate::icons::{self, Icon};
use crate::motion;
use crate::screens::welcome::{self, Welcome};
use crate::screens::{files, home, link, live, matrix, settings};
use crate::theme::{self, Palette, S1, S2, S3, S4, mix};
use crate::widgets::{self, Btn, safe};
use egui::{
    Align, Align2, Area, CentralPanel, Color32, CornerRadius, Frame, Id, Key, Label, Layout,
    Margin, Modifiers, Order, Panel, Rect, RichText, ScrollArea, Sense, Stroke, TextureHandle, Ui,
    UiBuilder, Vec2, WidgetInfo, pos2, vec2,
};
use mixerlink_app::api::{
    AppCommand, AppSnapshot, Backend, BridgeState, HealthState, Phase, TransferState,
};
use mixerlink_app::demo::DemoBackend;
use mixerlink_proto::compat::Severity;
use mixerlink_proto::control::Role;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Friendly messages disappear by themselves after this long; warnings stay.
const TOAST_SECONDS: f64 = 7.0;
const TOASTS_SHOWN: usize = 3;
/// The activity light stays on this long after an edit.
const ACTIVITY_LIGHT_MS: u64 = 1_200;
/// So many edits turn a knob of the logo all the way up; the next ones turn it down again.
const EDITS_PER_TURN: u64 = 12;
/// "4 s ago" texts are refreshed this often while nothing else happens.
const CLOCK_REFRESH: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Screen {
    #[default]
    Home,
    Matrix,
    Live,
    Files,
    Link,
    Settings,
}

impl Screen {
    pub const ALL: [Self; 6] = [
        Self::Home,
        Self::Matrix,
        Self::Live,
        Self::Files,
        Self::Link,
        Self::Settings,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Matrix => "Setup match",
            Self::Live => "Live session",
            Self::Files => "Files",
            Self::Link => "FL Studio",
            Self::Settings => "Settings",
        }
    }

    #[must_use]
    pub const fn icon(self) -> Icon {
        match self {
            Self::Home => Icon::Home,
            Self::Matrix => Icon::Compare,
            Self::Live => Icon::Faders,
            Self::Files => Icon::Folder,
            Self::Link => Icon::Plug,
            Self::Settings => Icon::Gear,
        }
    }
}

/// A question asked before something that cannot be undone.
#[derive(Debug)]
pub struct Confirm {
    pub title: String,
    pub body: String,
    pub action: &'static str,
    pub command: AppCommand,
}

/// What a screen may read and do. Commands are sent after the frame is drawn.
pub struct Cx<'a> {
    pub snap: &'a AppSnapshot,
    pub out: &'a mut Vec<AppCommand>,
    pub dialogs: &'a mut Dialogs,
    pub confirm: &'a mut Option<Confirm>,
    pub go: &'a mut Screen,
    pub demo_wanted: &'a mut bool,
    pub toast: &'a mut Option<String>,
    pub now_ms: u64,
}

impl std::fmt::Debug for Cx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cx").finish_non_exhaustive()
    }
}

impl Cx<'_> {
    pub fn send(&mut self, command: AppCommand) {
        self.out.push(command);
    }
    /// Copies text and says so.
    pub fn copy(&mut self, ui: &Ui, what: &str, text: String) {
        ui.copy_text(text);
        *self.toast = Some(format!("{what} copied."));
    }
}

/// A message in the corner. It is kept for a moment after it is gone, to fade out.
struct Message {
    /// Number of the engine's notice, or `None` for one of our own.
    notice: Option<u64>,
    icon: Icon,
    colour: Color32,
    text: String,
    gone: bool,
}

/// Which page is open: the screen, and for Home also what it is showing.
type Place = (Screen, u8);

#[derive(Debug, Default)]
struct Screens {
    home: home::State,
    matrix: matrix::State,
    live: live::State,
    files: files::State,
    settings: settings::State,
}

pub struct App {
    backend: Option<Arc<dyn Backend>>,
    /// The real engine while the demo is on top of it.
    parked: Option<Option<Arc<dyn Backend>>>,
    /// Why there is no engine.
    engine_problem: String,
    pub screen: Screen,
    screens: Screens,
    dialogs: Dialogs,
    confirm: Option<Confirm>,
    local_toast: Option<(String, f64)>,
    first_seen: HashMap<u64, f64>,
    messages: Vec<Message>,
    /// The page of the last frame, and from which side the open one arrived (-1 or 1).
    place: Option<(Place, f32)>,
    logo: Option<TextureHandle>,
    /// Where the navigation shows the logo; a very low window has no room for it.
    logo_at: Option<Rect>,
    welcome: Welcome,
    applied: Option<(bool, u16)>,
    contrast_override: Option<bool>,
    /// For the pictures in the documentation, which messages would cover.
    pub hide_messages: bool,
    /// False while screenshots are taken, which need a fixed size.
    pub follow_scale: bool,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("screen", &self.screen)
            .finish_non_exhaustive()
    }
}

impl App {
    /// `Err` carries a sentence that explains why the engine is missing.
    #[must_use]
    pub fn new(ctx: &egui::Context, backend: Result<Arc<dyn Backend>, String>) -> Self {
        let (backend, engine_problem) = match backend {
            Ok(backend) => (Some(backend), String::new()),
            Err(problem) => (None, problem),
        };
        if let Some(backend) = &backend {
            listen(ctx, backend.as_ref());
        }
        Self {
            backend,
            parked: None,
            engine_problem,
            screen: Screen::Home,
            screens: Screens::default(),
            dialogs: Dialogs::default(),
            confirm: None,
            local_toast: None,
            first_seen: HashMap::new(),
            messages: Vec::new(),
            place: None,
            logo: load_logo(ctx),
            logo_at: None,
            welcome: Welcome::Over,
            applied: None,
            contrast_override: None,
            hide_messages: false,
            follow_scale: true,
        }
    }

    pub fn send(&self, command: AppCommand) {
        if let Some(backend) = &self.backend {
            backend.send(command);
        }
    }

    /// Starts with the welcome page. Without an engine there is something more urgent to say.
    pub fn greet(&mut self) {
        if self.backend.is_some() {
            self.welcome = Welcome::Open;
        }
    }

    /// For screenshots: switches the look without saving a setting.
    pub fn force_contrast(&mut self, on: bool) {
        self.contrast_override = Some(on);
    }

    fn start_demo(&mut self, ctx: &egui::Context) {
        match DemoBackend::start() {
            Ok(demo) => {
                listen(ctx, &demo);
                let real = self.backend.replace(Arc::new(demo));
                self.parked = Some(real);
                self.reset_screens();
            }
            Err(_) => self.engine_problem = "The demo could not start. Try again.".into(),
        }
    }

    fn leave_demo(&mut self) {
        if let Some(real) = self.parked.take() {
            self.backend = real;
            self.reset_screens();
        }
    }

    fn reset_screens(&mut self) {
        self.screens = Screens::default();
        self.confirm = None;
        self.first_seen.clear();
        self.screen = Screen::Home;
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let Some(backend) = self.backend.clone() else {
            self.apply_style(ui, false, 100);
            self.no_engine(ui);
            return;
        };
        let snap = backend.snapshot();
        let (contrast, scale) = self.screens.settings.look(&snap.config);
        self.apply_style(ui, self.contrast_override.unwrap_or(contrast), scale);
        if self.welcome == Welcome::Open {
            if welcome::show(ui) {
                self.welcome = Welcome::Leaving;
                ui.ctx().request_repaint();
            }
            return;
        }
        if self.welcome == Welcome::Leaving {
            welcome::fade_words(ui.ctx());
        }
        self.shortcuts(ui);

        let mut out = Vec::new();
        let mut demo_wanted = false;
        let mut leave_demo = false;
        let mut toast = None;
        if let Some((purpose, paths)) = self.dialogs.take() {
            match self.screens.settings.take_paths(&purpose, &paths) {
                true => {}
                false => out.extend(dialogs::command_for(purpose, paths)),
            }
        }

        let whole = ui.max_rect();
        let edge = self.rail(ui, &snap);
        let margin = if ui.available_width() < 700.0 { 14 } else { 28 };
        self.top_bar(ui, &snap, margin, &mut out, &mut leave_demo);
        let (arrived, from) = self.arrival(ui.ctx(), snap.phase);
        CentralPanel::no_frame()
            .frame(
                Frame::new()
                    .fill(Palette::of(ui).base)
                    .inner_margin(Margin::symmetric(margin, 0)),
            )
            .show(ui, |ui| {
                // A new page comes in from the side of the tab that was pressed.
                let start = vec2(0.0, 12.0 * from * (1.0 - arrived));
                let place = UiBuilder::new().max_rect(ui.max_rect().translate(start));
                ui.scope_builder(place, |ui| {
                    ui.multiply_opacity(arrived);
                    let mut cx = Cx {
                        snap: &snap,
                        out: &mut out,
                        dialogs: &mut self.dialogs,
                        confirm: &mut self.confirm,
                        go: &mut self.screen,
                        demo_wanted: &mut demo_wanted,
                        toast: &mut toast,
                        now_ms: unix_ms(),
                    };
                    let s = &mut self.screens;
                    match *cx.go {
                        Screen::Home => {
                            page(ui, "home", |ui| home::show(ui, &mut cx, &mut s.home));
                        }
                        Screen::Matrix => matrix::show(ui, &mut cx, &mut s.matrix),
                        Screen::Live => live::show(ui, &mut cx, &mut s.live),
                        Screen::Files => {
                            page(ui, "files", |ui| files::show(ui, &mut cx, &mut s.files));
                        }
                        Screen::Link => page(ui, "link", |ui| link::show(ui, &mut cx)),
                        Screen::Settings => settings::show(ui, &mut cx, &mut s.settings),
                    }
                });
            });
        page_corners(ui, whole, edge, f32::from(margin).min(20.0));
        if self.welcome == Welcome::Leaving && welcome::leave(ui, whole, edge, self.logo_at) {
            self.welcome = Welcome::Over;
        }

        let now = ui.input(|i| i.time);
        if let Some(text) = toast {
            self.local_toast = Some((text, now));
        }
        self.toasts(ui, &snap, now, &mut out);
        self.ask_confirmation(ui, &mut out);

        for command in out {
            backend.send(command);
        }
        if demo_wanted {
            self.start_demo(ui.ctx());
        } else if leave_demo {
            self.leave_demo();
        }
        if matches!(self.screen, Screen::Live | Screen::Files) {
            ui.ctx().request_repaint_after(CLOCK_REFRESH);
        }
    }

    fn apply_style(&mut self, ui: &mut Ui, high_contrast: bool, scale_percent: u16) {
        if self.applied == Some((high_contrast, scale_percent)) {
            return;
        }
        self.applied = Some((high_contrast, scale_percent));
        theme::apply(ui.ctx(), high_contrast);
        ui.set_style(ui.ctx().global_style());
        if self.follow_scale {
            let scale = f32::from(scale_percent.clamp(75, 200)) / 100.0;
            ui.ctx().set_zoom_factor(scale);
        }
        ui.ctx().request_repaint();
    }

    /// Ctrl+1 to Ctrl+6 switch screens.
    fn shortcuts(&mut self, ui: &Ui) {
        let keys = [
            Key::Num1,
            Key::Num2,
            Key::Num3,
            Key::Num4,
            Key::Num5,
            Key::Num6,
        ];
        for (key, screen) in keys.into_iter().zip(Screen::ALL) {
            if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, key)) {
                self.screen = screen;
            }
        }
    }

    /// How far the open page has arrived (0 to 1), and from which side it comes.
    fn arrival(&mut self, ctx: &egui::Context, phase: Phase) -> (f32, f32) {
        let part = match (self.screen, phase) {
            (Screen::Home, Phase::Idle) => 1,
            (Screen::Home, Phase::Hosting) => 2,
            (Screen::Home, Phase::Joined | Phase::Reconnecting) => 3,
            (Screen::Home, Phase::Opening | Phase::Connecting | Phase::WaitingForApproval) => 4,
            _ => 0,
        };
        let place = (self.screen, part);
        let from = match self.place {
            Some((last, from)) if last == place => from,
            Some((last, _)) if index_of(last.0) > index_of(place.0) => -1.0,
            _ => 1.0,
        };
        self.place = Some((place, from));
        let id = Id::unique(("page", place));
        (motion::appear(ctx, id, motion::MOVE), from)
    }

    // ---- frame around the screens ------------------------------------------

    fn top_bar(
        &self,
        ui: &mut Ui,
        snap: &AppSnapshot,
        margin: i8,
        out: &mut Vec<AppCommand>,
        leave_demo: &mut bool,
    ) {
        let p = Palette::of(ui);
        let frame = Frame::new()
            .fill(p.base)
            .inner_margin(Margin::symmetric(margin, 12));
        Panel::top("top-bar")
            .frame(frame)
            .resizable(false)
            .show_separator_line(p.outlined())
            .show(ui, |ui| {
                let wide = ui.available_width() >= 780.0;
                widgets::sides(
                    ui,
                    |ui| room_state(ui, snap),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = S4;
                        pause_button(ui, snap, out, wide);
                        if snap.demo {
                            demo_badge(ui, self.parked.is_some(), leave_demo);
                        }
                        activity_light(ui, snap);
                        status_chips(ui, snap, wide);
                    },
                );
            });
    }

    /// The orange navigation. Returns the line where the page begins.
    fn rail(&mut self, ui: &mut Ui, snap: &AppSnapshot) -> f32 {
        let p = Palette::of(ui);
        let room = ui.available_size();
        let compact = room.x < 760.0 || room.y < 480.0;
        let (width, height, head) = if compact {
            (60.0, 44.0, 56.0)
        } else {
            (96.0, 60.0, 72.0)
        };
        // In a very low window the tabs need all the space.
        let head = if room.y < 360.0 { S2 } else { head };
        let panel = Panel::left("rail")
            .frame(Frame::new().fill(p.rail))
            .resizable(false)
            .show_separator_line(p.outlined())
            .exact_size(width)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, S1);
                let area = ui.max_rect();
                self.logo_at = (head > S2).then(|| {
                    let side = if compact { 34.0 } else { 46.0 };
                    let middle = pos2(area.center().x, area.top() + head / 2.0 + 1.0);
                    Rect::from_center_size(middle, Vec2::splat(side))
                });
                if let Some(rect) = self.logo_at {
                    self.logo(ui, snap, rect);
                }
                ui.add_space(head - S1);
                let top = area.top() + head;
                // It moves from tab to tab, not when the window changes its size.
                #[allow(clippy::cast_precision_loss)]
                let target = index_of(self.screen) as f32;
                let id = Id::unique("open-tab");
                let tab = motion::glide(ui.ctx(), id, target, motion::MOVE);
                open_tab(ui, area, top + tab * (height + S1), height);
                for screen in Screen::ALL {
                    let open = self.screen == screen;
                    if nav_item(ui, screen, open, badge(screen, snap), height) {
                        self.screen = screen;
                    }
                }
            });
        panel.response.rect.right()
    }

    /// The two knobs of the logo. The dark one turns with every edit that comes in, the
    /// white one with every edit that goes out.
    #[allow(clippy::unused_self)]
    fn logo(&self, ui: &Ui, snap: &AppSnapshot, rect: Rect) {
        let turned = |name: &str, edits: u64| {
            let step = edits % (2 * EDITS_PER_TURN);
            #[allow(clippy::cast_precision_loss)]
            let target = step.min(2 * EDITS_PER_TURN - step) as f32 / EDITS_PER_TURN as f32;
            motion::glide(ui.ctx(), Id::unique(("logo", name)), target, motion::TURN)
        };
        let rings = Rings {
            turned: [
                turned("in", snap.sync.ops_in),
                turned("out", snap.sync.ops_out),
            ],
            ..Rings::of_logo(&Palette::of(ui))
        };
        rings.paint(ui.painter(), rect);
    }

    fn toasts(&mut self, ui: &Ui, snap: &AppSnapshot, now: f64, out: &mut Vec<AppCommand>) {
        self.first_seen
            .retain(|id, _| snap.notices.iter().any(|n| n.id == *id));
        let mut next_change = f64::INFINITY;
        for notice in &snap.notices {
            let seen = *self.first_seen.entry(notice.id).or_insert(now);
            if notice.severity == Severity::Info {
                let left = seen + TOAST_SECONDS - now;
                if left <= 0.0 {
                    out.push(AppCommand::DismissNotice(notice.id));
                }
                next_change = next_change.min(left.max(0.05));
            }
        }
        if let Some((_, since)) = &self.local_toast {
            let left = since + 2.5 - now;
            if left <= 0.0 {
                self.local_toast = None;
            } else {
                next_change = next_change.min(left);
            }
        }
        if next_change.is_finite() {
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(next_change));
        }
        if self.hide_messages {
            return;
        }
        let p = Palette::of(ui);
        let hidden = snap.notices.len().saturating_sub(TOASTS_SHOWN);
        self.collect_messages(&p, snap, hidden);
        if self.messages.is_empty() && hidden == 0 {
            return;
        }
        Area::new(Id::unique("toasts"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, vec2(-S4, -S4))
            .show(ui.ctx(), |ui| {
                let width = 350.0_f32.min(ui.ctx().content_rect().width() - 2.0 * S4);
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = S2;
                self.messages.retain(|message| {
                    let id = ui.scope_id().with(("message", message.notice));
                    let arrived = motion::appear(ui.ctx(), id, motion::MOVE);
                    let shown = motion::reveal(ui, id, !message.gone, |ui| {
                        let start = vec2(28.0 * (1.0 - arrived), 0.0);
                        let place = UiBuilder::new().max_rect(ui.max_rect().translate(start));
                        ui.scope_builder(place, |ui| {
                            ui.multiply_opacity(arrived);
                            toast(ui, &p, message)
                        })
                        .inner
                    });
                    if let (Some(true), Some(notice)) = (shown, message.notice) {
                        out.push(AppCommand::DismissNotice(notice));
                    }
                    !message.gone || shown.is_some()
                });
                if hidden > 0 && ui.add(Btn::new("Dismiss all messages").small()).clicked() {
                    out.extend(snap.notices.iter().map(|n| AppCommand::DismissNotice(n.id)));
                }
            });
    }

    /// Brings the list of shown messages up to date. Old ones are only marked, because they
    /// still have to fade out.
    fn collect_messages(&mut self, p: &Palette, snap: &AppSnapshot, hidden: usize) {
        let own = self.local_toast.iter().map(|(text, _)| Message {
            notice: None,
            icon: Icon::Check,
            colour: p.ok,
            text: text.clone(),
            gone: false,
        });
        let notices = snap.notices.iter().skip(hidden).map(|notice| {
            let (icon, colour) = widgets::severity_look(p, notice.severity);
            Message {
                notice: Some(notice.id),
                icon,
                colour,
                text: safe(&notice.text),
                gone: false,
            }
        });
        for message in &mut self.messages {
            message.gone = true;
        }
        for message in own.chain(notices) {
            let known = |m: &&mut Message| m.notice == message.notice;
            match self.messages.iter_mut().find(known) {
                Some(shown) => *shown = message,
                None => self.messages.push(message),
            }
        }
    }

    fn ask_confirmation(&mut self, ui: &Ui, out: &mut Vec<AppCommand>) {
        let id = Id::unique("confirm");
        let Some(question) = &self.confirm else {
            widgets::dialog_closed(ui.ctx(), id);
            return;
        };
        let mut answer = None;
        let response = widgets::dialog(ui.ctx(), id, 390.0, |ui| {
            ui.add(Label::new(theme::card_title(safe(&question.title))).wrap());
            widgets::muted(ui, safe(&question.body));
            ui.add_space(S3);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // Room for the focus ring between the two.
                ui.spacing_mut().item_spacing.x = S3;
                if ui.add(Btn::new(question.action).danger()).clicked() {
                    answer = Some(true);
                }
                let cancel = ui.add(Btn::new("Cancel"));
                // Start on the harmless choice, so Enter cannot destroy anything.
                if ui.memory(|m| m.focused().is_none()) {
                    cancel.request_focus();
                }
                if cancel.clicked() {
                    answer = Some(false);
                }
            });
        });
        if response.should_close() && answer.is_none() {
            answer = Some(false);
        }
        if let Some(yes) = answer
            && let Some(question) = self.confirm.take()
            && yes
        {
            out.push(question.command);
        }
    }

    fn no_engine(&mut self, ui: &mut Ui) {
        let mut start = false;
        CentralPanel::default_margins().show(ui, |ui| {
            page(ui, "no-engine", |ui| {
                ui.vertical_centered(|ui| {
                    ui.set_max_width(460.0);
                    ui.add_space(ui.available_height().min(600.0) * 0.18);
                    if let Some(logo) = &self.logo {
                        ui.add(egui::Image::new(logo).fit_to_exact_size(Vec2::splat(88.0)));
                    }
                    ui.add_space(S3);
                    ui.add(
                        Label::new(theme::page_title("MixerLink could not start its engine"))
                            .wrap(),
                    );
                    widgets::muted(ui, safe(&self.engine_problem));
                    ui.add_space(S3);
                    widgets::muted(
                        ui,
                        "You can still look around with made-up people, plugins and files.",
                    );
                    ui.add_space(S2);
                    start = ui
                        .add(Btn::new("Explore demo").icon(Icon::Play).primary())
                        .clicked();
                });
            });
        });
        if start {
            self.start_demo(ui.ctx());
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.send(AppCommand::Shutdown);
        if let Some(Some(real)) = &self.parked {
            real.send(AppCommand::Shutdown);
        }
    }
}

fn index_of(screen: Screen) -> usize {
    Screen::ALL.iter().position(|s| *s == screen).unwrap_or(0)
}

/// Rounds the page where it meets the navigation.
fn page_corners(ui: &Ui, whole: Rect, edge: f32, radius: f32) {
    let p = Palette::of(ui);
    if p.outlined() {
        return;
    }
    let colours = [p.rail, p.base];
    let painter = ui.painter().with_clip_rect(whole);
    let (top, bottom) = (pos2(edge, whole.top()), pos2(edge, whole.bottom()));
    brand::notch(&painter, top, vec2(1.0, 1.0), radius, colours);
    brand::notch(&painter, bottom, vec2(1.0, -1.0), radius, colours);
}

/// Redraw when, and only when, the engine has something new.
fn listen(ctx: &egui::Context, backend: &dyn Backend) {
    let ctx = ctx.clone();
    backend.on_change(Box::new(move || ctx.request_repaint()));
}

fn load_logo(ctx: &egui::Context) -> Option<TextureHandle> {
    let image = crate::decode_png(include_bytes!("../../../assets/icon-256.png"))?;
    // The picture is drawn far smaller than it is; mipmaps keep the thin lines smooth.
    let options = egui::TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear));
    Some(ctx.load_texture("logo", image, options))
}

#[must_use]
pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
}

/// A scrolling page with the standard margins.
///
/// The scroll bar stands in the margin, so nothing moves aside when it appears.
pub fn page(ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui)) {
    let place = ui.available_rect_before_wrap();
    let with_bar = place.with_max_x(place.right() + S3);
    ui.data_mut(|d| d.insert_temp(page_height_id(), place.height()));
    let mut around = ui.new_child(UiBuilder::new().id_salt(id).max_rect(with_bar));
    ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink([false, false])
        .show(&mut around, |ui| {
            ui.set_max_width(place.width());
            ui.spacing_mut().item_spacing.y = S3;
            ui.add_space(S2);
            add(ui);
            ui.add_space(S4);
        });
    ui.expand_to_include_rect(place);
}

fn page_height_id() -> Id {
    Id::unique("page-height")
}

/// How much of the open [`page`] the window shows at once.
pub fn page_height(ui: &Ui) -> f32 {
    ui.data(|d| d.get_temp(page_height_id())).unwrap_or(0.0)
}

/// Title on the left, actions on the right, or below it when there is no room.
pub fn heading(ui: &mut Ui, title: &str, hint: &str, actions: impl FnOnce(&mut Ui)) {
    let id = ui.scope_id().with(("heading", title));
    // Known from the last frame; infinite while the buttons need more than one row.
    let buttons = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(0.0);
    let font = theme::strong(theme::PAGE_TITLE);
    let text = widgets::one_line(ui, title, font, Palette::of(ui).text, f32::INFINITY);
    let beside = text.size().x + S3 + buttons <= ui.available_width();
    let mut width = 0.0;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        let name = Label::new(theme::page_title(title)).truncate();
        let add = |ui: &mut Ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(S2);
            actions(ui);
            let used = ui.min_rect();
            let one_row = used.height() < 1.5 * theme::CONTROL_HEIGHT;
            width = if one_row { used.width() } else { f32::INFINITY };
        };
        if beside {
            widgets::sides(
                ui,
                |ui| {
                    ui.add(name);
                },
                add,
            );
        } else {
            ui.add(name);
            ui.add_space(S1);
            widgets::row(ui, add);
        }
        if !hint.is_empty() {
            widgets::muted(ui, hint);
        }
    });
    #[allow(clippy::float_cmp)]
    if width != buttons {
        ui.data_mut(|d| d.insert_temp(id, width));
        ui.ctx().request_repaint();
    }
}

// ---- parts of the top bar --------------------------------------------------

#[must_use]
pub const fn phase_text(phase: Phase) -> &'static str {
    match phase {
        Phase::Idle => "Not in a room",
        Phase::Opening => "Opening the room",
        Phase::Hosting => "Hosting",
        Phase::Connecting => "Connecting",
        Phase::WaitingForApproval => "Waiting for the host",
        Phase::Joined => "Connected",
        Phase::Reconnecting => "Connection lost, retrying",
    }
}

fn room_state(ui: &mut Ui, snap: &AppSnapshot) {
    let p = Palette::of(ui);
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let title = match &snap.room {
            Some(room) => safe(&room.name),
            None => "MixerLink".to_owned(),
        };
        widgets::cut(ui, theme::card_title(title));
        let mut text = phase_text(snap.phase).to_owned();
        if snap.phase.in_room() {
            let people = snap.peers.len();
            let noun = if people == 1 { "person" } else { "people" };
            text = format!("{text}, {people} {noun}");
        }
        let colour = if snap.phase == Phase::Reconnecting {
            p.warn
        } else {
            p.muted
        };
        widgets::cut(ui, theme::small(text).color(colour));
    });
}

fn status_chips(ui: &mut Ui, snap: &AppSnapshot, wide: bool) {
    let p = Palette::of(ui);
    let text = |long: &'static str| if wide { long } else { "" };
    let (colour, word, meaning) = match snap.bridge.state {
        BridgeState::Connected => (p.ok, "FL linked", "MixerLink is talking to FL Studio."),
        BridgeState::WaitingForScript => (
            p.warn,
            "FL waiting",
            "The MIDI ports are ready, but FL Studio has not answered yet. Open the FL Studio screen for help.",
        ),
        BridgeState::PortsBusy => (
            p.bad,
            "Ports busy",
            "Another program is using the MixerLink MIDI ports. Open the FL Studio screen for help.",
        ),
        BridgeState::PortsMissing => (
            p.bad,
            "FL not linked",
            "The two virtual MIDI ports do not exist yet. Open the FL Studio screen for help.",
        ),
    };
    // This side is laid out from right to left.
    if let Some(role) = snap.my_role {
        widgets::chip(ui, Some(Icon::Person), role.label(), p.text)
            .on_hover_text(format!("Your role. {}", role_meaning(role)));
    }
    let icon = if colour == p.ok {
        Icon::Plug
    } else {
        Icon::Warning
    };
    widgets::chip(ui, Some(icon), text(word), colour).on_hover_text(meaning);
    if snap.phase.in_room() {
        let (icon, colour, word, meaning) = if snap.phase == Phase::Reconnecting {
            (
                Icon::ShieldOff,
                p.warn,
                "Offline",
                "Nothing is sent while the connection is down.",
            )
        } else {
            (
                Icon::Shield,
                p.ok,
                "Encrypted",
                "Everything between you and the host is encrypted, and both sides proved that they know the room code.",
            )
        };
        widgets::chip(ui, Some(icon), text(word), colour).on_hover_text(meaning);
    }
}

#[must_use]
pub const fn role_meaning(role: Role) -> &'static str {
    match role {
        Role::Host => "The host runs the room and lets people in.",
        Role::CoOp => "Co-op: sends and receives edits.",
        Role::Follow => "Follow: receives edits but cannot send any.",
        Role::Inspector => {
            "Inspector: sees setups and activity. Nothing is written to their FL Studio."
        }
    }
}

fn activity_light(ui: &mut Ui, snap: &AppSnapshot) {
    let p = Palette::of(ui);
    let age = snap
        .sync
        .last_activity_ms
        .map(|at| unix_ms().saturating_sub(at));
    let lit = !snap.sync.paused && age.is_some_and(|age| age < ACTIVITY_LIGHT_MS);
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
    if lit {
        let left = ACTIVITY_LIGHT_MS.saturating_sub(age.unwrap_or(0)).max(20);
        ui.ctx().request_repaint_after(Duration::from_millis(left));
    }
    // A ring that fills while edits are moving.
    let t = motion::ease(ui.ctx(), response.id.with("lit"), lit, motion::MOVE);
    let painter = ui.painter();
    painter.circle_stroke(
        rect.center(),
        5.5,
        Stroke::new(2.0, mix(p.outline, p.ok, t)),
    );
    if t > 0.0 {
        painter.circle_filled(rect.center(), 5.5 * t, p.ok);
    }
    let word = if lit {
        "Edits are moving"
    } else {
        "No edits right now"
    };
    response.widget_info(|| WidgetInfo::labeled(egui::Role::Label, true, word));
    response.on_hover_text(format!(
        "{word}. Received {} and sent {} in this session.",
        snap.sync.ops_in, snap.sync.ops_out
    ));
}

fn demo_badge(ui: &mut Ui, can_leave: bool, leave: &mut bool) {
    let p = Palette::of(ui);
    if can_leave && ui.add(Btn::new("Leave demo").quiet().small()).clicked() {
        *leave = true;
    }
    widgets::tag(ui, "DEMO", p.on_chosen, p.chosen)
        .on_hover_text("Everything shown is made up. Nothing leaves this PC.");
}

fn pause_button(ui: &mut Ui, snap: &AppSnapshot, out: &mut Vec<AppCommand>, wide: bool) {
    let paused = snap.sync.paused;
    let (label, icon) = match (paused, wide) {
        (true, true) => ("Resume sync", Icon::Play),
        (true, false) => ("Resume", Icon::Play),
        (false, true) => ("Pause sync", Icon::Pause),
        (false, false) => ("Pause", Icon::Pause),
    };
    let button = Btn::new(label).icon(icon).large();
    let button = if paused { button.primary() } else { button };
    let response = ui.add(button).on_hover_text(if paused {
        "Sync is paused. Nothing is sent or applied until you resume."
    } else {
        "Stop sending and applying edits right away. You stay in the room."
    });
    if response.clicked() {
        out.push(AppCommand::SetPaused(!paused));
    }
}

// ---- navigation ------------------------------------------------------------

/// Small number on a navigation item: how many things wait for the user there.
fn badge(screen: Screen, snap: &AppSnapshot) -> usize {
    match screen {
        Screen::Home => snap.pending.len(),
        Screen::Live => usize::from(snap.sync.pending_snapshot.is_some()),
        Screen::Files => snap
            .offers
            .iter()
            .filter(|o| !o.mine && o.state == TransferState::Offered)
            .count(),
        Screen::Link => snap
            .health
            .iter()
            .filter(|h| h.state == HealthState::Failed)
            .count(),
        Screen::Matrix | Screen::Settings => 0,
    }
}

/// The open tab is an opening in the orange that shows the page behind it.
fn open_tab(ui: &Ui, area: Rect, top: f32, height: f32) {
    let p = Palette::of(ui);
    let painter = ui.painter();
    if p.outlined() {
        let at = Rect::from_min_max(
            pos2(area.left() + 6.0, top),
            pos2(area.right() - 6.0, top + height),
        );
        painter.rect_filled(at, 12.0, p.chosen);
        return;
    }
    let at = Rect::from_min_max(
        pos2(area.left() + S2, top),
        pos2(area.right(), top + height),
    );
    let corners = CornerRadius {
        nw: 14,
        sw: 14,
        ..CornerRadius::ZERO
    };
    painter.rect_filled(at, corners, p.base);
    let colours = [p.base, p.rail];
    brand::notch(painter, at.right_top(), vec2(-1.0, -1.0), 12.0, colours);
    brand::notch(painter, at.right_bottom(), vec2(-1.0, 1.0), 12.0, colours);
}

fn nav_item(ui: &mut Ui, screen: Screen, open: bool, badge: usize, height: f32) -> bool {
    let p = Palette::of(ui);
    let compact = height < 50.0;
    let size = vec2(ui.available_width(), height);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let name = if badge > 0 {
        format!("{}, {badge} waiting", screen.label())
    } else {
        screen.label().to_owned()
    };
    response.widget_info(|| WidgetInfo::selected(egui::Role::Button, true, open, &name));
    let ctx = ui.ctx();
    let painter = ui.painter();
    let id = response.id;
    let follow = |name: &str, on: bool| motion::ease(ctx, id.with(name), on, motion::QUICK);
    let lit = follow("hover", response.hovered() && !open);
    let pressed = follow("press", response.is_pointer_button_down_on());
    let chosen = motion::ease(ctx, id.with("open"), open, motion::MOVE);

    // The part of the item that is painted; the whole width can be pressed.
    let tile = Rect::from_min_max(
        rect.min + vec2(S2, 0.0),
        pos2(rect.right() - S2, rect.bottom()),
    );
    if lit > 0.0 {
        let shade = if p.outlined() {
            p.hover
        } else {
            Color32::WHITE
        };
        let strength = if p.outlined() { lit } else { 0.22 * lit };
        painter.rect_filled(tile, 14.0, shade.gamma_multiply(strength));
    }
    let on_open = if p.outlined() { p.on_chosen } else { p.text };
    let colour = mix(p.on_rail, on_open, chosen);
    let centre = if compact {
        tile.center()
    } else {
        pos2(tile.center().x, rect.top() + 23.0)
    };
    // The icon hops when its tab opens, and gives way under the finger.
    let hop = (chosen * std::f32::consts::PI).sin() * 0.14;
    let side = 23.0 * (1.0 + hop - 0.08 * pressed);
    let turn = if screen == Screen::Settings {
        // One tooth further, so it looks the same when it stops.
        chosen * std::f32::consts::FRAC_PI_4
    } else {
        0.0
    };
    icons::paint_turned(
        painter,
        Rect::from_center_size(centre, Vec2::splat(side)),
        screen.icon(),
        colour,
        turn,
    );
    if !compact {
        let font = egui::FontId::proportional(12.5);
        let label = widgets::one_line(ui, screen.label(), font, colour, rect.width());
        let x = tile.center().x - label.size().x / 2.0;
        painter.galley_with_override_text_color(pos2(x, rect.bottom() - 21.0), label, colour);
    }
    if badge > 0 {
        nav_badge(
            ui,
            id.with(("badge", badge)),
            centre + vec2(14.0, -10.0),
            badge,
            chosen,
        );
    }
    widgets::focus_ring(ui, &response, tile.shrink(3.0), 11.0);
    let clicked = response.clicked();
    if compact {
        response.on_hover_text(name);
    }
    clicked
}

/// Pops up when the number changes.
fn nav_badge(ui: &Ui, id: Id, at: egui::Pos2, count: usize, open: f32) {
    let p = Palette::of(ui);
    let (fill, colour) = if p.outlined() {
        (p.accent_fill, p.on_accent)
    } else {
        // Dark on the orange, and orange where the open tab shows the dark page.
        (mix(p.on_rail, p.rail, open), mix(p.rail, p.on_rail, open))
    };
    let size = motion::appear(ui.ctx(), id, motion::MOVE);
    let text = if count > 9 {
        "9+".to_owned()
    } else {
        count.to_string()
    };
    let painter = ui.painter();
    painter.circle_filled(at, 8.5 * (0.4 + 0.6 * size), fill);
    let font = theme::strong(11.5);
    painter.text(at, Align2::CENTER_CENTER, text, font, colour);
}

/// Returns true when the close button was pressed.
fn toast(ui: &mut Ui, p: &Palette, message: &Message) -> bool {
    let close = message.notice.is_some();
    let mut dismissed = false;
    Frame::new()
        .fill(p.raised)
        .stroke(Stroke::new(1.0, p.edge))
        .corner_radius(CornerRadius::same(14))
        .shadow(ui.visuals().popup_shadow)
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                widgets::icon(ui, message.icon, 18.0, message.colour);
                let room = ui.available_width() - if close { 36.0 } else { 0.0 };
                ui.vertical(|ui| {
                    ui.set_width(room);
                    ui.add(Label::new(RichText::new(&message.text)).wrap());
                });
                if close {
                    dismissed = ui
                        .add(
                            Btn::new("Dismiss")
                                .icon(Icon::Cross)
                                .icon_only()
                                .quiet()
                                .small(),
                        )
                        .clicked();
                }
            });
        });
    dismissed
}
