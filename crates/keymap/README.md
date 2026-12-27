# keymap

Pure modal key engine for rune-mail. No UI dependency: the app owns the mode and context and feeds keys in.

## Wiring into the app

1. Build the keymap once: `UserConfig::parse(&keys_toml)?` then `Keymap::build(preset, &cfg)?`
   (`cfg.preset()` is the `preset = ...` line of `keys.toml`, if any). `:set keymap=gmail` rebuilds
   and calls `Engine::set_keymap`.
2. Convert each Rune `KeyEvent { key, mods }` into a `Key`. The mapping below is for macOS; off
   macOS Rune sets `cmd` together with `ctrl` for the primary modifier, so `cmd` cannot be copied
   as is (use `logo` for the cmd chords there). Source: `rune-core/src/keys.rs`, `rune/src/popup/mac_keyboard.rs`.
   - `Text(s)`: for every char `c` of `s`, in order, feed `Key::new(Code::Char(c), mods)` with the
     event's modifiers, except that `alt` is dropped when `c` is not an ASCII letter or digit: text
     composed with Option (`{` `}` `[` `]` `|` `~` on AZERTY and similar layouts) is the plain
     character the layout produced, not an Option chord. Option+ASCII letter or digit stays a chord.
     Never use `Key::char(c)` here: on macOS Ctrl+letter arrives as `Text("d")`
     with `mods.ctrl`, and Shift+Space as `Text(" ")` with `mods.shift`. `Key::new` turns a space
     into `Code::Space`, folds shift into letter case, and keeps chord letters lowercase (Caps Lock
     cannot change a chord).
   - `Command(c)` (a char typed with Cmd, already lowercased): `Key::new(Code::Char(c), mods)`, same rule.
   - Named keys: `Enter`, `Escape`, `Tab`, `Backspace`, `Delete`, `Left`, `Right`, `Up`, `Down`,
     `Home`, `End`, `PageUp`, `PageDown` map to the `Code` variants of the same name (`Escape` is `Code::Esc`).
   - `Function(n)`: Rune sends F1-F24. Use `Key::try_new(Code::F(n), mods)`: it returns `None` for
     F13-F24, which are not bindable. Treat `None` as not bound and leave the event unconsumed.
   - Paste arrives through `on_paste`, not as a key event; it never reaches the engine.
3. On each key call `engine.feed(mode, ctx, key, now_ms)`:
   - `Action { action, count }`: perform it.
   - `Pending`: show `engine.pending()` in the status line.
   - `Cancelled`: a pending sequence or count was dropped; clear the status line. The key was consumed.
   - `Unbound`: the engine did not use the key; let your own event reach its target (text field).
4. Timer: after each `feed`, if `engine.deadline()` is `Some(t)`, schedule a wake-up at `t` and call
   `engine.tick(now_ms)` then. It returns `Some(Cancelled)` when it discarded the expired sequence
   (a timeout never fires an action). A bare count never expires.
5. Call `engine.reset()` whenever the app changes mode or context without a key (a click, opening a
   thread from a background event, a finished command). `feed` also drops pending input when the
   `(mode, ctx)` pair differs from the previous call, but `reset()` clears the status line state too.

## Notation

Keys are written back to back: `gg`, `dd`, `<C-d>`, `g<Space>`. Whitespace between keys is ignored,
so `g i` is `gi`. Specials: `<CR> <Esc> <Tab> <Space> <BS> <Del> <Up> <Down> <Left> <Right> <Home>
<End> <PageUp> <PageDown> <F1>..<F12> <lt> <gt>`. Modifiers: `C-` ctrl, `S-` shift (letters and named
keys only), `A-` alt, `D-` cmd.

## keys.toml

```toml
preset = "vim"          # or "gmail"
counts = true
timeout_ms = 1000       # must be > 0

[normal.mail]           # [mode.scope]; applies to both presets
e = "archive"
dd = "none"             # unbind

[gmail.normal.list]     # only when the gmail preset is active
x = "star"
```

Modes: normal visual insert command hint. Scopes: global, mail (list + reader), list, reader, composer.
A binding may not be a prefix of another binding in the same mode and context; insert, command and
hint modes take single keys only. With counts on, keys `1`-`9` cannot start a binding.

Both presets bind `A` in `normal.reader` to `attachments`. While the picker
is open the app handles selection, preview, save and dismissal directly.

Both presets bind `<D-S-a>` to `attach_files` in `normal.composer` and
`insert.composer`. Use the composer palette to remove files by number.

In both presets, `normal.mail` maps `<D-s>` to `save_search` and `<D-S-s>`
to `saved_searches`. The app handles name entry, selection, confirmation
and dismissal inside the saved searches dialog.

## Composer body motions (M10)

The Vim preset adds bindings to `[normal.composer]`. The app uses them only
when the last field was the message body. The engine resolves complete
sequences and counts, including `0` as a standalone key. The app checks for
an explicit count before feeding G to distinguish `1G` from `G`.

| Default keys | Actions in the same order |
|---|---|
| h, j, k, l | body_left, body_down, body_up, body_right |
| 0, ^, $ | body_line_start, body_first_nonblank, body_line_end |
| w, b, e | body_next_word, body_previous_word, body_word_end |
| gg, G | body_first_line, body_last_line |
| a, I, A | body_append, body_insert_start, body_append_end |

If an existing override binds a single `g` in the composer, unbind `gg`
in that section to avoid the prefix conflict. For example, this keeps a
custom help shortcut.

```toml
[normal.composer]
gg = "none"
g = "help"
```

## Local snooze (M11)

Both presets bind `B` to `snooze` and `gz` to `go_snoozed` in
`[normal.mail]`. In Inbox the first binding opens a time chooser. In Snoozed
it returns the selected conversation early. The app handles chooser navigation
and confirmation. Custom mail shortcuts that replace the entire g prefix
must also unbind `gz` with `gz = "none"`.
