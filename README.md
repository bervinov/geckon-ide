# geckon

A native code editor for macOS with an AI assistant built in, written in
Rust on [GPUI](https://www.gpui.rs).

**Website: <https://ide.geckon.io>**

geckon is not released yet: there are no signed builds or updates, so to
try it you build it yourself.

## Build

Needs macOS, Xcode (GPUI compiles its Metal shaders with it) and a Rust
toolchain.

```bash
scripts/bundle.sh
```

This builds a release binary and wraps it as `dist/Geckon Code.app`, which
can be opened in place or dragged into /Applications. To run it from the
source tree instead:

```bash
cargo run --release
```

## The assistant's model

The assistant talks to Anthropic's, OpenAI's or DeepSeek's models with a
key of your own. Pick the model by a click on its name under the
assistant's prompt (Cmd-L), where a list comes up to search by typing; a
name that is not on it can be typed in whole. It can be set in the
settings (Cmd-,) too, or in the settings file as `ai_model`; its name
says whose it is, and `ai_provider` says so for a name that does not. The panel asks for that
provider's key the first time and keeps it in the macOS Keychain;
`ANTHROPIC_API_KEY`, `OPENAI_API_KEY` or `DEEPSEEK_API_KEY` in the
environment works too.

## More

- [ROADMAP.md](ROADMAP.md): what geckon has, what it does not have yet, and
  what comes next.
- [docs/walkthrough.md](docs/walkthrough.md): a 30-minute walk through the
  app on screen.
- The website's source is in
  [bervinov/geckon-site](https://github.com/bervinov/geckon-site).

## License

MIT, see [LICENSE](LICENSE).
