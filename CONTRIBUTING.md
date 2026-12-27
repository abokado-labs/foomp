# Contributing

Bug reports are welcome. Say what you did, what happened, and which systems and
versions both devices run.

For a larger change, open an issue first, so we can agree on it before you do
the work. Foomp is meant to stay small: a feature has to earn its place.

Before you send a change:

    cargo test -p foomp-core
    cargo test -p foomp

- `core/` holds all the state. The interface shows a copy of it and sends
  commands back; it never sees file paths it did not get from a drop.
- Everything another device sends, names and texts included, is untrusted. In
  the interface, set it with `textContent`, never `innerHTML`.
- Do not change `vendor/localsend`. Report problems there to LocalSend.
- After changing dependencies, run `python3 tools/licenses.py`.

By sending a change you agree that it is published under the
[Apache License 2.0](LICENSE).
