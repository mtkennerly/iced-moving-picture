//! Display a moving picture in your user interface
use std::time::{Duration, Instant};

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

use crate::{
    decode::Frame,
    frames::{apply_speed, Frames, DEFAULT_SPEED},
};

const MAX_REDRAW_WAIT: Duration = Duration::from_secs(60 * 60 * 24);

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
            let outcome = state.advance(self.frames.slice(), now, self.speed, self.looping);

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
            &self.frames.slice()[state.index].handle,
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
    use super::*;
    use crate::Position;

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
        Frames::from_raw(test_frames(delays_ms))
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
        state.advance(frames.slice(), t1, DEFAULT_SPEED, false);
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
}
