//! A tap switches languages, while a held right Alt remains Option.
use super::{EmulationHandle, Event, KeyboardEvent, PointerEvent};
use core_foundation::{
    base::{CFType, CFTypeRef, TCFType},
    string::{CFString, CFStringRef},
};
use input_event::scancode::Linux;

const TAP_MS: u32 = 350;

#[derive(Default)]
pub(super) struct LanguageTap(Option<(EmulationHandle, u32, u32)>);

impl LanguageTap {
    pub(super) fn observe(&mut self, event: Event, handle: EmulationHandle, idle: bool) -> bool {
        if matches!(event, Event::Pointer(PointerEvent::Motion { .. })) {
            return false;
        }
        let pending = self.0.take();
        let Event::Keyboard(KeyboardEvent::Key { time, key, state }) = event else {
            return false;
        };
        // The sender and receiver both use time zero for forced key releases.
        if time == 0
            || !matches!(
                Linux::try_from(key),
                Ok(Linux::KeyRightalt | Linux::KeyHanguel)
            )
        {
            return false;
        }
        if state == 1 && idle {
            self.0 = Some((handle, key, time));
        }
        state == 0
            && pending.is_some_and(|(peer, down, start)| {
                peer == handle && down == key && time.wrapping_sub(start) <= TAP_MS
            })
    }
}

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn TISCopyInputSourceForLanguage(language: CFStringRef) -> CFTypeRef;
    fn TISCopyCurrentKeyboardInputSource() -> CFTypeRef;
    fn TISSelectInputSource(source: CFTypeRef) -> i32;
}

fn source(language: &str) -> Option<CFType> {
    let language = CFString::new(language);
    let source = unsafe { TISCopyInputSourceForLanguage(language.as_concrete_TypeRef()) };
    (!source.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(source) })
}

// Use enabled input methods, including third-party Korean IMEs. Leave other
// languages alone and do not depend on the user's input-source shortcut.
pub(super) fn toggle() {
    let (Some(korean), Some(english)) = (source("ko"), source("en")) else {
        return;
    };
    let current = unsafe { TISCopyCurrentKeyboardInputSource() };
    if current.is_null() || korean == english {
        return;
    }
    let current = unsafe { CFType::wrap_under_create_rule(current) };
    let next = if current == korean {
        english
    } else if current == english {
        korean
    } else {
        return;
    };
    let result = unsafe { TISSelectInputSource(next.as_CFTypeRef()) };
    if result != 0 {
        log::warn!("failed to switch keyboard input source: {result}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: Linux, state: u8, time: u32) -> Event {
        Event::Keyboard(KeyboardEvent::Key {
            key: code as u32,
            time,
            state,
        })
    }

    #[test]
    fn short_tap_once_even_across_timestamp_wrap() {
        for code in [Linux::KeyRightalt, Linux::KeyHanguel] {
            let mut tap = LanguageTap::default();
            assert!(!tap.observe(key(code, 1, u32::MAX - 10), 1, true));
            assert!(tap.observe(key(code, 0, 45), 1, false));
            assert!(!tap.observe(key(code, 0, 50), 1, true));
        }
    }

    #[test]
    fn ignore_chords_holds_cleanup_and_other_peers() {
        let press = key(Linux::KeyRightalt, 1, 100);
        let release = key(Linux::KeyRightalt, 0, 200);
        for (event, peer) in [
            (key(Linux::KeyA, 1, 110), 1),
            (
                Event::Pointer(PointerEvent::Button {
                    time: 110,
                    button: input_event::BTN_LEFT,
                    state: 1,
                }),
                1,
            ),
            (key(Linux::KeyRightalt, 0, 800), 1),
            (key(Linux::KeyRightalt, 0, 0), 1),
            (release, 2),
        ] {
            let mut tap = LanguageTap::default();
            assert!(!tap.observe(press, 1, true));
            assert!(!tap.observe(event, peer, false));
            assert!(!tap.observe(release, 1, false));
        }
        let mut tap = LanguageTap::default();
        assert!(!tap.observe(press, 1, false));
        assert!(!tap.observe(release, 1, false));
    }
}
