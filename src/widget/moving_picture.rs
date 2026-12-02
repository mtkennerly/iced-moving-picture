//! Display a moving picture in your user interface
#[cfg(any(feature = "async-fs", feature = "tokio"))]
use std::path::Path;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use iced_futures::futures::{AsyncRead, AsyncReadExt};
#[cfg(any(feature = "async-fs", feature = "tokio"))]
use iced_runtime::Task;
use iced_widget::core::{
    border::Radius,
    image::{self as iced_image, FilterMethod, Handle},
    layout,
    mouse::Cursor,
    renderer,
    widget::{tree, Tree},
    window, Clipboard, ContentFit, Element, Event, Layout, Length, Rectangle, Rotation, Shell,
    Size, Widget,
};

use crate::decode::Frame;

pub use crate::decode::{is_animated_bytes, is_animated_path, is_animated_reader};

pub const DEFAULT_SPEED: f64 = 1.0;

fn apply_speed(duration: Duration, speed: f64) -> Duration {
    if !speed.is_finite() || speed <= 0.0 {
        return duration;
    }

    Duration::from_nanos((duration.as_nanos() as f64 / speed) as u64)
}

#[derive(Debug)]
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

/// The frames of a decoded image
#[derive(ignorable::Debug)]
pub struct Frames {
    #[ignored(Debug)]
    frames: Vec<Frame>,
    pending_seek: Mutex<Option<usize>>,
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

            Self::from_bytes(bytes)
        };

        Task::perform(f, std::convert::identity)
    }

    /// Decode [`Frames`] from the supplied async reader
    pub async fn from_reader<R: AsyncRead>(reader: R) -> Result<Self, Error> {
        let mut reader = std::pin::pin!(reader);
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await?;

        Self::from_bytes(bytes)
    }

    /// Decode [`Frames`] from the supplied bytes
    pub fn from_bytes(bytes: impl AsRef<[u8]>) -> Result<Self, Error> {
        let frames = crate::decode::frames(bytes.as_ref())?;

        Ok(Frames {
            frames,
            pending_seek: Mutex::new(None),
        })
    }

    fn first(&self) -> &Frame {
        &self.frames[0]
    }

    /// Returns the total number of frames.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Returns the total duration of a single loop through all frames.
    /// If you haven't customized the playback speed, pass [`DEFAULT_SPEED`].
    pub fn duration(&self, speed: f64) -> Duration {
        let total = self
            .frames
            .iter()
            .map(|frame| frame.delay)
            .sum::<Duration>();
        apply_speed(total, speed)
    }

    /// Returns the elapsed duration at the start of the given frame.
    /// If you haven't customized the playback speed, pass [`DEFAULT_SPEED`].
    pub fn duration_at(&self, index: usize, speed: f64) -> Duration {
        let total = self
            .frames
            .iter()
            .take(index)
            .map(|frame| frame.delay)
            .sum::<Duration>();
        apply_speed(total, speed)
    }

    /// Queue a seek to a specific position.
    pub fn seek(&self, position: Position) {
        *self.pending_seek.lock().unwrap() = Some(self.frame_at_position(&position));
    }

    fn take_seek(&self) -> Option<usize> {
        self.pending_seek.lock().unwrap().take()
    }

    fn frame_at_position(&self, position: &Position) -> usize {
        match position {
            Position::Frame(n) => (*n).min(self.frames.len() - 1),
            Position::Time(t) => {
                let mut acc = Duration::ZERO;
                for (i, frame) in self.frames.iter().enumerate() {
                    if *t < acc + frame.delay {
                        return i;
                    }
                    acc += frame.delay;
                }
                self.frames.len() - 1
            }
        }
    }
}

impl Clone for Frames {
    fn clone(&self) -> Self {
        Self {
            frames: self.frames.clone(),
            pending_seek: Mutex::new(None),
        }
    }
}

struct State {
    first_handle_id: iced_image::Id,
    index: usize,
    current: Current,
    paused_elapsed: Option<Duration>,
    ended: bool,
}

impl State {
    fn sync_pause(&mut self, paused: bool, now: Instant) {
        if paused {
            if self.paused_elapsed.is_none() {
                self.paused_elapsed = Some(now.duration_since(self.current.started));
            }
        } else if let Some(elapsed) = self.paused_elapsed.take() {
            self.current.started = now.checked_sub(elapsed).unwrap_or(now);
        }
    }
}

struct Current {
    frame: Frame,
    started: Instant,
}

impl Current {
    fn new(frame: Frame, started: Instant) -> Self {
        Self { frame, started }
    }
}

impl From<Frame> for Current {
    fn from(frame: Frame) -> Self {
        Self::new(frame, Instant::now())
    }
}

/// A frame that displays an image while keeping aspect ratio
#[derive(ignorable::Debug)]
pub struct MovingPicture<'a, Message> {
    frames: &'a Frames,
    width: Length,
    height: Length,
    content_fit: ContentFit,
    filter_method: FilterMethod,
    rotation: Rotation,
    border_radius: Radius,
    opacity: f32,
    paused: bool,
    looping: bool,
    speed: f64,
    #[ignored(Debug)]
    on_new_frame: Option<Box<dyn Fn(usize) -> Message>>,
    #[ignored(Debug)]
    on_last_frame: Option<Box<dyn Fn() -> Message>>,
}

impl<'a, Message> MovingPicture<'a, Message> {
    /// Creates a new [`MovingPicture`] with the given [`Frames`]
    pub fn new(frames: &'a Frames) -> Self {
        MovingPicture {
            frames,
            width: Length::Shrink,
            height: Length::Shrink,
            content_fit: ContentFit::default(),
            filter_method: FilterMethod::default(),
            rotation: Rotation::default(),
            border_radius: Radius::default(),
            opacity: 1.0,
            paused: false,
            looping: true,
            speed: DEFAULT_SPEED,
            on_new_frame: None,
            on_last_frame: None,
        }
    }

    /// Sets the width of the boundaries.
    pub fn width(mut self, width: Length) -> Self {
        self.width = width;
        self
    }

    /// Sets the height of the boundaries.
    pub fn height(mut self, height: Length) -> Self {
        self.height = height;
        self
    }

    /// Sets the [`ContentFit`] of the [`Image`].
    ///
    /// Defaults to [`ContentFit::Contain`]
    pub fn content_fit(mut self, content_fit: ContentFit) -> Self {
        self.content_fit = content_fit;
        self
    }

    /// Sets the [`FilterMethod`] of the [`Image`].
    pub fn filter_method(mut self, filter_method: FilterMethod) -> Self {
        self.filter_method = filter_method;
        self
    }

    /// Applies the given [`Rotation`] to the [`Image`].
    pub fn rotation(mut self, rotation: impl Into<Rotation>) -> Self {
        self.rotation = rotation.into();
        self
    }

    /// Sets the [`Radius`] of the [`Image`].
    pub fn border_radius(mut self, radius: Radius) -> Self {
        self.border_radius = radius;
        self
    }

    /// Sets the opacity of the [`Image`].
    ///
    /// It should be in the [0.0, 1.0] range—`0.0` meaning completely transparent,
    /// and `1.0` meaning completely opaque.
    pub fn opacity(mut self, opacity: impl Into<f32>) -> Self {
        self.opacity = opacity.into();
        self
    }

    /// Sets whether playback should pause on the current frame.
    pub fn paused(mut self, paused: bool) -> Self {
        self.paused = paused;
        self
    }

    /// Sets whether playback should loop to the first frame after the last frame.
    pub fn looping(mut self, looping: bool) -> Self {
        self.looping = looping;
        self
    }

    /// Sets playback speed multiplier. Default is [`DEFAULT_SPEED`].
    pub fn speed(mut self, speed: f64) -> Self {
        self.speed = speed;
        self
    }

    /// Sets message to emit when a new frame becomes visible.
    pub fn on_new_frame(mut self, f: impl Fn(usize) -> Message + 'static) -> Self {
        self.on_new_frame = Some(Box::new(f));
        self
    }

    /// Sets message to emit after playing the last frame.
    pub fn on_last_frame(mut self, f: impl Fn() -> Message + 'static) -> Self {
        self.on_last_frame = Some(Box::new(f));
        self
    }
}

impl<'a, Message, Theme, Renderer> Widget<Message, Theme, Renderer> for MovingPicture<'a, Message>
where
    Renderer: iced_image::Renderer<Handle = Handle>,
{
    fn size(&self) -> Size<Length> {
        Size::new(self.width, self.height)
    }

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        let first = self.frames.first();
        tree::State::new(State {
            first_handle_id: first.handle.id(),
            index: 0,
            current: first.clone().into(),
            paused_elapsed: self.paused.then_some(Duration::ZERO),
            ended: false,
        })
    }

    fn diff(&self, tree: &mut Tree) {
        let state = tree.state.downcast_mut::<State>();
        let first = self.frames.first();

        if state.first_handle_id != first.handle.id() {
            *state = State {
                first_handle_id: first.handle.id(),
                index: 0,
                current: first.clone().into(),
                paused_elapsed: self.paused.then_some(Duration::ZERO),
                ended: false,
            };
        } else {
            state.sync_pause(self.paused, Instant::now());
        }
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        iced_widget::image::layout(
            renderer,
            limits,
            &self.frames.first().handle,
            self.width,
            self.height,
            None,
            self.content_fit,
            self.rotation,
            false,
        )
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        _layout: Layout<'_>,
        _cursor: Cursor,
        _renderer: &Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();

        if let Some(index) = self.frames.take_seek() {
            if state.index != index {
                state.index = index;
                state.current = self.frames.frames[index].clone().into();
                state.ended = false;
                if self.paused {
                    state.paused_elapsed = Some(Duration::ZERO);
                }

                if let Some(f) = &self.on_new_frame {
                    shell.publish(f(index));
                }
            }
        }

        if self.paused {
            return;
        }

        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            let elapsed = now.duration_since(state.current.started);
            let effective_delay = apply_speed(state.current.frame.delay, self.speed);

            if elapsed >= effective_delay {
                let is_last_frame = state.index == self.frames.frames.len() - 1;
                let already_ended = state.ended;

                if is_last_frame && !self.looping {
                    if !state.ended {
                        state.ended = true;

                        if let Some(f) = &self.on_last_frame {
                            shell.publish(f());
                        }
                    }

                    return;
                } else {
                    state.ended = false;
                }

                state.index = (state.index + 1) % self.frames.frames.len();
                state.current = Current::new(self.frames.frames[state.index].clone(), *now);

                if let Some(f) = &self.on_new_frame {
                    shell.publish(f(state.index));
                }

                if is_last_frame && !already_ended {
                    if let Some(f) = &self.on_last_frame {
                        shell.publish(f());
                    }
                }

                let next_delay = apply_speed(state.current.frame.delay, self.speed);
                if let Some(at) = now.checked_add(next_delay) {
                    shell.request_redraw_at(window::RedrawRequest::At(at));
                }
            } else {
                let remaining = effective_delay - elapsed;
                if let Some(at) = now.checked_add(remaining) {
                    shell.request_redraw_at(window::RedrawRequest::At(at));
                }
            }
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: Cursor,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_ref::<State>();

        iced_widget::image::draw(
            renderer,
            layout,
            &state.current.frame.handle,
            None,
            self.border_radius,
            self.content_fit,
            self.filter_method,
            self.rotation,
            self.opacity,
            1.0,
        );
    }
}

impl<'a, Message: 'a, Theme, Renderer> From<MovingPicture<'a, Message>>
    for Element<'a, Message, Theme, Renderer>
where
    Renderer: iced_image::Renderer<Handle = Handle> + 'a,
{
    fn from(w: MovingPicture<'a, Message>) -> Element<'a, Message, Theme, Renderer> {
        Element::new(w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_speed_handles_invalid_values() {
        let delay = Duration::from_millis(100);
        assert_eq!(apply_speed(delay, 2.0), Duration::from_millis(50));
        assert_eq!(apply_speed(delay, 0.5), Duration::from_millis(200));
        assert_eq!(apply_speed(delay, 0.0), delay);
        assert_eq!(apply_speed(delay, -1.0), delay);
        assert_eq!(apply_speed(delay, f64::NAN), delay);
        assert_eq!(apply_speed(delay, f64::INFINITY), delay);
    }

    #[test]
    fn pause_resume_preserves_elapsed_time() {
        let frame = Frame {
            delay: Duration::from_millis(100),
            handle: Handle::from_rgba(1, 1, vec![0, 0, 0, 0]),
        };
        let t0 = Instant::now();
        let mut state = State {
            first_handle_id: frame.handle.id(),
            index: 0,
            current: Current::new(frame, t0),
            paused_elapsed: None,
            ended: false,
        };

        // Pause after 40ms, stay paused for 5s, then resume.
        let t_pause = t0 + Duration::from_millis(40);
        state.sync_pause(true, t_pause);
        state.sync_pause(true, t_pause + Duration::from_secs(2));

        let t_resume = t_pause + Duration::from_secs(5);
        state.sync_pause(false, t_resume);

        assert_eq!(
            t_resume.duration_since(state.current.started),
            Duration::from_millis(40)
        );
    }
}
