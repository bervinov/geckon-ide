# Vendored crates

## gpui

`gpui` 0.2.2 as published on crates.io (Apache-2.0, see `gpui/LICENSE-APACHE`),
without its examples, and with these changes:

- `src/window.rs`, `Window::dispatch_event`: a pointer that moves with no
  button held no longer counts as input for the rule that keeps presenting
  the current frame for a second after input. Moving the pointer over the
  window used to cost about a tenth of a processor core and some 100 MB of
  frame buffers, with nothing on screen changing. Keys, scrolling, clicks and
  drags still get the extra frames, which keep the display at its full rate.
- `src/window.rs` and `src/platform/mac/window.rs`: the clock that asks the
  window for frames stops when there has been nothing to show for three
  ticks in a row, and starts again the moment something wants a frame: a
  part of the window asks to be drawn, input other than a plain pointer move
  arrives, or a callback is set for the next frame. An idle window used to
  be woken at every refresh of the display, 120 times a second on a recent
  MacBook, to find it had nothing to do. The pieces are `pause_frames` and
  `frame_waker` on `PlatformWindow`, `wake_frames` on the window's
  invalidator, and `resume_frames` for macOS.
- `src/platform/mac/display_link.rs`: starting or stopping a link twice in a
  row is harmless, which the above needs.
- `src/frame_stats.rs` (new): counts of clock ticks, frames drawn, frames
  shown again and the time drawing took, for geckon's frame log; and
  `steady()`, true when the environment sets `GECKON_STEADY_FRAMES`, which
  turns the two changes above off so that their effect can be measured, and
  is the way out should they misbehave.
- `src/frame_stats.rs`, `src/window.rs` and
  `src/platform/mac/metal_renderer.rs`: once `frame_stats::time_input` has
  asked for it, the time from an input event reaching the window to the
  display reporting that the frame drawn in answer is on it is measured (the
  drawable's presented handler gives the moment). Nothing is registered
  with the display unless that was asked.
- `src/frame_stats.rs`, `present_after_input`: after input the frame is no
  longer sent to the screen again at every tick for a second. Measured on a
  120 Hz MacBook display, those frames queued ahead of the one answering the
  next key: a key reached the screen in 40 ms with them and 27-28 ms
  without, at three keys a second as at ten, and typing cost 19-22 mW with
  them and 4-10 mW without. `GECKON_PRESENT_AFTER_INPUT_MS` sets a length.
- `src/frame_stats.rs`, `drawables`, used in `metal_renderer.rs`: the layer
  keeps two drawables, not three. A scrolled frame reached the screen in
  32 ms instead of 40, and the window holds about 20 MB less.
  `GECKON_DRAWABLES` sets the number.
- `GECKON_DISPLAY_SYNC=0` makes the layer present without waiting for the
  display's refresh. It is off, and only for trying out: the moments the
  display then reports are not refreshes of the display (they fall off its
  beat), so the delay to the screen cannot be measured this way, and
  nothing shows that it gets shorter.
- `GECKON_STEADY_FRAMES` undoes the two changes above as well.
- `src/window.rs`, `Window::dispatch_input` (new): gives the window an input
  event as the platform would, for the app to drive itself when measured.
- `src/platform/mac/metal_renderer.rs`, `Pipelines` and `prepare_pipelines`,
  called from `MacPlatform::new`: the graphics device, the shaders and the
  render pipelines are made on a thread of their own from the moment the
  platform is made, and kept for every window, rather than made on the
  main thread for each window as it opens. With `runtime_shaders` that was
  7 ms of the main thread at launch with the system's cache of compiled
  shaders warm, and more with it cold.
- `src/window.rs`, `Window::new`: a window opened without a tabbing
  identifier does not ask AppKit about its tab group or tabbed windows.
  Asking made AppKit build a tab group for the window, about 10 ms of the
  launch, for a window that can never be tabbed.
- `src/platform/mac/window.rs`, `MacWindow::open`: a normal or floating
  window comes on screen at once, without the zoom AppKit animates a new
  window in with. Starting that animation took some 5 ms of the launch.
- `src/text_system.rs`, `TextSystem::warm_up` (new): lays out a text in a
  font and draws each of its glyphs once, throwing the drawings away, so
  that geckon can have the system read the fonts of the first frame on a
  thread of its own while the application starts.
- `src/frame_stats.rs`, `on_startup`, with calls in `metal_renderer.rs`,
  `platform/mac/window.rs` and `window.rs`: geckon's startup log is told
  when the shaders are loaded, the pipelines and the renderer made, when
  AppKit is asked to run the application and when it begins launching it
  (`platform/mac/platform.rs`), the window shown and first active, and
  when the first frames are sent to the screen and the display reports one
  shown. Nothing is told, and the first
  frames are not followed, unless `GECKON_STARTUP_LOG` asked for the log.
- `src/taffy.rs`: two literals are given their type, to quiet a warning from
  newer compilers.
- `src/interactive.rs`, `ExternalPaths::new`: makes the paths of a file
  drop from a list, so that geckon's tests can drop files on the window as
  the Finder does.
- `Cargo.toml`: the entries for the examples are removed along with them.

`Cargo.toml` at the root of the project points the build here with
`[patch.crates-io]`.
