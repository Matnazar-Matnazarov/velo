//! What the keyboard means whatever its layout.

use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};

/// `key`, or for a letter that is not Latin the one an English layout has in
/// its place. Shortcuts are written on the keys of most keyboards, and nobody
/// changes the layout to use a player.
pub fn latin(key: Key, place: PhysicalKey, shift: bool) -> Key {
    let foreign = matches!(&key, Key::Character(c) if !c.is_ascii());
    let PhysicalKey::Code(code) = place else { return key };
    match at(code) {
        Some((plain, shifted)) if foreign => Key::Character(if shift { shifted } else { plain }.into()),
        _ => key,
    }
}

/// What an English layout has there, without and with Shift.
fn at(code: KeyCode) -> Option<(&'static str, &'static str)> {
    use KeyCode as K;
    Some(match code {
        K::KeyA => ("a", "A"),
        K::KeyB => ("b", "B"),
        K::KeyC => ("c", "C"),
        K::KeyD => ("d", "D"),
        K::KeyE => ("e", "E"),
        K::KeyF => ("f", "F"),
        K::KeyG => ("g", "G"),
        K::KeyH => ("h", "H"),
        K::KeyI => ("i", "I"),
        K::KeyJ => ("j", "J"),
        K::KeyK => ("k", "K"),
        K::KeyL => ("l", "L"),
        K::KeyM => ("m", "M"),
        K::KeyN => ("n", "N"),
        K::KeyO => ("o", "O"),
        K::KeyP => ("p", "P"),
        K::KeyQ => ("q", "Q"),
        K::KeyR => ("r", "R"),
        K::KeyS => ("s", "S"),
        K::KeyT => ("t", "T"),
        K::KeyU => ("u", "U"),
        K::KeyV => ("v", "V"),
        K::KeyW => ("w", "W"),
        K::KeyX => ("x", "X"),
        K::KeyY => ("y", "Y"),
        K::KeyZ => ("z", "Z"),
        K::Digit0 => ("0", ")"),
        K::Digit1 => ("1", "!"),
        K::Digit2 => ("2", "@"),
        K::Digit3 => ("3", "#"),
        K::Digit4 => ("4", "$"),
        K::Digit5 => ("5", "%"),
        K::Digit6 => ("6", "^"),
        K::Digit7 => ("7", "&"),
        K::Digit8 => ("8", "*"),
        K::Digit9 => ("9", "("),
        K::Comma => (",", "<"),
        K::Period => (".", ">"),
        K::Slash => ("/", "?"),
        K::BracketLeft => ("[", "{"),
        K::BracketRight => ("]", "}"),
        K::Backslash => ("\\", "|"),
        _ => return None,
    })
}

/// Whether a key does its work again and again while it is held. Those that
/// switch something would only make it flicker.
pub fn repeats(key: &Key) -> bool {
    match key {
        Key::Named(k) => {
            matches!(k, NamedKey::ArrowLeft | NamedKey::ArrowRight | NamedKey::ArrowUp | NamedKey::ArrowDown)
        }
        Key::Character(c) => c.len() == 1 && "jJlLgGhH,.<>[]{}+=-_".contains(c.as_str()),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(c: &str, code: KeyCode, shift: bool) -> String {
        match latin(Key::Character(c.into()), PhysicalKey::Code(code), shift) {
            Key::Character(c) => c.to_string(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn shortcuts_work_on_a_cyrillic_layout() {
        assert_eq!(typed("а", KeyCode::KeyF, false), "f");
        assert_eq!(typed("М", KeyCode::KeyV, true), "V");
        assert_eq!(typed("х", KeyCode::BracketLeft, false), "[");
        assert_eq!(typed("ю", KeyCode::Period, false), ".");
    }

    /// Latin layouts mean what they type, wherever the key is.
    #[test]
    fn latin_layouts_are_left_alone() {
        assert_eq!(typed("a", KeyCode::KeyQ, false), "a");
        assert_eq!(typed("?", KeyCode::Digit7, true), "?");
        let space = Key::Named(NamedKey::Space);
        assert_eq!(latin(space.clone(), PhysicalKey::Code(KeyCode::Space), false), space);
    }

    #[test]
    fn switches_do_not_flicker_when_held() {
        let c = |c: &str| Key::Character(c.into());
        assert!(repeats(&c("j")) && repeats(&c(".")) && repeats(&Key::Named(NamedKey::ArrowUp)));
        assert!(!repeats(&c("f")) && !repeats(&c("m")) && !repeats(&Key::Named(NamedKey::Space)) && !repeats(&c("")));
    }
}
