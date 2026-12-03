## v0.4.0 (2026-12-02)

* Changed:
  * Removed `Kind` and `Frames::kind()` in favor of automatic format detection.
  * `Frames::from_bytes` now rejects static (single-frame) GIFs, matching the other formats.
  * `Frames::from_reader` now always takes a `futures::AsyncRead`, making the `tokio` feature additive.
  * Flattened the public API to the crate root (made `widget` private and moved `Frames`, `Error`, `Position`, and `DEFAULT_SPEED` to the root).
* Added:
  * Support for animated WebP.
  * Support for animated JPEG XL (behind the `jxl` feature).
  * Support for animated AVIF (behind the `avif` feature).
  * `is_animated_path`, `is_animated_reader`, and `is_animated_bytes`
    to check whether an image is a supported animation.
  * `Frames::from_bytes` now accepts `impl AsRef<[u8]>` instead of only `Vec<u8>`.
  * `MovingPicture::{crop, expand, scale}` for parity with `iced::widget::Image`.
  * `MovingPicture::{width, height, border_radius}` now accept `impl Into<_>`,
    and `on_new_frame`/`on_last_frame` now accept non-`'static` closures.
  * `Frames::{from_path, load_from_bytes, size, frame_handle}`.
* Fixed:
  * Frame redraw scheduling used the previous frame's delay instead of the new frame's delay.
  * Unpausing counted paused time as elapsed and skipped the current frame.
  * Non-positive, non-finite, or extremely small/large playback speeds could produce invalid frame delays or stall redraw scheduling.
  * Zero-delay frames (and GIF delays under 20ms) spun at maximum refresh rate instead of defaulting to 100ms.
  * Frame timing drifted over time and capped out at one frame per redraw at high playback speeds.
  * `Frames::seek` ignored playback speed for `Position::Time`, only affected one widget when sharing `Frames`, could miss redraws or timer resets, and wasn't preserved by `Frames::clone`.
  * Compiling with `--no-default-features` failed because `Frames::load_from_path` unconditionally depended on `async-fs`.
  * Enabling both `async-fs` and `tokio` left `async-fs` unused.
  * `Frames::load_from_path` and `Frames::from_reader` decoded animations synchronously on the async executor thread.

## v0.3.1 (2026-11-15)

* Fixed:
  * `DEFAULT_SPEED` wasn't public.

## v0.3.0 (2026-11-15)

* Changed:
  * Consolidated the `Gif` and `Apng` widgets into a single `MovingPicture` widget.
    The API is the same, except that `load_from_path`, `from_reader`, and `from_bytes`
    now take a `Kind` argument.
* Added:
  * Control playback:
    * `Frames::seek`
    * `MovingPicture::{paused, looping, speed}`
    * `DEFAULT_SPEED`
  * Inspect playback:
    * `Frames::{len, duration, duration_at}`
    * `MovingPicture::{on_new_frame, on_last_frame}`

## v0.2.0 (2025-12-12)

* Added:
  * Support for APNGs.
* Changed:
  * `gif::Error` and `gif::Frames` now implement `Clone`.

## v0.1.0 (2025-12-12)

* Initial release.

  This is a fork of `iced_gif` v0.13.0, updated for compatibility with Iced v0.14.0.

  There are no API changes, except for the addition of `Gif::border_radius`.
