//! Guest keyboard layouts: which keys type a character in the guest.
//!
//! The client sends scancodes and the guest's layout decides the character
//! (see [`crate::keymap`]). That is right when both sides use the same
//! layout. When they do not, or when there is no keyboard at all (text
//! typed from the clipboard), a [`GuestLayout`] says which keys to press.
//!
//! Only what every guest does alike is here: a character is left out when
//! Linux's text console, X11 and Windows disagree about its keys.

use crate::KeyCode;

/// A keyboard layout a guest may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GuestLayout {
    Us,
    /// Portuguese (Brazil), ABNT2.
    Abnt2,
}

/// One key to press and release, with the modifiers it needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stroke {
    pub key: KeyCode,
    pub shift: bool,
    pub altgr: bool,
}

/// The ABNT2 keys that differ from the US ones: what each types alone, with
/// Shift and with AltGr. A combining accent stands for a dead key. The
/// second places of `/`, `?` and `°` (AltGr with Q, W and E) are left out.
const ABNT2: &[(KeyCode, &str)] = &[
    (KeyCode::Backquote, "'\""),
    (KeyCode::Digit1, "1!¹"),
    (KeyCode::Digit2, "2@²"),
    (KeyCode::Digit3, "3#³"),
    (KeyCode::Digit4, "4$£"),
    (KeyCode::Digit5, "5%¢"),
    (KeyCode::Digit6, "6\u{308}¬"),
    (KeyCode::Equal, "=+§"),
    (KeyCode::BracketLeft, "\u{301}\u{300}"),
    (KeyCode::BracketRight, "[{ª"),
    (KeyCode::Semicolon, "çÇ"),
    (KeyCode::Quote, "\u{303}\u{302}"),
    (KeyCode::Backslash, "]}º"),
    (KeyCode::IntlBackslash, "\\|"),
    (KeyCode::Slash, ";:"),
    (KeyCode::IntlRo, "/?°"),
];

/// What a dead key makes of the next one: the accent, then pairs of the key
/// typed after it and the result (the Latin-1 letters, which every guest
/// composes). `´` and `¨` are not here: after a dead key, Space types them
/// on Windows but `'` and `"` on Linux.
const COMPOSED: &[(char, &str)] = &[
    ('\u{301}', "aáeéiíoóuúyýAÁEÉIÍOÓUÚYÝ"),
    ('\u{300}', " `aàeèiìoòuùAÀEÈIÌOÒUÙ"),
    ('\u{303}', " ~aãnñoõAÃNÑOÕ"),
    ('\u{302}', " ^aâeêiîoôuûAÂEÊIÎOÔUÛ"),
    ('\u{308}', "aäeëiïoöuüyÿAÄEËIÏOÖUÜ"),
];

impl GuestLayout {
    /// Every layout.
    pub const ALL: &'static [Self] = &[Self::Us, Self::Abnt2];

    /// Its name in the settings (kbd's name of the layout).
    pub fn tag(self) -> &'static str {
        match self {
            Self::Us => "us",
            Self::Abnt2 => "br-abnt2",
        }
    }

    /// The layout of a [`GuestLayout::tag`]; none for one this version does
    /// not know.
    pub fn from_tag(tag: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|l| l.tag() == tag)
    }

    /// The key whose cap shows `symbol` (a character or, as a combining
    /// accent, a dead key).
    fn key(self, symbol: char) -> Option<Stroke> {
        let own: &[(KeyCode, &str)] = match self {
            Self::Us => &[],
            Self::Abnt2 => ABNT2,
        };
        let found = own.iter().find_map(|&(key, symbols)| {
            let level = symbols.chars().position(|s| s == symbol)?;
            Some(Stroke {
                key,
                shift: level == 1,
                altgr: level == 2,
            })
        });
        found.or_else(|| {
            let (key, shift) = KeyCode::for_us_char(symbol)?;
            // A key the layout changes no longer types the US character.
            (!own.iter().any(|(k, _)| *k == key)).then_some(Stroke {
                key,
                shift,
                altgr: false,
            })
        })
    }

    /// The one key that types `c` by itself: none when `c` takes a dead key
    /// or the layout does not have it.
    pub fn stroke(self, c: char) -> Option<Stroke> {
        let accent = COMPOSED.iter().any(|(accent, _)| *accent == c);
        (!accent).then(|| self.key(c)).flatten()
    }

    /// The keys that type `c`, a dead key first where it takes one. `\n` is
    /// Enter and `\t` Tab. `None` when the layout cannot type it.
    pub fn strokes(self, c: char) -> Option<Vec<Stroke>> {
        if let Some(stroke) = self.stroke(c) {
            return Some(vec![stroke]);
        }
        COMPOSED.iter().find_map(|&(accent, pairs)| {
            let pairs: Vec<char> = pairs.chars().collect();
            let base = pairs.chunks(2).find(|pair| pair[1] == c)?[0];
            Some(vec![self.key(accent)?, self.stroke(base)?])
        })
    }
}
