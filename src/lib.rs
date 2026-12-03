#![doc = include_str!("../README.md")]

mod decode;
mod frames;
mod widget;

pub use decode::{is_animated_bytes, is_animated_path, is_animated_reader};
pub use frames::{Error, Frames, Position, DEFAULT_SPEED};
pub use widget::{moving_picture, MovingPicture};
