//! Windows virtual keys, and modifiers that stay down for the next key.

pub const BACKSPACE: u16 = 0x08;
pub const SHIFT: usize = 2;
/// Left Ctrl, Alt, Shift and Windows, in the order of the buttons.
pub const MODIFIERS: [u16; 4] = [0xA2, 0xA4, 0xA0, 0x5B];

/// With Shift. "ß" stays as it is, because it would become two characters.
pub fn upper(c: char) -> char {
    let mut all = c.to_uppercase();
    match (all.next(), all.next()) {
        (Some(one), None) => one,
        _ => c,
    }
}

/// Characters that are always sent as keys.
pub fn control(c: char) -> Option<u16> {
    match c {
        '\n' | '\r' => Some(0x0D),
        '\t' => Some(0x09),
        _ => None,
    }
}

/// The key for a character in a shortcut such as Ctrl+C. Punctuation follows the US layout.
pub fn shortcut(c: char) -> Option<u16> {
    Some(match c {
        '0'..='9' | 'A'..='Z' | ' ' => c as u16,
        'a'..='z' => c.to_ascii_uppercase() as u16,
        ';' => 0xBA,
        '=' | '+' => 0xBB,
        ',' => 0xBC,
        '-' => 0xBD,
        '.' => 0xBE,
        '/' => 0xBF,
        '`' => 0xC0,
        '[' => 0xDB,
        '\\' => 0xDC,
        ']' => 0xDD,
        '\'' => 0xDE,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Level {
    #[default]
    Off = 0,
    Once = 1,
    Locked = 2,
}

/// One tap holds a modifier for the next key or click, a double tap locks it, another tap lets go.
/// The key is really held down on the PC meanwhile, so Alt+Tab and Ctrl+click work too.
#[derive(Clone, Copy, Default)]
pub struct Modifiers {
    pub levels: [Level; 4],
    tapped: [f64; 4],
}

impl Modifiers {
    const DOUBLE_TAP: f64 = 0.4;

    /// Letters must then go as keys, not as text.
    pub fn make_shortcuts(&self) -> bool {
        self.levels.iter().enumerate().any(|(i, l)| i != SHIFT && *l != Level::Off)
    }

    pub fn any(&self) -> bool {
        self.levels != [Level::Off; 4]
    }

    /// Some(true) to press the key on the PC, Some(false) to let go of it.
    pub fn tap(&mut self, i: usize, at: f64) -> Option<bool> {
        let quick = at - self.tapped[i] < Self::DOUBLE_TAP;
        self.tapped[i] = at;
        let (level, change) = match self.levels[i] {
            Level::Off => (Level::Once, Some(true)),
            Level::Once if quick => (Level::Locked, None),
            _ => (Level::Off, Some(false)),
        };
        self.levels[i] = level;
        change
    }

    /// Call after a key or click. Returns the keys to let go of.
    pub fn consume(&mut self) -> [Option<u16>; 4] {
        std::array::from_fn(|i| {
            let done = self.levels[i] == Level::Once;
            if done {
                self.levels[i] = Level::Off;
            }
            done.then_some(MODIFIERS[i])
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characters_and_their_keys() {
        assert_eq!(control('\n'), Some(0x0D));
        assert_eq!(control('\t'), Some(0x09));
        assert_eq!(control('a'), None);
        assert_eq!((shortcut('c'), shortcut('C'), shortcut('5')), (Some(0x43), Some(0x43), Some(0x35)));
        assert_eq!((shortcut('é'), shortcut('か'), shortcut('😀')), (None, None, None));
        assert_eq!((upper('a'), upper('é'), upper('ß'), upper('1'), upper('か')), ('A', 'É', 'ß', '1', 'か'));
    }

    #[test]
    fn modifier_holds_for_one_key_and_locks_on_double_tap() {
        let (ctrl, alt) = (0, 1);
        let mut m = Modifiers::default();
        assert_eq!(m.tap(ctrl, 1.0), Some(true));
        assert!(m.make_shortcuts());
        assert_eq!(m.consume(), [Some(0xA2), None, None, None]);
        assert!(!m.any());

        assert_eq!(m.tap(alt, 10.0), Some(true));
        assert_eq!(m.tap(alt, 10.2), None);
        assert_eq!(m.levels[alt], Level::Locked);
        assert_eq!(m.consume(), [None; 4], "a locked modifier stays");
        assert_eq!(m.tap(alt, 11.0), Some(false));

        assert_eq!(m.tap(SHIFT, 20.0), Some(true));
        assert!(!m.make_shortcuts(), "Shift alone still types text");
        assert_eq!(m.tap(SHIFT, 21.0), Some(false));
    }
}
