//! Touch widgets from the Android port: row-level touch arbitration for scrollable lists
//! ([`touch_row`]), forced drag-to-scroll for panel bodies ([`panel_scroll`]) and a fingertip
//! hit band for scroll bars ([`touch_scroll_target`]). The ribbon-widgets module was
//! restructured away upstream; this file carries only the port's additions.

use egui::{Response, Ui};

/// Touch arbitration for draggable rows in scrollable lists (the slide sorter and friends): a
/// finger press on a row can mean scroll (vertical pan), grab (hold, then drag to reorder),
/// hold (the row's long-press menu) or tap (the row's click). The arbiter owns the press while
/// the finger is down and pans the enclosing scroll area while the press is a scroll, so the
/// row only has to skip its own drag and click while the finger scrolls. Copied from
/// FigCraft's `widgets::touch_row` (same port series, sibling copying as house rules allow).
mod touch_arbiter {
    /// The distance a finger may wobble before the press is no longer a click (egui's
    /// `max_click_dist` is 6.0 too; a constant keeps the arbiter self-contained).
    pub(super) const MOVED: f32 = 6.0;
    /// The hold a finger keeps before a move becomes a drag instead of a scroll. Below egui's
    /// own long-press timeout (0.8 s), so holding and then dragging beats the context menu.
    pub(super) const HOLD: f64 = 0.55;
}
use touch_arbiter::{HOLD, MOVED};

/// What a finger's press turned out to mean. Latched for the rest of the press, so a scroll
/// never turns back into a grab because the finger later travelled past the hold.
#[derive(Clone, Copy, Debug, PartialEq)]
enum TouchKind {
    /// Not settled yet: still a candidate for a click, a scroll, the menu and a drag.
    Undecided,
    /// The finger moved before the hold expired: the enclosing list is scrolling.
    Scroll,
    /// The hold expired with the finger still: egui's long-press is on the press. A move before
    /// it opens the row's menu turns the hold into the row's drag, a move after it does not.
    Held,
    /// The hold expired and the finger then moved: the row's drag.
    Grab,
}

/// Which scroll area a finger press started in and where: temp data, gone after the lift. The
/// area id is the gesture's identity (and gates the pan: one finger pans one area).
#[derive(Clone, Copy, Debug, PartialEq)]
struct TouchPress {
    /// Identity of the enclosing scroll area (its `id_salt`).
    area: egui::Id,
    /// The row the finger went down on: only that row may act on the press (every other row of
    /// the area asks too, and gets no verdict).
    row: egui::Id,
    /// Where the finger went down.
    origin: egui::Pos2,
    /// What the finger meant.
    kind: TouchKind,
    /// Whether egui's long-press opened the row's context menu during this press: under an open
    /// menu a finger moving on must not pick the row up.
    menu: bool,
}

fn touch_press_id() -> egui::Id {
    egui::Id::unique("deckcraft-touch-row-press")
}

/// The (pass, area) that already spent this pass's pan.
fn touch_pan_id() -> egui::Id {
    egui::Id::unique("deckcraft-touch-row-pan")
}

/// Whether this pass has already spent the finger's pan on `area`. Every row of a scroll area
/// consults [`touch_row`], and the scroll delta *accumulates* — one pan per pass, not one per
/// row.
fn panned_this_pass(ctx: &egui::Context, pass: u64, area: egui::Id) -> bool {
    if ctx.data(|d| d.get_temp::<(u64, egui::Id)>(touch_pan_id())) == Some((pass, area)) {
        return true;
    }
    ctx.data_mut(|d| d.insert_temp(touch_pan_id(), (pass, area)));
    false
}

/// What the arbiter says this frame about a row's press (see the `touch_arbiter` module).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TouchRow {
    /// No arbitrated press this frame (a mouse press, or none).
    None,
    /// A finger press neither held long enough nor moved: keep waiting.
    Pressing,
    /// The finger moved before the hold expired: the row must not grab; the list is scrolling.
    Scroll,
    /// The hold expired with the finger still: the row must not grab; egui's own long-press
    /// opens the row's context menu.
    Hold,
    /// The finger held and then moved: the row grabs now and keeps its drag while the finger is
    /// down.
    Grab,
}

/// A draggable row consults this every frame so a finger can scroll instead of picking it up.
///
/// `row` is the row's own response (only the row the press began on may act on it), `area` an
/// identity of the enclosing scroll area (its `id_salt`). While the press is a scroll the
/// helper pans that area with the pointer delta; the row only needs to skip starting its drag
/// and its click. A mouse press is never arbitrated, so desktop behaviour is untouched.
pub fn touch_row(ui: &Ui, row: &Response, area: egui::Id) -> TouchRow {
    let ctx = ui.ctx().clone();
    // All reads up front (no nested `data`/`input` calls — those lock for write):
    let (touch, pressed, down, origin, press_start, pos, delta, time) = ctx.input(|i| {
        (
            i.any_touches(),
            i.pointer.primary_pressed(),
            i.pointer.any_down(),
            i.pointer.press_origin(),
            i.pointer.press_start_time(),
            i.pointer.interact_pos().or(i.pointer.hover_pos()),
            i.pointer.delta(),
            i.time,
        )
    });
    let pass = ctx.cumulative_pass_nr();
    let press = ctx.data(|d| d.get_temp::<Option<TouchPress>>(touch_press_id())).flatten();
    let press = match press {
        Some(p) => Some(p),
        None if touch && pressed && origin.is_some_and(|o| row.rect.contains(o)) => {
            let p = TouchPress { area, row: row.id, origin: origin.unwrap_or_else(|| row.rect.center()), kind: TouchKind::Undecided, menu: false };
            ctx.data_mut(|d| d.insert_temp(touch_press_id(), Some(p)));
            Some(p)
        }
        None => None,
    };
    let Some(press) = press else { return TouchRow::None };

    if !down {
        // The finger lifted this frame (egui keeps interact_pos through a touch release, and
        // the click answers from the row's own response): the arbitration is over.
        ctx.data_mut(|d| d.remove::<Option<TouchPress>>(touch_press_id()));
        return TouchRow::None;
    }
    if !touch {
        // A mouse pressed while a press was arbitrated (or the touch state lost): this frame
        // adds no meaning.
        return TouchRow::None;
    }
    let Some(pos) = pos else {
        // A `PointerGone` while held (a touch release is such a frame): keep waiting.
        return TouchRow::Pressing;
    };
    // Settle the press once: the finger decides what it meant by moving, and only *when* it
    // moved against the hold says which — early is a scroll, after the hold is the row's drag.
    // A finger that never moves leaves the press to egui, whose long-press opens the row's
    // context menu; a move after that menu opened must not pick the row up under it.
    let held = press_start.is_some_and(|t| time - t > HOLD);
    let moved = press.origin.distance(pos) > MOVED;
    let menu = row.long_touched() || press.menu;
    let kind = match press.kind {
        TouchKind::Undecided if moved => {
            if held {
                TouchKind::Grab
            } else {
                TouchKind::Scroll
            }
        }
        TouchKind::Undecided if held => TouchKind::Held,
        TouchKind::Held if moved && !menu => TouchKind::Grab,
        settled => settled,
    };
    if kind != press.kind || menu != press.menu {
        let settled = TouchPress { kind, menu, ..press };
        ctx.data_mut(|d| d.insert_temp(touch_press_id(), Some(settled)));
    }
    if kind == TouchKind::Scroll {
        // A scrolling finger: hand this pass's pointer delta to the enclosing scroll area —
        // instantly, the drag *is* the scroll. The content follows the finger: a finger moving
        // up (negative delta.y) scrolls down, which the area's inverted accounting produces
        // from the same sign. Only the area the press began in pans, and only once per pass.
        if press.area == area && delta != egui::Vec2::ZERO && !panned_this_pass(&ctx, pass, area) {
            ui.scroll_with_delta(delta);
        }
    }
    if press.row != row.id {
        // Another row of the area: it adds no verdict. A hold-then-drag must grab only the row
        // the finger went down on, never every visible row it passes. The pan above still runs
        // here, so the area keeps following the finger even if the pressed row scrolled away.
        return TouchRow::None;
    }
    match kind {
        TouchKind::Scroll => TouchRow::Scroll,
        TouchKind::Grab => TouchRow::Grab,
        TouchKind::Held => TouchRow::Hold,
        TouchKind::Undecided => TouchRow::Pressing,
    }
}

/// Widen the scroll bars' hit band to a fingertip's 24 points on a touch screen. Called on the
/// `Ui` whose scroll bars draw, once per pass: the band is what a finger aims at, and egui's
/// own touch detection (the first `Event::Touch`) says when to widen it. Mouse hosts keep the
/// theme's band.
pub fn touch_scroll_target(ui: &mut Ui) {
    if ui.input(|i| i.has_touch_screen()) && ui.spacing().scroll.bar_width < 24.0 {
        ui.spacing_mut().scroll.bar_width = 24.0;
    }
}

/// Force drag-to-scroll on a scrollable body: a finger dragged inside it pans it. egui's
/// default (`DragScroll::OnTouch`) already pans once touch is detected, but the force removes
/// the detection dependency, so panels, dialogs and the file browser scroll the same way on
/// every host — and the test harness exercises it like a finger does.
pub fn panel_scroll(sa: egui::ScrollArea) -> egui::ScrollArea {
    sa.scroll_source(egui::containers::scroll_area::ScrollSource { drag: egui::containers::scroll_area::DragScroll::Always, ..Default::default() })
}

#[cfg(test)]
mod touch_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::{TouchRow, panel_scroll, touch_row, touch_scroll_target};

    /// A scrollable area whose rows consult `touch_row`, fed the events an Android backend
    /// sends (an `Event::Touch` plus the emulated pointer events, a `PointerGone` when the
    /// finger lifts). `answers` stacks what row 7 was told each frame; `offset_y` the area's
    /// offset after each frame.
    struct Bench {
        answers: Vec<TouchRow>,
        offset_y: Vec<f32>,
        row7: egui::Pos2,
        /// The row gap below row 7: a drag there is a drag of the body itself, not of a widget,
        /// which is what drag-to-scroll answers to.
        gap: egui::Pos2,
        always: bool,
    }

    fn frame(b: &mut Bench, ctx: &egui::Context, events: Vec<egui::Event>, at: f64) {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 200.0));
        let area = egui::Id::unique("deckcraft-bench-scroll");
        let warm = events.is_empty();
        let input = egui::RawInput { screen_rect: Some(screen), time: Some(at), events, ..Default::default() };
        let mut offset = 0.0;
        let always = b.always;
        let mut run = ctx.run_ui(input, |ui| {
            let sa = egui::ScrollArea::vertical().id_salt(area).auto_shrink([false, false]);
            let sa = if always { panel_scroll(sa) } else { sa };
            let out = sa.show(ui, |ui| {
                for i in 0..20 {
                    let r = ui.add_sized([ui.available_width(), 18.0], egui::Button::new(format!("row {i}")));
                    let answer = touch_row(ui, &r, area);
                    if i == 7 {
                        b.answers.push(answer);
                        if warm {
                            b.row7 = r.rect.center();
                            b.gap = egui::pos2(r.rect.center().x, r.rect.max.y + 4.0);
                        }
                    }
                }
            });
            offset = out.state.clamped_offset().y;
        });
        run.textures_delta.clear();
        b.offset_y.push(offset);
    }

    fn bench() -> (egui::Context, Bench) {
        (
            egui::Context::default(),
            Bench { answers: Vec::new(), offset_y: Vec::new(), row7: egui::Pos2::ZERO, gap: egui::pos2(150.0, 0.0), always: false },
        )
    }

    fn touch(phase: egui::TouchPhase, pos: egui::Pos2) -> egui::Event {
        egui::Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase, pos, force: Some(0.5) }
    }

    fn button(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }
    }

    /// A finger on a row that drags up before the hold expires: the row sees `Scroll`, never
    /// `Hold`/`Grab`, and the area's offset actually moves (the arbiter pans it).
    #[test]
    fn an_early_finger_move_scrolls_and_does_not_grab() {
        let (ctx, mut b) = bench();
        // A warm-up pass, as the app has run many frames before a finger lands: egui hit-tests
        // the press against the previous pass's widgets, and with none it has no candidate.
        frame(&mut b, &ctx, vec![], -0.1);
        let at = b.row7;
        frame(&mut b, &ctx, vec![touch(egui::TouchPhase::Start, at), egui::Event::PointerMoved(at), button(at, true)], 0.0);
        assert_eq!(b.answers.last(), Some(&TouchRow::Pressing), "a wait at first: {:?}", b.answers);
        for k in 1..=5 {
            let p = egui::pos2(at.x, at.y - 15.0 * k as f32);
            frame(&mut b, &ctx, vec![touch(egui::TouchPhase::Move, p), egui::Event::PointerMoved(p)], 0.1 * k as f64);
        }
        frame(&mut b, &ctx, vec![], 0.6);
        assert!(b.answers.contains(&TouchRow::Scroll), "an early move scrolls: {:?}", b.answers);
        assert!(!b.answers.iter().any(|a| matches!(a, TouchRow::Hold | TouchRow::Grab)), "no grab: {:?}", b.answers);
        assert!(*b.offset_y.last().unwrap() > 20.0, "the area really panned: {:?}", b.offset_y);
    }

    /// A finger held still on a row is told `Hold` and never grabs: egui's own long-press opens
    /// the row's menu. Moving *after* the hold turns it into `Grab`, and the offset stays put.
    #[test]
    fn a_still_hold_is_left_to_the_long_press_and_only_a_move_after_it_grabs() {
        let (ctx, mut b) = bench();
        frame(&mut b, &ctx, vec![], -0.1);
        let at = b.row7;
        frame(&mut b, &ctx, vec![touch(egui::TouchPhase::Start, at), egui::Event::PointerMoved(at), button(at, true)], 0.0);
        for k in 1..=6 {
            frame(&mut b, &ctx, vec![touch(egui::TouchPhase::Move, at), egui::Event::PointerMoved(at)], 0.1 * k as f64);
        }
        assert!(b.answers.contains(&TouchRow::Hold), "a still hold is the menu's: {:?}", b.answers);
        assert!(!b.answers.iter().any(|a| matches!(a, TouchRow::Grab | TouchRow::Scroll)), "nothing else: {:?}", b.answers);
        assert_eq!(*b.offset_y.last().unwrap(), 0.0, "the area never panned: {:?}", b.offset_y);
        for k in 1..=3 {
            let p = egui::pos2(at.x, at.y - 8.0 * k as f32);
            frame(&mut b, &ctx, vec![touch(egui::TouchPhase::Move, p), egui::Event::PointerMoved(p)], 0.7 + 0.1 * k as f64);
        }
        assert_eq!(b.answers.last(), Some(&TouchRow::Grab), "a move after the hold grabs: {:?}", b.answers);
        assert_eq!(*b.offset_y.last().unwrap(), 0.0, "a grabbed drag never pans the list: {:?}", b.offset_y);
    }

    /// A mouse press is never arbitrated: the row sees `None` every frame, so its ordinary
    /// `drag_started` answers desktop behaviour untouched.
    #[test]
    fn a_mouse_press_is_never_arbitrated() {
        let (ctx, mut b) = bench();
        frame(&mut b, &ctx, vec![], -0.1);
        let at = b.row7;
        frame(&mut b, &ctx, vec![egui::Event::PointerMoved(at), button(at, true)], 0.0);
        for k in 1..=5 {
            let p = egui::pos2(at.x, at.y - 15.0 * k as f32);
            frame(&mut b, &ctx, vec![egui::Event::PointerMoved(p)], 0.1 * k as f32 as f64);
        }
        assert!(b.answers.iter().all(|a| *a == TouchRow::None), "a mouse press is none of the arbiter's business: {:?}", b.answers);
    }

    /// On a touch screen the scroll bar's hit band widens to 24 points; on a mouse host it
    /// stays whatever the theme set. Read through the `Ui` whose scroll bars draw with it.
    #[test]
    fn a_touch_screen_widens_the_scroll_bar_hit_band() {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 200.0));
        let mut widened = 0.0;
        let mut run = egui::Context::default().run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                events: vec![touch(egui::TouchPhase::Start, egui::pos2(100.0, 100.0))],
                ..Default::default()
            },
            |ui| {
                touch_scroll_target(ui);
                widened = ui.spacing().scroll.bar_width;
            },
        );
        run.textures_delta.clear();
        assert_eq!(widened, 24.0, "a fingertip band: {widened}");
        let mut kept = -1.0;
        let mut run = egui::Context::default().run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            touch_scroll_target(ui);
            kept = ui.spacing().scroll.bar_width;
        });
        run.textures_delta.clear();
        assert_ne!(kept, 24.0, "a mouse host keeps its band: {kept}");
    }
}
