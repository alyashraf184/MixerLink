//! Draws every screen without a real window and presses the important buttons.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use mixerlink_app::api::*;
use mixerlink_app::demo::DemoBackend;
use mixerlink_proto::compat::{
    CompatAlert, CompatReport, CompatRow, MatchStatus, PeerCell, Severity,
};
use mixerlink_proto::control::{DisplayName, Note, Role, RoomName};
use mixerlink_proto::daw::ParamGroup;
use mixerlink_proto::manifest::{PluginFormat, PluginKind};
use mixerlink_proto::path_rules::SafeRelPath;
use mixerlink_proto::{DeviceId, PeerId, Text};
use mixerlink_ui::app::{App, Screen};
use mixerlink_ui::{motion, theme};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Shows a given snapshot and writes down the commands.
struct Recorder {
    snapshot: Mutex<Arc<AppSnapshot>>,
    commands: Mutex<Vec<AppCommand>>,
}

impl Backend for Recorder {
    fn snapshot(&self) -> Arc<AppSnapshot> {
        Arc::clone(&self.snapshot.lock().unwrap())
    }
    fn send(&self, command: AppCommand) {
        self.commands.lock().unwrap().push(command);
    }
    fn on_change(&self, _wake: Box<dyn Fn() + Send + Sync>) {}
}

/// The demo's data, frozen.
fn demo() -> AppSnapshot {
    let mut snapshot = (*DemoBackend::start().unwrap().snapshot()).clone();
    snapshot.notices.clear();
    snapshot
}

struct Window {
    harness: Harness<'static, App>,
    recorder: Arc<Recorder>,
}

impl Window {
    fn sized(snapshot: AppSnapshot, screen: Screen, size: [f32; 2]) -> Self {
        // Longer than any animation, so each frame shows the finished picture.
        Self::with_frames_of(0.25, snapshot, screen, size)
    }

    fn with_frames_of(seconds: f32, snapshot: AppSnapshot, screen: Screen, size: [f32; 2]) -> Self {
        let recorder = Arc::new(Recorder {
            snapshot: Mutex::new(Arc::new(snapshot)),
            commands: Mutex::default(),
        });
        let backend: Arc<dyn Backend> = recorder.clone();
        let harness = Harness::builder()
            .with_size(size)
            .with_step_dt(seconds)
            .allow_missing_glyphs()
            .with_context_setup(|ctx| {
                // The fonts built into egui, so the tests do not depend on the PC.
                theme::install_fonts(ctx, false);
                theme::apply(ctx, false);
            })
            .build_eframe(|cc| {
                let mut app = App::new(&cc.egui_ctx, Ok(backend));
                app.screen = screen;
                app
            });
        let mut window = Self { harness, recorder };
        window.settle();
        window
    }

    fn open(snapshot: AppSnapshot, screen: Screen) -> Self {
        Self::sized(snapshot, screen, [1280.0, 1600.0])
    }

    /// A few frames; the clock in the texts would keep `run` busy.
    fn settle(&mut self) {
        self.harness.run_steps(4);
    }

    fn click(&mut self, label: &str) {
        self.harness
            .query_all_by_label(label)
            .next()
            .unwrap_or_else(|| panic!("no '{label}' on the screen"))
            .click();
        self.settle();
    }

    /// What the program does at its start when Windows is set to show no animations.
    fn stop_animations(&self) {
        motion::set_enabled(&self.harness.ctx, false);
        theme::apply(&self.harness.ctx, false);
    }

    /// Whether the window only waits for something to happen, instead of drawing on and on.
    fn rests(&self) -> bool {
        let root = &self.harness.output().viewport_output[&egui::ViewportId::ROOT];
        root.repaint_delay > Duration::from_secs(1)
    }

    fn shows(&self, text: &str) -> bool {
        self.harness
            .query_all_by_label_contains(text)
            .next()
            .is_some()
    }

    fn take(&self) -> Vec<AppCommand> {
        std::mem::take(&mut *self.recorder.commands.lock().unwrap())
    }

    /// Clicks and expects exactly one command.
    fn command(&mut self, label: &str) -> AppCommand {
        self.take();
        self.click(label);
        let mut commands = self.take();
        assert_eq!(commands.len(), 1, "{label}: {commands:?}");
        commands.remove(0)
    }
}

const SIZES: [[f32; 2]; 6] = [
    // Maximized on usual screens.
    [2048.0, 1104.0],
    [1536.0, 816.0],
    [1280.0, 800.0],
    [960.0, 640.0],
    // 960 x 640 and 1280 x 800 at a 200 % scale.
    [480.0, 320.0],
    [640.0, 400.0],
];

/// Every widget must stay inside the window sideways; scrolling is only vertical,
/// except for the wide comparison table.
fn check_width(window: &Window, screen: Screen, size: [f32; 2]) {
    if screen == Screen::Matrix {
        return;
    }
    let mut nodes = vec![window.harness.root()];
    while let Some(node) = nodes.pop() {
        if let Some(label) = node.accesskit_node().label() {
            let rect = node.rect();
            assert!(
                rect.left() >= -1.0 && rect.right() <= size[0] + 1.0,
                "{screen:?} at {size:?}: '{label}' sticks out: {rect:?}"
            );
        }
        nodes.extend(node.children());
    }
}

/// The demo's data as somebody sees it who is a guest, or in no room at all.
fn demo_in(phase: Phase) -> AppSnapshot {
    let mut snapshot = demo();
    snapshot.phase = phase;
    snapshot.pending.clear();
    if phase == Phase::Idle {
        snapshot.room = None;
        snapshot.peers.clear();
    }
    snapshot
}

fn draw_everywhere(snapshot: &AppSnapshot) {
    for size in SIZES {
        for screen in Screen::ALL {
            let window = Window::sized(snapshot.clone(), screen, size);
            check_width(&window, screen, size);
        }
    }
}

#[test]
fn every_screen_draws_demo_data() {
    draw_everywhere(&demo());
    for size in SIZES {
        for phase in [Phase::Idle, Phase::Joined, Phase::Reconnecting] {
            let window = Window::sized(demo_in(phase), Screen::Home, size);
            check_width(&window, Screen::Home, size);
        }
    }
    for screen in Screen::ALL {
        assert!(Window::open(demo(), screen).shows("DEMO"));
    }
}

#[test]
fn every_screen_draws_an_empty_snapshot() {
    draw_everywhere(&AppSnapshot::default());
    for phase in [
        Phase::Opening,
        Phase::Hosting,
        Phase::Connecting,
        Phase::WaitingForApproval,
        Phase::Joined,
        Phase::Reconnecting,
    ] {
        let snapshot = AppSnapshot {
            phase,
            ..AppSnapshot::default()
        };
        for screen in Screen::ALL {
            Window::open(snapshot.clone(), screen);
        }
    }
    assert!(Window::open(AppSnapshot::default(), Screen::Live).shows("You are not in a room"));
    assert!(!Window::open(AppSnapshot::default(), Screen::Home).shows("DEMO"));
}

/// Text that tries to break the layout or to look like something else.
fn hostile(which: usize) -> String {
    match which {
        0 => "W".repeat(4_000),
        1 => "שלום עולם مرحبا بالعالم ".repeat(30),
        2 => "👩‍🎤🎛️🔥".repeat(200),
        3 => "https://evil.example/login \u{202E}exe.flp\u{202C}\n\n\n\tfoo".to_owned(),
        _ => "a\u{0301}\u{0301}\u{0301}\u{0301}\u{0301}\u{0301}".repeat(300),
    }
}

fn poisoned(which: usize) -> AppSnapshot {
    let mut s = demo();
    let text = hostile(which);
    let name: DisplayName = Text::clean(&text);
    for peer in &mut s.peers {
        peer.name = name.clone();
    }
    for person in &mut s.pending {
        person.name = name.clone();
    }
    if let Some(room) = &mut s.room {
        room.name = RoomName::clean(&text);
    }
    for room in &mut s.discovered {
        room.name = RoomName::clean(&text);
    }
    for offer in &mut s.offers {
        offer.offer.note = Note::clean(&text);
        offer.offer.path = SafeRelPath::parse(&format!("{}.wav", "x".repeat(110))).unwrap();
        if matches!(offer.state, TransferState::Failed(_)) {
            offer.state = TransferState::Failed(text.clone());
        }
    }
    for item in Arc::make_mut(&mut s.activity) {
        item.kind = match &item.kind {
            ActivityKind::Edit { key, outcome, .. } => ActivityKind::Edit {
                key: *key,
                old: Some(text.clone()),
                new: text.clone(),
                outcome: *outcome,
            },
            ActivityKind::Note(_) => ActivityKind::Note(text.clone()),
            ActivityKind::Info(_) => ActivityKind::Info(text.clone()),
            ActivityKind::Warning(_) => ActivityKind::Warning(text.clone()),
        };
    }
    let report = Arc::make_mut(s.compat.as_mut().unwrap());
    for (_, peer) in &mut report.peers {
        *peer = text.clone();
    }
    for row in &mut report.rows {
        row.name = text.clone();
        row.vendor = Some(text.clone());
        for cell in &mut row.cells {
            for (_, version) in &mut cell.installed {
                *version = Some(text.clone());
            }
        }
    }
    report.alerts = vec![
        CompatAlert {
            severity: Severity::Problem,
            message: text.clone(),
        };
        40
    ];
    for backup in &mut s.backups {
        backup.original_name = text.clone();
    }
    for check in &mut s.health {
        check.title = text.clone();
        check.detail = text.clone();
        check.fix = Some(text.clone());
    }
    for device in &mut s.trusted {
        device.name = text.clone();
    }
    s.banned = (0..3)
        .map(|n| BannedView {
            device: DeviceId([n; 32]),
            name: text.clone(),
            banned_unix_ms: 0,
        })
        .collect();
    s.notices = (0..12)
        .map(|id| Notice {
            id,
            severity: Severity::Problem,
            text: text.clone(),
        })
        .collect();
    s
}

#[test]
fn hostile_text_neither_breaks_the_layout_nor_becomes_a_link() {
    for which in 0..5 {
        let snapshot = poisoned(which);
        draw_everywhere(&snapshot);
        for screen in Screen::ALL {
            let window = Window::open(snapshot.clone(), screen);
            let mut nodes = vec![window.harness.root()];
            while let Some(node) = nodes.pop() {
                let node_data = node.accesskit_node();
                assert_ne!(node_data.role(), egui::accesskit::Role::Link);
                let label = node_data.label().unwrap_or_default();
                assert!(!label.contains('\u{202E}'), "{screen:?}: {label:?}");
                nodes.extend(node.children());
            }
        }
    }
}

#[test]
fn pause_and_navigation() {
    let mut window = Window::open(demo(), Screen::Home);
    assert!(matches!(
        window.command("Pause sync"),
        AppCommand::SetPaused(true)
    ));
    window.click("Live session");
    assert_eq!(window.harness.state().screen, Screen::Live);
    window
        .harness
        .key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Num6);
    window.settle();
    assert_eq!(window.harness.state().screen, Screen::Settings);

    let mut snapshot = demo();
    snapshot.sync.paused = true;
    let mut window = Window::open(snapshot, Screen::Live);
    assert!(window.shows("Sync is paused"));
    assert!(matches!(
        window.command("Resume sync"),
        AppCommand::SetPaused(false)
    ));
}

#[test]
fn approving_and_denying() {
    let snapshot = demo();
    let device = snapshot.pending[0].device;
    let mut window = Window::open(snapshot, Screen::Home);
    window.click("Remember this device");
    match window.command("Approve") {
        AppCommand::Approve {
            device: d,
            role: Role::CoOp,
            remember: true,
        } => assert_eq!(d, device),
        other => panic!("{other:?}"),
    }
    assert!(matches!(window.command("Deny"), AppCommand::Deny { device: d } if d == device));
}

#[test]
fn a_click_cannot_hit_the_card_that_moved_up() {
    let mut snapshot = demo();
    let mut second = snapshot.pending[0].clone();
    second.device = DeviceId([7; 32]);
    second.name = DisplayName::clean("Stranger");
    snapshot.pending.truncate(1);
    snapshot.pending.push(second.clone());
    let mut window = Window::open(snapshot.clone(), Screen::Home);
    // The first person is gone, and the stranger's card takes that place.
    snapshot.pending.remove(0);
    *window.recorder.snapshot.lock().unwrap() = Arc::new(snapshot);
    window.harness.run_steps(1);
    window.take();
    window.harness.get_by_label("Approve").click();
    window.harness.run_steps(1);
    assert!(window.take().is_empty(), "the click came too early");
    window.settle();
    match window.command("Approve") {
        AppCommand::Approve { device, .. } => assert_eq!(device, second.device),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_waiting_guest_sees_the_number_the_host_sees() {
    let mut snapshot = demo();
    let device = DeviceId([0x5A; 32]);
    snapshot.phase = Phase::WaitingForApproval;
    snapshot.my_device = Some(device);
    let window = Window::open(snapshot, Screen::Home);
    assert!(window.shows(&device.code()));

    let mut snapshot = demo();
    snapshot.pending[0].device = device;
    snapshot.pending[0].name_in_use = true;
    let window = Window::open(snapshot, Screen::Home);
    assert!(window.shows(&device.code()) && window.shows("already uses this name"));
}

#[test]
fn closing_the_room_asks_first() {
    let mut window = Window::open(demo(), Screen::Home);
    window.click("Close room");
    assert!(window.shows("Close the room?"));
    window.click("Cancel");
    assert!(!window.shows("Close the room?"));
    assert!(window.take().is_empty());
    window.click("Close room");
    // Enter must not confirm: the harmless button has the focus.
    window.harness.key_press(egui::Key::Enter);
    window.settle();
    assert!(window.take().is_empty());
}

#[test]
fn a_dialog_that_fades_away_is_not_in_the_way() {
    let mut window = Window::with_frames_of(0.02, demo(), Screen::Home, [960.0, 640.0]);
    window.harness.run_steps(20);
    window.click("Close room");
    window.harness.run_steps(20);
    let dialog = window.harness.get_by_label("Cancel").rect();
    window.click("Cancel");
    // Now its picture still fades, but the page below already takes the click.
    assert!(!window.rests() && !window.shows("Close the room?"));
    let below = window.harness.get_by_label("Copy invite").rect();
    assert!((below.center().y - dialog.center().y).abs() < 200.0);
    window.click("Copy invite");
    assert!(window.shows("Invite copied"));
    assert!(window.take().is_empty());
}

/// Things that slide away are still drawn for a moment, but a second click does nothing.
#[test]
fn what_slides_away_takes_no_clicks() {
    let mut window = Window::with_frames_of(0.02, demo(), Screen::Settings, [1280.0, 1600.0]);
    window.harness.run_steps(20);
    window.click("High contrast");
    window.harness.run_steps(20);
    let save = window.harness.get_by_label("Save settings").rect().center();
    let press = |window: &mut Window| {
        for pressed in [true, false] {
            window.harness.event(egui::Event::PointerButton {
                pos: save,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
        }
        window.harness.run_steps(2);
    };
    window.harness.hover_at(save);
    window.harness.run_steps(2);
    window.take();
    press(&mut window);
    assert_eq!(window.take().len(), 1);
    assert!(
        window.shows("Save settings"),
        "it is gone too early to test"
    );
    press(&mut window);
    assert!(window.take().is_empty());
    window.harness.run_steps(20);
    assert!(!window.shows("Save settings"));
}

/// MixerLink runs next to FL Studio for hours, so it may not keep the PC busy.
#[test]
fn every_screen_comes_to_rest() {
    let (alone, guest) = (demo_in(Phase::Idle), demo_in(Phase::Joined));
    for snapshot in [demo(), alone, guest, AppSnapshot::default()] {
        for screen in Screen::ALL {
            for size in [[1280.0, 1600.0], [2048.0, 1104.0]] {
                let mut window = Window::sized(snapshot.clone(), screen, size);
                window.settle();
                assert!(window.rests(), "{screen:?} in {:?}", snapshot.phase);
            }
        }
    }
    let mut window = Window::open(demo(), Screen::Home);
    for tab in [
        "Files, 2 waiting",
        "Settings",
        "Setup match",
        "Live session",
    ] {
        window.click(tab);
        window.settle();
        assert!(window.rests(), "{tab}");
    }
}

/// With "Animation effects" switched off in Windows, everything is in place at once.
#[test]
fn without_animations_nothing_moves() {
    let mut waiting = demo();
    waiting.phase = Phase::Connecting;
    for (snapshot, moves) in [(demo(), false), (waiting, true)] {
        let mut window = Window::with_frames_of(0.02, snapshot, Screen::Home, [1280.0, 800.0]);
        window.harness.run_steps(80);
        assert_eq!(window.rests(), !moves);
        window.stop_animations();
        window.harness.run_steps(2);
        assert!(window.rests());
    }
    let mut window = Window::with_frames_of(0.02, demo(), Screen::Home, [1280.0, 800.0]);
    window.stop_animations();
    window.harness.run_steps(80);
    window.click("Close room");
    assert!(window.rests() && window.shows("Close the room?"));
    window.click("Cancel");
    assert!(window.rests() && !window.shows("Close the room?"));
    window.click("Settings");
    assert!(window.rests() && window.shows("Settings and privacy"));
}

#[test]
fn creating_and_joining() {
    let mut snapshot = demo();
    let invite = snapshot.room.take().unwrap().invite.unwrap();
    snapshot.phase = Phase::Idle;
    let mut window = Window::open(snapshot, Screen::Home);
    match window.command("Create room") {
        AppCommand::CreateRoom {
            name,
            port: Some(47_820),
            default_role: Role::CoOp,
        } => assert_eq!(name, "Mika Sol's room"),
        other => panic!("{other:?}"),
    }
    window.click("Join room");
    assert!(window.take().is_empty(), "an empty invite cannot be sent");
    window
        .harness
        .get_by_role_and_label(egui::accesskit::Role::TextInput, "Invite")
        .focus();
    window.settle();
    window
        .harness
        .get_by_role_and_label(egui::accesskit::Role::TextInput, "Invite")
        .type_text(&invite);
    window.settle();
    assert!(matches!(window.command("Join room"), AppCommand::JoinInvite(text) if text == invite));
}

#[test]
fn live_session_controls() {
    let mut snapshot = demo();
    snapshot.sync.pending_snapshot = Some(14);
    let nova = snapshot.peers[1].id;
    let mut window = Window::open(snapshot, Screen::Live);
    assert!(window.shows("in 14 places"));
    assert!(matches!(
        window.command("Use the room's values"),
        AppCommand::ResolveSnapshot { apply: true }
    ));
    assert!(matches!(
        window.command("Keep mine"),
        AppCommand::ResolveSnapshot { apply: false }
    ));
    assert!(matches!(
        window.command("Undo last remote edit"),
        AppCommand::UndoLastRemoteBatch
    ));
    assert!(matches!(
        window.command("Preview only"),
        AppCommand::SetDryRun(true)
    ));
    assert!(matches!(
        window.command("Channel Rack"),
        AppCommand::SetLock {
            target: LockTarget::Group(ParamGroup::Channels),
            locked: true
        }
    ));
    assert!(matches!(
        window.command("Unlock"),
        AppCommand::SetLock {
            target: LockTarget::MixerTrack(1),
            locked: false
        }
    ));
    window.click("Remove or ban Nova Reyes");
    window.click("Ban this device");
    assert!(window.take().is_empty(), "banning needs a second click");
    assert!(matches!(window.command("Ban"), AppCommand::Ban(id) if id == nova));
}

#[test]
fn files() {
    let snapshot = demo();
    let offer = |index: usize| snapshot.offers[index].offer.id;
    let (first, mine) = (offer(0), offer(6));
    let backup = snapshot.backups[0].id.clone();
    let mut window = Window::sized(snapshot.clone(), Screen::Files, [1280.0, 2400.0]);
    match window.command("Accept") {
        AppCommand::AcceptOffer {
            offer,
            folder: None,
        } => assert_eq!(offer, first),
        other => panic!("{other:?}"),
    }
    assert!(matches!(window.command("Decline"), AppCommand::DeclineOffer(id) if id == first));
    assert!(matches!(window.command("Withdraw"), AppCommand::WithdrawOffer(id) if id == mine));
    assert!(matches!(
        window.command("Ask everyone to get it"),
        AppCommand::AskEveryoneToPull(id) if id == mine
    ));
    window.click("Delete backup");
    assert!(window.take().is_empty(), "deleting needs a second click");
    assert!(matches!(
        window.command("Delete"),
        AppCommand::DeleteBackup { id } if id == backup
    ));
}

#[test]
fn fl_studio_link() {
    let mut window = Window::open(demo(), Screen::Link);
    assert!(matches!(
        window.command("Update script"),
        AppCommand::InstallScript
    ));
    assert!(matches!(
        window.command("Reconnect"),
        AppCommand::ReconnectBridge
    ));
    assert!(matches!(
        window.command("Test answer time"),
        AppCommand::PingBridge
    ));
    assert!(matches!(
        window.command("Check again"),
        AppCommand::RefreshHealth
    ));
    window.click("Uninstall");
    assert!(window.take().is_empty());
    window.click("Cancel");
}

#[test]
fn settings_are_saved_only_on_request() {
    let mut window = Window::sized(demo(), Screen::Settings, [1280.0, 2400.0]);
    assert!(!window.shows("You have unsaved changes."));
    window.click("High contrast");
    assert!(window.shows("You have unsaved changes."));
    assert!(window.take().is_empty());
    match window.command("Save settings") {
        AppCommand::SaveConfig(config) => assert!(config.high_contrast),
        other => panic!("{other:?}"),
    }
    window.click("Show data");
    assert!(window.shows("fl_installs"));
    window.click("Forget");
    assert!(window.shows("Forget Nova Reyes?"));
}

#[test]
fn notices_can_be_dismissed() {
    let mut snapshot = demo();
    snapshot.notices = vec![Notice {
        id: 77,
        severity: Severity::Problem,
        text: "The port is in use.".into(),
    }];
    let mut window = Window::open(snapshot, Screen::Home);
    assert!(window.shows("The port is in use."));
    assert!(matches!(
        window.command("Dismiss"),
        AppCommand::DismissNotice(77)
    ));
}

const START: &str = "Let's make music";

#[test]
fn the_welcome_page_leads_into_the_program() {
    for size in SIZES {
        let mut window = Window::sized(demo(), Screen::Home, size);
        window.harness.state_mut().greet();
        window.harness.run_steps(40);
        assert!(window.shows(START) && window.shows("MixerLink"), "{size:?}");
        assert!(window.rests(), "{size:?}");
        check_width(&window, Screen::Home, size);
        // Nothing of the program can be reached before the start.
        assert!(!window.shows("Close room") && !window.shows("Settings"));
        window
            .harness
            .key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Num6);
        window.settle();
        assert_eq!(window.harness.state().screen, Screen::Home);

        window.click(START);
        assert!(!window.shows(START) && window.shows("Settings"), "{size:?}");
        window.harness.run_steps(20);
        assert!(window.rests(), "{size:?}");
        assert!(window.take().is_empty());
    }
}

/// Somebody in a hurry does not have to wait for the pictures.
#[test]
fn the_start_button_works_at_once() {
    let mut window = Window::with_frames_of(0.01, demo(), Screen::Home, [1280.0, 800.0]);
    window.harness.state_mut().greet();
    window.settle();
    window.click(START);
    // The tile is still on its way, and the program below can already be used.
    assert!(!window.rests());
    window.click("Files, 2 waiting");
    assert!(window.shows("Offered to you"));

    let mut window = Window::sized(demo(), Screen::Home, [1280.0, 800.0]);
    window.harness.state_mut().greet();
    window.settle();
    window.harness.key_press(egui::Key::Enter);
    window.settle();
    assert!(!window.shows(START) && window.shows("Close room"));

    let mut window = Window::sized(demo(), Screen::Home, [1280.0, 800.0]);
    window.stop_animations();
    window.harness.state_mut().greet();
    window.harness.run_steps(2);
    assert!(window.shows(START));
    window.settle();
    assert!(window.rests());
    window.click(START);
    assert!(window.rests() && !window.shows(START));
}

#[test]
fn home_fills_a_large_window_and_leads_everywhere() {
    for size in [[2048.0, 1104.0], [1536.0, 816.0], [2560.0, 1400.0]] {
        for (phase, last) in [
            (Phase::Hosting, "Edits: "),
            (Phase::Joined, "Edits: "),
            (Phase::Idle, "Finish the setup"),
        ] {
            let mut snapshot = demo_in(phase);
            snapshot.demo = true;
            let mut window = Window::sized(snapshot, Screen::Home, size);
            window.settle();
            let mut nodes = window.harness.query_all_by_label_contains(last);
            let bottom = nodes.next().expect(last).rect().bottom();
            // Everything can be seen without scrolling, and hardly any space is left.
            assert!(bottom <= size[1] - 27.0, "{phase:?} {size:?}: {bottom}");
            if phase != Phase::Idle {
                assert!(bottom >= size[1] - 32.0, "{phase:?} {size:?}: {bottom}");
            }
        }
    }
    for (tile, page) in [
        ("FL Studio: Linked", "FL Studio link"),
        ("Setup match: ", "Name rules"),
        ("Files: 2 waiting", "Offered to you"),
        ("Edits: ", "Undo last remote edit"),
        ("Show all", "Undo last remote edit"),
    ] {
        let mut window = Window::sized(demo(), Screen::Home, [2048.0, 1104.0]);
        let mut nodes = window.harness.query_all_by_label_contains(tile);
        nodes.next().expect(tile).click();
        drop(nodes);
        window.settle();
        assert!(window.shows(page), "{tile}");
        assert!(window.take().is_empty());
    }
}

#[test]
fn without_an_engine_the_demo_still_starts() {
    let mut harness = Harness::builder()
        .with_size([1280.0, 800.0])
        .allow_missing_glyphs()
        .with_context_setup(|ctx| {
            theme::install_fonts(ctx, false);
            theme::apply(ctx, false);
        })
        .build_eframe(|cc| {
            let mut app = App::new(&cc.egui_ctx, Err("Not linked yet.".into()));
            // The problem is more urgent than a welcome.
            app.greet();
            app
        });
    harness.run_steps(3);
    harness.get_by_label("Not linked yet.");
    harness.get_by_label("Explore demo").click();
    harness.run_steps(4);
    harness.get_by_label("DEMO");
    harness.get_by_label("Leave demo").click();
    harness.run_steps(4);
    harness.get_by_label("Not linked yet.");
}

/// 5,000 plugins and 8 people: only the visible rows may cost time.
#[test]
fn a_huge_comparison_stays_fast() {
    let peers: Vec<_> = (0..8u8)
        .map(|i| (PeerId([i; 16]), format!("Person {i}")))
        .collect();
    let rows = (0..5_000)
        .map(|i| CompatRow {
            name: format!("Plugin {i}"),
            vendor: Some("Somebody".into()),
            kind: PluginKind::Effect,
            status: MatchStatus::ExactMatch,
            cells: peers
                .iter()
                .map(|(peer, _)| PeerCell {
                    peer: *peer,
                    installed: vec![(PluginFormat::Vst3, Some("1.2.3".into()))],
                })
                .collect(),
        })
        .collect();
    let mut snapshot = demo();
    snapshot.compat = Some(Arc::new(CompatReport {
        peers,
        rows,
        ..CompatReport::default()
    }));
    let mut window = Window::sized(snapshot, Screen::Matrix, [1280.0, 800.0]);
    assert!(window.shows("Plugin 0"));
    assert!(!window.shows("Plugin 4999"));
    let start = Instant::now();
    window.harness.run_steps(50);
    let frame = start.elapsed() / 50;
    // Generous, because test builds are slow and the PC may be busy.
    assert!(
        frame < Duration::from_millis(40),
        "one frame took {frame:?}"
    );
}

#[test]
fn a_midi_keyboard_can_be_chosen() {
    let mut snapshot = demo();
    snapshot.config.keyboard = Some("Old Keys".into());
    snapshot.keyboard.state = KeyboardState::Missing;
    let mut window = Window::sized(snapshot, Screen::Settings, [1280.0, 2400.0]);
    assert!(window.shows("This keyboard is not plugged in."));
    assert!(window.shows("Also play it in my FL Studio"));
    window
        .harness
        .get_by(|node| node.value().as_deref() == Some("Old Keys"))
        .click();
    window.settle();
    window.click("Digital Piano");
    // The old problem says nothing about the new keyboard.
    assert!(!window.shows("This keyboard is not plugged in."));
    match window.command("Save settings") {
        AppCommand::SaveConfig(config) => {
            assert_eq!(config.keyboard.as_deref(), Some("Digital Piano"));
        }
        other => panic!("{other:?}"),
    }
}
