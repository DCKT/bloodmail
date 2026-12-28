# Blood keymap

Bloodmail's modal key engine runs without host services. The built-in bindings live in [vim.blood](vim.blood) and [gmail.blood](gmail.blood).

- For each key event, feed the normalized `Key` and the current `Mode` and `Context` into `Engine.feed`. `Engine.feed_notation` offers the same interface for one canonical keyboard notation string.
- Schedule the next timeout using `Engine.deadline` and call `Engine.tick` when it is due. Call `Engine.reset` when moving focus or changing context without feeding a key.
- Use `Config.parse` for `keys.toml` contents, then use `Engine.configure` to install the preset and overrides. Parsing checks conflicts against both presets. `Keymap.with_overrides` extends one existing keymap.
- Use `parse_command` for command line text and `Engine.bindings` for effective shortcut help.

The `keys.toml` parser accepts TOML strings, booleans, integers, tables and dotted paths. Use strings for action names, booleans for counts and integers for timeout values.

Run `../blood test`, `../blood check`, and `../blood lint` from this directory.
