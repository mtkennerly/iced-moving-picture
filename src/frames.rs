use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use iced_futures::futures::{AsyncRead, AsyncReadExt};
#[cfg(any(feature = "async-fs", feature = "tokio"))]
use iced_runtime::Task;
use iced_widget::core::{image::Handle, Size};

use crate::decode::Frame;

pub const DEFAULT_SPEED: f64 = 1.0;

pub(crate) fn apply_speed(duration: Duration, speed: f64) -> Duration {
    if !speed.is_finite() || speed <= 0.0 || speed == DEFAULT_SPEED || duration.is_zero() {
        return duration;
    }

    let scaled =
        Duration::try_from_secs_f64(duration.as_secs_f64() / speed).unwrap_or(Duration::MAX);

    if scaled.is_zero() {
        Duration::from_nanos(1)
    } else {
        scaled
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    Frame(usize),
    Time(Duration),
}

/// Error loading or decoding an image
#[derive(Debug, Clone, thiserror::Error)]
pub enum Error {
    /// Decode error
    #[error(transparent)]
    Image(#[from] Arc<image::ImageError>),
    /// Load error
    #[error(transparent)]
    Io(#[from] Arc<std::io::Error>),
}

impl std::convert::From<image::ImageError> for Error {
    fn from(value: image::ImageError) -> Self {
        Self::Image(Arc::new(value))
    }
}

impl std::convert::From<std::io::Error> for Error {
    fn from(value: std::io::Error) -> Self {
        Self::Io(Arc::new(value))
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct SeekState {
    generation: u64,
    position: Option<Position>,
    seen: bool,
}

/// The frames of a decoded image
#[derive(ignorable::Debug)]
pub struct Frames {
    #[ignored(Debug)]
    frames: Arc<[Frame]>,
    seek: Mutex<SeekState>,
}

async fn decode_bytes_offload(bytes: Vec<u8>) -> Result<Frames, Error> {
    #[cfg(feature = "tokio")]
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        return handle
            .spawn_blocking(move || Frames::from_bytes(bytes))
            .await
            .map_err(std::io::Error::other)?;
    }

    let (tx, rx) = iced_futures::futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(Frames::from_bytes(bytes));
    });

    rx.await.map_err(std::io::Error::other)?
}

impl Frames {
    /// Load [`Frames`] from the supplied path
    #[cfg(any(feature = "async-fs", feature = "tokio"))]
    pub fn load_from_path(path: impl AsRef<Path>) -> Task<Result<Frames, Error>> {
        let path = path.as_ref().to_path_buf();

        let f = async move {
            #[cfg(all(feature = "async-fs", feature = "tokio"))]
            let bytes = if tokio::runtime::Handle::try_current().is_ok() {
                tokio::fs::read(path).await?
            } else {
                async_fs::read(path).await?
            };
            #[cfg(all(feature = "async-fs", not(feature = "tokio")))]
            let bytes = async_fs::read(path).await?;
            #[cfg(all(feature = "tokio", not(feature = "async-fs")))]
            let bytes = tokio::fs::read(path).await?;

            decode_bytes_offload(bytes).await
        };

        Task::perform(f, std::convert::identity)
    }

    /// Load [`Frames`] from the supplied bytes asynchronously
    #[cfg(any(feature = "async-fs", feature = "tokio"))]
    pub fn load_from_bytes(bytes: impl Into<Vec<u8>>) -> Task<Result<Frames, Error>> {
        Task::perform(decode_bytes_offload(bytes.into()), std::convert::identity)
    }

    /// Decode [`Frames`] from the supplied path
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, Error> {
        let bytes = std::fs::read(path)?;
        Self::from_bytes(bytes)
    }

    /// Decode [`Frames`] from the supplied async reader
    pub async fn from_reader<R: AsyncRead>(reader: R) -> Result<Self, Error> {
        let mut reader = std::pin::pin!(reader);
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await?;

        decode_bytes_offload(bytes).await
    }

    /// Decode [`Frames`] from the supplied bytes
    pub fn from_bytes(bytes: impl AsRef<[u8]>) -> Result<Self, Error> {
        let frames = crate::decode::frames(bytes.as_ref())?.into();

        Ok(Frames {
            frames,
            seek: Mutex::new(SeekState::default()),
        })
    }

    #[cfg(test)]
    pub(crate) fn from_raw(frames: Vec<Frame>) -> Self {
        Self {
            frames: frames.into(),
            seek: Mutex::new(SeekState::default()),
        }
    }

    pub(crate) fn slice(&self) -> &[Frame] {
        &self.frames
    }

    pub(crate) fn first(&self) -> &Frame {
        &self.frames[0]
    }

    /// Returns the total number of frames.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Returns the dimensions of the animation in pixels.
    pub fn size(&self) -> Size<u32> {
        match &self.frames[0].handle {
            Handle::Rgba { width, height, .. } => Size::new(*width, *height),
            _ => unreachable!("decoded frames always use RGBA handles"),
        }
    }

    /// Returns the image [`Handle`] for the frame at `index`, if in bounds.
    pub fn frame_handle(&self, index: usize) -> Option<&Handle> {
        self.frames.get(index).map(|frame| &frame.handle)
    }

    /// Returns the total duration of a single loop through all frames.
    /// If you haven't customized the playback speed, pass [`DEFAULT_SPEED`].
    pub fn duration(&self, speed: f64) -> Duration {
        self.duration_at(self.frames.len(), speed)
    }

    /// Returns the elapsed duration at the start of the given frame.
    /// If you haven't customized the playback speed, pass [`DEFAULT_SPEED`].
    pub fn duration_at(&self, index: usize, speed: f64) -> Duration {
        let total = self
            .frames
            .iter()
            .take(index)
            .map(|frame| frame.delay)
            .fold(Duration::ZERO, Duration::saturating_add);
        apply_speed(total, speed)
    }

    /// Queue a seek to a specific position.
    pub fn seek(&self, position: Position) {
        let mut seek = self.seek.lock().unwrap();
        seek.generation = seek.generation.wrapping_add(1);
        seek.position = Some(position);
        seek.seen = false;
    }

    pub(crate) fn initial_seek_generation(&self) -> u64 {
        let seek = self.seek.lock().unwrap();
        if seek.seen {
            seek.generation
        } else {
            0
        }
    }

    pub(crate) fn pending_seek(&self, last_generation: u64) -> Option<(u64, Position)> {
        let mut seek = self.seek.lock().unwrap();
        if seek.generation != last_generation {
            seek.seen = true;
            seek.position.map(|position| (seek.generation, position))
        } else {
            None
        }
    }

    pub(crate) fn frame_at_position(&self, position: Position, speed: f64) -> usize {
        match position {
            Position::Frame(n) => n.min(self.frames.len() - 1),
            Position::Time(t) => {
                let mut acc = Duration::ZERO;
                for (i, frame) in self.frames.iter().enumerate() {
                    acc = acc.saturating_add(apply_speed(frame.delay, speed));
                    if t < acc {
                        return i;
                    }
                }
                self.frames.len() - 1
            }
        }
    }
}

impl Clone for Frames {
    fn clone(&self) -> Self {
        Self {
            frames: Arc::clone(&self.frames),
            seek: Mutex::new(*self.seek.lock().unwrap()),
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    fn test_frames(delays_ms: &[u64]) -> Frames {
        let frames = delays_ms
            .iter()
            .map(|&ms| Frame {
                delay: Duration::from_millis(ms),
                handle: Handle::from_rgba(1, 1, vec![0, 0, 0, 0]),
            })
            .collect();
        Frames::from_raw(frames)
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        struct ThreadWaker(std::thread::Thread);
        impl std::task::Wake for ThreadWaker {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }

        let waker = std::task::Waker::from(Arc::new(ThreadWaker(std::thread::current())));
        let mut cx = std::task::Context::from_waker(&waker);
        let mut future = std::pin::pin!(future);

        loop {
            match future.as_mut().poll(&mut cx) {
                std::task::Poll::Ready(val) => return val,
                std::task::Poll::Pending => std::thread::park(),
            }
        }
    }

    #[test_case(Duration::from_millis(100), DEFAULT_SPEED => Duration::from_millis(100) ; "default_speed")]
    #[test_case(Duration::from_millis(100), 2.0 => Duration::from_millis(50) ; "double_speed")]
    #[test_case(Duration::from_millis(100), 0.5 => Duration::from_millis(200) ; "half_speed")]
    #[test_case(Duration::from_millis(100), 0.0 => Duration::from_millis(100) ; "zero_speed")]
    #[test_case(Duration::from_millis(100), -1.0 => Duration::from_millis(100) ; "negative_speed")]
    #[test_case(Duration::from_millis(100), f64::NAN => Duration::from_millis(100) ; "nan_speed")]
    #[test_case(Duration::from_millis(100), f64::INFINITY => Duration::from_millis(100) ; "infinite_speed")]
    #[test_case(Duration::from_millis(100), 1e-300 => Duration::MAX ; "tiny_speed_overflow")]
    #[test_case(Duration::from_millis(100), 1e300 => Duration::from_nanos(1) ; "huge_speed_underflow")]
    #[test_case(Duration::ZERO, 2.0 => Duration::ZERO ; "zero_duration")]
    fn apply_speed_handles_invalid_and_extreme_values(delay: Duration, speed: f64) -> Duration {
        apply_speed(delay, speed)
    }

    #[test_case(Position::Time(Duration::from_millis(0)), DEFAULT_SPEED => 0 ; "t0_1x")]
    #[test_case(Position::Time(Duration::from_millis(100)), DEFAULT_SPEED => 1 ; "t100_1x")]
    #[test_case(Position::Time(Duration::from_millis(100)), 2.0 => 2 ; "t100_2x")]
    #[test_case(Position::Time(Duration::from_millis(150)), 2.0 => 3 ; "t150_2x")]
    #[test_case(Position::Time(Duration::from_millis(400)), 0.5 => 2 ; "t400_half")]
    #[test_case(Position::Time(Duration::from_secs(10)), DEFAULT_SPEED => 3 ; "past_end_clamped")]
    #[test_case(Position::Frame(2), DEFAULT_SPEED => 2 ; "frame_in_range")]
    #[test_case(Position::Frame(99), DEFAULT_SPEED => 3 ; "frame_clamped")]
    fn seek_resolves_position_with_speed(position: Position, speed: f64) -> usize {
        let frames = test_frames(&[100, 100, 100, 100]);
        frames.frame_at_position(position, speed)
    }

    #[test]
    fn from_reader_decodes_async() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join("rust-lang-ferris.gif");
        let bytes = std::fs::read(path).unwrap();
        let reader = iced_futures::futures::io::Cursor::new(bytes);

        let frames = block_on(Frames::from_reader(reader)).unwrap();
        assert!(frames.len() > 1);
    }

    #[test]
    fn from_path_size_and_frame_handle() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join("bouncing-beach-ball.webp");

        let frames = Frames::from_path(path).unwrap();
        assert_eq!(frames.len(), 20);
        assert_eq!(frames.size(), Size::new(100, 100));
        assert!(frames.frame_handle(0).is_some());
        assert!(frames.frame_handle(19).is_some());
        assert!(frames.frame_handle(20).is_none());
    }
}
