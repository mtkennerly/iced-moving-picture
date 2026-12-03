# Iced Moving Picture

`iced_moving_picture` is an Iced widget library
(forked from [iced_gif](https://github.com/tarkah/iced_gif))
to show animated images using [Iced](https://github.com/iced-rs/iced).

Supported formats:

* GIF
* APNG
* WebP
* JPEG XL
* AVIF

Feature flags:

* `async-fs` (default): Enable async file loading using `async-fs`.
* `tokio`: Enable async file loading using `tokio`.
* `jxl`: Enable animated JPEG XL support.
* `avif`: Enable animated AVIF support.

[Sample code](https://github.com/mtkennerly/iced-moving-picture/blob/master/example/src/main.rs) (run with: `cargo run -p example`)

## Demo
![](https://raw.githubusercontent.com/mtkennerly/iced-moving-picture/master/assets/demo.gif)
