//! "Paste as Keystrokes" of the Console tab: the local clipboard's text
//! typed into the guest key by key, for guests that take no clipboard (a
//! text console, a login prompt, a boot loader).
//!
//! The text is the user's, often a password: it is never logged, and no
//! message shows it. The only parts of it on screen are the characters the
//! guest's layout cannot type, in the question before typing.

use std::time::{Duration, Instant};

use xen_vnc::{GuestLayout, Input, KeyCode};

use crate::console_keys::{char_keysym, stroke_inputs};

/// The time each key press or release is given. Guests drop keys that come
/// faster than they are read: an emulated USB keyboard is read every 10 ms
/// and keeps 16 events.
const PER_EVENT: Duration = Duration::from_millis(10);

/// The time after Enter: the command it starts may change the terminal's
/// mode, which can drop what was typed ahead.
const AFTER_ENTER: Duration = Duration::from_millis(100);

/// How late typing may be and still catch up; after a longer stall it goes
/// on from where it is, at its usual pace.
const MAX_LATE: Duration = Duration::from_millis(50);

/// How the guest takes characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Scancodes, for a guest with this layout.
    Layout(GuestLayout),
    /// Keysyms: the character itself (the text consoles of servers and PV
    /// guests).
    Keysyms,
}

impl Target {
    /// The inputs that type `c`, every key up again at the end; `None`
    /// when it cannot be typed. Of the control characters only `\n`
    /// (Enter) and `\t` can.
    fn inputs(self, c: char) -> Option<Vec<Input>> {
        match self {
            Self::Layout(layout) => {
                let strokes = layout.strokes(c)?;
                Some(strokes.into_iter().flat_map(stroke_inputs).collect())
            }
            Self::Keysyms => {
                let keysym = match c {
                    '\n' => KeyCode::Enter.keysym(false),
                    '\t' => KeyCode::Tab.keysym(false),
                    c if c.is_control() => return None,
                    c => char_keysym(c),
                };
                let key = |down| Input::Key {
                    down,
                    scancode: 0,
                    keysym,
                };
                Some(vec![key(true), key(false)])
            }
        }
    }
}

/// How long the guest is given for `inputs`, which typed `c`.
fn pace(c: char, inputs: &[Input]) -> Duration {
    let keys = PER_EVENT * u32::try_from(inputs.len()).unwrap_or(u32::MAX);
    if c == '\n' { keys + AFTER_ENTER } else { keys }
}

/// The clipboard's text with one `\n` per line end.
pub fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// What typing a text into a guest comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub target: Target,
    /// The characters that can be typed.
    chars: Vec<char>,
    /// Those that cannot, once each, in the text's order.
    pub missing: Vec<char>,
    pub line_ends: usize,
    pub duration: Duration,
}

impl Plan {
    /// `text`: normalized.
    pub fn new(text: &str, target: Target) -> Self {
        let mut plan = Self {
            target,
            chars: Vec::new(),
            missing: Vec::new(),
            line_ends: 0,
            duration: Duration::ZERO,
        };
        for c in text.chars() {
            match target.inputs(c) {
                Some(inputs) => {
                    plan.duration += pace(c, &inputs);
                    plan.line_ends += usize::from(c == '\n');
                    plan.chars.push(c);
                }
                None if plan.missing.contains(&c) => {}
                None => plan.missing.push(c),
            }
        }
        plan
    }

    /// How many characters are typed.
    pub fn len(&self) -> usize {
        self.chars.len()
    }

    /// Whether the user is asked first: a line end runs a command, and a
    /// character left out changes what is typed.
    pub fn needs_question(&self) -> bool {
        self.line_ends > 0 || !self.missing.is_empty()
    }
}

/// A character in the question, for the user to recognize: itself, unless
/// it does not show, and its code.
pub fn describe(c: char) -> String {
    let code = format!("U+{:04X}", u32::from(c));
    let combining = ('\u{300}'..='\u{36f}').contains(&c);
    if c.is_control() || c.is_whitespace() || combining {
        code
    } else {
        format!("{c} ({code})")
    }
}

/// A text being typed.
pub struct Typing {
    target: Target,
    chars: std::vec::IntoIter<char>,
    total: usize,
    next: Instant,
}

impl Typing {
    pub fn new(plan: Plan, now: Instant) -> Self {
        Self {
            target: plan.target,
            total: plan.chars.len(),
            chars: plan.chars.into_iter(),
            next: now,
        }
    }

    /// The inputs due by `now`. Each character's come whole, so stopping
    /// between two calls leaves no key down in the guest.
    pub fn due(&mut self, now: Instant) -> Vec<Input> {
        if now > self.next + MAX_LATE {
            self.next = now;
        }
        let mut out = Vec::new();
        while self.next <= now
            && let Some(c) = self.chars.next()
        {
            let inputs = self.target.inputs(c).unwrap_or_default();
            self.next += pace(c, &inputs);
            out.extend(inputs);
        }
        out
    }

    pub fn is_done(&self) -> bool {
        self.chars.len() == 0
    }

    pub fn total(&self) -> usize {
        self.total
    }

    pub fn typed(&self) -> usize {
        self.total - self.chars.len()
    }

    /// How long until the next character.
    pub fn wait(&self, now: Instant) -> Duration {
        self.next.saturating_duration_since(now)
    }
}

/// The guest layout that is the same as this computer's, where the
/// computer says which it uses: on macOS, by the input source's name. The
/// toolkits do not tell on the other systems.
pub fn local_layout() -> Option<GuestLayout> {
    #[cfg(target_os = "macos")]
    let source = crate::macos::keyboard_layout();
    #[cfg(not(target_os = "macos"))]
    let source: Option<String> = None;
    // The tests must not depend on the computer's layout.
    layout_of_input_source(source.filter(|_| !cfg!(test)).as_deref()?)
}

/// The guest layout with the same characters as a macOS keyboard layout.
/// Only the exact ones: "U.S. International" has dead keys US has not.
fn layout_of_input_source(id: &str) -> Option<GuestLayout> {
    match id.strip_prefix("com.apple.keylayout.")? {
        "US" | "ABC" => Some(GuestLayout::Us),
        "Brazilian-ABNT2" => Some(GuestLayout::Abnt2),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const US: Target = Target::Layout(GuestLayout::Us);
    const ABNT2: Target = Target::Layout(GuestLayout::Abnt2);

    /// Runs `typing` to its end; what was sent and the time it took.
    fn run(mut typing: Typing, start: Instant) -> (Vec<Input>, Duration) {
        let mut now = start;
        let mut out = Vec::new();
        while !typing.is_done() {
            out.extend(typing.due(now));
            now += typing.wait(now);
        }
        (out, now - start)
    }

    fn nothing_down(inputs: &[Input]) {
        let mut down = std::collections::BTreeSet::new();
        for i in inputs {
            let Input::Key {
                down: d,
                scancode,
                keysym,
            } = i
            else {
                panic!("{i:?}");
            };
            if *d {
                assert!(down.insert((*scancode, *keysym)));
            } else {
                assert!(down.remove(&(*scancode, *keysym)));
            }
        }
        assert!(down.is_empty(), "{down:?}");
    }

    #[test]
    fn line_ends_become_one_enter_each() {
        assert_eq!(normalize("a\r\nb\nc\rd\r\n"), "a\nb\nc\nd\n");
        let plan = Plan::new(&normalize("a\r\nb"), US);
        assert_eq!((plan.len(), plan.line_ends), (3, 1));
        assert!(plan.needs_question());
        assert!(!Plan::new("one line\tonly", US).needs_question());
    }

    #[test]
    fn control_characters_are_never_sent() {
        let controls: String = (0..0x20u8)
            .chain([0x7f])
            .map(char::from)
            .chain(['\u{85}', '\u{9b}'])
            .collect();
        for target in [US, ABNT2, Target::Keysyms] {
            let plan = Plan::new(&normalize(&controls), target);
            assert_eq!(plan.chars, ['\t', '\n', '\n'], "{target:?}");
            assert_eq!(plan.missing.len(), controls.chars().count() - 3);
        }
    }

    #[test]
    fn what_cannot_be_typed_is_listed_once() {
        let plan = Plan::new("não €5 €6", US);
        assert_eq!(plan.missing, ['ã', '€']);
        assert_eq!(plan.chars.iter().collect::<String>(), "no 5 6");
        assert!(plan.needs_question());
        assert_eq!(Plan::new("não €5", ABNT2).missing, ['€']);
        assert!(Plan::new("não €5", Target::Keysyms).missing.is_empty());
        assert_eq!(describe('€'), "€ (U+20AC)");
        assert_eq!(describe('\u{1b}'), "U+001B");
        assert_eq!(describe('\u{a0}'), "U+00A0");
        assert_eq!(describe('\u{301}'), "U+0301");
    }

    #[test]
    fn typing_keeps_its_pace_and_leaves_nothing_down() {
        let start = Instant::now();
        let text = "sudo Ls | \u{e7}\u{e3} ~\n";
        for target in [ABNT2, Target::Keysyms] {
            let plan = Plan::new(text, target);
            let duration = plan.duration;
            let (inputs, took) = run(Typing::new(plan, start), start);
            nothing_down(&inputs);
            assert_eq!(took, duration);
            assert!(took >= PER_EVENT * u32::try_from(inputs.len()).unwrap());
        }
        // After a stall it does not hurry to make up for it.
        let mut typing = Typing::new(Plan::new(&"a".repeat(100), US), start);
        assert_eq!(typing.due(start).len(), 2);
        let late = typing.due(start + Duration::from_secs(5));
        assert_eq!(late.len(), 2);
        assert_eq!((typing.typed(), typing.total()), (2, 100));
        // Stopped anywhere, no key is down.
        let mut typing = Typing::new(Plan::new("\u{c3}|\u{aa}", ABNT2), start);
        let mut now = start;
        while !typing.is_done() {
            nothing_down(&typing.due(now));
            now += PER_EVENT;
        }
    }

    #[test]
    fn only_the_same_layouts_are_recognized() {
        let of = |name: &str| layout_of_input_source(&format!("com.apple.keylayout.{name}"));
        assert_eq!(of("US"), Some(GuestLayout::Us));
        assert_eq!(of("ABC"), Some(GuestLayout::Us));
        assert_eq!(of("Brazilian-ABNT2"), Some(GuestLayout::Abnt2));
        for other in ["Brazilian-Pro", "USInternational-PC", "German", ""] {
            assert_eq!(of(other), None, "{other}");
        }
        assert_eq!(layout_of_input_source("com.apple.inputmethod.SCIM"), None);
    }
}
