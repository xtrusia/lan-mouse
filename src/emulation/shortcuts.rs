//! Translate only remote copy and paste chords. Wait for the next key
//! before posting Command as Windows' logo key, which opens Start on a tap.
use input_event::{Event, KeyboardEvent, PointerEvent, scancode::Linux};
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Shortcuts {
    held: Option<Modifier>,
}

struct Modifier {
    physical: u32,
    sent: Option<u32>,
    command_mask: bool,
    other_keys: HashSet<u32>,
}

fn key(time: u32, key: u32, state: u8) -> Event {
    Event::Keyboard(KeyboardEvent::Key { time, key, state })
}

impl Shortcuts {
    pub(super) fn translate(&mut self, event: Event, idle: bool, windows: bool) -> Vec<Event> {
        let (time, code, state) = match event {
            Event::Keyboard(KeyboardEvent::Key { time, key, state }) => (time, key, state),
            Event::Keyboard(KeyboardEvent::Modifiers { depressed, .. }) => {
                if let Some(held) = &mut self.held {
                    // macOS follows FlagsChanged with the XKB Mod4 (Command) mask.
                    held.command_mask = depressed & (1 << 6) != 0;
                }
                return vec![event];
            }
            Event::Pointer(PointerEvent::Motion { .. }) => return vec![event],
            Event::Pointer(_) => (0, 0, 1),
        };
        let scan = Linux::try_from(code).ok();
        let candidate = if windows {
            time == 0 && matches!(scan, Some(Linux::KeyLeftMeta | Linux::KeyRightmeta))
        } else {
            time != 0 && matches!(scan, Some(Linux::KeyLeftCtrl | Linux::KeyRightCtrl))
        };
        let Some(held) = &mut self.held else {
            if idle && candidate && state == 1 {
                self.held = Some(Modifier {
                    physical: code,
                    sent: None,
                    command_mask: false,
                    other_keys: HashSet::new(),
                });
                return vec![];
            }
            return vec![event];
        };
        if code == held.physical {
            if state != 0 {
                return vec![];
            }
            let sent = held.sent;
            self.held = None;
            return match sent {
                Some(modifier) => vec![key(time, modifier, 0)],
                None => vec![key(time, code, 1), event],
            };
        }
        if state != 1 {
            held.other_keys.remove(&code);
            return vec![event];
        }
        let clipboard = held.other_keys.is_empty()
            && matches!(scan, Some(Linux::KeyC | Linux::KeyV))
            && (!windows || held.command_mask);
        if code != 0 && !held.other_keys.insert(code) {
            return vec![event];
        }
        let target = if !clipboard {
            held.physical
        } else if windows {
            Linux::KeyLeftCtrl as u32
        } else {
            Linux::KeyLeftMeta as u32
        };
        let mut events = vec![];
        if held.sent != Some(target) {
            if let Some(previous) = held.sent {
                events.push(key(time, previous, 0));
            }
            events.push(key(time, target, 1));
            held.sent = Some(target);
        }
        events.push(event);
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Linux::*;

    fn mask() -> Event {
        Event::Keyboard(KeyboardEvent::Modifiers {
            depressed: 1 << 6,
            latched: 0,
            locked: 0,
            group: 0,
        })
    }

    #[test]
    fn copy_paste_then_another_key_with_modifier_held() {
        for (windows, physical, target, time) in [
            (true, KeyLeftMeta, KeyLeftCtrl, 0),
            (true, KeyRightmeta, KeyLeftCtrl, 0),
            (false, KeyLeftCtrl, KeyLeftMeta, 123),
            (false, KeyRightCtrl, KeyLeftMeta, 456),
        ] {
            let down = |code: Linux| key(time, code as u32, 1);
            let up = |code: Linux| key(time, code as u32, 0);
            let mut chords = Shortcuts::default();
            assert!(chords.translate(down(physical), true, windows).is_empty());
            let mut send = |event| chords.translate(event, false, windows);
            if windows {
                assert_eq!(send(mask()), [mask()]);
            }
            assert_eq!(send(down(KeyC)), [down(target), down(KeyC)]);
            assert_eq!(send(up(KeyC)), [up(KeyC)]);
            assert_eq!(send(down(KeyV)), [down(KeyV)]);
            assert_eq!(send(up(KeyV)), [up(KeyV)]);
            assert_eq!(send(down(KeyA)), [up(target), down(physical), down(KeyA)]);
            assert_eq!(send(up(KeyA)), [up(KeyA)]);
            assert_eq!(send(down(KeyC)), [up(physical), down(target), down(KeyC)]);
            assert_eq!(send(up(KeyC)), [up(KeyC)]);
            assert_eq!(send(up(physical)), [up(target)]);
        }
    }

    #[test]
    fn modifier_first_release_does_not_leave_keys_down() {
        let mut chords = Shortcuts::default();
        let ctrl = |state| key(1, KeyLeftCtrl as u32, state);
        let v = |state| key(2, KeyV as u32, state);
        assert!(chords.translate(ctrl(1), true, false).is_empty());
        assert_eq!(
            chords.translate(v(1), true, false),
            [key(2, KeyLeftMeta as u32, 1), v(1)]
        );
        assert_eq!(
            chords.translate(ctrl(0), false, false),
            [key(1, KeyLeftMeta as u32, 0)]
        );
        assert_eq!(chords.translate(v(0), false, false), [v(0)]);
    }

    #[test]
    fn preserve_windows_history_and_multi_modifier_shortcuts() {
        let win = key(123, KeyLeftMeta as u32, 1);
        let v = key(124, KeyV as u32, 1);
        let mut chords = Shortcuts::default();
        assert_eq!(chords.translate(win, true, true), [win]);
        assert_eq!(chords.translate(v, false, true), [v]);
        let ctrl = key(125, KeyLeftCtrl as u32, 1);
        let shift = key(126, KeyLeftShift as u32, 1);
        assert!(chords.translate(ctrl, true, false).is_empty());
        assert_eq!(
            chords.translate(shift, true, false),
            [key(126, KeyLeftCtrl as u32, 1), shift]
        );
        assert_eq!(chords.translate(v, false, false), [v]);
    }
}
