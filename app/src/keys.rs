//! Keys on the wire are Windows virtual-key codes; this maps the toolkit's
//! keys to them.
use egui::Key;

pub const VK_TAB: u16 = 0x09;
pub const VK_SHIFT: u16 = 0x10;
pub const VK_CONTROL: u16 = 0x11;
pub const VK_MENU: u16 = 0x12; // Alt
pub const VK_ESCAPE: u16 = 0x1B;
pub const VK_SNAPSHOT: u16 = 0x2C; // Print Screen
pub const VK_LWIN: u16 = 0x5B;
pub const VK_F4: u16 = 0x73;

/// Keys that produce a character when pressed on their own.
pub fn printable(key: Key) -> bool {
    use Key::*;
    let name = key.name();
    (name.len() == 1 && name.as_bytes()[0].is_ascii_alphanumeric())
        || matches!(
            key,
            Space
                | Colon
                | Comma
                | Backslash
                | Slash
                | Pipe
                | Questionmark
                | Exclamationmark
                | OpenBracket
                | CloseBracket
                | OpenCurlyBracket
                | CloseCurlyBracket
                | Backtick
                | Minus
                | Period
                | Plus
                | Equals
                | Semicolon
                | Quote
        )
}

pub fn vk(key: Key) -> Option<u16> {
    use Key::*;
    let name = key.name();
    if name.len() == 1 {
        let c = name.as_bytes()[0];
        if c.is_ascii_uppercase() || c.is_ascii_digit() {
            return Some(c as u16);
        }
    }
    Some(match key {
        ArrowLeft => 0x25,
        ArrowUp => 0x26,
        ArrowRight => 0x27,
        ArrowDown => 0x28,
        Escape => VK_ESCAPE,
        Tab => VK_TAB,
        Backspace => 0x08,
        Enter => 0x0D,
        Space => 0x20,
        Insert => 0x2D,
        Delete => 0x2E,
        Home => 0x24,
        End => 0x23,
        PageUp => 0x21,
        PageDown => 0x22,
        // The signs, by the key they sit on in the US layout.
        Semicolon | Colon => 0xBA,
        Equals | Plus => 0xBB,
        Comma => 0xBC,
        Minus => 0xBD,
        Period => 0xBE,
        Slash | Questionmark => 0xBF,
        Backtick => 0xC0,
        OpenBracket | OpenCurlyBracket => 0xDB,
        Backslash | Pipe => 0xDC,
        CloseBracket | CloseCurlyBracket => 0xDD,
        Quote => 0xDE,
        Exclamationmark => 0x31,
        F1 => 0x70,
        F2 => 0x71,
        F3 => 0x72,
        F4 => 0x73,
        F5 => 0x74,
        F6 => 0x75,
        F7 => 0x76,
        F8 => 0x77,
        F9 => 0x78,
        F10 => 0x79,
        F11 => 0x7A,
        F12 => 0x7B,
        F13 => 0x7C,
        F14 => 0x7D,
        F15 => 0x7E,
        F16 => 0x7F,
        F17 => 0x80,
        F18 => 0x81,
        F19 => 0x82,
        F20 => 0x83,
        F21 => 0x84,
        F22 => 0x85,
        F23 => 0x86,
        F24 => 0x87,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_digits_and_the_usual_keys_have_codes() {
        assert_eq!(vk(Key::A), Some(0x41));
        assert_eq!(vk(Key::Z), Some(0x5A));
        assert_eq!(vk(Key::Num0), Some(0x30));
        assert_eq!(vk(Key::Num9), Some(0x39));
        assert_eq!(vk(Key::Enter), Some(0x0D));
        assert_eq!(vk(Key::F5), Some(0x74));
        assert_eq!(vk(Key::F12), Some(0x7B));
        assert!(printable(Key::A) && printable(Key::Num5) && printable(Key::Space) && printable(Key::Comma));
        assert!(!printable(Key::Enter) && !printable(Key::F1) && !printable(Key::ArrowLeft) && !printable(Key::Tab));
        // Every key that prints something must also have a code, or shortcuts with it would be lost.
        for key in Key::ALL {
            if printable(*key) {
                assert!(vk(*key).is_some(), "{key:?}");
            }
        }
    }
}
