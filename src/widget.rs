mod moving_picture;

pub use moving_picture::MovingPicture;

/// Creates a new [`MovingPicture`] with the given [`Frames`](crate::Frames)
pub fn moving_picture<'a, Message>(frames: &'a crate::Frames) -> MovingPicture<'a, Message> {
    MovingPicture::new(frames)
}
