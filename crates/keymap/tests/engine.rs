mod common;

use common::*;
use keymap::{
    Action::*, Code, Context::*, Engine, Error, Key, Keymap, Mode::*, Mods, Outcome, Preset,
    UserConfig,
};

fn vim() -> Rig {
    Rig::new(Engine::new(Keymap::preset(Preset::Vim)))
}

fn gmail() -> Rig {
    Rig::new(Engine::new(Keymap::preset(Preset::Gmail)))
}

fn with(preset: Preset, toml: &str) -> Rig {
    Rig::new(Engine::new(
        Keymap::preset(preset).with_overrides(toml).unwrap(),
    ))
}

fn err(toml: &str) -> String {
    Keymap::preset(Preset::Vim)
        .with_overrides(toml)
        .unwrap_err()
        .to_string()
}

#[test]
fn counts() {
    let mut r = vim();
    assert_eq!(
        r.keys(Normal, List, "5j"),
        vec![Outcome::Pending, act_n(MoveDown, 5)]
    );
    assert_eq!(r.last(Normal, List, "12k"), act_n(MoveUp, 12));
    assert_eq!(
        r.keys(Normal, List, "3dd"),
        vec![Outcome::Pending, Outcome::Pending, act_n(Trash, 3)]
    );
    assert_eq!(r.last(Normal, List, "j"), act(MoveDown));
    assert_eq!(r.last(Normal, List, "0"), Outcome::Unbound);
    assert_eq!(r.last(Normal, List, "10j"), act_n(MoveDown, 10));
    assert_eq!(
        r.last(Normal, List, "99999999999j"),
        act_n(MoveDown, 99_999)
    );
}

#[test]
fn breaker_cancels_everything_with_or_without_count() {
    let mut r = vim();
    assert_eq!(r.last(Normal, List, "gj"), Outcome::Cancelled);
    assert_eq!(r.last(Normal, List, "5gj"), Outcome::Cancelled);
    assert_eq!(r.engine.pending(), (&[][..], None));
    assert_eq!(r.last(Normal, List, "5Q"), Outcome::Cancelled);
    assert_eq!(r.last(Normal, List, "Q"), Outcome::Unbound);
    // Nothing leaked: j is a plain j with count 1.
    assert_eq!(r.last(Normal, List, "j"), act(MoveDown));
    // The breaker is consumed, not restarted: after "dg" the second g does not start "gg".
    assert_eq!(
        r.keys(Normal, List, "dgg"),
        vec![Outcome::Pending, Outcome::Cancelled, Outcome::Pending]
    );
}

#[test]
fn esc_cancels_pending_and_count() {
    let mut r = vim();
    assert_eq!(r.last(Normal, Reader, "z<Esc>"), Outcome::Cancelled);
    assert_eq!(r.last(Normal, List, "5<Esc>"), Outcome::Cancelled);
    assert_eq!(r.last(Normal, Reader, "j"), act(ScrollDown));
}

#[test]
fn gmail_ignores_digits() {
    let mut r = gmail();
    for d in "0123456789".chars() {
        assert_eq!(r.last(Normal, List, &d.to_string()), Outcome::Unbound);
    }
    assert_eq!(r.last(Normal, List, "j"), act(MoveDown));
}

#[test]
fn timeout_discards_and_reports() {
    let mut r = vim();
    assert_eq!(r.last(Normal, List, "g"), Outcome::Pending);
    let start = r.now;
    assert_eq!(r.engine.deadline(), Some(start + 1000));
    assert_eq!(r.wait(999), None);
    assert_eq!(r.engine.pending().0.len(), 1);
    assert_eq!(r.wait(1), Some(Outcome::Cancelled));
    assert!(r.engine.pending().0.is_empty());
    assert_eq!(r.engine.deadline(), None);
    assert_eq!(r.wait(5000), None);
    assert_eq!(r.last(Normal, List, "i"), Outcome::Unbound);
}

#[test]
fn bare_count_never_expires() {
    let mut r = vim();
    assert_eq!(r.last(Normal, List, "5"), Outcome::Pending);
    assert_eq!(r.engine.deadline(), None);
    assert_eq!(r.wait(60_000), None);
    assert_eq!(r.last(Normal, List, "j"), act_n(MoveDown, 5));
}

#[test]
fn stale_prefix_is_dropped_even_without_tick() {
    let mut r = vim();
    r.last(Normal, List, "g");
    r.now += 5000;
    assert_eq!(r.last(Normal, List, "i"), Outcome::Unbound);
}

#[test]
fn custom_timeout_and_zero_rejected() {
    let mut r = with(Preset::Vim, "timeout_ms = 200");
    r.last(Normal, List, "g");
    assert_eq!(r.engine.deadline(), Some(r.now + 200));
    assert_eq!(r.wait(199), None);
    assert_eq!(r.wait(1), Some(Outcome::Cancelled));
    let e = err("timeout_ms = 0");
    assert!(e.contains("timeout_ms") && e.contains("positive"), "{e}");
}

#[test]
fn ambiguous_bindings_are_rejected() {
    let e = err("[normal.list]\ng = \"help\"\n");
    assert!(
        e.contains("normal.list") && e.contains("\"g\"") && e.contains("prefix"),
        "{e}"
    );
    // Across scopes: a global binding that prefixes a list binding.
    let e = err("[normal.global]\nd = \"help\"\n");
    assert!(e.contains("\"d\""), "{e}");
    // Only the new body motion conflicts here. Mail prefixes are out of scope.
    assert!(err("[normal.composer]\ng = \"help\"\n").contains("prefix"));
    Keymap::preset(Preset::Vim)
        .with_overrides("[normal.composer]\ngg = \"none\"\ng = \"help\"\n")
        .unwrap();
    // Removing the longer ones first makes it legal.
    Keymap::preset(Preset::Vim)
        .with_overrides("[normal.mail]\ngz = \"none\"\ngi = \"none\"\ngs = \"none\"\ngt = \"none\"\ngd = \"none\"\nga = \"none\"\ngl = \"none\"\ngg = \"none\"\ngx = \"none\"\n[normal.reader]\ngx = \"none\"\n[normal.list]\ng = \"help\"\n")
        .unwrap();
}

#[test]
fn passthrough_modes_reject_sequences() {
    for toml in [
        "[insert.composer]\njk = \"exit_mode\"\n",
        "[command.global]\ngg = \"exit_mode\"\n",
        "[hint.global]\nab = \"exit_mode\"\n",
    ] {
        let e = err(toml);
        assert!(e.contains("single keys"), "{toml}: {e}");
    }
    Keymap::preset(Preset::Vim)
        .with_overrides("[insert.composer]\n\"<C-j>\" = \"exit_mode\"\n")
        .unwrap();
}

#[test]
fn counts_reject_digit_bindings() {
    let e = err("[normal.list]\n\"5\" = \"top\"\n");
    assert!(e.contains("count") && e.contains("\"5\""), "{e}");
    let e = err("[normal.list]\n\"2x\" = \"top\"\n");
    assert!(e.contains("count"), "{e}");
    // 0 is not a count starter; gmail has no counts so digits are fine there.
    Keymap::preset(Preset::Vim)
        .with_overrides("[normal.list]\n\"0\" = \"top\"\n")
        .unwrap();
    Keymap::preset(Preset::Gmail)
        .with_overrides("[normal.list]\n\"5\" = \"top\"\n")
        .unwrap();
    // Enabling counts over an existing digit binding is also caught.
    let km = Keymap::preset(Preset::Gmail)
        .with_overrides("[normal.list]\n\"5\" = \"top\"\n")
        .unwrap();
    assert!(km.with_overrides("counts = true").is_err());
}

#[test]
fn insert_passthrough() {
    let mut r = vim();
    for s in [
        "a", "j", "gg", "5", "dd", "<CR>", "<Tab>", "<Space>", "<C-d>", "<BS>", "Z",
    ] {
        for o in r.keys(Insert, Composer, s) {
            assert_eq!(o, Outcome::Unbound, "{s}");
        }
    }
    assert_eq!(r.last(Insert, Composer, "<Esc>"), act(ExitMode));
    assert_eq!(r.last(Insert, Composer, "<C-[>"), act(ExitMode));
    assert_eq!(r.last(Insert, Composer, "<D-CR>"), act(Send));
    assert_eq!(r.last(Insert, List, "<D-CR>"), Outcome::Unbound);
    assert!(r.engine.pending().0.is_empty());
}

#[test]
fn pending_does_not_leak_across_context_or_mode() {
    let mut r = vim();
    r.last(Normal, List, "g");
    assert_eq!(r.last(Normal, Reader, "x"), Outcome::Unbound);
    r.last(Normal, List, "g");
    assert_eq!(r.last(Insert, List, "i"), Outcome::Unbound);
    assert_eq!(r.last(Normal, List, "i"), Outcome::Unbound);
}

#[test]
fn key_events_normalize() {
    let mut r = vim();
    let shift = Mods {
        shift: true,
        ..Mods::NONE
    };
    assert_eq!(
        r.engine
            .feed(Normal, List, Key::new(Code::Char('g'), shift), 0),
        act(Bottom)
    );
    // Caps Lock + ctrl+d.
    let ctrl = Mods {
        ctrl: true,
        ..Mods::NONE
    };
    assert_eq!(
        r.engine
            .feed(Normal, List, Key::new(Code::Char('D'), ctrl), 1),
        act(HalfPageDown)
    );
}

#[test]
fn override_add_replace_remove() {
    let base = Keymap::preset(Preset::Vim);
    let km = base
        .with_overrides(
            "[normal.mail]\ne = \"archive\"\na = \"star\"\ndd = \"none\"\n[normal.list]\n\"<C-j>\" = \"move_down\"\n",
        )
        .unwrap();
    let mut r = Rig::new(Engine::new(km));
    assert_eq!(r.last(Normal, List, "e"), act(Archive));
    assert_eq!(r.last(Normal, List, "a"), act(Star));
    assert_eq!(r.last(Normal, List, "<C-j>"), act(MoveDown));
    assert_eq!(r.last(Normal, List, "d"), Outcome::Unbound);
    let mut orig = Rig::new(Engine::new(base));
    assert_eq!(orig.last(Normal, List, "dd"), act(Trash));
}

#[test]
fn none_hides_a_less_specific_binding() {
    let mut r = with(Preset::Vim, "[normal.reader]\na = \"none\"\n");
    assert_eq!(r.last(Normal, Reader, "a"), Outcome::Unbound);
    assert_eq!(r.last(Normal, List, "a"), act(Archive));
}

#[test]
fn override_can_toggle_counts() {
    let mut r = with(Preset::Gmail, "counts = true");
    assert_eq!(r.last(Normal, List, "3j"), act_n(MoveDown, 3));
}

#[test]
fn case_folding_in_override_keys() {
    let mut r = with(Preset::Vim, "[normal.list]\n\"<C-R>\" = \"help\"\n");
    assert_eq!(r.last(Normal, List, "<C-r>"), act(Help));
}

#[test]
fn user_config_presets_and_sections() {
    let src = r#"
preset = "gmail"

[normal.list]
"<C-j>" = "move_down"

[vim.normal.list]
x = "star"

[gmail.normal.list]
x = "archive"
"#;
    let cfg = UserConfig::parse(src).unwrap();
    assert_eq!(cfg.preset(), Some(Preset::Gmail));
    let mut g = Rig::new(Engine::new(Keymap::build(Preset::Gmail, &cfg).unwrap()));
    assert_eq!(g.last(Normal, List, "x"), act(Archive));
    assert_eq!(g.last(Normal, List, "<C-j>"), act(MoveDown));
    let mut v = Rig::new(Engine::new(Keymap::build(Preset::Vim, &cfg).unwrap()));
    assert_eq!(v.last(Normal, List, "x"), act(Star));
    assert_eq!(v.last(Normal, List, "<C-j>"), act(MoveDown));
    // with_overrides applies the section of the keymap's own preset.
    let km = Keymap::preset(Preset::Vim).with_overrides(src).unwrap();
    assert_eq!(Rig::new(Engine::new(km)).last(Normal, List, "x"), act(Star));
    assert_eq!(UserConfig::parse("").unwrap().preset(), None);
    assert!(matches!(
        UserConfig::parse("preset = \"emacs\"").unwrap_err(),
        Error::Setting { .. }
    ));
    assert!(matches!(
        UserConfig::parse("preset = 3").unwrap_err(),
        Error::Setting { .. }
    ));
    // Errors inside a preset section still name the key.
    let e = UserConfig::parse("[vim.normal.list]\n\"<C-\" = \"top\"\n")
        .unwrap_err()
        .to_string();
    assert!(e.contains("<C-"), "{e}");
}

#[test]
fn override_errors_are_specific() {
    let e = err("[normal.list]\n\"<C-\" = \"top\"\n");
    assert!(e.contains("normal.list") && e.contains("<C-"), "{e}");

    let e = err("[normal.list]\nx = \"explode\"\n");
    assert!(e.contains("explode") && e.contains("\"x\""), "{e}");

    let e = Keymap::preset(Preset::Vim)
        .with_overrides("[normal.list\nx = 1")
        .unwrap_err();
    assert!(matches!(e, Error::Toml(_)));
    assert!(e.to_string().contains("line 1"), "{e}");

    assert!(err("[nomal.list]\nx = \"top\"").contains("nomal"));
    assert!(err("[normal.lisst]\nx = \"top\"").contains("lisst"));
    assert!(err("[normal.list]\nx = 3").contains("integer"));
    assert!(err("counts = \"yes\"").contains("counts"));
    assert!(err("timeout_ms = -5").contains("timeout_ms"));
    assert!(err("[normal.list]\n\"<S-1>\" = \"top\"").contains("S-"));
}

#[test]
fn structure_errors_are_readable() {
    let e = err("normal = 3");
    assert!(
        e.contains("[normal]") && e.contains("scope") && e.contains("integer"),
        "{e}"
    );
    assert!(!e.contains("unknown section"), "{e}");

    let e = err("[normal]\nlist = 3\n");
    assert!(
        e.contains("\"list\"") && e.contains("[normal.list]") && !e.contains("key \"\""),
        "{e}"
    );

    let e = err("[normal]\nx = \"top\"\n");
    assert!(
        e.contains("scope header") && e.contains("[normal.list]"),
        "{e}"
    );
}

#[test]
fn bindings_listing_is_effective() {
    let km = Keymap::preset(Preset::Vim);
    let b = km.bindings(Normal, Reader);
    assert!(
        b.iter()
            .any(|(s, a)| keymap::format_sequence(s) == "yy" && *a == CopyText)
    );
    assert!(!b.iter().any(|(s, _)| keymap::format_sequence(s) == "x"));
    assert_eq!(
        km.lookup(Normal, List, &keymap::parse_sequence("dd").unwrap()),
        Some(Trash)
    );
}

#[test]
fn ambiguity_errors_name_the_offending_section() {
    let e = err("[normal.global]\nz = \"help\"\n");
    assert!(e.starts_with("[normal.global]"), "{e}");
    let e = err("[vim.normal.global]\nz = \"help\"\n");
    assert!(e.starts_with("[vim.normal.global]"), "{e}");
    // The user's section is blamed even when it holds the longer sequence.
    let e = err("[normal.list]\n\"ggg\" = \"help\"\n");
    assert!(e.starts_with("[normal.list]"), "{e}");
}

#[test]
fn two_spellings_of_one_key_in_a_section_are_rejected() {
    for toml in [
        "[normal.list]\n\"<C-d>\" = \"top\"\n\"<C-D>\" = \"bottom\"\n",
        "[normal.list]\nG = \"top\"\n\"<S-g>\" = \"bottom\"\n",
    ] {
        let e = err(toml);
        assert!(
            e.contains("normal.list") && e.contains("bound twice"),
            "{e}"
        );
    }
}

#[test]
fn user_config_checks_both_presets_at_load() {
    let src = "preset = \"gmail\"\n[vim.normal.list]\ng = \"help\"\n";
    let e = UserConfig::parse(src).unwrap_err().to_string();
    assert!(e.contains("vim.normal.list") && e.contains("prefix"), "{e}");
    let e = UserConfig::parse("[gmail.normal.list]\n\"5\" = \"top\"\ncounts = true\n").unwrap_err();
    assert!(e.to_string().contains("count"), "{e}");
    assert!(UserConfig::parse("preset = \"vim\"\n[gmail.normal.list]\ny = \"help\"\n").is_ok());
}

#[test]
fn error_wording() {
    let e = err("[normal]\nlist = 3\n");
    assert!(e.contains("is an integer"), "{e}");
    let e = err("foo = 1");
    assert!(
        e.contains("preset") && e.contains("vim") && e.contains("gmail"),
        "{e}"
    );
}

#[test]
fn ctrl_bracket_is_esc_in_normal_mode() {
    let mut r = vim();
    assert_eq!(r.last(Normal, Reader, "<C-[>"), act(BackToList));
    assert_eq!(r.last(Normal, Reader, "z<C-[>"), Outcome::Cancelled);
    assert_eq!(r.last(Normal, List, "5<C-[>"), Outcome::Cancelled);
}
