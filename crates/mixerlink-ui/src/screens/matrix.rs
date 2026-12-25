//! Compares the plugins and versions of everybody in the room.

use crate::app::{Cx, heading};
use crate::brand::{self, Rings};
use crate::dialogs::Purpose;
use crate::icons::{self, Icon};
use crate::motion;
use crate::theme::{self, Palette, S1, S2, S3, S4};
use crate::widgets::{self, Btn, safe};
use egui::{Color32, FontId, Id, Label, Rect, ScrollArea, Sense, Ui, Vec2, WidgetInfo, pos2, vec2};
use egui_extras::{Column, TableBuilder};
use mixerlink_app::api::{AppCommand, ReportFormat};
use mixerlink_proto::Text;
use mixerlink_proto::compat::{AliasRule, CompatReport, CompatRow, MatchStatus, PeerCell};
use mixerlink_proto::manifest::PluginFormat;
use std::cmp::Ordering;
use std::fmt::Write as _;
use std::sync::Arc;

const ROW_HEIGHT: f32 = 38.0;
const MAX_ALIASES: usize = 200;
/// From this width on, all page actions fit next to the title.
const WIDE: f32 = 760.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
enum Filter {
    #[default]
    All,
    Mismatches,
    Missing,
    Exact,
    Format,
}

impl Filter {
    const ALL: [Self; 5] = [
        Self::All,
        Self::Mismatches,
        Self::Missing,
        Self::Exact,
        Self::Format,
    ];
    const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Mismatches => "Version differs",
            Self::Missing => "Missing",
            Self::Exact => "Match",
            Self::Format => "Different format",
        }
    }
    fn accepts(self, status: MatchStatus) -> bool {
        match self {
            Self::All => true,
            Self::Mismatches => status.is_version_mismatch(),
            Self::Missing => status.is_missing(),
            Self::Exact => status == MatchStatus::ExactMatch,
            Self::Format => status == MatchStatus::FormatMismatch,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
enum SortBy {
    Name,
    /// Worst first.
    #[default]
    Status,
    Peer(usize),
}

/// The filtered and sorted row numbers, kept until something they depend on changes.
#[derive(Debug)]
struct Cache {
    report: Arc<CompatReport>,
    search: String,
    filter: Filter,
    sort: (SortBy, bool),
    rows: Vec<usize>,
    counts: [usize; 5],
}

#[derive(Debug, Default)]
pub struct State {
    search: String,
    filter: Filter,
    sort: (SortBy, bool),
    cache: Option<Cache>,
    aliases: Option<Vec<(String, String)>>,
}

pub fn show(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    // Tall windows: the table takes what is left. Small windows: the page scrolls.
    if ui.available_height() >= 520.0 {
        ui.spacing_mut().item_spacing.y = S3;
        ui.add_space(S2);
        content(ui, cx, state, None);
    } else {
        crate::app::page(ui, "matrix", |ui| content(ui, cx, state, Some(320.0)));
    }
    alias_editor(ui, cx, state);
}

fn content(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State, table_height: Option<f32>) {
    let report = cx.snap.compat.clone();
    let wide = ui.available_width() >= WIDE;
    heading(ui, "Setup match", "", |ui| {
        let scanning = cx.snap.scan.running;
        let label = if scanning { "Scanning" } else { "Scan again" };
        if ui
            .add_enabled(
                !scanning,
                Btn::new(label)
                    .icon(Icon::Refresh)
                    .spin_once()
                    .busy(scanning),
            )
            .on_hover_text("Looks for FL Studio and plugins again. Plugins are never started.")
            .clicked()
        {
            cx.send(AppCommand::Rescan);
        }
        if let Some(report) = &report {
            report_menu(ui, cx, report);
            if wide {
                name_rules_button(ui, cx, state);
            }
        }
    });
    let Some(report) = report.filter(|r| !r.rows.is_empty()) else {
        widgets::card(ui, |ui| {
            if cx.snap.scan.running {
                ui.vertical_centered(|ui| {
                    ui.add_space(S4);
                    brand::waiting(ui, 64.0, 0.0);
                    ui.add(Label::new(theme::bold("Looking for your plugins")).wrap());
                    widgets::muted(ui, "This can take a minute the first time.");
                    ui.add_space(S4);
                });
            } else {
                widgets::empty(
                    ui,
                    Icon::Compare,
                    "No plugin list yet",
                    "Click Scan again to find FL Studio and your plugins.",
                );
            }
        });
        return;
    };
    tiles(ui, &report);
    alerts(ui, &report);
    refresh_cache(state, &report);
    toolbar(ui, cx, state, wide);
    let height = table_height.unwrap_or_else(|| (ui.available_height() - S4).max(160.0));
    let rows = state
        .cache
        .as_ref()
        .map(|c| c.rows.as_slice())
        .unwrap_or_default();
    if rows.is_empty() {
        widgets::card(ui, |ui| {
            widgets::empty(
                ui,
                Icon::Search,
                "Nothing matches",
                "Try another word, or choose All to see every plugin.",
            );
        });
        return;
    }
    // Another filter or order shows other rows, so they fade in.
    let id = ui.scope_id().with(("rows", state.filter, state.sort));
    let seen = motion::appear(ui.ctx(), id, motion::MOVE);
    let clicked = ui.scope(|ui| {
        ui.multiply_opacity(0.25 + 0.75 * seen);
        table(ui, &report, rows, state.sort, height)
    });
    if let Some(sort) = clicked.inner {
        state.sort = sort;
    }
}

fn report_menu(ui: &mut Ui, cx: &mut Cx<'_>, report: &CompatReport) {
    if ui
        .add(Btn::new("Copy report").icon(Icon::Copy).confirms())
        .clicked()
    {
        cx.copy(ui, "Report", report_text(report));
    }
    let button = ui.add_enabled(
        !cx.dialogs.is_open(),
        Btn::new("Save report").icon(Icon::Download),
    );
    widgets::menu(&button, |ui| {
        for (label, format) in [
            ("Text report (Markdown)", ReportFormat::Markdown),
            ("Data file (JSON)", ReportFormat::Json),
        ] {
            if ui.add(Btn::new(label).entry()).clicked() {
                cx.dialogs.open(ui.ctx(), Purpose::ExportReport(format));
                ui.close();
            }
        }
    });
}

// ---- summary ---------------------------------------------------------------

/// What a tile shows next to its number or word.
#[derive(Clone, Copy)]
enum Sign {
    /// The rings of the logo: linked when everybody has the same, apart when not.
    Rings(Option<bool>),
    /// A knob turned to this percentage.
    Knob(u8),
}

impl Sign {
    fn text(self) -> String {
        match self {
            Self::Rings(Some(true)) => "Same".to_owned(),
            Self::Rings(Some(false)) => "Different".to_owned(),
            Self::Rings(None) => "Nobody to compare".to_owned(),
            Self::Knob(percent) => format!("{percent} %"),
        }
    }

    fn draw(self, ui: &mut Ui, size: f32) {
        let p = Palette::of(ui);
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
        let id = ui.scope_id().with("sign");
        match self {
            Self::Rings(same) => {
                let (back, front) = match same {
                    Some(true) => (p.accent, p.text),
                    Some(false) => (p.warn, p.warn),
                    None => (p.outline, p.outline),
                };
                let apart = if same == Some(true) { 0.0 } else { 1.0 };
                let rings = Rings {
                    apart: motion::glide(ui.ctx(), id, apart, motion::TURN),
                    ..Rings::linked(back, front)
                };
                rings.paint(ui.painter(), rect);
            }
            Self::Knob(percent) => {
                let colour = widgets::share_colour(&p, percent);
                let part = f32::from(percent.min(100)) / 100.0;
                // The knob is turned up when the page opens.
                let up = motion::appear(ui.ctx(), id.with("up"), motion::TURN);
                let part = motion::glide(ui.ctx(), id, part, motion::TURN) * up;
                brand::knob(ui.painter(), rect, part, colour, brand::quiet_track(&p));
            }
        }
    }
}

fn tiles(ui: &mut Ui, report: &CompatReport) {
    let p = Palette::of(ui);
    let tiles = [
        (
            "FL Studio version",
            Sign::Rings(report.fl_versions_match),
            "Projects saved in a newer FL Studio cannot be opened in an older one.",
        ),
        (
            "Sample rate",
            Sign::Rings(report.sample_rates_match),
            "How many times per second sound is measured. Different rates can change how effects sound.",
        ),
        (
            "FL Studio plugins shared",
            Sign::Knob(report.native_ready_percent),
            "Plugins that come with FL Studio and that everybody has.",
        ),
        (
            "Other plugins shared",
            Sign::Knob(report.third_party_ready_percent),
            "Plugins from other makers that everybody has.",
        ),
    ];
    ui.add_space(S1);
    widgets::card_grid(ui, "tiles", 180.0, tiles.len(), |ui, index| {
        let Some((title, sign, help)) = tiles.get(index) else {
            return;
        };
        let content = ui.horizontal(|ui| {
            sign.draw(ui, 46.0);
            ui.add_space(S1);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                let word = egui::RichText::new(sign.text()).font(theme::strong(20.0));
                widgets::cut(ui, word);
                ui.add(Label::new(theme::small(*title).color(p.muted)).wrap());
            });
        });
        // The whole tile explains itself, not only the letters.
        let tile = content.response.rect.expand(14.0);
        let id = ui.scope_id().with("tile");
        ui.interact(tile, id, Sense::hover()).on_hover_text(*help);
    });
}

fn alerts(ui: &mut Ui, report: &CompatReport) {
    if report.alerts.is_empty() {
        return;
    }
    let p = Palette::of(ui);
    widgets::card(ui, |ui| {
        // Three rows, then it scrolls, so the table keeps its space.
        ScrollArea::vertical()
            .id_salt("alerts")
            .max_height(80.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = S1;
                for alert in &report.alerts {
                    ui.horizontal_top(|ui| {
                        let (icon, colour) = widgets::severity_look(&p, alert.severity);
                        widgets::icon(ui, icon, 18.0, colour);
                        ui.add(Label::new(safe(&alert.message)).wrap());
                    });
                }
            });
    });
}

// ---- search, filter, sort --------------------------------------------------

fn toolbar(ui: &mut Ui, cx: &Cx<'_>, state: &mut State, wide: bool) {
    let counts = state.cache.as_ref().map(|c| c.counts).unwrap_or_default();
    ui.horizontal_wrapped(|ui| {
        let width = 230.0_f32.min(ui.available_width());
        ui.allocate_ui(vec2(width, 34.0), |ui| {
            widgets::search_box(ui, &mut state.search, "Search plugin or maker", 80)
                .accessible_name("Search plugins");
        });
        for (filter, count) in Filter::ALL.into_iter().zip(counts) {
            let label = format!("{} {count}", filter.label());
            if ui
                .add(Btn::new(&label).selected(state.filter == filter))
                .clicked()
            {
                state.filter = filter;
            }
        }
        if !wide {
            name_rules_button(ui, cx, state);
        }
    });
}

fn name_rules_button(ui: &mut Ui, cx: &Cx<'_>, state: &mut State) {
    if ui
        .add(Btn::new("Name rules").icon(Icon::Swap))
        .on_hover_text("Tell MixerLink that two different names are the same plugin.")
        .clicked()
    {
        let rules = cx.snap.aliases.iter();
        state.aliases = Some(
            rules
                .map(|a| (a.from.to_string(), a.to.to_string()))
                .collect(),
        );
    }
}

/// Lower is more urgent.
const fn urgency(status: MatchStatus) -> u8 {
    match status {
        MatchStatus::MissingLocally => 0,
        MatchStatus::MissingOnPeers => 1,
        MatchStatus::MajorVersionMismatch => 2,
        MatchStatus::FormatMismatch => 3,
        MatchStatus::NativeVersionSkew => 4,
        MatchStatus::MinorVersionMismatch => 5,
        MatchStatus::UnknownMetadata => 6,
        MatchStatus::ExactMatch => 7,
    }
}

fn refresh_cache(state: &mut State, report: &Arc<CompatReport>) {
    let fresh = state.cache.as_ref().is_some_and(|c| {
        Arc::ptr_eq(&c.report, report)
            && c.search == state.search
            && c.filter == state.filter
            && c.sort == state.sort
    });
    if fresh {
        return;
    }
    let wanted = state.search.trim().to_lowercase();
    let mut counts = [0usize; 5];
    let mut rows: Vec<(String, usize)> = Vec::new();
    for (index, row) in report.rows.iter().enumerate() {
        let name = row.name.to_lowercase();
        let found = wanted.is_empty()
            || name.contains(&wanted)
            || row
                .vendor
                .as_ref()
                .is_some_and(|v| v.to_lowercase().contains(&wanted));
        if !found {
            continue;
        }
        for (count, filter) in counts.iter_mut().zip(Filter::ALL) {
            *count += usize::from(filter.accepts(row.status));
        }
        if state.filter.accepts(row.status) {
            rows.push((name, index));
        }
    }
    let (by, reverse) = state.sort;
    let cell = |index: usize, peer: usize| {
        report
            .rows
            .get(index)
            .and_then(|r| r.cells.get(peer))
            .map(cell_text)
            .unwrap_or_default()
    };
    let status = |index: usize| {
        report
            .rows
            .get(index)
            .map_or(u8::MAX, |r| urgency(r.status))
    };
    rows.sort_by(|(name_a, a), (name_b, b)| {
        let order = match by {
            SortBy::Name => Ordering::Equal,
            SortBy::Status => status(*a).cmp(&status(*b)),
            SortBy::Peer(peer) => cell(*a, peer).cmp(&cell(*b, peer)),
        };
        let order = order.then_with(|| name_a.cmp(name_b));
        if reverse { order.reverse() } else { order }
    });
    state.cache = Some(Cache {
        report: Arc::clone(report),
        search: state.search.clone(),
        filter: state.filter,
        sort: state.sort,
        rows: rows.into_iter().map(|(_, index)| index).collect(),
        counts,
    });
}

// ---- table -----------------------------------------------------------------

fn status_look(p: &Palette, status: MatchStatus) -> (Icon, Color32) {
    match status {
        MatchStatus::ExactMatch => (Icon::CheckCircle, p.ok),
        MatchStatus::MinorVersionMismatch | MatchStatus::NativeVersionSkew => (Icon::Info, p.info),
        MatchStatus::MajorVersionMismatch => (Icon::Warning, p.warn),
        MatchStatus::FormatMismatch => (Icon::Swap, p.warn),
        MatchStatus::MissingOnPeers | MatchStatus::MissingLocally => (Icon::Problem, p.bad),
        MatchStatus::UnknownMetadata => (Icon::Question, p.muted),
    }
}

const fn status_help(status: MatchStatus) -> &'static str {
    match status {
        MatchStatus::ExactMatch => "Everybody has the same version and format.",
        MatchStatus::MinorVersionMismatch => {
            "Small version difference. Projects normally sound the same."
        }
        MatchStatus::MajorVersionMismatch => {
            "Big version difference. Settings may load differently, so agree on one version."
        }
        MatchStatus::FormatMismatch => {
            "Same plugin in another format, for example VST2 and VST3. FL Studio may not find it when opening the project."
        }
        MatchStatus::MissingOnPeers => {
            "Somebody does not have this plugin. Render the track to audio before you share the project."
        }
        MatchStatus::MissingLocally => {
            "You do not have this plugin. Ask for a rendered audio version of tracks that use it."
        }
        MatchStatus::UnknownMetadata => "At least one version could not be read from the file.",
        MatchStatus::NativeVersionSkew => {
            "This plugin comes with FL Studio, and the FL Studio versions differ."
        }
    }
}

fn cell_text(cell: &PeerCell) -> String {
    if cell.installed.is_empty() {
        return "Not installed".to_owned();
    }
    let mut out = String::new();
    for (format, version) in cell.installed.iter().take(4) {
        if !out.is_empty() {
            out.push_str(", ");
        }
        if *format != PluginFormat::Native {
            out.push_str(format.label());
            out.push(' ');
        }
        out.push_str(version.as_deref().unwrap_or("version unknown"));
    }
    out
}

/// Draws the table and returns the new sort order when a column title was clicked.
fn table(
    ui: &mut Ui,
    report: &CompatReport,
    rows: &[usize],
    sort: (SortBy, bool),
    height: f32,
) -> Option<(SortBy, bool)> {
    const NAME: f32 = 200.0;
    const STATUS: f32 = 190.0;
    const PEER: f32 = 120.0;
    // Left and right margin of every cell, set in the theme.
    const CELL_MARGINS: f32 = 20.0;
    let mut clicked = None;
    let peers = report.peers.len().max(1);
    #[allow(clippy::cast_precision_loss)]
    let needed = NAME + STATUS + PEER * peers as f32 + CELL_MARGINS * (peers + 2) as f32;
    // The scroll bar and the frame need a little room too.
    let available = ui.available_width() - 12.0;
    #[allow(clippy::cast_precision_loss)]
    let spare = ((available - needed) / (peers + 1) as f32).max(0.0);
    ScrollArea::horizontal()
        .id_salt("matrix-sideways")
        .auto_shrink([false, false])
        .max_height(height)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            TableBuilder::new(ui)
                .id_salt("matrix-table")
                .sense(Sense::hover())
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::exact(NAME + spare).clip(true))
                .column(Column::exact(STATUS).clip(true))
                .columns(Column::exact(PEER + spare).clip(true), peers)
                .min_scrolled_height(120.0)
                .max_scroll_height((height - 46.0).max(120.0))
                .auto_shrink([false, true])
                .header(34.0, |mut header| {
                    let mut title = |by: SortBy, text: &str| {
                        header.col(|ui| {
                            let direction = (sort.0 == by).then_some(sort.1);
                            if column_title(ui, text, direction) {
                                clicked = Some((by, direction == Some(false)));
                            }
                        });
                    };
                    title(SortBy::Name, "Plugin");
                    title(SortBy::Status, "Result");
                    for (index, (_, name)) in report.peers.iter().enumerate() {
                        let name = safe(name);
                        let text = if index == 0 {
                            format!("{name} (you)")
                        } else {
                            name
                        };
                        title(SortBy::Peer(index), &text);
                    }
                })
                .body(|body| {
                    body.rows(ROW_HEIGHT, rows.len(), |mut line| {
                        let row = rows.get(line.index()).and_then(|i| report.rows.get(*i));
                        let Some(row) = row else { return };
                        line.col(|ui| name_cell(ui, row));
                        line.col(|ui| status_cell(ui, row.status));
                        for peer in 0..peers {
                            line.col(|ui| peer_cell(ui, row, peer));
                        }
                    });
                });
        });
    clicked
}

/// `direction`: `None` = not sorted by this column, `Some(true)` = reversed.
fn column_title(ui: &mut Ui, text: &str, direction: Option<bool>) -> bool {
    let p = Palette::of(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
    response
        .widget_info(|| WidgetInfo::labeled(egui::Role::Button, true, format!("Sort by {text}")));
    let lit = response.hovered() || direction.is_some();
    let lit = motion::ease(ui.ctx(), response.id.with("lit"), lit, motion::QUICK);
    let colour = theme::mix(p.muted, p.text, lit);
    let galley = widgets::one_line(ui, text, theme::strong(13.0), colour, rect.width() - 18.0);
    let end = rect.left() + galley.size().x;
    let at = pos2(rect.left(), rect.center().y - galley.size().y / 2.0);
    ui.painter()
        .galley_with_override_text_color(at, galley, colour);
    if let Some(reversed) = direction {
        let at = Rect::from_center_size(pos2(end + 11.0, rect.center().y), Vec2::splat(13.0));
        let angle = if reversed { std::f32::consts::PI } else { 0.0 };
        let turn = motion::glide(ui.ctx(), response.id.with("turn"), angle, motion::MOVE);
        icons::paint_turned(ui.painter(), at, Icon::ChevronDown, p.accent, turn);
    }
    widgets::focus_ring(ui, &response, rect, 4.0);
    let clicked = response.clicked();
    response.on_hover_text(format!("Sort by {text}"));
    clicked
}

fn name_cell(ui: &mut Ui, row: &CompatRow) {
    let muted = Palette::of(ui).muted;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        widgets::cut(ui, theme::bold(safe(&row.name)));
        let vendor = row
            .vendor
            .as_deref()
            .map_or_else(|| "Unknown maker".to_owned(), safe);
        widgets::cut(ui, theme::small(vendor).color(muted));
    });
}

fn status_cell(ui: &mut Ui, status: MatchStatus) {
    let p = Palette::of(ui);
    let (icon, colour) = status_look(&p, status);
    widgets::icon(ui, icon, 16.0, colour);
    ui.add_space(6.0);
    widgets::cut(ui, egui::RichText::new(status.label()).color(p.text))
        .on_hover_text(status_help(status));
}

fn peer_cell(ui: &mut Ui, row: &CompatRow, peer: usize) {
    let p = Palette::of(ui);
    let Some(cell) = row.cells.get(peer) else {
        return;
    };
    let missing = cell.installed.is_empty();
    let differs = row
        .cells
        .first()
        .is_some_and(|mine| mine.installed != cell.installed);
    let colour = if differs && !missing { p.text } else { p.muted };
    if missing {
        widgets::icon(ui, Icon::Cross, 12.0, p.bad);
        ui.add_space(S1);
    }
    let text = safe(&cell_text(cell));
    widgets::cut(
        ui,
        egui::RichText::new(text)
            .font(FontId::proportional(13.0))
            .color(colour),
    );
}

// ---- name rules ------------------------------------------------------------

fn alias_editor(ui: &Ui, cx: &mut Cx<'_>, state: &mut State) {
    let id = Id::unique("aliases");
    let Some(rules) = &mut state.aliases else {
        widgets::dialog_closed(ui.ctx(), id);
        return;
    };
    let mut close = false;
    let mut save = false;
    let response = widgets::dialog(ui.ctx(), id, 560.0, |ui| {
        let screen = ui.ctx().content_rect().size();
        widgets::card_heading(
            ui,
            "Name rules",
            "Some plugins have another name on another PC. Say here which names mean the same plugin.",
        );
        ScrollArea::vertical()
            .max_height((screen.y - 280.0).max(80.0))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                if rules.is_empty() {
                    widgets::empty(
                        ui,
                        Icon::Swap,
                        "No rules yet",
                        "Click Add rule to make one.",
                    );
                }
                let mut remove = None;
                for (index, (from, to)) in rules.iter_mut().enumerate() {
                    ui.push_id(index, |ui| {
                        let seen =
                            motion::appear(ui.ctx(), ui.scope_id().with("seen"), motion::MOVE);
                        ui.multiply_opacity(seen);
                        ui.horizontal(|ui| {
                            let width = ((ui.available_width() - 120.0) / 2.0).max(60.0);
                            ui.allocate_ui(vec2(width, 34.0), |ui| {
                                widgets::text_box(ui, from, "This name", 96)
                                    .accessible_name("This name");
                            });
                            widgets::muted(ui, "means");
                            ui.allocate_ui(vec2(width, 34.0), |ui| {
                                widgets::text_box(ui, to, "This plugin", 96)
                                    .accessible_name("This plugin");
                            });
                            let button = Btn::new("Remove rule").icon(Icon::Trash);
                            if ui.add(button.icon_only().quiet()).clicked() {
                                remove = Some(index);
                            }
                        });
                    });
                }
                if let Some(index) = remove {
                    rules.remove(index);
                }
            });
        ui.add_space(S2);
        widgets::sides(
            ui,
            |ui| {
                let more = rules.len() < MAX_ALIASES;
                if ui
                    .add_enabled(more, Btn::new("Add rule").icon(Icon::Plus))
                    .clicked()
                {
                    rules.push((String::new(), String::new()));
                }
            },
            |ui| {
                save = ui.add(Btn::new("Save rules").primary()).clicked();
                close = ui.add(Btn::new("Cancel").quiet()).clicked();
            },
        );
    });
    if save {
        let rules = rules
            .iter()
            .map(|(from, to)| AliasRule {
                from: Text::clean(from),
                to: Text::clean(to),
            })
            .filter(|r| !r.from.is_empty() && !r.to.is_empty() && r.from != r.to)
            .collect();
        cx.send(AppCommand::SetAliases(rules));
    }
    if save || close || response.should_close() {
        state.aliases = None;
    }
}

/// Plain Markdown for the clipboard.
fn report_text(report: &CompatReport) -> String {
    let clean = |text: &str| safe(text).replace('|', "/");
    let mut out = String::from("# MixerLink setup report\n\n");
    for alert in &report.alerts {
        let _ = writeln!(out, "- {}", clean(&alert.message));
    }
    out.push_str("\n| Plugin | Result |");
    for (_, name) in &report.peers {
        let _ = write!(out, " {} |", clean(name));
    }
    out.push_str("\n|---|---|");
    out.push_str(&"---|".repeat(report.peers.len()));
    out.push('\n');
    for row in &report.rows {
        let _ = write!(out, "| {} | {} |", clean(&row.name), row.status.label());
        for cell in &row.cells {
            let _ = write!(out, " {} |", clean(&cell_text(cell)));
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use mixerlink_proto::PeerId;
    use mixerlink_proto::manifest::PluginKind;

    fn report(count: usize) -> Arc<CompatReport> {
        let row = |i: usize| CompatRow {
            name: format!("Plugin {i:04}"),
            vendor: Some(if i.is_multiple_of(2) { "Even" } else { "Odd" }.into()),
            kind: PluginKind::Effect,
            status: if i.is_multiple_of(10) {
                MatchStatus::MissingLocally
            } else {
                MatchStatus::ExactMatch
            },
            cells: vec![PeerCell {
                peer: PeerId([1; 16]),
                installed: vec![(PluginFormat::Vst3, Some(format!("1.{i}")))],
            }],
        };
        Arc::new(CompatReport {
            peers: vec![(PeerId([1; 16]), "A|B".into())],
            rows: (0..count).map(row).collect(),
            ..CompatReport::default()
        })
    }

    #[test]
    fn filter_search_and_sort() {
        let report = report(100);
        let mut state = State::default();
        refresh_cache(&mut state, &report);
        let cache = state.cache.as_ref().unwrap();
        assert_eq!(cache.counts, [100, 0, 10, 90, 0]);
        assert_eq!(cache.rows[0..2], [0, 10], "urgent rows come first");

        state.filter = Filter::Exact;
        state.search = " EVEN ".into();
        state.sort = (SortBy::Name, true);
        refresh_cache(&mut state, &report);
        let cache = state.cache.as_ref().unwrap();
        assert_eq!(cache.rows.len(), 40);
        assert_eq!(cache.rows[0], 98);
    }

    #[test]
    fn the_copied_report_is_a_valid_table() {
        let text = report_text(&report(3));
        let lines: Vec<&str> = text.lines().filter(|l| l.starts_with('|')).collect();
        assert_eq!(lines.len(), 5);
        assert!(lines.iter().all(|l| l.matches('|').count() == 4), "{text}");
    }
}
