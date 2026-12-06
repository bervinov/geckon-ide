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

## More

- [ROADMAP.md](ROADMAP.md): what geckon has, what it does not have yet, and
  what comes next.
- [docs/walkthrough.md](docs/walkthrough.md): a 30-minute walk through the
  app on screen.
- The website's source is in
  [bervinov/geckon-site](https://github.com/bervinov/geckon-site).

## License

MIT, see [LICENSE](LICENSE).
