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

    fn initial_seek_generation(&self) -> u64 {
        let seek = self.seek.lock().unwrap();
        if seek.seen {
            seek.generation
        } else {
            0
        }
    }

    fn pending_seek(&self, last_generation: u64) -> Option<(u64, Position)> {
        let mut seek = self.seek.lock().unwrap();
        if seek.generation != last_generation {
            seek.seen = true;
            seek.position.map(|position| (seek.generation, position))
        } else {
            None
        }
    }

    fn frame_at_position(&self, position: Position, speed: f64) -> usize {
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

struct State {
    first_handle_id: iced_image::Id,
    index: usize,
    started: Instant,
    paused_elapsed: Option<Duration>,
    ended: bool,
    last_seek_generation: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum SeekOutcome {
    None,
    SameFrame,
    NewFrame(usize),
}

#[derive(Default)]
struct AdvanceOutcome {
    new_frame: Option<usize>,
    last_frame_completed: bool,
    next_redraw_in: Option<Duration>,
}

impl State {
    fn new(frames: &Frames, paused: bool, now: Instant) -> Self {
        Self {
            first_handle_id: frames.first().handle.id(),
            index: 0,
            started: now,
            paused_elapsed: paused.then_some(Duration::ZERO),
            ended: false,
            last_seek_generation: frames.initial_seek_generation(),
        }
    }

    fn sync_pause(&mut self, paused: bool, now: Instant) {
        if paused {
            if self.paused_elapsed.is_none() {
                self.paused_elapsed = Some(now.duration_since(self.started));
            }
        } else if let Some(elapsed) = self.paused_elapsed.take() {
            self.started = now.checked_sub(elapsed).unwrap_or(now);
        }
    }

    fn apply_seek(
        &mut self,
        frames: &Frames,
        speed: f64,
        paused: bool,
        now: Option<Instant>,
    ) -> SeekOutcome {
        let Some((generation, position)) = frames.pending_seek(self.last_seek_generation) else {
            return SeekOutcome::None;
        };
        self.last_seek_generation = generation;

        let index = frames.frame_at_position(position, speed);
        let changed = self.index != index;

        self.index = index;
        self.started = now.unwrap_or_else(Instant::now);
        self.ended = false;
        self.paused_elapsed = paused.then_some(Duration::ZERO);

        if changed {
            SeekOutcome::NewFrame(index)
        } else {
            SeekOutcome::SameFrame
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
                return AdvanceOutcome::default();
            }

            self.ended = false;
            self.index = (self.index + 1) % frames.len();
            self.started = now;

            return AdvanceOutcome {
                new_frame: Some(self.index),
                next_redraw_in: Some(apply_speed(frames[self.index].delay, speed)),
                ..Default::default()
            };
        }

        let mut remaining = now.duration_since(self.started);
        let first_delay = apply_speed(frames[self.index].delay, speed);

        if remaining < first_delay {
            return AdvanceOutcome {
                next_redraw_in: Some(first_delay - remaining),
                ..Default::default()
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
                    self.started = now;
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

        self.index = index;
        self.started = now.checked_sub(remaining).unwrap_or(now);

        let next_delay = apply_speed(frames[index].delay, speed);
        let wait = next_delay.saturating_sub(remaining);

        AdvanceOutcome {
            new_frame: Some(index),
            last_frame_completed: completed_last_frame,
            next_redraw_in: Some(wait),
        }
    }
}

/// A frame that displays an image while keeping aspect ratio
#[derive(ignorable::Debug)]
pub struct MovingPicture<'a, Message> {
    frames: &'a Frames,
    width: Length,
    height: Length,
    crop: Option<Rectangle<u32>>,
    border_radius: Radius,
    content_fit: ContentFit,
    filter_method: FilterMethod,
    rotation: Rotation,
    opacity: f32,
    scale: f32,
    expand: bool,
    paused: bool,
    looping: bool,
    speed: f64,
    #[ignored(Debug)]
    on_new_frame: Option<Box<dyn Fn(usize) -> Message + 'a>>,
    #[ignored(Debug)]
    on_last_frame: Option<Box<dyn Fn() -> Message + 'a>>,
}

impl<'a, Message> MovingPicture<'a, Message> {
    /// Creates a new [`MovingPicture`] with the given [`Frames`]
    pub fn new(frames: &'a Frames) -> Self {
        MovingPicture {
            frames,
            width: Length::Shrink,
            height: Length::Shrink,
            crop: None,
            border_radius: Radius::default(),
            content_fit: ContentFit::default(),
            filter_method: FilterMethod::default(),
            rotation: Rotation::default(),
            opacity: 1.0,
            scale: 1.0,
            expand: false,
            paused: false,
            looping: true,
            speed: DEFAULT_SPEED,
            on_new_frame: None,
            on_last_frame: None,
        }
    }

    /// Sets the width of the boundaries.
    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = width.into();
        self
    }

    /// Sets the height of the boundaries.
    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.height = height.into();
        self
    }

    /// Sets whether to fill as much available space as possible while keeping
    /// aspect ratio and without allocating extra space on [`Length::Shrink`] axes.
    pub fn expand(mut self, expand: bool) -> Self {
        self.expand = expand;
        self
    }

    /// Sets the [`ContentFit`] of the [`MovingPicture`].
    ///
    /// Defaults to [`ContentFit::Contain`]
    pub fn content_fit(mut self, content_fit: ContentFit) -> Self {
        self.content_fit = content_fit;
        self
    }

    /// Sets the [`FilterMethod`] of the [`MovingPicture`].
    pub fn filter_method(mut self, filter_method: FilterMethod) -> Self {
        self.filter_method = filter_method;
        self
    }

    /// Applies the given [`Rotation`] to the [`MovingPicture`].
    pub fn rotation(mut self, rotation: impl Into<Rotation>) -> Self {
        self.rotation = rotation.into();
        self
    }

    /// Sets the [`Radius`] of the [`MovingPicture`].
    pub fn border_radius(mut self, radius: impl Into<Radius>) -> Self {
        self.border_radius = radius.into();
        self
    }

    /// Sets the opacity of the [`MovingPicture`].
    ///
    /// It should be in the [0.0, 1.0] range—`0.0` meaning completely transparent,
    /// and `1.0` meaning completely opaque.
    pub fn opacity(mut self, opacity: impl Into<f32>) -> Self {
        self.opacity = opacity.into();
        self
    }

    /// Sets the scale factor drawn from the center.
    pub fn scale(mut self, scale: f32) -> Self {
        self.scale = scale;
        self
    }

    /// Crops the image to the given [`Rectangle`] region in absolute coordinates
    /// before applying transformations or [`ContentFit`].
    pub fn crop(mut self, region: Rectangle<u32>) -> Self {
        self.crop = Some(region);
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
    pub fn on_new_frame(mut self, f: impl Fn(usize) -> Message + 'a) -> Self {
        self.on_new_frame = Some(Box::new(f));
        self
    }

    /// Sets message to emit after playing the last frame.
    pub fn on_last_frame(mut self, f: impl Fn() -> Message + 'a) -> Self {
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
        tree::State::new(State::new(self.frames, self.paused, Instant::now()))
    }

    fn diff(&self, tree: &mut Tree) {
        let state = tree.state.downcast_mut::<State>();
        let first = self.frames.first();

        if state.first_handle_id != first.handle.id() {
            *state = State::new(self.frames, self.paused, Instant::now());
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
            self.crop,
            self.content_fit,
            self.rotation,
            self.expand,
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
        let redraw_now = match event {
            Event::Window(window::Event::RedrawRequested(now)) => Some(*now),
            _ => None,
        };

        match state.apply_seek(self.frames, self.speed, self.paused, redraw_now) {
            SeekOutcome::None => {}
            outcome => {
                if let SeekOutcome::NewFrame(index) = outcome {
                    if let Some(f) = &self.on_new_frame {
                        shell.publish(f(index));
                    }
                }

                if redraw_now.is_none() {
                    shell.request_redraw();
                }
            }
        }

        if self.paused {
            return;
        }

        if let Some(now) = redraw_now {
            let outcome = state.advance(&self.frames.frames, now, self.speed, self.looping);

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
            &self.frames.frames[state.index].handle,
            self.crop,
            self.border_radius,
            self.content_fit,
            self.filter_method,
            self.rotation,
            self.opacity,
            self.scale,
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

    fn test_frames_struct(delays_ms: &[u64]) -> Frames {
        Frames {
            frames: test_frames(delays_ms).into(),
            seek: Mutex::new(SeekState::default()),
        }
    }

    fn test_state(frames: &[Frame], t0: Instant) -> State {
        State {
            first_handle_id: frames[0].handle.id(),
            index: 0,
            started: t0,
            paused_elapsed: None,
            ended: false,
            last_seek_generation: 0,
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
            t_resume.duration_since(state.started),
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
        assert_eq!(state.started, t0 + Duration::from_millis(20));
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
        assert_eq!(state.started, t3);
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

    #[test_case(Position::Time(Duration::from_millis(0)), DEFAULT_SPEED => 0 ; "t0_1x")]
    #[test_case(Position::Time(Duration::from_millis(100)), DEFAULT_SPEED => 1 ; "t100_1x")]
    #[test_case(Position::Time(Duration::from_millis(100)), 2.0 => 2 ; "t100_2x")]
    #[test_case(Position::Time(Duration::from_millis(150)), 2.0 => 3 ; "t150_2x")]
    #[test_case(Position::Time(Duration::from_millis(400)), 0.5 => 2 ; "t400_half")]
    #[test_case(Position::Time(Duration::from_secs(10)), DEFAULT_SPEED => 3 ; "past_end_clamped")]
    #[test_case(Position::Frame(2), DEFAULT_SPEED => 2 ; "frame_in_range")]
    #[test_case(Position::Frame(99), DEFAULT_SPEED => 3 ; "frame_clamped")]
    fn seek_resolves_position_with_speed(position: Position, speed: f64) -> usize {
        let frames = test_frames_struct(&[100, 100, 100, 100]);
        frames.frame_at_position(position, speed)
    }

    #[test]
    fn seek_reaches_multiple_widgets_sharing_frames() {
        let frames = test_frames_struct(&[100, 100, 100, 100]);
        let t0 = Instant::now();
        let mut state_a = State::new(&frames, false, t0);
        let mut state_b = State::new(&frames, false, t0);

        frames.seek(Position::Frame(2));

        let t1 = t0 + Duration::from_millis(50);
        assert_eq!(
            state_a.apply_seek(&frames, DEFAULT_SPEED, false, Some(t1)),
            SeekOutcome::NewFrame(2)
        );
        assert_eq!(
            state_b.apply_seek(&frames, DEFAULT_SPEED, false, Some(t1)),
            SeekOutcome::NewFrame(2)
        );
        assert_eq!(state_a.index, 2);
        assert_eq!(state_b.index, 2);

        // Neither widget re-applies the same seek.
        assert_eq!(
            state_a.apply_seek(&frames, DEFAULT_SPEED, false, Some(t1)),
            SeekOutcome::None
        );
        assert_eq!(
            state_b.apply_seek(&frames, DEFAULT_SPEED, false, Some(t1)),
            SeekOutcome::None
        );
    }

    #[test]
    fn seek_to_current_frame_resets_timer_and_ended() {
        let frames = test_frames_struct(&[100, 100]);
        let t0 = Instant::now();
        let mut state = State::new(&frames, false, t0);

        // Play to end without looping.
        let t1 = t0 + Duration::from_millis(300);
        state.advance(&frames.frames, t1, DEFAULT_SPEED, false);
        assert_eq!(state.index, 1);
        assert!(state.ended);

        // Seek to the same last frame: clears `ended` and resets `started` without duplicate index change.
        frames.seek(Position::Frame(1));
        let t2 = t1 + Duration::from_millis(50);
        assert_eq!(
            state.apply_seek(&frames, DEFAULT_SPEED, false, Some(t2)),
            SeekOutcome::SameFrame
        );
        assert_eq!(state.index, 1);
        assert!(!state.ended);
        assert_eq!(state.started, t2);
    }

    #[test]
    fn seek_before_mount_applies_once_and_stale_seek_ignored_on_remount() {
        let frames = test_frames_struct(&[100, 100, 100]);
        frames.seek(Position::Frame(2));

        // Cloning before mount preserves the pending seek.
        let cloned = frames.clone();
        let t0 = Instant::now();
        let mut cloned_state = State::new(&cloned, false, t0);
        assert_eq!(
            cloned_state.apply_seek(&cloned, DEFAULT_SPEED, false, Some(t0)),
            SeekOutcome::NewFrame(2)
        );

        // First mount sees the pre-mount seek.
        let mut first_state = State::new(&frames, false, t0);
        assert_eq!(
            first_state.apply_seek(&frames, DEFAULT_SPEED, false, Some(t0)),
            SeekOutcome::NewFrame(2)
        );

        // Later remount starts cleanly at frame 0 instead of replaying the stale seek.
        let mut remounted_state = State::new(&frames, false, t0);
        assert_eq!(
            remounted_state.apply_seek(&frames, DEFAULT_SPEED, false, Some(t0)),
            SeekOutcome::None
        );
        assert_eq!(remounted_state.index, 0);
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
}
