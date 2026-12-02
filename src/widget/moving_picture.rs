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

const MAX_REDRAW_WAIT: Duration = Duration::from_secs(60 * 60 * 24);

fn apply_speed(duration: Duration, speed: f64) -> Duration {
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

struct AdvanceOutcome {
    new_frame: Option<usize>,
    last_frame_completed: bool,
    next_redraw_in: Option<Duration>,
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

    fn advance(
        &mut self,
        frames: &[Frame],
        now: Instant,
        speed: f64,
        looping: bool,
    ) -> AdvanceOutcome {
        let last_index = frames.len() - 1;

        if self.ended {
            if !looping {
                return AdvanceOutcome {
                    new_frame: None,
                    last_frame_completed: false,
                    next_redraw_in: None,
                };
            }

            self.ended = false;
            self.index = (self.index + 1) % frames.len();
            self.current = Current::new(frames[self.index].clone(), now);

            return AdvanceOutcome {
                new_frame: Some(self.index),
                last_frame_completed: false,
                next_redraw_in: Some(apply_speed(self.current.frame.delay, speed)),
            };
        }

        let mut remaining = now.duration_since(self.current.started);
        let first_delay = apply_speed(self.current.frame.delay, speed);

        if remaining < first_delay {
            return AdvanceOutcome {
                new_frame: None,
                last_frame_completed: false,
                next_redraw_in: Some(first_delay - remaining),
            };
        }

        let mut index = self.index;
        let mut completed_last_frame = false;

        if looping {
            let loop_duration = frames
                .iter()
                .map(|frame| apply_speed(frame.delay, speed))
                .fold(Duration::ZERO, Duration::saturating_add);

            if !loop_duration.is_zero() && remaining >= loop_duration {
                completed_last_frame = true;
                let rem_nanos = remaining.as_nanos() % loop_duration.as_nanos();
                remaining = Duration::new(
                    (rem_nanos / 1_000_000_000) as u64,
                    (rem_nanos % 1_000_000_000) as u32,
                );
            }
        }

        for _ in 0..frames.len() {
            let delay = apply_speed(frames[index].delay, speed);
            if remaining < delay {
                break;
            }

            if index == last_index {
                completed_last_frame = true;

                if !looping {
                    let changed = index != self.index;
                    self.index = index;
                    self.current = Current::new(frames[index].clone(), now);
                    self.ended = true;

                    return AdvanceOutcome {
                        new_frame: changed.then_some(index),
                        last_frame_completed: true,
                        next_redraw_in: None,
                    };
                }
            }

            remaining -= delay;
            index = (index + 1) % frames.len();
        }

        let started = now.checked_sub(remaining).unwrap_or(now);
        let next_delay = apply_speed(frames[index].delay, speed);
        let wait = next_delay.saturating_sub(remaining);

        self.index = index;
        self.current = Current::new(frames[index].clone(), started);

        AdvanceOutcome {
            new_frame: Some(index),
            last_frame_completed: completed_last_frame,
            next_redraw_in: Some(wait),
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
            let outcome = state.advance(&self.frames.frames, *now, self.speed, self.looping);

            if let Some(index) = outcome.new_frame {
                if let Some(f) = &self.on_new_frame {
                    shell.publish(f(index));
                }
            }

            if outcome.last_frame_completed {
                if let Some(f) = &self.on_last_frame {
                    shell.publish(f());
                }
            }

            if let Some(wait) = outcome.next_redraw_in {
                let wait = wait.min(MAX_REDRAW_WAIT);
                if let Some(at) = now.checked_add(wait) {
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
    use test_case::test_case;

    use super::*;

    fn test_frames(delays_ms: &[u64]) -> Vec<Frame> {
        delays_ms
            .iter()
            .map(|&ms| Frame {
                delay: Duration::from_millis(ms),
                handle: Handle::from_rgba(1, 1, vec![0, 0, 0, 0]),
            })
            .collect()
    }

    fn test_state(frames: &[Frame], t0: Instant) -> State {
        State {
            first_handle_id: frames[0].handle.id(),
            index: 0,
            current: Current::new(frames[0].clone(), t0),
            paused_elapsed: None,
            ended: false,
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

    #[test]
    fn pause_resume_preserves_elapsed_time() {
        let frames = test_frames(&[100, 100]);
        let t0 = Instant::now();
        let mut state = test_state(&frames, t0);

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

    #[test]
    fn advance_carries_over_overshoot_without_drift() {
        let frames = test_frames(&[20, 20, 20]);
        let t0 = Instant::now();
        let mut state = test_state(&frames, t0);

        // Redraw arrives 13ms late (at 33ms instead of 20ms).
        let t1 = t0 + Duration::from_millis(33);
        let outcome = state.advance(&frames, t1, DEFAULT_SPEED, true);

        assert_eq!(state.index, 1);
        assert_eq!(outcome.new_frame, Some(1));
        assert!(!outcome.last_frame_completed);
        assert_eq!(outcome.next_redraw_in, Some(Duration::from_millis(7)));
        assert_eq!(state.current.started, t0 + Duration::from_millis(20));
    }

    #[test]
    fn advance_skips_multiple_frames_at_high_speed() {
        let frames = test_frames(&[20, 20, 20, 20]);
        let t0 = Instant::now();
        let mut state = test_state(&frames, t0);

        // At 4x speed each frame is 5ms; after 17ms we should be 2ms into frame 3.
        let t1 = t0 + Duration::from_millis(17);
        let outcome = state.advance(&frames, t1, 4.0, true);

        assert_eq!(state.index, 3);
        assert_eq!(outcome.new_frame, Some(3));
        assert!(!outcome.last_frame_completed);
        assert_eq!(outcome.next_redraw_in, Some(Duration::from_millis(3)));
    }

    #[test]
    fn advance_wraps_huge_elapsed_time_when_looping() {
        let frames = test_frames(&[100, 100, 100]);
        let t0 = Instant::now();
        let mut state = test_state(&frames, t0);

        // 1000 full loops (300s) + 140ms -> 40ms into frame 1.
        let t1 = t0 + Duration::from_secs(300) + Duration::from_millis(140);
        let outcome = state.advance(&frames, t1, DEFAULT_SPEED, true);

        assert_eq!(state.index, 1);
        assert_eq!(outcome.new_frame, Some(1));
        assert!(outcome.last_frame_completed);
        assert_eq!(outcome.next_redraw_in, Some(Duration::from_millis(60)));
    }

    #[test]
    fn advance_stops_on_last_frame_and_resumes_cleanly_when_looping_reenabled() {
        let frames = test_frames(&[100, 100, 100]);
        let t0 = Instant::now();
        let mut state = test_state(&frames, t0);

        // Elapsed exceeds entire animation without looping.
        let t1 = t0 + Duration::from_millis(500);
        let outcome = state.advance(&frames, t1, DEFAULT_SPEED, false);

        assert_eq!(state.index, 2);
        assert!(state.ended);
        assert_eq!(outcome.new_frame, Some(2));
        assert!(outcome.last_frame_completed);
        assert_eq!(outcome.next_redraw_in, None);

        // Subsequent redraws while still non-looping do nothing.
        let t2 = t1 + Duration::from_secs(5);
        let idle = state.advance(&frames, t2, DEFAULT_SPEED, false);
        assert_eq!(idle.new_frame, None);
        assert!(!idle.last_frame_completed);
        assert_eq!(idle.next_redraw_in, None);

        // Re-enabling looping after sitting ended for 10s resumes cleanly at frame 0.
        let t3 = t2 + Duration::from_secs(10);
        let resumed = state.advance(&frames, t3, DEFAULT_SPEED, true);
        assert_eq!(state.index, 0);
        assert!(!state.ended);
        assert_eq!(resumed.new_frame, Some(0));
        assert!(!resumed.last_frame_completed);
        assert_eq!(resumed.next_redraw_in, Some(Duration::from_millis(100)));
        assert_eq!(state.current.started, t3);
    }

    #[test]
    fn tiny_speed_still_schedules_valid_redraw() {
        let frames = test_frames(&[100, 100]);
        let t0 = Instant::now();
        let mut state = test_state(&frames, t0);

        let t1 = t0 + Duration::from_millis(16);
        let outcome = state.advance(&frames, t1, 1e-20, true);
        let wait = outcome.next_redraw_in.unwrap().min(MAX_REDRAW_WAIT);

        assert!(t1.checked_add(wait).is_some());
    }
}
