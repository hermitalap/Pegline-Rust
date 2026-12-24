//! Bringing the line on screen, taking it away, and moving it between monitors.
//!
//! The line is a no-activate overlay that must never steal focus, so "show"
//! and "hide" are not simple window operations: `present` waits for a moment
//! when no full-screen app owns the screen, `reveal` springs the strip down,
//! and `dismiss` runs the retract animation before the window is hidden.
//!
//! Every function here is on `App` because it has to touch the overlay, the
//! scene channel and the state machine together; they live in their own file
//! so that `tick` reads as orchestration rather than window plumbing.

use super::HIDE_DELAY;
use crate::logging;
use crate::scene::Command;
use crate::win32::{self, Monitor};

impl super::App {
    pub(super) fn wanted(&self) -> bool {
        !self.line.items.is_empty()
            || self.state.keep_open
            || self.settings.line_always()
            || self.dev.demo
    }

    /// Whether the automatic "keep line on screen" rule should act. The user
    /// putting the line away on purpose clears it until something reveals the
    /// line again.
    pub(super) fn resident_active(&self) -> bool {
        self.settings.line_always() && !self.state.resident_hidden
    }

    /// Stores and applies the tray's "Keep line on screen" switch.
    pub(super) fn set_line_always(&mut self, on: bool) {
        self.settings.set_line_always(on);
        self.state.resident_hidden = false;
        if on {
            self.update_resident();
        }
    }

    /// Brings the line back when the switch is on but the line is down for a
    /// reason other than an explicit hide: the strip was dismissed because a
    /// full-screen app owned the screen, or a reveal was skipped while one did.
    pub(super) fn update_resident(&mut self) {
        if !self.resident_active() || self.state.hide_at.is_some() {
            return;
        }
        if self.state.is_present && self.state.is_revealed {
            return;
        }
        if !self.state.is_present {
            self.present();
        }
        if self.state.is_present {
            self.reveal(false, 0.0);
        }
    }

    pub(super) fn present(&mut self) {
        if self.state.is_present {
            return;
        }
        // A full screen app on the line's monitor owns the screen; never put
        // the strip over it (WPF `Refresh` made the same call).
        let blocked = self
            .screen
            .is_some_and(|screen| win32::foreground_is_fullscreen_on(screen.bounds));
        if blocked {
            return;
        }
        if let Some(overlay) = self.windows.overlay.as_mut() {
            overlay.show(true);
            self.state.is_present = true;
            self.state.hide_at = None;
        }
    }

    pub(super) fn dismiss(&mut self, now: f64) {
        if !self.state.is_present {
            return;
        }
        self.hide_preview();
        self.state.preview_state.reset();
        self.set_revealed(false);
        if self.state.hide_at.is_none() {
            self.state.hide_at = Some(now + HIDE_DELAY);
        }
    }

    pub(super) fn reveal(&mut self, pin: bool, peek: f64) {
        // A reveal is the user (or a capture) asking for the line: it also
        // cancels a pending hide and resumes the resident rule after the line
        // was put away on purpose.
        self.state.resident_hidden = false;
        self.state.hide_at = None;
        if !self.state.is_present {
            return;
        }
        if pin {
            self.state.pinned = true;
        }
        if peek > 0.0 {
            self.state.peek_until = win32::now_seconds() + peek;
        }
        self.state.away_since = None;
        if self.state.is_revealed {
            return;
        }
        if std::mem::take(&mut self.state.fit_pending) {
            self.enforce_capacity();
        }
        self.state.is_revealed = true;
        self.send_scene(Command::Reveal(true));
        if let Some(overlay) = self.windows.overlay.as_mut() {
            overlay.show(true);
        }
    }

    pub(super) fn set_revealed(&mut self, revealed: bool) {
        if self.state.is_revealed == revealed {
            return;
        }
        self.state.is_revealed = revealed;
        self.state.pinned = false;
        self.state.peek_until = 0.0;
        self.state.note_peek_on = false;
        if !revealed {
            self.state.hover = None;
            self.state.hover_action = None;
            if let Some(overlay) = self.windows.overlay.as_ref() {
                overlay.set_hand_cursor(false);
            }
            self.send_scene(Command::Hover(None));
            self.send_scene(Command::HoverAction(None));
            self.hide_preview();
            self.cancel_note_hover();
            self.state.preview_state.reset();
        }
        self.send_scene(Command::Reveal(revealed));
    }

    pub(super) fn toggle(&mut self) {
        if self.state.is_revealed {
            if self.settings.line_always() {
                // Keep the switch on, but do not fight the user: the resident
                // rule stays quiet until the next reveal.
                self.state.resident_hidden = true;
            }
            self.dismiss(win32::now_seconds());
            // An empty line opened on purpose is dismissed on purpose too; it
            // must not linger forever behind the 0.7 s empty-line rule.
            if self.line.items.is_empty() {
                self.state.keep_open = false;
            }
        } else {
            // "Open the line on purpose" (WPF `keepOpen`): an empty line stays
            // down with its hint instead of retracting after 0.7 s.
            self.state.keep_open = true;
            let screen = Self::pointer_screen();
            if let Some(screen) = screen {
                if self
                    .screen
                    .is_none_or(|current| !current.same_layout(&screen))
                {
                    self.place_on_screen(screen);
                }
            }
            self.present();
            self.reveal(true, 0.0);
        }
    }

    pub(super) fn place_on_screen(&mut self, screen: Monitor) {
        self.apply_screen(screen);
        self.enforce_capacity();
        self.state.fit_pending = false;
    }

    /// Moves and resizes the strip for `screen` without touching the row.
    /// Callers decide whether the capacity must be re-applied.
    fn apply_screen(&mut self, screen: Monitor) {
        self.cancel_note_hover();
        self.hide_preview();
        self.state.preview_state.reset();
        let cap = self.frame_cap_period(screen);
        if let Some(overlay) = self.windows.overlay.as_mut() {
            overlay.place(screen.work, screen.dpi);
            overlay.send(Command::SetVisible(self.state.is_present));
            overlay.set_frame_cap(cap);
        }
        self.screen = Some(screen);
    }

    /// Re-reads the monitor layout after a display, work-area or DPI change and
    /// moves the strip to the monitor it belongs to: the current one while it
    /// still exists (its bounds, work area or DPI may have changed), otherwise
    /// the monitor under the pointer, otherwise the primary. When the line is
    /// up the capacity is applied at once; while it is down the cards are left
    /// alone and the next reveal applies it, so a display change cannot drop
    /// cards into a strip nobody can see.
    pub(super) fn on_display_change(&mut self) {
        let monitors = win32::monitors();
        let target = display_target(&monitors, self.screen, Self::pointer_screen());
        let Some(screen) = target else {
            logging::error("display change: no monitors found");
            return;
        };
        if self
            .screen
            .is_some_and(|current| current.same_layout(&screen))
        {
            // Geometry is unchanged, but a display change can alter the
            // refresh rate the frame cap is compared against.
            logging::trace("display change: geometry unchanged");
            if let Some(overlay) = self.windows.overlay.as_ref() {
                overlay.set_frame_cap(self.frame_cap_period(screen));
            }
            return;
        }
        if self.state.is_revealed && self.state.pin_press.is_some() {
            // The pin's window coordinates just changed underneath the drag.
            self.finish_pin_press();
        }
        logging::trace(format!(
            "display change: screen bounds={:?} work={:?} dpi={}",
            screen.bounds, screen.work, screen.dpi
        ));
        if self.state.is_revealed {
            self.place_on_screen(screen);
        } else {
            self.apply_screen(screen);
            self.state.fit_pending = true;
        }
    }
}

/// Picks the monitor the line should occupy after a display change: keep the
/// current monitor when it still exists, else follow the pointer, else the
/// primary, else any remaining monitor.
fn display_target(
    monitors: &[Monitor],
    current: Option<Monitor>,
    pointer: Option<Monitor>,
) -> Option<Monitor> {
    current
        .and_then(|screen| {
            monitors
                .iter()
                .find(|monitor| monitor.handle == screen.handle)
                .copied()
        })
        .or_else(|| {
            pointer.and_then(|screen| {
                monitors
                    .iter()
                    .find(|monitor| monitor.handle == screen.handle)
                    .copied()
            })
        })
        .or_else(|| monitors.iter().find(|monitor| monitor.primary).copied())
        .or_else(|| monitors.first().copied())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::RectI;
    use windows::Win32::Graphics::Gdi::HMONITOR;

    fn monitor(id: usize, primary: bool, width: i32, dpi: u32) -> Monitor {
        let bounds = RectI::new(0, 0, width, 1080);
        Monitor {
            handle: HMONITOR(std::ptr::without_provenance_mut::<core::ffi::c_void>(id)),
            bounds,
            work: bounds,
            dpi,
            primary,
        }
    }

    #[test]
    fn display_target_keeps_the_current_monitor_with_its_new_geometry() {
        let current = monitor(1, true, 1920, 96);
        let updated = monitor(1, true, 2560, 144);
        let other = monitor(2, false, 1920, 96);
        let target = display_target(&[other, updated], Some(current), Some(other));
        assert_eq!(
            target.map(|m| (m.handle, m.bounds.width())),
            Some((updated.handle, 2560))
        );
    }

    #[test]
    fn display_target_follows_the_pointer_when_the_current_monitor_is_gone() {
        let gone = monitor(7, false, 1920, 96);
        let primary = monitor(1, true, 1920, 96);
        let secondary = monitor(2, false, 1280, 120);
        let target = display_target(&[primary, secondary], Some(gone), Some(secondary));
        assert_eq!(target.map(|m| m.handle), Some(secondary.handle));
    }

    #[test]
    fn display_target_falls_back_to_the_primary_monitor() {
        let gone = monitor(7, false, 1920, 96);
        let primary = monitor(1, true, 1920, 96);
        let secondary = monitor(2, false, 1280, 120);
        let target = display_target(&[secondary, primary], Some(gone), None);
        assert_eq!(target.map(|m| m.handle), Some(primary.handle));
    }
}
