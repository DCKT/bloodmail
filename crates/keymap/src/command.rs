use crate::action::Action;
use crate::error::Error;
use crate::keymap::Preset;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    // Argument-less commands share their meaning with the key actions.
    Run(Action),
    Label(String),
    Move(String),
    Search(String),
    SetKeymap(Preset),
    Quit,
}

impl Command {
    // Completion candidates, in display order.
    pub fn names() -> &'static [&'static str] {
        &[
            "archive",
            "trash",
            "label",
            "move",
            "search",
            "set keymap=vim",
            "set keymap=gmail",
            "x",
            "wq",
            "w",
            "q",
            "q!",
            "help",
        ]
    }
}

fn bad(command: &str, reason: impl Into<String>) -> Error {
    Error::BadArgument {
        command: command.to_string(),
        reason: reason.into(),
    }
}

pub fn parse_command(input: &str) -> Result<Command, Error> {
    let input = input.trim();
    let input = input.strip_prefix(':').unwrap_or(input).trim();
    let (name, rest) = match input.split_once(char::is_whitespace) {
        Some((n, r)) => (n, r.trim()),
        None => (input, ""),
    };
    if name.is_empty() {
        return Err(Error::EmptyCommand);
    }
    let no_args = |c: Command| {
        if rest.is_empty() {
            Ok(c)
        } else {
            Err(bad(name, "takes no arguments"))
        }
    };
    let one_arg = |what: &str| {
        if rest.is_empty() {
            Err(bad(name, format!("missing {what}")))
        } else {
            Ok(rest.to_string())
        }
    };
    match name {
        "archive" => no_args(Command::Run(Action::Archive)),
        "trash" => no_args(Command::Run(Action::Trash)),
        "label" => one_arg("label name").map(Command::Label),
        "move" => one_arg("destination").map(Command::Move),
        "search" => one_arg("query").map(Command::Search),
        "x" | "wq" => no_args(Command::Run(Action::Send)),
        "w" => no_args(Command::Run(Action::SaveDraft)),
        "q" => no_args(Command::Quit),
        "q!" => no_args(Command::Run(Action::Discard)),
        "help" => no_args(Command::Run(Action::Help)),
        "set" => {
            let (key, value) = rest
                .split_once('=')
                .map(|(k, v)| (k.trim(), v.trim()))
                .ok_or_else(|| bad(name, "expected key=value, e.g. set keymap=vim"))?;
            match key {
                "keymap" => value
                    .parse::<Preset>()
                    .map(Command::SetKeymap)
                    .map_err(|_| {
                        bad(
                            name,
                            format!("unknown keymap {value:?} (expected vim or gmail)"),
                        )
                    }),
                _ => Err(bad(name, format!("unknown setting {key:?}"))),
            }
        }
        _ => Err(Error::UnknownCommand(name.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_commands() {
        assert_eq!(
            parse_command("archive").unwrap(),
            Command::Run(Action::Archive)
        );
        assert_eq!(
            parse_command(":trash").unwrap(),
            Command::Run(Action::Trash)
        );
        assert_eq!(parse_command("  x ").unwrap(), Command::Run(Action::Send));
        assert_eq!(parse_command("wq").unwrap(), Command::Run(Action::Send));
        assert_eq!(parse_command("w").unwrap(), Command::Run(Action::SaveDraft));
        assert_eq!(parse_command("q").unwrap(), Command::Quit);
        assert_eq!(parse_command("q!").unwrap(), Command::Run(Action::Discard));
        assert_eq!(parse_command("help").unwrap(), Command::Run(Action::Help));
    }

    #[test]
    fn commands_with_arguments() {
        assert_eq!(
            parse_command("label Work Stuff").unwrap(),
            Command::Label("Work Stuff".into())
        );
        assert_eq!(
            parse_command("move Archive").unwrap(),
            Command::Move("Archive".into())
        );
        assert_eq!(
            parse_command("search from:bob  has:attachment").unwrap(),
            Command::Search("from:bob  has:attachment".into())
        );
        assert_eq!(
            parse_command("set keymap=gmail").unwrap(),
            Command::SetKeymap(Preset::Gmail)
        );
        assert_eq!(
            parse_command("set keymap = vim").unwrap(),
            Command::SetKeymap(Preset::Vim)
        );
    }

    #[test]
    fn errors() {
        assert_eq!(parse_command("").unwrap_err(), Error::EmptyCommand);
        assert_eq!(parse_command(":").unwrap_err(), Error::EmptyCommand);
        assert_eq!(
            parse_command("frobnicate").unwrap_err(),
            Error::UnknownCommand("frobnicate".into())
        );
        for bad in [
            "label",
            "move  ",
            "search",
            "archive now",
            "q! please",
            "set",
            "set keymap=emacs",
            "set foo=1",
            "set keymap",
        ] {
            assert!(
                matches!(parse_command(bad), Err(Error::BadArgument { .. })),
                "{bad}"
            );
        }
    }

    #[test]
    fn every_name_parses_or_needs_args() {
        for n in Command::names() {
            match parse_command(n) {
                Ok(_) => {}
                Err(Error::BadArgument { .. }) if ["label", "move", "search"].contains(n) => {}
                Err(e) => panic!("{n}: {e}"),
            }
        }
    }
}
