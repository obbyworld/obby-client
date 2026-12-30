# Changelog

This is for Rust, TypeScript, Python and C. The Dart package has
[its own](bindings/obby-dart/CHANGELOG.md), which also lists what is new in the engine.

## 0.5.0

Change your code for these, in every language:

- Pass the time with `handle_connected`, `handle_bytes`, `send` and `check_link`, as you did with
  `tick`: a monotonic one, and the wall clock.
- `handle_connected` asks whether the link is encrypted. The engine sends passwords only over one that
  is, unless you set `allow_insecure_login`.
- One function takes every command: `command` in Rust and `send` everywhere else. The function for
  each command is gone.
- `send` is the command for messages, notices and actions. You choose its `id`, and one `send_confirmed`
  or `send_failed` event comes back with it. `command_timed_out` is gone.
- `history` is the command that `fetch_history` was, and one `history_page` or `history_failed` event
  answers it.
- Call `seed_random` with 32 random bytes before you connect. A login with SCRAM and encrypted chats
  need them.
- The `plain` login is now `password`, which uses SCRAM when the server offers it. `scram` lost its
  `nonce`. In JSON the login names its kind in `type`, where it was `mechanism`.
- A nick the engine cannot use, and a field it does not know, are errors. The error names the field and
  never its value.
- A command without a connection comes back as `command_refused`.
- After `link_dead`, close your socket and call `handle_disconnected`. A `reconnect_after` event says
  when to try again. When there is nothing to retry, such as after a refused login, none comes, and
  `reconnect_abandoned` is gone.
- Changes to the model carry what changed. `message_edited` is what the changes for reactions and
  deletions were, and `member_changed`, `member_left` and `members_reset` replace
  `channel_members_changed`.

In TypeScript, Python and C:

- `model` is gone. Read the part you need with `state`, `targets`, `members`, `messages` and `person`.

In TypeScript:

- `ObbyAsyncClient` replaces `connect` in `obby-client/driver`. It keeps your chats over a lost
  connection: `attach` each new `WebSocket` to it. It also reads servers that leave out the line end,
  which most do.
- What the package throws is an `Error`.
- An optional field may be left out, or be `null`.

In Python:

- Write `Client({"nick": "me"})`. `from_config` and the keyword arguments are gone, and every value is
  a dict.

In C:

- `obby_client_new` takes JSON, and `obby_client_poll_events_json` returns the events. The config
  struct, the event kinds and the functions that read an event are gone.
- `obby_client_send` was `obby_client_command_from_json`. `obby_client_last_error` says what
  is wrong with JSON the engine could not read.
- The header works in C++.
