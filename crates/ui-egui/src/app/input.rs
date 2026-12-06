use craft::ui::runtime::windows::WindowHost;

use super::{InputTarget, SlideApp, show};

impl SlideApp {
    /// Reads the owners and layout that give a queued window coordinate its meaning.
    pub(crate) fn input_target(&self, ctx: &egui::Context) -> InputTarget {
        let bits = |value: f32| if value.is_finite() { value.to_bits() } else { 0 };
        let scroll = crate::ribbon::scroll_position(self, ctx).x;
        InputTarget {
            documents: self.session.documents().len(),
            active: self.session.active().map(|document| document.uid),
            slide: self.session.active().map(|document| document.selection.slide),
            view: self.ui.view,
            zoom: self.ui.zoom.map(bits),
            canvas: self.canvas_rect().map(|rect| [bits(rect.min.x), bits(rect.min.y), bits(rect.max.x), bits(rect.max.y)]),
            canvas_scale: bits(self.canvas_scale()),
            dialog: crate::dialogs::top_dialog(ctx),
            palette_open: self.palette_open,
            palette_state: self.palette_open.then(|| egui::Id::unique(("palette", &self.palette_state.query, self.palette_state.selected))),
            backstage: self.backstage.as_ref().map(|backstage| egui::Id::unique(("backstage", backstage.page.id()))),
            ribbon_tab: egui::Id::unique(("ribbon-tab", self.ui.tab.as_str())),
            ribbon_collapsed: self.ui.ribbon_collapsed,
            ribbon_scroll: if scroll.is_finite() { scroll.to_bits() } else { 0 },
            show: self.show.as_ref().map(show::Show::input_state),
            opening: self.opening.as_ref().map(|opening| opening.key),
        }
    }

    /// Records the target at admission, before the window host delivers any injected step.
    pub(crate) fn note_injected(&mut self, ctx: &egui::Context) {
        self.injected_target = Some(self.input_target(ctx));
    }

    /// Withdraws stale steps through the host; no input is copied or replayed on a rerun.
    /// Each pass compares its current owners, including a modal opened by the preceding pass.
    /// The host keeps the rest of the request whose step already ran, so a key whose press
    /// ended the show still gets its release; the control channel fails a waiter only for a
    /// step the host withdrew before it ran.
    pub(crate) fn withdraw_if_retargeted(&mut self, ctx: &egui::Context) {
        let host = WindowHost::of(ctx);
        if host.injected_idle() {
            self.injected_target = None;
            return;
        }
        if self.injected_target.is_some_and(|target| target != self.input_target(ctx)) {
            host.withdraw_injected(host.current());
            self.injected_target = None;
        }
    }
}

/// Called only on Android, from [`SlideApp::raw_input_hook`]; everywhere else winit reports the
/// real modifiers, which this would only duplicate.
///
/// Android: winit's backend never emits `ModifiersChanged` (it ignores the meta state Android
/// carries on every `KeyEvent`), so egui-winit's own modifiers state — what shortcuts and the
/// wheel and click events read — is always empty. Track the modifier key events as they arrive,
/// fill every other event's `modifiers` with what was held when it fired, and end the frame with
/// a `ModifiersChanged` carrying the end state. Mirrors FilmCraft's `stamp_android_modifiers`
/// (same port series), as WordCraft's does.
#[cfg(any(target_os = "android", test))]
pub(crate) fn stamp_android_modifiers(events: &mut Vec<egui::Event>, held: &mut egui::Modifiers) {
    for event in events.iter_mut() {
        match event {
            // A lost focus clears the tracked state, so a modifier held while the app is
            // backgrounded cannot stick.
            egui::Event::WindowFocused(false) => *held = egui::Modifiers::NONE,
            egui::Event::Key { key: egui::Key::ControlLeft | egui::Key::ControlRight, pressed, .. } => {
                held.ctrl = *pressed;
                // As egui-winit itself does on every platform but macOS: the shortcut is Ctrl,
                // and COMMAND chords need `command` set.
                held.command = *pressed;
            }
            egui::Event::Key { key: egui::Key::ShiftLeft | egui::Key::ShiftRight, pressed, .. } => held.shift = *pressed,
            egui::Event::Key { key: egui::Key::AltLeft | egui::Key::AltRight, pressed, .. } => held.alt = *pressed,
            // The wheel and the buttons carry their own modifiers too (Ctrl + wheel zooms the
            // slide, Ctrl + click adds to the shape selection), and egui-winit fills them from
            // its own state — always empty here. Stamp them with what was held when they fired.
            egui::Event::Key { modifiers, .. } => *modifiers = *held,
            egui::Event::MouseWheel { modifiers, .. } | egui::Event::PointerButton { modifiers, .. } => {
                *modifiers = *held;
            }
            _ => {}
        }
    }
    // `held.command` mirrors ctrl here (COMMAND chords match). Appended last: egui applies
    // `ModifiersChanged` events in order, so the frame-level modifiers end up as this frame's
    // end state — not a stale value left in eframe's pending input buffer from an earlier frame.
    events.push(egui::Event::ModifiersChanged(*held));
}
