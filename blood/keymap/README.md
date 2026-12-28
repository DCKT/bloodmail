# Blood keymap

The `rune_mail.keymap` package is a standalone port of the Rust modal key engine. It needs no host services. The built-in bindings mirror the Vim and Gmail TOML presets in `crates/keymap/presets/`.

- For each key event, feed the normalized `Key` and the current `Mode` and `Context` into `Engine.feed`. `Engine.feed_notation` offers the same interface for one canonical keyboard notation string.
- Schedule the next timeout using `Engine.deadline` and call `Engine.tick` when it is due. Call `Engine.reset` when moving focus or changing context without feeding a key.
- Use `Config.parse` for `keys.toml` contents, then use `Engine.configure` to install the preset and overrides. Parsing checks conflicts against both presets. `Keymap.with_overrides` extends one existing keymap.
- Use `parse_command` for command line text and `Engine.bindings` for effective shortcut help.

The configuration parser handles the TOML strings, booleans, integers, tables and dotted paths that the keymap accepts. It is specific to `keys.toml`. TOML datetime, float and array values cannot configure any setting or binding, and diagnostics for malformed values of those types can differ from the Rust parser.

Run `../blood test`, `../blood check`, and `../blood lint` from this directory.
