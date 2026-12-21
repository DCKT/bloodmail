use std::fmt;
use std::str::FromStr;

use crate::error::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Code {
    Char(char),
    Enter,
    Esc,
    Tab,
    Space,
    Backspace,
    Delete,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    // 1..=12
    F(u8),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub cmd: bool,
}

impl Mods {
    pub const NONE: Mods = Mods {
        ctrl: false,
        shift: false,
        alt: false,
        cmd: false,
    };

    pub fn is_none(self) -> bool {
        self == Mods::NONE
    }
}

// Fields are private so every Key is in canonical form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key {
    code: Code,
    mods: Mods,
}

impl Key {
    // Canonical form, so "G", "<S-g>" and a Shift+g event are one key, and "<C-D>" is "<C-d>":
    // without ctrl/alt/cmd a shift folds into the letter's case; with one of them the letter is
    // lowercased (Caps Lock must not change a chord) and shift is kept only if it was explicit.
    // Shift on a non-letter char is dropped: the layout already produced the shifted char.
    pub fn new(code: Code, mut mods: Mods) -> Key {
        let mut code = code;
        if code == Code::Char(' ') {
            code = Code::Space;
        }
        if let Code::Char(c) = code {
            if c.is_alphabetic() {
                if mods.ctrl || mods.alt || mods.cmd {
                    code = Code::Char(c.to_lowercase().next().unwrap_or(c));
                } else {
                    if mods.shift {
                        code = Code::Char(c.to_uppercase().next().unwrap_or(c));
                    }
                    mods.shift = false;
                }
            } else {
                mods.shift = false;
            }
        }
        Key { code, mods }
    }

    // None for a function key outside F1-F12 (F13-F24 are left to the OS and never bindable).
    pub fn try_new(code: Code, mods: Mods) -> Option<Key> {
        if let Code::F(n) = code
            && !(1..=12).contains(&n)
        {
            return None;
        }
        Some(Key::new(code, mods))
    }

    pub fn plain(code: Code) -> Key {
        Key::new(code, Mods::NONE)
    }

    pub fn char(c: char) -> Key {
        Key::plain(Code::Char(c))
    }

    pub fn ctrl(c: char) -> Key {
        Key::new(
            Code::Char(c),
            Mods {
                ctrl: true,
                ..Mods::NONE
            },
        )
    }

    pub fn cmd(c: char) -> Key {
        Key::new(
            Code::Char(c),
            Mods {
                cmd: true,
                ..Mods::NONE
            },
        )
    }

    pub fn code(&self) -> Code {
        self.code
    }

    pub fn mods(&self) -> Mods {
        self.mods
    }

    // Esc, or its terminal spelling Ctrl-[.
    pub fn is_esc(&self) -> bool {
        (self.code == Code::Esc && self.mods.is_none()) || *self == Key::ctrl('[')
    }
}

fn notation(input: &str, reason: impl Into<String>) -> Error {
    Error::Notation {
        input: input.to_string(),
        reason: reason.into(),
    }
}

fn parse_inner(inner: &str) -> Result<Key, String> {
    let mut mods = Mods::NONE;
    let mut rest = inner;
    while rest.len() > 2 && rest.as_bytes()[1] == b'-' && rest.is_char_boundary(2) {
        match rest.as_bytes()[0].to_ascii_uppercase() {
            b'C' => mods.ctrl = true,
            b'S' => mods.shift = true,
            b'A' | b'M' => mods.alt = true,
            b'D' => mods.cmd = true,
            _ => break,
        }
        rest = &rest[2..];
    }
    let lower = rest.to_ascii_lowercase();
    let code = match lower.as_str() {
        "cr" | "enter" | "return" => Code::Enter,
        "esc" | "escape" => Code::Esc,
        "tab" => Code::Tab,
        "space" => Code::Space,
        "bs" | "backspace" => Code::Backspace,
        "del" | "delete" => Code::Delete,
        "up" => Code::Up,
        "down" => Code::Down,
        "left" => Code::Left,
        "right" => Code::Right,
        "home" => Code::Home,
        "end" => Code::End,
        "pageup" => Code::PageUp,
        "pagedown" => Code::PageDown,
        "lt" => Code::Char('<'),
        "gt" => Code::Char('>'),
        _ => {
            let f = lower
                .strip_prefix('f')
                .and_then(|n| n.parse::<u8>().ok().map(|v| (n, v)))
                .filter(|(n, v)| (1..=12).contains(v) && *n == v.to_string())
                .map(|(_, v)| v);
            if let Some(n) = f {
                Code::F(n)
            } else {
                let mut it = rest.chars();
                match (it.next(), it.next()) {
                    (Some(c), None) => Code::Char(c),
                    _ => return Err(format!("unknown key name {rest:?}")),
                }
            }
        }
    };
    if let Code::Char(c) = code
        && mods.shift
        && !c.is_alphabetic()
    {
        return Err(format!(
            "S- only applies to letters; write the shifted character itself instead of <S-{c}>"
        ));
    }
    Ok(Key::new(code, mods))
}

impl FromStr for Key {
    type Err = Error;

    fn from_str(s: &str) -> Result<Key, Error> {
        let mut keys = parse_sequence(s)?;
        if keys.len() != 1 {
            return Err(notation(s, "expected exactly one key"));
        }
        Ok(keys.remove(0))
    }
}

// Canonical sequence notation: keys written back to back, no separators ("gg", "<C-d>", "g<Space>").
// Whitespace between keys is ignored on input, so "g i" parses as "gi". Literal '<' and '>' are
// written <lt> and <gt> (a bare '>' is also accepted on input).
pub fn parse_sequence(s: &str) -> Result<Vec<Key>, Error> {
    let mut keys = Vec::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            continue;
        }
        if c != '<' {
            keys.push(Key::char(c));
            continue;
        }
        let mut inner = String::new();
        let mut closed = false;
        for n in chars.by_ref() {
            if n == '>' {
                closed = true;
                break;
            }
            inner.push(n);
        }
        if !closed {
            return Err(notation(
                s,
                "unterminated '<' (write a literal '<' as <lt>)",
            ));
        }
        if inner.is_empty() {
            return Err(notation(s, "empty <>"));
        }
        keys.push(parse_inner(&inner).map_err(|r| notation(s, r))?);
    }
    if keys.is_empty() {
        return Err(notation(s, "empty key sequence"));
    }
    Ok(keys)
}

pub fn format_sequence(keys: &[Key]) -> String {
    keys.iter().map(|k| k.to_string()).collect()
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let (Code::Char(c), true) = (self.code, self.mods.is_none())
            && c != '<'
            && c != '>'
        {
            return write!(f, "{c}");
        }
        f.write_str("<")?;
        if self.mods.ctrl {
            f.write_str("C-")?;
        }
        if self.mods.shift {
            f.write_str("S-")?;
        }
        if self.mods.alt {
            f.write_str("A-")?;
        }
        if self.mods.cmd {
            f.write_str("D-")?;
        }
        match self.code {
            Code::Char('<') => f.write_str("lt")?,
            Code::Char('>') => f.write_str("gt")?,
            Code::Char(c) => write!(f, "{c}")?,
            Code::Enter => f.write_str("CR")?,
            Code::Esc => f.write_str("Esc")?,
            Code::Tab => f.write_str("Tab")?,
            Code::Space => f.write_str("Space")?,
            Code::Backspace => f.write_str("BS")?,
            Code::Delete => f.write_str("Del")?,
            Code::Up => f.write_str("Up")?,
            Code::Down => f.write_str("Down")?,
            Code::Left => f.write_str("Left")?,
            Code::Right => f.write_str("Right")?,
            Code::Home => f.write_str("Home")?,
            Code::End => f.write_str("End")?,
            Code::PageUp => f.write_str("PageUp")?,
            Code::PageDown => f.write_str("PageDown")?,
            Code::F(n) => write!(f, "F{n}")?,
        }
        f.write_str(">")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seq(s: &str) -> Vec<Key> {
        parse_sequence(s).unwrap()
    }

    fn shift() -> Mods {
        Mods {
            shift: true,
            ..Mods::NONE
        }
    }

    #[test]
    fn plain_chars() {
        assert_eq!(seq("gg"), vec![Key::char('g'), Key::char('g')]);
        assert_eq!(seq("G"), vec![Key::char('G')]);
        assert_eq!(
            seq("#}!"),
            vec![Key::char('#'), Key::char('}'), Key::char('!')]
        );
    }

    #[test]
    fn named_and_modified() {
        assert_eq!(seq("<C-d>"), vec![Key::ctrl('d')]);
        assert_eq!(seq("<D-k>"), vec![Key::cmd('k')]);
        assert_eq!(seq("<CR>"), vec![Key::plain(Code::Enter)]);
        assert_eq!(seq("<Esc>"), vec![Key::plain(Code::Esc)]);
        assert_eq!(seq("<Tab>"), vec![Key::plain(Code::Tab)]);
        assert_eq!(seq("<Space>"), vec![Key::plain(Code::Space)]);
        assert_eq!(seq("<S-Space>"), vec![Key::new(Code::Space, shift())]);
        let cmd = Mods {
            cmd: true,
            ..Mods::NONE
        };
        assert_eq!(seq("<D-CR>"), vec![Key::new(Code::Enter, cmd)]);
        assert_eq!(seq("<lt>"), vec![Key::char('<')]);
        assert_eq!(seq("<gt>"), vec![Key::char('>')]);
    }

    #[test]
    fn extended_keys() {
        for (s, code) in [
            ("<Del>", Code::Delete),
            ("<Home>", Code::Home),
            ("<End>", Code::End),
            ("<PageUp>", Code::PageUp),
            ("<PageDown>", Code::PageDown),
            ("<F1>", Code::F(1)),
            ("<F12>", Code::F(12)),
        ] {
            assert_eq!(seq(s), vec![Key::plain(code)], "{s}");
        }
        assert_eq!(seq("<C-Del>").len(), 1);
        assert!(parse_sequence("<F13>").is_err());
        assert!(parse_sequence("<F0>").is_err());
        assert!(parse_sequence("<F01>").is_err());
        assert!(Key::try_new(Code::F(13), Mods::NONE).is_none());
        assert!(Key::try_new(Code::F(0), Mods::NONE).is_none());
        assert!(Key::try_new(Code::F(12), Mods::NONE).is_some());
        // A bare 'f' stays a char.
        assert_eq!(seq("<f>"), vec![Key::char('f')]);
    }

    #[test]
    fn whitespace_separator_is_accepted() {
        assert_eq!(seq("g i"), seq("gi"));
    }

    #[test]
    fn shift_and_case_normalization() {
        assert_eq!(seq("<S-g>"), seq("G"));
        assert_eq!(Key::new(Code::Char('g'), shift()), Key::char('G'));
        assert_eq!(
            Key::new(Code::Char(' '), Mods::NONE),
            Key::plain(Code::Space)
        );
        assert_eq!(seq("<C-D>"), seq("<C-d>"));
        assert_eq!(seq("<C-R>"), seq("<C-r>"));
        assert_ne!(seq("<C-S-d>"), seq("<C-d>"));
        // Caps Lock + ctrl+d arrives as an uppercase char with ctrl and no shift.
        let ctrl = Mods {
            ctrl: true,
            ..Mods::NONE
        };
        assert_eq!(Key::new(Code::Char('D'), ctrl), Key::ctrl('d'));
        // Real Ctrl+Shift+d keeps shift.
        let both = Mods {
            ctrl: true,
            shift: true,
            ..Mods::NONE
        };
        assert_eq!(Key::new(Code::Char('D'), both), seq("<C-S-d>")[0]);
        // Shift on a symbol from an event is dropped.
        assert_eq!(Key::new(Code::Char('!'), shift()), Key::char('!'));
    }

    #[test]
    fn shift_on_non_letter_is_rejected_in_notation() {
        for bad in ["<S-1>", "<S-]>", "<C-S-]>"] {
            let e = parse_sequence(bad).unwrap_err();
            assert!(
                e.to_string().contains("only applies to letters"),
                "{bad}: {e}"
            );
        }
        assert!(parse_sequence("<S-Tab>").is_ok());
    }

    #[test]
    fn display_round_trips() {
        for s in [
            "gg",
            "<C-d>",
            "<D-CR>",
            "<S-Space>",
            "<Esc>",
            "<lt>",
            "<gt>",
            "g<Space>",
            "<C-S-d>",
            "#",
            "<A-x>",
            "<Del>",
            "<Home>",
            "<End>",
            "<PageUp>",
            "<PageDown>",
            "<F5>",
            "<C-[>",
        ] {
            assert_eq!(format_sequence(&seq(s)), s, "{s}");
        }
    }

    #[test]
    fn errors_name_the_input() {
        for bad in ["<C-d", "<>", "<Foo>", "", "   ", "<C-Foo>"] {
            let e = parse_sequence(bad).unwrap_err();
            assert!(matches!(e, Error::Notation { .. }), "{bad}: {e}");
            assert!(e.to_string().contains(&format!("{bad:?}")), "{e}");
        }
        assert!("ab".parse::<Key>().is_err());
        assert_eq!("<C-r>".parse::<Key>().unwrap(), Key::ctrl('r'));
    }
}
