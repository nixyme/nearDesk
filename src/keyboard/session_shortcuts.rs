use rdev::Key;

#[derive(Default)]
pub(super) struct Shortcuts {
    // Remember the destination selected on key-down even if modifiers change on repeat or release.
    held: [Option<bool>; 3],
}

impl Shortcuts {
    pub(super) fn candidate(key: Key) -> bool {
        matches!(key, Key::F12 | Key::KeyT | Key::Return)
    }

    pub(super) fn process(
        &mut self,
        key: Key,
        down: bool,
        mods: Option<(bool, bool, bool, bool)>,
        notify: impl FnOnce(&'static str),
    ) -> bool {
        let (index, action, required) = match key {
            Key::F12 => (0, "diagnostics", (false, false, false, false)),
            Key::KeyT => (1, "toolbar", (true, true, true, false)),
            Key::Return => (2, "fullscreen", (true, true, false, false)),
            _ => return false,
        };
        let held = &mut self.held[index];
        if !down {
            return held.take().unwrap_or(false);
        }
        if let Some(captured) = *held {
            return captured;
        }
        let Some(mods) = mods else { return false };
        let captured = mods == required;
        *held = Some(captured);
        if captured {
            notify(action);
        }
        captured
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn captured_release_survives_fullscreen_focus_handoff() {
        let mut shortcuts = Shortcuts::default();
        let plain = (false, false, false, false);
        let ctrl_alt = (true, true, false, false);
        assert!(shortcuts.process(Key::Return, true, Some(ctrl_alt), |_| {}));
        assert!(shortcuts.process(Key::Return, true, None, |_| panic!("repeat while unfocused")));
        assert!(shortcuts.process(Key::Return, false, None, |_| panic!("release while unfocused")));
        assert!(!shortcuts.process(Key::F12, true, None, |_| panic!("no focused viewer")));
        assert!(!shortcuts.process(Key::Return, true, Some(plain), |_| panic!("ordinary Enter")));
    }

    #[test]
    fn grab_consumes_only_local_chords_and_their_matching_releases() {
        let plain = (false, false, false, false);
        for (key, mods, expected) in [
            (Key::F12, plain, Some("diagnostics")),
            (Key::F12, (false,true,false,false), None),
            (Key::F12, (false,false,false,true), None),
            (Key::KeyT, (true,true,true,false), Some("toolbar")),
            (Key::Return, (true,true,false,false), Some("fullscreen")),
            (Key::Return, (true,true,true,false), None),
        ] {
            let mut shortcuts = Shortcuts::default();
            let mut sent = Vec::new();
            assert_eq!(shortcuts.process(key, true, Some(mods), |action| sent.push(action)), expected.is_some());
            assert_eq!(shortcuts.process(key, true, Some(plain), |_| panic!("repeated")), expected.is_some());
            assert_eq!(shortcuts.process(key, false, Some(plain), |_| panic!("key release")), expected.is_some());
            assert_eq!(sent.into_iter().next(), expected);
        }
    }
}
