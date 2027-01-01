use super::*;
use gdk::{Key, ModifierType};
use glib::Propagation;

impl View {
    // Factories also bind offscreen items. Compare allocated card rectangles
    // with the viewport, not the first loaded row or the current selection.
    pub fn keycaps(&self, show: bool) -> Vec<u32> {
        let cards = self.cards.borrow();
        let mut visible = Vec::new();
        if show {
            for card in cards.values() {
                if card.root.is_mapped()
                    && let Some(item) = card.item.upgrade()
                    && item.position() < self.model.n_items()
                    && card.root.height() > 0
                    && let Some((_, top)) = card.root.translate_coordinates(&self.scroller, 0., 0.)
                    // Skip a clipped leading badge so the first readable key is 1.
                    && top >= 0.
                    && top + f64::from(card.keys.height().max(card.badge.height()) + 6)
                        <= f64::from(self.scroller.height())
                {
                    visible.push(item.position());
                }
            }
            visible.sort_unstable();
            visible.truncate(9);
        }
        self.alt.set(show);
        for card in cards.values() {
            let n = card
                .item
                .upgrade()
                .and_then(|item| visible.iter().position(|i| *i == item.position()));
            if let Some(n) = n {
                card.keys.set_text(&(n + 1).to_string());
            }
            card.keys.set_visible(n.is_some());
            card.badge.set_opacity(if n.is_some() { 0. } else { 1. });
            card.actions
                .set_visible(!show && card.root.state_flags().contains(gtk::StateFlags::PRELIGHT));
        }
        visible
    }

    pub fn keyboard(self: &Rc<Self>) {
        let keys = gtk::EventControllerKey::new();
        // Preserve Shift+Enter and arrow navigation before GtkSearchEntry
        // consumes them, but give an active IM composition every keystroke.
        // If a backend offers no GtkText delegate, keep the default bubble phase.
        if let Some(text) = self.search.delegate().and_downcast::<gtk::Text>() {
            let weak = Rc::downgrade(self);
            text.connect_preedit_changed(move |_, preedit| {
                if let Some(view) = weak.upgrade() {
                    view.composing.set(!preedit.is_empty());
                }
            });
            keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        }
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, mods| {
            let Some(v) = weak.upgrade() else {
                return Propagation::Proceed;
            };
            if v.composing.get() || v.confirming.get() || !v.history.is_visible() {
                return Propagation::Proceed;
            }
            let ctrl = mods.contains(ModifierType::CONTROL_MASK);
            match key {
                Key::Alt_L | Key::Alt_R => {
                    v.keycaps(true);
                    return Propagation::Proceed;
                }
                Key::Escape => v.window.close(),
                Key::f | Key::F if ctrl => {
                    v.search.grab_focus();
                }
                Key::s | Key::S if ctrl => v.batch(0),
                Key::p | Key::P if ctrl => v.batch(1),
                Key::Delete if ctrl => v.batch(2),
                Key::Up | Key::Down if v.model.n_items() > 0 => {
                    let current = v.selection.selected();
                    let i = if key == Key::Up {
                        current.saturating_sub(1)
                    } else {
                        current.saturating_add(1)
                    };
                    let i = i.min(v.model.n_items() - 1);
                    v.selection.set_selected(i);
                    if let Some(list) = v.scroller.child() {
                        let _ = list.activate_action("list.scroll-to-item", Some(&i.to_variant()));
                    }
                }
                Key::Return | Key::KP_Enter => {
                    if gtk::prelude::GtkWindowExt::focus(&v.window).is_some_and(|w| {
                        w.is::<gtk::Button>()
                            || w.is::<gtk::CheckButton>()
                            || w.is::<gtk::ToggleButton>()
                    }) {
                        return Propagation::Proceed;
                    }
                    v.activate(mods.contains(ModifierType::SHIFT_MASK));
                }
                _ if !ctrl && mods.contains(ModifierType::ALT_MASK) => {
                    let Some(digit) = key
                        .to_unicode()
                        .and_then(|c| c.to_digit(10))
                        .filter(|n| *n > 0)
                    else {
                        return Propagation::Proceed;
                    };
                    if let Some(i) = v.keycaps(true).get(digit as usize - 1) {
                        v.selection.set_selected(*i);
                        v.activate(false);
                    }
                }
                _ => return Propagation::Proceed,
            }
            Propagation::Stop
        });
        let weak = Rc::downgrade(self);
        keys.connect_key_released(move |_, key, _, _| {
            if matches!(key, Key::Alt_L | Key::Alt_R)
                && let Some(v) = weak.upgrade()
            {
                v.keycaps(false);
            }
        });
        self.window.add_controller(keys);
        let weak = Rc::downgrade(self);
        self.window.connect_is_active_notify(move |w| {
            if !w.is_active()
                && let Some(v) = weak.upgrade()
            {
                v.keycaps(false);
            }
        });
    }
}
