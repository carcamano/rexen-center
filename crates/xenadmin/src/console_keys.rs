//! Keyboard for the console: egui key events → physical keys
//! ([`KeyCode`], hence XT scancodes), the keys held, and the console's own
//! shortcuts.
//!
//! egui reports each key twice: `key` (logical, after the local layout) and
//! `physical_key` (the position). The console uses the position, so the
//! guest's layout decides the character: an ABNT2 keyboard types `ç` into an
//! ABNT2 guest because the `ç` key's position (`Semicolon`, scancode `0x27`)
//! is what goes out. egui-winit has no name for the ABNT2/JIS key left of
//! right Shift (`IntlRo`) and reports it with only its logical key, `/` or
//! `?`, which no other key does: that is mapped back to `IntlRo`.
//!
//! With a guest layout chosen for the VM ([`Keyboard::key_for_layout`]),
//! the character the local layout typed goes out instead, as the keys that
//! type it in the guest. Keys that type nothing still go by position.

use std::collections::BTreeMap;

use egui::{Key, Modifiers};
use xen_vnc::{GuestLayout, Input, KeyCode, Stroke};

/// The position `key` names, for keys egui knows by position.
fn by_position(key: Key) -> Option<KeyCode> {
    use KeyCode as K;
    Some(match key {
        Key::ArrowDown => K::ArrowDown,
        Key::ArrowLeft => K::ArrowLeft,
        Key::ArrowRight => K::ArrowRight,
        Key::ArrowUp => K::ArrowUp,
        Key::Escape => K::Escape,
        Key::Tab => K::Tab,
        Key::Backspace => K::Backspace,
        Key::Enter => K::Enter,
        Key::Space => K::Space,
        Key::Insert => K::Insert,
        Key::Delete => K::Delete,
        Key::Home => K::Home,
        Key::End => K::End,
        Key::PageUp => K::PageUp,
        Key::PageDown => K::PageDown,
        Key::Comma => K::Comma,
        Key::Backslash => K::Backslash,
        Key::Slash => K::Slash,
        Key::OpenBracket => K::BracketLeft,
        Key::CloseBracket => K::BracketRight,
        Key::Backtick => K::Backquote,
        Key::Minus => K::Minus,
        Key::Period => K::Period,
        Key::Plus => K::NumpadAdd,
        Key::Equals => K::Equal,
        Key::Semicolon => K::Semicolon,
        Key::Quote => K::Quote,
        // Shifted symbols only come as logical keys: their unshifted key.
        Key::Colon => K::Semicolon,
        Key::Pipe => K::Backslash,
        Key::Questionmark => K::Slash,
        Key::Exclamationmark => K::Digit1,
        Key::OpenCurlyBracket => K::BracketLeft,
        Key::CloseCurlyBracket => K::BracketRight,
        Key::Num0 => K::Digit0,
        Key::Num1 => K::Digit1,
        Key::Num2 => K::Digit2,
        Key::Num3 => K::Digit3,
        Key::Num4 => K::Digit4,
        Key::Num5 => K::Digit5,
        Key::Num6 => K::Digit6,
        Key::Num7 => K::Digit7,
        Key::Num8 => K::Digit8,
        Key::Num9 => K::Digit9,
        Key::A => K::KeyA,
        Key::B => K::KeyB,
        Key::C => K::KeyC,
        Key::D => K::KeyD,
        Key::E => K::KeyE,
        Key::F => K::KeyF,
        Key::G => K::KeyG,
        Key::H => K::KeyH,
        Key::I => K::KeyI,
        Key::J => K::KeyJ,
        Key::K => K::KeyK,
        Key::L => K::KeyL,
        Key::M => K::KeyM,
        Key::N => K::KeyN,
        Key::O => K::KeyO,
        Key::P => K::KeyP,
        Key::Q => K::KeyQ,
        Key::R => K::KeyR,
        Key::S => K::KeyS,
        Key::T => K::KeyT,
        Key::U => K::KeyU,
        Key::V => K::KeyV,
        Key::W => K::KeyW,
        Key::X => K::KeyX,
        Key::Y => K::KeyY,
        Key::Z => K::KeyZ,
        Key::F1 => K::F1,
        Key::F2 => K::F2,
        Key::F3 => K::F3,
        Key::F4 => K::F4,
        Key::F5 => K::F5,
        Key::F6 => K::F6,
        Key::F7 => K::F7,
        Key::F8 => K::F8,
        Key::F9 => K::F9,
        Key::F10 => K::F10,
        Key::F11 => K::F11,
        Key::F12 => K::F12,
        Key::ShiftLeft => K::ShiftLeft,
        Key::ShiftRight => K::ShiftRight,
        Key::ControlLeft => K::ControlLeft,
        Key::ControlRight => K::ControlRight,
        Key::AltLeft => K::AltLeft,
        Key::AltRight => K::AltRight,
        Key::SuperLeft => K::MetaLeft,
        Key::SuperRight => K::MetaRight,
        Key::IntlBackslash => K::IntlBackslash,
        Key::CapsLock => K::CapsLock,
        Key::NumLock => K::NumLock,
        Key::ScrollLock => K::ScrollLock,
        Key::PrintScreen => K::PrintScreen,
        Key::Pause => K::Pause,
        Key::Menu => K::ContextMenu,
        _ => return None,
    })
}

/// The physical key of an egui key event.
pub fn key_code(key: Key, physical_key: Option<Key>) -> Option<KeyCode> {
    match physical_key {
        Some(p) => by_position(p),
        // The ABNT2/JIS key egui-winit cannot name (see the module docs).
        None if matches!(key, Key::Slash | Key::Questionmark) => Some(KeyCode::IntlRo),
        None => by_position(key),
    }
}

/// Whether the key at this position types a character on a PC keyboard.
fn printable(code: KeyCode) -> bool {
    (0x20..0x100).contains(&code.keysym(false))
}

/// The character `key` names, letters in lower case.
fn key_char(key: Key) -> Option<char> {
    let mut name = match key {
        Key::Space => return Some(' '),
        Key::Minus => return Some('-'),
        Key::Quote => return Some('\''),
        _ => key.symbol_or_name().chars(),
    };
    match (name.next(), name.next()) {
        (Some(c), None) if c.is_ascii() => Some(c.to_ascii_lowercase()),
        _ => None,
    }
}

/// A key pressed or released here, with the text the local layout made of
/// it (egui's two events for one key).
#[derive(Debug, Clone, Copy)]
pub struct LocalKey<'a> {
    /// The logical and the physical key; none for a text without a key
    /// event (keys egui has no name for, a composed character).
    pub key: Option<(Key, Option<Key>)>,
    pub pressed: bool,
    pub modifiers: Modifiers,
    pub text: Option<&'a str>,
}

/// What to do with a [`LocalKey`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct KeyResult {
    pub inputs: Vec<Input>,
    pub shortcut: Option<Shortcut>,
    /// The guest's layout has no key for the text: nothing was sent.
    pub cannot_type: bool,
}

/// What the console does with a key event besides (or instead of) sending
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    /// Ctrl+Alt+Insert: send Ctrl+Alt+Del (the original's default).
    CtrlAltDel,
    /// Ctrl+Alt+F: full screen on or off.
    Fullscreen,
    /// Alt+Shift+U: undock or redock.
    Dock,
    /// Right Ctrl pressed and released alone: release the keyboard (the
    /// original's default "uncapture" key).
    Release,
}

/// The keys held in the guest, and modifier tracking for the shortcuts.
#[derive(Debug, Default)]
pub struct Keyboard {
    /// Keys sent down and not yet up, with the keysym they went with.
    held: BTreeMap<KeyCode, u32>,
    /// Right Ctrl went down and nothing else since.
    right_ctrl_alone: bool,
    /// Alt keys down here that the guest does not know of (only with a
    /// guest layout), and whether they have been used. Until another key
    /// goes with it, Alt may only be there to type a character (AltGr, a
    /// Mac's Option); an Alt pressed and released around that character
    /// would open the menu in a Windows guest.
    waiting: BTreeMap<KeyCode, bool>,
    /// V went down here, as a key or as a paste, and is not up yet.
    v_down: bool,
    /// Ctrl went up and no key went down since.
    ctrl_let_go: bool,
}

fn input(code: KeyCode, down: bool, shift: bool) -> Input {
    Input::Key {
        down,
        scancode: code.scancode(),
        keysym: code.keysym(shift),
    }
}

/// The inputs of one stroke typed from no modifier held: they all go up
/// again.
pub fn stroke_inputs(stroke: Stroke) -> Vec<Input> {
    Keyboard::default().stroke(stroke.key, Some(stroke.shift), stroke.altgr)
}

impl Keyboard {
    fn held(&self, k: KeyCode) -> bool {
        self.held.contains_key(&k)
    }

    fn ctrl(&self) -> bool {
        self.held(KeyCode::ControlLeft) || self.held(KeyCode::ControlRight)
    }

    fn alt(&self) -> bool {
        self.held(KeyCode::AltLeft) || self.held(KeyCode::AltRight) || !self.waiting.is_empty()
    }

    fn shift(&self) -> bool {
        self.held(KeyCode::ShiftLeft) || self.held(KeyCode::ShiftRight)
    }

    /// The shortcut `code` is with the modifiers held.
    fn shortcut(&self, code: KeyCode) -> Option<Shortcut> {
        match code {
            KeyCode::Insert if self.ctrl() && self.alt() => Some(Shortcut::CtrlAltDel),
            KeyCode::KeyF if self.ctrl() && self.alt() => Some(Shortcut::Fullscreen),
            KeyCode::KeyU if self.alt() && self.shift() && !self.ctrl() => Some(Shortcut::Dock),
            _ => None,
        }
    }

    /// Handles one key event: the inputs for the guest, and a shortcut if
    /// the key is one (then the key itself is not sent).
    pub fn key(&mut self, code: KeyCode, pressed: bool) -> (Vec<Input>, Option<Shortcut>) {
        let mut out = Vec::new();
        self.ctrl_let_go = !pressed && matches!(code, KeyCode::ControlLeft | KeyCode::ControlRight);
        if pressed {
            self.right_ctrl_alone = code == KeyCode::ControlRight;
            let shortcut = self.shortcut(code);
            if shortcut.is_some() {
                return (out, shortcut);
            }
            let keysym = code.keysym(self.shift());
            self.held.insert(code, keysym);
            out.push(Input::Key {
                down: true,
                scancode: code.scancode(),
                keysym,
            });
            (out, None)
        } else {
            let release = code == KeyCode::ControlRight && self.right_ctrl_alone;
            self.right_ctrl_alone = false;
            // Keys whose press was a shortcut were never sent.
            if let Some(keysym) = self.held.remove(&code) {
                out.push(Input::Key {
                    down: false,
                    scancode: code.scancode(),
                    keysym,
                });
            }
            (out, release.then_some(Shortcut::Release))
        }
    }

    /// Releases every key still held (focus lost).
    pub fn release_all(&mut self) -> Vec<Input> {
        self.right_ctrl_alone = false;
        self.ctrl_let_go = false;
        self.waiting.clear();
        std::mem::take(&mut self.held)
            .into_iter()
            .map(|(code, keysym)| Input::Key {
                down: false,
                scancode: code.scancode(),
                keysym,
            })
            .collect()
    }

    /// Whether a key that types a character goes as a key event in keysym
    /// mode: only with Ctrl or Alt held (Ctrl+C…); otherwise the character
    /// comes from the text event, after the local layout.
    pub fn send_in_keysym_mode(&self, code: KeyCode) -> bool {
        !printable(code) || self.ctrl() || self.alt()
    }

    /// Handles a key of a guest whose layout is `layout`, chosen by the
    /// user. `mac`: Option is this keyboard's AltGr.
    ///
    /// * A character goes as the keys that type it in the guest, pressed
    ///   and released at once (the local key repeat repeats them), so none
    ///   is left down. Modifiers held here that those keys do not take are
    ///   let go of meanwhile.
    /// * With Ctrl, Alt or the Windows key, the key that carries the same
    ///   letter or symbol in the guest goes; the position when it has none.
    /// * Keys that type nothing go by position, down and up as they are
    ///   here. A dead key sends nothing: its character comes later. Neither
    ///   does Caps Lock: the characters typed here already follow it.
    pub fn key_for_layout(&mut self, layout: GuestLayout, local: LocalKey, mac: bool) -> KeyResult {
        let mut out = KeyResult::default();
        let code = local.key.and_then(|(key, physical)| {
            let code = key_code(key, physical);
            // The number pad without Num Lock: egui gives the digit's
            // position, and the key it is now.
            let moves = matches!(
                key,
                Key::ArrowDown
                    | Key::ArrowLeft
                    | Key::ArrowRight
                    | Key::ArrowUp
                    | Key::Home
                    | Key::End
                    | Key::PageUp
                    | Key::PageDown
                    | Key::Insert
                    | Key::Delete
            );
            if moves { by_position(key) } else { code }
        });
        if !local.pressed {
            let position = local.key.and_then(|(_, physical)| by_position(physical?));
            for code in [code, position].into_iter().flatten() {
                match self.waiting.remove(&code) {
                    // Alt alone, which means something to many guests.
                    Some(false) => {
                        out.inputs
                            .extend([input(code, true, false), input(code, false, false)]);
                    }
                    Some(true) => {}
                    None => {
                        let (inputs, shortcut) = self.key(code, false);
                        out.inputs.extend(inputs);
                        out.shortcut = out.shortcut.or(shortcut);
                    }
                }
            }
            return out;
        }
        self.right_ctrl_alone = code == Some(KeyCode::ControlRight);
        self.ctrl_let_go = false;
        // Alt, not AltGr: the toolkit does not count AltGr as Alt.
        let alt = local.modifiers.alt;
        let typed = local.text.filter(|_| !(alt && !mac) && !self.meta());
        if let Some(code) = code {
            match code {
                KeyCode::CapsLock => return out,
                KeyCode::AltLeft | KeyCode::AltRight => {
                    if !self.held(code) {
                        self.waiting.entry(code).or_insert(false);
                    }
                    return out;
                }
                _ => {}
            }
            let shortcut = self.shortcut(code);
            if shortcut.is_some() && (typed.is_none() || alt) {
                self.waiting.values_mut().for_each(|used| *used = true);
                out.shortcut = shortcut;
                return out;
            }
            if local.text.is_none() && !printable(code) {
                if !code.is_modifier() {
                    out.inputs = self.send_waiting();
                }
                out.inputs.extend(self.key(code, true).0);
                return out;
            }
        }
        if let Some(text) = typed {
            let strokes: Option<Vec<_>> = text.chars().map(|c| layout.strokes(c)).collect();
            match strokes {
                Some(strokes) => {
                    out.inputs = self.type_strokes(strokes.concat());
                    return out;
                }
                // Option with a letter types a symbol on a Mac; one the
                // guest does not have is taken for Alt with that letter.
                None if alt => {}
                None => {
                    self.waiting.values_mut().for_each(|used| *used = true);
                    out.cannot_type = true;
                    return out;
                }
            }
        } else if !(self.ctrl() || self.meta() || alt) {
            // A dead key.
            self.waiting.values_mut().for_each(|used| *used = true);
            return out;
        }
        // Ctrl, Alt or the Windows key with a character.
        let text = local.text.filter(|_| !mac).and_then(|t| {
            let mut chars = t.chars();
            chars.next().filter(|_| chars.next().is_none())
        });
        let named = local.key.and_then(|(key, _)| key_char(key));
        // egui falls back to the position when it has no name for the
        // logical key, and then the symbol is only a guess.
        let sure = text.is_some() || local.key.is_some_and(|(key, at)| Some(key) != at);
        let c = text.or(named);
        let stroke = c
            .and_then(|c| layout.stroke(c.to_lowercase().next().unwrap_or(c)))
            .filter(|s| !s.altgr);
        let (key, shift) = match (stroke, code) {
            // Shift stays as it is held: Ctrl+Shift+C is not Ctrl+C.
            (Some(s), _) if c.is_some_and(char::is_alphabetic) => (s.key, None),
            (Some(s), _) if sure => (s.key, Some(s.shift)),
            (Some(s), _) => (s.key, s.shift.then_some(true)),
            (None, Some(code)) => (code, None),
            (None, None) => return out,
        };
        if alt {
            out.inputs = self.send_waiting();
        } else {
            // AltGr that chose the symbol.
            self.waiting.values_mut().for_each(|used| *used = true);
        }
        out.inputs.extend(self.stroke(key, shift, false));
        out
    }

    /// Notes that V went down: a key event, or (`paste`) the paste event
    /// that stands for Ctrl+V. Without Ctrl that one was another key's
    /// (Shift+Insert, a Paste key).
    pub fn v_pressed(&mut self, paste: bool) {
        self.v_down = !paste || self.ctrl();
    }

    /// V went up. egui-winit says nothing when Ctrl+V finds the clipboard
    /// empty, so a V that goes up without having gone down, with Ctrl, was
    /// that: the inputs that press it in the guest after all.
    pub fn v_released(&mut self, code: KeyCode) -> Vec<Input> {
        let lost = !std::mem::take(&mut self.v_down);
        let tap = [input(code, true, false), input(code, false, false)];
        let ctrl = KeyCode::ControlLeft;
        if lost && self.ctrl() {
            tap.into()
        } else if lost && self.ctrl_let_go {
            // Ctrl went up before V did.
            let [down, up] = tap;
            vec![
                input(ctrl, true, false),
                down,
                up,
                input(ctrl, false, false),
            ]
        } else {
            Vec::new()
        }
    }

    fn meta(&self) -> bool {
        self.held(KeyCode::MetaLeft) || self.held(KeyCode::MetaRight)
    }

    /// Presses the Alt keys held back, before something that goes with
    /// them (a key, a mouse button).
    pub fn send_waiting(&mut self) -> Vec<Input> {
        let waiting = std::mem::take(&mut self.waiting);
        waiting
            .into_keys()
            .map(|code| {
                self.held.insert(code, code.keysym(false));
                input(code, true, false)
            })
            .collect()
    }

    /// Types `strokes` as text: Ctrl and Alt are up in the guest meanwhile.
    fn type_strokes(&mut self, strokes: Vec<Stroke>) -> Vec<Input> {
        let mut out = Vec::new();
        self.waiting.values_mut().for_each(|used| *used = true);
        for alt in [KeyCode::AltLeft, KeyCode::AltRight] {
            if self.held.remove(&alt).is_some() {
                out.push(input(alt, false, false));
                self.waiting.insert(alt, true);
            }
        }
        let ctrl: Vec<KeyCode> = [KeyCode::ControlLeft, KeyCode::ControlRight]
            .into_iter()
            .filter(|c| self.held(*c))
            .collect();
        out.extend(ctrl.iter().map(|c| input(*c, false, false)));
        for s in strokes {
            out.extend(self.stroke(s.key, Some(s.shift), s.altgr));
        }
        out.extend(ctrl.iter().map(|c| input(*c, true, false)));
        out
    }

    /// Presses and releases `key`, with Shift as given (none: as it is
    /// held) and AltGr if asked; Shift is then as it was.
    fn stroke(&self, key: KeyCode, shift: Option<bool>, altgr: bool) -> Vec<Input> {
        let held: Vec<KeyCode> = [KeyCode::ShiftLeft, KeyCode::ShiftRight]
            .into_iter()
            .filter(|s| self.held(*s))
            .collect();
        let shift = shift.unwrap_or(!held.is_empty());
        // The keys whose state changes around the key, and to what.
        let mut around: Vec<(KeyCode, bool)> = match (shift, held.is_empty()) {
            (true, true) => vec![(KeyCode::ShiftLeft, true)],
            (false, false) => held.into_iter().map(|s| (s, false)).collect(),
            _ => Vec::new(),
        };
        if altgr {
            around.push((KeyCode::AltRight, true));
        }
        let before = around.iter().map(|&(k, down)| input(k, down, false));
        let after = around.iter().rev().map(|&(k, down)| input(k, !down, false));
        let taps = [input(key, true, shift), input(key, false, shift)];
        before.chain(taps).chain(after).collect()
    }

    /// Whether `code` is held down in the guest.
    #[cfg(test)]
    pub fn is_held(&self, code: KeyCode) -> bool {
        self.held(code)
    }
}

/// The keysym of a typed character (X11: Latin-1 as is, other Unicode
/// characters as `0x01000000 + code point`).
pub fn char_keysym(c: char) -> u32 {
    let cp = u32::from(c);
    if (0x20..0x100).contains(&cp) {
        cp
    } else {
        0x0100_0000 | cp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn down(code: KeyCode) -> Input {
        Input::Key {
            down: true,
            scancode: code.scancode(),
            keysym: code.keysym(false),
        }
    }

    #[test]
    fn the_physical_key_wins_over_the_layout() {
        // AZERTY: the key labelled A sits where US has Q.
        assert_eq!(key_code(Key::A, Some(Key::Q)), Some(KeyCode::KeyQ));
        // ABNT2: `ç` has no egui name; its position is Semicolon.
        assert_eq!(
            key_code(Key::Semicolon, Some(Key::Semicolon)),
            Some(KeyCode::Semicolon)
        );
        // ABNT2 `\|` (the ISO key) and the `/?` key egui-winit cannot name.
        assert_eq!(
            key_code(Key::Backslash, Some(Key::IntlBackslash)),
            Some(KeyCode::IntlBackslash)
        );
        assert_eq!(key_code(Key::Slash, None), Some(KeyCode::IntlRo));
        assert_eq!(key_code(Key::Questionmark, None), Some(KeyCode::IntlRo));
        // US `/` has its position.
        assert_eq!(key_code(Key::Slash, Some(Key::Slash)), Some(KeyCode::Slash));
        // No physical key (tests, some platforms): the logical one.
        assert_eq!(key_code(Key::Enter, None), Some(KeyCode::Enter));
        assert_eq!(key_code(Key::Colon, None), Some(KeyCode::Semicolon));
        assert_eq!(key_code(Key::Copy, None), None);
    }

    #[test]
    fn every_egui_key_with_a_position_maps() {
        let unmapped: Vec<Key> = Key::ALL
            .iter()
            .copied()
            .filter(|k| by_position(*k).is_none())
            .collect();
        // Only keys a PC keyboard does not send to a guest.
        for k in &unmapped {
            let name = k.name();
            assert!(
                name.starts_with('F') && name.len() == 3 && name > "F12"
                    || name.starts_with("Browser")
                    || name.starts_with("Media")
                    || name.starts_with("Audio")
                    || name.starts_with("Launch")
                    || [
                        "Copy", "Cut", "Paste", "Fn", "Eject", "Help", "Power", "Sleep", "Clear"
                    ]
                    .contains(&name),
                "{name} has no position"
            );
        }
    }

    #[test]
    fn keys_are_held_released_and_shortcuts_are_not_sent() {
        let mut kb = Keyboard::default();
        let (out, s) = kb.key(KeyCode::ControlLeft, true);
        assert_eq!((out, s), (vec![down(KeyCode::ControlLeft)], None));
        kb.key(KeyCode::AltLeft, true);
        // Ctrl+Alt+Insert → Ctrl+Alt+Del, Insert itself not sent.
        assert_eq!(
            kb.key(KeyCode::Insert, true),
            (vec![], Some(Shortcut::CtrlAltDel))
        );
        assert_eq!(kb.key(KeyCode::Insert, false), (vec![], None));
        assert_eq!(
            kb.key(KeyCode::KeyF, true),
            (vec![], Some(Shortcut::Fullscreen))
        );
        // Releasing on focus loss lets go of Ctrl and Alt.
        let released = kb.release_all();
        assert_eq!(released.len(), 2);
        assert!(
            released
                .iter()
                .all(|i| matches!(i, Input::Key { down: false, .. }))
        );
        assert!(!kb.is_held(KeyCode::ControlLeft));

        // Shift changes the keysym (for keysym-mode servers), not the scancode.
        kb.key(KeyCode::ShiftLeft, true);
        let (out, _) = kb.key(KeyCode::KeyA, true);
        assert_eq!(
            out,
            [Input::Key {
                down: true,
                scancode: 0x1e,
                keysym: u32::from('A')
            }]
        );
        kb.release_all();

        // Right Ctrl alone releases the keyboard; with another key it does not.
        kb.key(KeyCode::ControlRight, true);
        let (out, s) = kb.key(KeyCode::ControlRight, false);
        assert_eq!(s, Some(Shortcut::Release));
        assert_eq!(out.len(), 1);
        kb.key(KeyCode::ControlRight, true);
        kb.key(KeyCode::KeyC, true);
        kb.key(KeyCode::KeyC, false);
        assert_eq!(kb.key(KeyCode::ControlRight, false).1, None);

        // Alt+Shift+U docks.
        kb.key(KeyCode::AltLeft, true);
        kb.key(KeyCode::ShiftLeft, true);
        assert_eq!(kb.key(KeyCode::KeyU, true).1, Some(Shortcut::Dock));
    }

    #[test]
    fn keysym_mode_leaves_characters_to_text_events() {
        let mut kb = Keyboard::default();
        assert!(!kb.send_in_keysym_mode(KeyCode::KeyA));
        assert!(kb.send_in_keysym_mode(KeyCode::Enter));
        kb.key(KeyCode::ControlLeft, true);
        assert!(kb.send_in_keysym_mode(KeyCode::KeyC));
        assert_eq!(char_keysym('a'), 0x61);
        assert_eq!(char_keysym('ç'), 0xe7);
        assert_eq!(char_keysym('€'), 0x0100_20ac);
    }

    /// A keyboard here and the guest behind it: what goes out, and what the
    /// guest holds down.
    struct Pair {
        kb: Keyboard,
        layout: GuestLayout,
        mac: bool,
        modifiers: Modifiers,
        down: std::collections::BTreeSet<u32>,
    }

    impl Pair {
        fn new(layout: GuestLayout) -> Self {
            Self {
                kb: Keyboard::default(),
                layout,
                mac: false,
                modifiers: Modifiers::NONE,
                down: Default::default(),
            }
        }

        /// The names of the keys sent, `+` pressed and `-` released; a key
        /// pressed and released at once has no sign.
        fn take(&mut self, inputs: Vec<Input>) -> String {
            let mut out: Vec<String> = Vec::new();
            for i in inputs {
                let Input::Key { down, scancode, .. } = i else {
                    panic!("{i:?}");
                };
                let code = KeyCode::ALL.iter().find(|k| k.scancode() == scancode);
                let name = code.unwrap().name();
                if down {
                    self.down.insert(scancode);
                    out.push(format!("+{name}"));
                } else {
                    assert!(self.down.remove(&scancode), "{name} was not down");
                    if out.last().is_some_and(|l| *l == format!("+{name}")) {
                        *out.last_mut().unwrap() = name.to_owned();
                    } else {
                        out.push(format!("-{name}"));
                    }
                }
            }
            out.join(" ")
        }

        fn event(
            &mut self,
            key: Key,
            at: Option<Key>,
            pressed: bool,
            text: Option<&str>,
        ) -> KeyResult {
            let local = LocalKey {
                key: Some((key, at)),
                pressed,
                modifiers: self.modifiers,
                text,
            };
            self.kb.key_for_layout(self.layout, local, self.mac)
        }

        /// Presses the key at `at`, which is `key` here and types `text`.
        fn press(&mut self, key: Key, at: Key, text: Option<&str>) -> String {
            let r = self.event(key, Some(at), true, text);
            assert_eq!((r.shortcut, r.cannot_type), (None, false));
            self.take(r.inputs)
        }

        fn release(&mut self, key: Key) -> String {
            let r = self.event(key, Some(key), false, None);
            self.take(r.inputs)
        }

        fn tap(&mut self, key: Key, at: Key, text: Option<&str>) -> String {
            let sent = self.press(key, at, text);
            assert_eq!(self.release(at), "", "released with the press");
            sent
        }

        /// Everything is up in the guest once it is up here.
        fn all_up(&self) {
            assert!(self.down.is_empty(), "{:?}", self.down);
            assert!(self.kb.waiting.is_empty());
        }
    }

    #[test]
    fn a_us_keyboard_types_its_characters_into_an_abnt2_guest() {
        let mut p = Pair::new(GuestLayout::Abnt2);
        // The rows of issue 30, then letters and Space.
        for (key, text, sent) in [
            (Key::Semicolon, ";", "Slash"),
            (Key::Slash, "/", "IntlRo"),
            (Key::OpenBracket, "[", "BracketRight"),
            (Key::CloseBracket, "]", "Backslash"),
            (Key::Quote, "'", "Backquote"),
            (Key::Backslash, "\\", "IntlBackslash"),
            (Key::A, "a", "KeyA"),
            (Key::Space, " ", "Space"),
            // Dead keys there, not here.
            (
                Key::Backtick,
                "`",
                "+ShiftLeft BracketLeft -ShiftLeft Space",
            ),
        ] {
            assert_eq!(p.tap(key, key, Some(text)), sent, "{text}");
        }
        // The key repeat types again, and nothing stays down.
        for _ in 0..3 {
            assert_eq!(p.press(Key::Slash, Key::Slash, Some("/")), "IntlRo");
        }
        assert_eq!(p.release(Key::Slash), "");
        // With Shift held, which goes by position.
        assert_eq!(p.press(Key::ShiftLeft, Key::ShiftLeft, None), "+ShiftLeft");
        for (key, at, text, sent) in [
            (Key::Questionmark, Key::Slash, "?", "IntlRo"),
            (Key::Num2, Key::Num2, "@", "Digit2"),
            // Dead there; each stroke puts Shift back as it is held.
            (
                Key::Num6,
                Key::Num6,
                "^",
                "Quote -ShiftLeft Space +ShiftLeft",
            ),
            (
                Key::Backtick,
                Key::Backtick,
                "~",
                "-ShiftLeft Quote ShiftLeft Space +ShiftLeft",
            ),
        ] {
            assert_eq!(p.tap(key, at, Some(text)), sent, "{text}");
        }
        assert_eq!(p.release(Key::ShiftLeft), "-ShiftLeft");
        p.all_up();
    }

    #[test]
    fn an_abnt2_keyboard_types_its_characters_into_a_us_guest() {
        let mut p = Pair::new(GuestLayout::Us);
        // `;` is on the key right of the period there; `ç` has no key.
        assert_eq!(p.tap(Key::Semicolon, Key::Slash, Some(";")), "Semicolon");
        let r = p.event(Key::Semicolon, Some(Key::Semicolon), true, Some("ç"));
        assert_eq!((r.inputs, r.cannot_type), (vec![], true));
        // The `/?` key comes without a position.
        let r = p.event(Key::Slash, None, true, Some("/"));
        assert_eq!(p.take(r.inputs), "Slash");
        // A dead key sends nothing; the character it makes comes later.
        assert_eq!(p.tap(Key::Quote, Key::Quote, None), "");
        assert_eq!(
            p.tap(Key::Space, Key::Space, Some("~")),
            "+ShiftLeft Backquote -ShiftLeft"
        );
        // An unfinished one types both.
        assert_eq!(p.tap(Key::X, Key::X, Some("'x")), "Quote KeyX");
        // Shift is let go of for a character that has none there.
        p.press(Key::ShiftLeft, Key::ShiftLeft, None);
        assert_eq!(
            p.tap(Key::Num8, Key::Num8, Some("=")),
            "-ShiftLeft Equal +ShiftLeft"
        );
        p.release(Key::ShiftLeft);
        p.all_up();
    }

    #[test]
    fn altgr_that_types_a_character_never_reaches_the_guest_as_alt() {
        let mut p = Pair::new(GuestLayout::Us);
        // ABNT2 here: AltGr+Q is `/`.
        assert_eq!(p.press(Key::AltRight, Key::AltRight, None), "");
        assert_eq!(p.tap(Key::Slash, Key::Q, Some("/")), "Slash");
        let r = p.event(Key::Num4, Some(Key::Num4), true, Some("£"));
        assert!(r.cannot_type && r.inputs.is_empty());
        assert_eq!(p.release(Key::AltRight), "");
        p.all_up();
        // Into ABNT2, `ª` takes the guest's own AltGr.
        p.layout = GuestLayout::Abnt2;
        assert_eq!(p.press(Key::AltRight, Key::AltRight, None), "");
        assert_eq!(
            p.tap(Key::CloseBracket, Key::CloseBracket, Some("ª")),
            "+AltRight BracketRight -AltRight"
        );
        assert_eq!(p.release(Key::AltRight), "");
        p.all_up();
        // Text with Ctrl held is Windows' AltGr: Ctrl is let go of.
        p.press(Key::ControlLeft, Key::ControlLeft, None);
        p.press(Key::AltRight, Key::AltRight, None);
        assert_eq!(
            p.tap(Key::Slash, Key::Q, Some("/")),
            "-ControlLeft IntlRo +ControlLeft"
        );
        p.release(Key::AltRight);
        p.release(Key::ControlLeft);
        p.all_up();
    }

    #[test]
    fn ctrl_and_alt_take_the_key_with_the_same_symbol() {
        let mut p = Pair::new(GuestLayout::Abnt2);
        p.modifiers = Modifiers::CTRL;
        assert_eq!(
            p.press(Key::ControlLeft, Key::ControlLeft, None),
            "+ControlLeft"
        );
        for (key, at, sent) in [
            (Key::C, Key::C, "KeyC"),
            // AZERTY's A is on the Q key.
            (Key::A, Key::Q, "KeyA"),
            // Ctrl+[ is Escape in a terminal, Ctrl+/ is undo.
            (Key::OpenBracket, Key::OpenBracket, "BracketRight"),
            (Key::Slash, Key::Slash, "IntlRo"),
            // ABNT2 has only a dead `: the position.
            (Key::Backtick, Key::Backtick, "Backquote"),
            (Key::ArrowLeft, Key::ArrowLeft, "+ArrowLeft"),
        ] {
            assert_eq!(p.press(key, at, None), sent, "{key:?}");
            p.release(at);
        }
        p.modifiers = Modifiers::CTRL | Modifiers::SHIFT;
        p.press(Key::ShiftLeft, Key::ShiftLeft, None);
        // Ctrl+Shift+C stays that.
        assert_eq!(p.tap(Key::C, Key::C, None), "KeyC");
        assert_eq!(p.tap(Key::Num2, Key::Num2, None), "Digit2");
        p.release(Key::ShiftLeft);
        p.release(Key::ControlLeft);
        p.all_up();

        // Alt: its text is not typed, and Alt is down for the key.
        p.modifiers = Modifiers::ALT;
        assert_eq!(p.press(Key::AltLeft, Key::AltLeft, None), "");
        assert_eq!(p.tap(Key::F, Key::F, Some("f")), "+AltLeft KeyF");
        assert_eq!(p.tap(Key::Slash, Key::Slash, Some("/")), "IntlRo");
        assert_eq!(p.release(Key::AltLeft), "-AltLeft");
        // Alt alone reaches the guest once it is released.
        assert_eq!(p.press(Key::AltLeft, Key::AltLeft, None), "");
        assert_eq!(p.release(Key::AltLeft), "AltLeft");
        // Alt+F4 and Alt with the mouse.
        p.press(Key::AltLeft, Key::AltLeft, None);
        assert_eq!(p.press(Key::F4, Key::F4, None), "+AltLeft +F4");
        assert_eq!(p.release(Key::F4), "-F4");
        assert_eq!(p.release(Key::AltLeft), "-AltLeft");
        p.press(Key::AltLeft, Key::AltLeft, None);
        let inputs = p.kb.send_waiting();
        assert_eq!(p.take(inputs), "+AltLeft");
        assert_eq!(p.release(Key::AltLeft), "-AltLeft");
        p.all_up();
    }

    #[test]
    fn option_on_a_mac_types_what_the_guest_has_and_is_alt_otherwise() {
        let mut p = Pair::new(GuestLayout::Abnt2);
        p.mac = true;
        p.modifiers = Modifiers::ALT;
        p.press(Key::AltLeft, Key::AltLeft, None);
        assert_eq!(p.tap(Key::C, Key::C, Some("ç")), "Semicolon");
        assert_eq!(p.release(Key::AltLeft), "");
        p.press(Key::AltLeft, Key::AltLeft, None);
        assert_eq!(p.tap(Key::F, Key::F, Some("ƒ")), "+AltLeft KeyF");
        // A character again, with Alt already down in the guest.
        assert_eq!(p.tap(Key::C, Key::C, Some("ç")), "-AltLeft Semicolon");
        assert_eq!(p.release(Key::AltLeft), "");
        p.all_up();
    }

    #[test]
    fn keys_that_type_nothing_go_by_position() {
        let mut p = Pair::new(GuestLayout::Abnt2);
        for key in [Key::Enter, Key::Tab, Key::Backspace, Key::F5, Key::Delete] {
            assert!(p.press(key, key, None).starts_with('+'), "{key:?}");
            assert!(p.release(key).starts_with('-'), "{key:?}");
        }
        // The number pad without Num Lock is not a digit.
        assert_eq!(p.press(Key::End, Key::Num1, None), "+End");
        let r = p.event(Key::End, Some(Key::Num1), false, None);
        assert_eq!(p.take(r.inputs), "-End");
        // Caps Lock is already in the characters.
        assert_eq!(p.tap(Key::CapsLock, Key::CapsLock, None), "");
        assert_eq!(
            p.tap(Key::A, Key::A, Some("A")),
            "+ShiftLeft KeyA -ShiftLeft"
        );
        // A character without a key event.
        let local = LocalKey {
            key: None,
            pressed: true,
            modifiers: Modifiers::NONE,
            text: Some("ã"),
        };
        let r = p.kb.key_for_layout(p.layout, local, false);
        assert_eq!(p.take(r.inputs), "Quote KeyA");
        p.all_up();
    }

    #[test]
    fn a_v_that_only_comes_up_was_ctrl_v() {
        let v = KeyCode::KeyV;
        let mut kb = Keyboard::default();
        kb.key(KeyCode::ControlLeft, true);
        assert_eq!(kb.v_released(v).len(), 2);
        // Seen going down, as a key or as a paste: nothing to make up for.
        for paste in [false, true] {
            kb.v_pressed(paste);
            assert_eq!(kb.v_released(v), []);
        }
        kb.key(KeyCode::ControlLeft, false);
        assert_eq!(kb.v_released(v).len(), 4, "with its own Ctrl");
        // Without Ctrl it was pressed somewhere else.
        kb.key(KeyCode::KeyA, true);
        assert_eq!(kb.v_released(v), []);
        // Shift+Insert pastes too, and says nothing about V.
        kb.v_pressed(true);
        kb.key(KeyCode::ControlLeft, true);
        assert_eq!(kb.v_released(v).len(), 2);
        // Focus lost in between.
        kb.key(KeyCode::ControlLeft, false);
        kb.release_all();
        assert_eq!(kb.v_released(v), []);
    }

    #[test]
    fn shortcuts_work_with_a_layout_and_nothing_stays_down() {
        let mut p = Pair::new(GuestLayout::Abnt2);
        p.press(Key::ControlLeft, Key::ControlLeft, None);
        p.press(Key::AltLeft, Key::AltLeft, None);
        p.modifiers = Modifiers::CTRL | Modifiers::ALT;
        for (key, shortcut) in [
            (Key::Insert, Shortcut::CtrlAltDel),
            (Key::F, Shortcut::Fullscreen),
        ] {
            let r = p.event(key, Some(key), true, None);
            assert_eq!((r.inputs, r.shortcut), (vec![], Some(shortcut)));
            assert_eq!(p.release(key), "");
        }
        assert_eq!(p.release(Key::AltLeft), "", "it was the shortcut's");
        p.release(Key::ControlLeft);
        p.all_up();
        // Alt+Shift+U comes with its text.
        p.modifiers = Modifiers::ALT | Modifiers::SHIFT;
        p.press(Key::ShiftLeft, Key::ShiftLeft, None);
        p.press(Key::AltLeft, Key::AltLeft, None);
        let r = p.event(Key::U, Some(Key::U), true, Some("U"));
        assert_eq!((r.inputs, r.shortcut), (vec![], Some(Shortcut::Dock)));
        // Focus lost with all of it held.
        let inputs = p.kb.release_all();
        assert_eq!(p.take(inputs), "-ShiftLeft");
        p.all_up();
        // Right Ctrl alone still releases the keyboard.
        p.modifiers = Modifiers::CTRL;
        p.press(Key::ControlRight, Key::ControlRight, None);
        let r = p.event(Key::ControlRight, Some(Key::ControlRight), false, None);
        assert_eq!(r.shortcut, Some(Shortcut::Release));
    }
}
