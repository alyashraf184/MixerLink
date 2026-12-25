//! Movement. Every animation in the program goes through here, so they share a few
//! timings, stop when they have arrived, and disappear together when Windows is set to
//! show no animations.
//!
//! Nothing here decides anything: a click counts at once, and only the picture follows.

use egui::collapsing_header::CollapsingState;
use egui::emath::easing::cubic_out;
use egui::epaint::ClippedShape;
use egui::{Context, Id, LayerId, Painter, Rect, Ui};
use std::hash::Hash;
use std::sync::Arc;
use std::time::Duration;

/// Hovering and pressing.
pub const QUICK: f32 = 0.10;
/// Things that slide, open or arrive.
pub const MOVE: f32 = 0.18;
/// Things that go away; faster, because nobody waits for them.
pub const LEAVE: f32 = 0.12;
/// Knobs turning to their value.
pub const TURN: f32 = 0.45;

fn switch_id() -> Id {
    Id::unique("mixerlink-motion")
}

/// Turns all movement on or off. It is on unless somebody says otherwise.
pub fn set_enabled(ctx: &Context, on: bool) {
    ctx.data_mut(|d| d.insert_temp(switch_id(), on));
}

#[must_use]
pub fn enabled(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp(switch_id())).unwrap_or(true)
}

/// The choice under Windows Settings > Accessibility > Visual effects > Animation effects.
#[must_use]
pub fn wanted_by_windows() -> bool {
    #[cfg(windows)]
    {
        // Windows keeps such choices as single bits. This one is bit 1 of the fifth byte.
        winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .open_subkey(r"Control Panel\Desktop")
            .and_then(|key| key.get_raw_value("UserPreferencesMask"))
            .ok()
            .is_none_or(|mask| shows_animations(&mask.bytes))
    }
    #[cfg(not(windows))]
    {
        true
    }
}

#[cfg(any(windows, test))]
fn shows_animations(mask: &[u8]) -> bool {
    mask.get(4).is_none_or(|byte| byte & 0b10 != 0)
}

/// How far something is that takes `seconds`, half a frame ahead, so the first picture
/// already moves.
#[allow(clippy::cast_possible_truncation)]
fn progress(ctx: &Context, since: f64, seconds: f32) -> f32 {
    let (now, frame) = ctx.input(|i| (i.time, i.predicted_dt));
    (((now - since) as f32 + frame * 0.5) / seconds).clamp(0.0, 1.0)
}

/// Two things that move under the same id would fight over it and never come to rest.
/// Development builds and tests stop here, so such a mistake is found at once.
#[cfg(debug_assertions)]
fn claim(ctx: &Context, id: Id) {
    let pass = ctx.cumulative_pass_nr();
    let owner = id.with("claimed");
    let last = ctx.data_mut(|d| {
        let last = d.get_temp::<u64>(owner);
        d.insert_temp(owner, pass);
        last
    });
    assert!(last != Some(pass), "two animations share the id {id:?}");
}
#[cfg(not(debug_assertions))]
const fn claim(_: &Context, _: Id) {}

/// 0 to 1 and back, following `on`.
pub fn ease(ctx: &Context, id: Id, on: bool, seconds: f32) -> f32 {
    claim(ctx, id);
    let seconds = if enabled(ctx) { seconds } else { 0.0 };
    ctx.animate_bool_with_time_and_easing(id, on, seconds, cubic_out)
}

#[derive(Clone, Copy)]
struct Glide {
    from: f32,
    to: f32,
    since: f64,
}

/// Follows `target`, fast at first and then slower. Starts at the target.
pub fn glide(ctx: &Context, id: Id, target: f32, seconds: f32) -> f32 {
    claim(ctx, id);
    if !enabled(ctx) {
        return target;
    }
    let now = ctx.input(|i| i.time);
    let mut state = ctx.data(|d| d.get_temp(id)).unwrap_or(Glide {
        from: target,
        to: target,
        since: f64::NEG_INFINITY,
    });
    let at = |s: &Glide| {
        let t = cubic_out(progress(ctx, s.since, seconds));
        s.from + (s.to - s.from) * t
    };
    #[allow(clippy::float_cmp)]
    if state.to != target {
        state = Glide {
            from: at(&state),
            to: target,
            since: now,
        };
    }
    ctx.data_mut(|d| d.insert_temp(id, state));
    let value = at(&state);
    if progress(ctx, state.since, seconds) < 1.0 {
        ctx.request_repaint();
    }
    value
}

#[derive(Clone, Copy)]
struct Seen {
    since: f64,
    pass: u64,
}

/// 0 to 1 when something is drawn that was not there a moment ago.
pub fn appear(ctx: &Context, id: Id, seconds: f32) -> f32 {
    claim(ctx, id);
    if !enabled(ctx) {
        return 1.0;
    }
    let now = ctx.input(|i| i.time);
    let pass = ctx.cumulative_pass_nr();
    let since = ctx
        .data(|d| d.get_temp::<Seen>(id))
        .filter(|seen| seen.pass + 1 >= pass)
        .map_or(now, |seen| seen.since);
    ctx.data_mut(|d| d.insert_temp(id, Seen { since, pass }));
    let t = progress(ctx, since, seconds);
    if t < 1.0 {
        ctx.request_repaint();
    }
    cubic_out(t)
}

/// 0 to 1 at an even pace from the first time it is drawn, and 1 from then on. A late
/// picture, as when a window opens, holds it up instead of skipping a part.
pub fn play(ctx: &Context, id: Id, seconds: f32) -> f32 {
    const LONGEST_STEP: f32 = 0.05;
    claim(ctx, id);
    if !enabled(ctx) {
        return 1.0;
    }
    let before = ctx.data(|d| d.get_temp::<f32>(id));
    let step = ctx.input(|i| i.stable_dt).min(LONGEST_STEP);
    let played = before.map_or(0.0, |before| before + step);
    if before.is_some_and(|before| before >= seconds) {
        return 1.0;
    }
    ctx.data_mut(|d| d.insert_temp(id, played));
    ctx.request_repaint();
    (played / seconds).min(1.0)
}

/// Remembers that something just happened, for [`fading`] and [`recent`].
pub fn fire(ctx: &Context, id: Id) {
    let now = ctx.input(|i| i.time);
    ctx.data_mut(|d| d.insert_temp(id, now));
}

/// 0 to 1 after [`fire`], then `None`.
#[must_use]
pub fn fading(ctx: &Context, id: Id, seconds: f32) -> Option<f32> {
    let since = ctx.data(|d| d.get_temp::<f64>(id))?;
    let t = progress(ctx, since, seconds);
    if t >= 1.0 || !enabled(ctx) {
        return None;
    }
    ctx.request_repaint();
    Some(cubic_out(t))
}

/// True for some time after [`fire`]. Not a movement, so it works without animations too.
#[must_use]
pub fn recent(ctx: &Context, id: Id, seconds: f64) -> bool {
    let Some(since) = ctx.data(|d| d.get_temp::<f64>(id)) else {
        return false;
    };
    let left = since + seconds - ctx.input(|i| i.time);
    if left > 0.0 {
        ctx.request_repaint_after(Duration::from_secs_f64(left));
    }
    left > 0.0
}

/// Shows `add` while `open`, and grows or shrinks when that changes. What is on its way
/// out can no longer be clicked.
pub fn reveal<R>(
    ui: &mut Ui,
    id_salt: impl Hash + std::fmt::Debug,
    open: bool,
    add: impl FnOnce(&mut Ui) -> R,
) -> Option<R> {
    let id = ui.scope_id().with(id_salt);
    let mut state = CollapsingState::load_with_default_open(ui.ctx(), id, open);
    state.set_open(open);
    let visible = state.openness(ui.ctx());
    let shown = state.show_body_unindented(ui, |ui| {
        ui.multiply_opacity(visible);
        if !open {
            ui.disable();
        }
        add(ui)
    });
    shown.map(|r| r.inner)
}

#[derive(Clone)]
struct Trace {
    shapes: Arc<Vec<ClippedShape>>,
    closed: Option<f64>,
}

/// Lets a floating layer (dialog, menu) fade out. Call it every frame, after the layer was
/// drawn. What fades is only a picture of the last frame: it takes no clicks, and screen
/// readers do not see it.
pub fn leave_trace(ctx: &Context, layer: LayerId, open: bool) {
    if !enabled(ctx) {
        return;
    }
    let id = layer.id.with("trace");
    if open {
        let shapes = ctx.graphics(|g| {
            g.get(layer)
                .map(|list| list.all_entries().cloned().collect::<Vec<_>>())
        });
        let trace = Trace {
            shapes: Arc::new(shapes.unwrap_or_default()),
            closed: None,
        };
        ctx.data_mut(|d| d.insert_temp(id, trace));
        return;
    }
    let Some(mut trace) = ctx.data(|d| d.get_temp::<Trace>(id)) else {
        return;
    };
    let closed = trace.closed.unwrap_or_else(|| ctx.input(|i| i.time));
    let t = progress(ctx, closed, LEAVE);
    if t >= 1.0 {
        ctx.data_mut(|d| d.remove::<Trace>(id));
        return;
    }
    let mut painter = Painter::new(ctx.clone(), LayerId::new(layer.order, id), Rect::EVERYTHING);
    painter.set_opacity(1.0 - t);
    for shape in trace.shapes.iter() {
        painter
            .with_clip_rect(shape.clip_rect)
            .add(shape.shape.clone());
    }
    trace.closed = Some(closed);
    ctx.data_mut(|d| d.insert_temp(id, trace));
    ctx.request_repaint();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_windows_choice_is_read_from_the_right_bit() {
        // Values Windows writes with animation effects on and off.
        assert!(shows_animations(&[0x9E, 0x1E, 0x07, 0x80, 0x12, 0, 0, 0]));
        assert!(!shows_animations(&[0x90, 0x12, 0x03, 0x80, 0x10, 0, 0, 0]));
        assert!(shows_animations(&[]));
    }

    /// Runs frames of 50 ms and returns what `draw` measured in each.
    fn frames(motion: bool, count: u8, mut draw: impl FnMut(&Context, u8) -> f32) -> Vec<f32> {
        let ctx = Context::default();
        set_enabled(&ctx, motion);
        (0..count)
            .map(|frame| {
                let input = egui::RawInput {
                    time: Some(f64::from(frame) * 0.05),
                    ..egui::RawInput::default()
                };
                let mut value = 0.0;
                let mut output = ctx.run_ui(input, |ui| value = draw(ui.ctx(), frame));
                output.textures_delta.clear();
                value
            })
            .collect()
    }

    #[test]
    fn values_glide_to_the_target_and_stay_there() {
        let id = Id::unique("test");
        let target = |frame: u8| if frame == 0 { 0.0 } else { 10.0 };
        let seen = frames(true, 10, |ctx, frame| glide(ctx, id, target(frame), MOVE));
        assert!(seen.is_sorted(), "{seen:?}");
        assert!(seen[1] < 10.0 && (seen[9] - 10.0).abs() < 0.001, "{seen:?}");
        let still = frames(false, 3, |ctx, frame| glide(ctx, id, target(frame), MOVE));
        assert!((still[1] - 10.0).abs() < 0.001, "{still:?}");
    }

    #[test]
    #[should_panic(expected = "two animations share the id")]
    fn two_things_cannot_move_under_one_id() {
        let id = Id::unique("test");
        frames(true, 1, |ctx, _| {
            glide(ctx, id, 0.0, MOVE) + glide(ctx, id, 1.0, MOVE)
        });
    }

    #[test]
    fn a_late_picture_skips_nothing() {
        let id = Id::unique("test");
        let ctx = Context::default();
        let mut seen = Vec::new();
        // The second picture comes three seconds late.
        for time in [0.0, 3.0, 3.05, 3.1, 3.15, 3.2, 3.25, 3.3] {
            let input = egui::RawInput {
                time: Some(time),
                ..egui::RawInput::default()
            };
            let mut output = ctx.run_ui(input, |ui| seen.push(play(ui.ctx(), id, 0.2)));
            output.textures_delta.clear();
        }
        assert!(seen.is_sorted() && seen[0] <= 0.0, "{seen:?}");
        assert!(seen[1] < 0.5 && seen[7] >= 1.0, "{seen:?}");
    }

    #[test]
    fn things_appear_again_after_they_were_gone() {
        let id = Id::unique("test");
        let seen = frames(true, 12, |ctx, frame| {
            if frame == 8 {
                return -1.0;
            }
            appear(ctx, id, MOVE)
        });
        assert!(seen[0] < 1.0 && seen[7] >= 1.0, "{seen:?}");
        assert!(seen[9] < 1.0, "{seen:?}");
    }
}
