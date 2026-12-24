//! The window: top bar, navigation, messages, and the current screen.

use crate::dialogs::{self, Dialogs};
use crate::icons::{self, Icon};
use crate::screens::{files, home, link, live, matrix, settings};
use crate::theme::{self, Palette, S1, S2, S3, S4, S6};
use crate::widgets::{self, Btn, safe};
use egui::{
    Align, Align2, Area, CentralPanel, Color32, CornerRadius, Frame, Id, Key, Label, Layout,
    Margin, Modal, Modifiers, Order, Panel, Rect, RichText, ScrollArea, Sense, Stroke,
    TextureHandle, Ui, Vec2, WidgetInfo, pos2, vec2,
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
/// "4 s ago" texts are refreshed this often while nothing else happens.
const CLOCK_REFRESH: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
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

    const fn icon(self) -> Icon {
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
    logo: Option<TextureHandle>,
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
            logo: load_logo(ctx),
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

        self.top_bar(ui, &snap, &mut out, &mut leave_demo);
        self.rail(ui, &snap);
        let margin = if ui.available_width() < 700.0 { 12 } else { 24 };
        CentralPanel::no_frame()
            .frame(
                Frame::new()
                    .fill(Palette::of(ui).base)
                    .inner_margin(Margin {
                        left: margin,
                        right: margin,
                        top: 0,
                        bottom: 0,
                    }),
            )
            .show(ui, |ui| {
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
                    Screen::Home => page(ui, "home", |ui| home::show(ui, &mut cx, &mut s.home)),
                    Screen::Matrix => matrix::show(ui, &mut cx, &mut s.matrix),
                    Screen::Live => live::show(ui, &mut cx, &mut s.live),
                    Screen::Files => page(ui, "files", |ui| files::show(ui, &mut cx, &mut s.files)),
                    Screen::Link => page(ui, "link", |ui| link::show(ui, &mut cx)),
                    Screen::Settings => settings::show(ui, &mut cx, &mut s.settings),
                }
            });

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

    // ---- frame around the screens ------------------------------------------

    fn top_bar(
        &self,
        ui: &mut Ui,
        snap: &AppSnapshot,
        out: &mut Vec<AppCommand>,
        leave_demo: &mut bool,
    ) {
        let p = Palette::of(ui);
        let frame = Frame::new()
            .fill(p.chrome)
            .inner_margin(Margin::symmetric(16, 10));
        Panel::top("top-bar")
            .frame(frame)
            .resizable(false)
            .show(ui, |ui| {
                let wide = ui.available_width() >= 860.0;
                widgets::sides(
                    ui,
                    |ui| {
                        if let Some(logo) = &self.logo {
                            ui.add(egui::Image::new(logo).fit_to_exact_size(Vec2::splat(32.0)));
                        }
                        ui.add_space(S1);
                        room_state(ui, snap);
                    },
                    |ui| {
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

    fn rail(&mut self, ui: &mut Ui, snap: &AppSnapshot) {
        let p = Palette::of(ui);
        let compact = ui.available_width() < 760.0 || ui.available_height() < 420.0;
        let width = if compact { 56.0 } else { 92.0 };
        Panel::left("rail")
            .frame(
                Frame::new()
                    .fill(p.chrome)
                    .inner_margin(Margin::symmetric(6, 4)),
            )
            .resizable(false)
            .exact_size(width)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = S1;
                for screen in Screen::ALL {
                    if nav_item(
                        ui,
                        screen,
                        self.screen == screen,
                        badge(screen, snap),
                        compact,
                    ) {
                        self.screen = screen;
                    }
                }
            });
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
        if self.hide_messages || (snap.notices.is_empty() && self.local_toast.is_none()) {
            return;
        }
        let p = Palette::of(ui);
        Area::new(Id::unique("toasts"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, vec2(-S4, -S4))
            .show(ui.ctx(), |ui| {
                let width = 340.0_f32.min(ui.ctx().content_rect().width() - 2.0 * S4);
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = S2;
                if let Some((text, _)) = &self.local_toast {
                    toast(ui, &p, Icon::Check, p.ok, text, false);
                }
                let hidden = snap.notices.len().saturating_sub(TOASTS_SHOWN);
                for notice in snap.notices.iter().skip(hidden) {
                    let (icon, colour) = widgets::severity_look(&p, notice.severity);
                    if toast(ui, &p, icon, colour, &safe(&notice.text), true) {
                        out.push(AppCommand::DismissNotice(notice.id));
                    }
                }
                if hidden > 0 && ui.add(Btn::new("Dismiss all messages").small()).clicked() {
                    out.extend(snap.notices.iter().map(|n| AppCommand::DismissNotice(n.id)));
                }
            });
    }

    fn ask_confirmation(&mut self, ui: &Ui, out: &mut Vec<AppCommand>) {
        let Some(question) = &self.confirm else {
            return;
        };
        let mut answer = None;
        let response = Modal::new(Id::unique("confirm")).show(ui.ctx(), |ui| {
            ui.set_width(380.0_f32.min(ui.ctx().content_rect().width() - 80.0));
            ui.add(Label::new(theme::card_title(safe(&question.title))).wrap());
            widgets::muted(ui, safe(&question.body));
            ui.add_space(S2);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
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
pub fn page(ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui)) {
    ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = S3;
            ui.add_space(S4);
            add(ui);
            ui.add_space(S6);
        });
}

/// Title on the left, actions on the right.
pub fn heading(ui: &mut Ui, title: &str, hint: &str, actions: impl FnOnce(&mut Ui)) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        widgets::sides(
            ui,
            |ui| {
                ui.add(Label::new(theme::page_title(title)).truncate());
            },
            |ui| {
                ui.spacing_mut().item_spacing.x = S2;
                actions(ui);
            },
        );
        if !hint.is_empty() {
            widgets::muted(ui, hint);
        }
    });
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
        widgets::cut(ui, theme::bold(title));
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
        ui.painter().circle_filled(rect.center(), 5.0, p.ok);
        let left = ACTIVITY_LIGHT_MS.saturating_sub(age.unwrap_or(0)).max(20);
        ui.ctx().request_repaint_after(Duration::from_millis(left));
    } else {
        ui.painter()
            .circle_stroke(rect.center(), 4.5, Stroke::new(1.5, p.outline));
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
    widgets::chip_filled(ui, None, "DEMO", Color32::BLACK, p.warn)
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

fn nav_item(ui: &mut Ui, screen: Screen, selected: bool, badge: usize, compact: bool) -> bool {
    let p = Palette::of(ui);
    let height = if compact { 44.0 } else { 60.0 };
    let size = vec2(ui.available_width(), height);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let name = if badge > 0 {
        format!("{}, {badge} waiting", screen.label())
    } else {
        screen.label().to_owned()
    };
    response.widget_info(|| WidgetInfo::selected(egui::Role::Button, true, selected, &name));
    let painter = ui.painter();
    if selected || response.hovered() {
        let fill = if selected { p.raised } else { p.card };
        painter.rect_filled(rect, CornerRadius::same(8), fill);
    }
    if selected {
        let bar = Rect::from_min_size(rect.min + vec2(0.0, height * 0.25), vec2(3.0, height * 0.5));
        painter.rect_filled(bar, 1.5, p.accent);
    }
    let colour = if selected || response.hovered() {
        p.text
    } else {
        p.muted
    };
    let centre = if compact {
        rect.center()
    } else {
        pos2(rect.center().x, rect.top() + 22.0)
    };
    icons::paint(
        painter,
        Rect::from_center_size(centre, Vec2::splat(22.0)),
        screen.icon(),
        colour,
    );
    if !compact {
        let font = egui::FontId::proportional(12.0);
        let label = widgets::one_line(ui, screen.label(), font, colour, rect.width());
        let x = rect.center().x - label.size().x / 2.0;
        painter.galley(pos2(x, rect.bottom() - 21.0), label, colour);
    }
    if badge > 0 {
        let at = centre + vec2(13.0, -10.0);
        painter.circle_filled(at, 8.0, p.accent_fill);
        let text = if badge > 9 {
            "9+".to_owned()
        } else {
            badge.to_string()
        };
        painter.text(
            at,
            Align2::CENTER_CENTER,
            text,
            theme::strong(11.0),
            p.on_accent,
        );
    }
    widgets::focus_ring(ui, &response, rect.shrink(2.0), 8.0);
    let clicked = response.clicked();
    if compact {
        response.on_hover_text(name);
    }
    clicked
}

fn toast(ui: &mut Ui, p: &Palette, kind: Icon, colour: Color32, text: &str, close: bool) -> bool {
    let mut dismissed = false;
    Frame::new()
        .fill(p.raised)
        .stroke(Stroke::new(1.0, p.outline))
        .corner_radius(CornerRadius::same(8))
        .shadow(ui.visuals().popup_shadow)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                widgets::icon(ui, kind, 18.0, colour);
                let room = ui.available_width() - if close { 36.0 } else { 0.0 };
                ui.vertical(|ui| {
                    ui.set_width(room);
                    ui.add(Label::new(RichText::new(text)).wrap());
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
