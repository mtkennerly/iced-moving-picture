//! Display a moving picture in your user interface
use std::{
    io,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use iced_runtime::Task;
use iced_widget::core::{
    border::Radius,
    image::{self as iced_image, FilterMethod, Handle, Image},
    layout,
    mouse::Cursor,
    renderer,
    widget::{tree, Tree},
    window, Clipboard, ContentFit, Element, Event, Layout, Length, Point, Rectangle, Rotation,
    Shell, Size, Vector, Widget,
};
use image::{
    codecs::{gif, png, webp},
    AnimationDecoder,
};

#[cfg(not(feature = "tokio"))]
use iced_futures::futures::{AsyncRead, AsyncReadExt};
#[cfg(feature = "tokio")]
use tokio::io::{AsyncRead, AsyncReadExt};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Apng,
    Avif,
    Gif,
    Jxl,
    WebP,
}

impl Format {
    fn detect(bytes: &[u8]) -> Option<Self> {
        match infer::get(bytes)?.mime_type() {
            "image/png" => Some(Self::Apng),
            "image/avif" => Some(Self::Avif),
            "image/gif" => Some(Self::Gif),
            "image/jxl" => Some(Self::Jxl),
            "image/webp" => Some(Self::WebP),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Apng => "APNG",
            Self::Avif => "AVIF",
            Self::Gif => "GIF",
            Self::Jxl => "JXL",
            Self::WebP => "WebP",
        }
    }
}

/// Checks whether the file at `path` is a supported animated image without decoding the full animation.
pub fn is_animated_path(path: impl AsRef<Path>) -> Result<bool, Error> {
    let file = std::fs::File::open(path)?;
    is_animated_reader(io::BufReader::new(file))
}

/// Checks whether `reader` contains a supported animated image without decoding the full animation.
pub fn is_animated_reader<R: io::BufRead + io::Seek>(mut reader: R) -> Result<bool, Error> {
    let start = reader.stream_position()?;
    let mut header = [0u8; 64];
    let mut read = 0;
    while read < header.len() {
        match reader.read(&mut header[read..])? {
            0 => break,
            n => read += n,
        }
    }
    reader.seek(io::SeekFrom::Start(start))?;

    match Format::detect(&header[..read]) {
        Some(Format::Apng) => Ok(png::PngDecoder::new(reader)?.is_apng()?),
        #[cfg(feature = "avif")]
        Some(Format::Avif) => is_animated_avif(reader),
        #[cfg(not(feature = "avif"))]
        Some(Format::Avif) => Ok(false),
        Some(Format::Gif) => {
            let decoder = gif::GifDecoder::new(reader)?;
            let mut frames = decoder.into_frames();
            let first = frames.next().transpose()?;
            let second = frames.next().transpose()?;
            Ok(first.is_some() && second.is_some())
        }
        #[cfg(feature = "jxl")]
        Some(Format::Jxl) => is_animated_jxl(reader),
        #[cfg(not(feature = "jxl"))]
        Some(Format::Jxl) => Ok(false),
        Some(Format::WebP) => Ok(webp::WebPDecoder::new(reader)?.has_animation()),
        None => Ok(false),
    }
}

/// Checks whether `bytes` contains a supported animated image without decoding the full animation.
pub fn is_animated_bytes(bytes: &[u8]) -> Result<bool, Error> {
    // AVIF parsing requires `&[u8]` rather than `io::Read`; handle it directly
    // to avoid copying `bytes` into a `Vec` inside `is_animated_reader`.
    #[cfg(feature = "avif")]
    if Format::detect(bytes) == Some(Format::Avif) {
        return is_animated_avif_bytes(bytes);
    }

    is_animated_reader(io::Cursor::new(bytes))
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
    first: Frame,
    #[ignored(Debug)]
    frames: Vec<Frame>,
    pending_seek: Mutex<Option<usize>>,
}

impl Frames {
    /// Load [`Frames`] from the supplied path
    pub fn load_from_path(path: impl AsRef<Path>) -> Task<Result<Frames, Error>> {
        #[cfg(feature = "tokio")]
        use tokio::fs::File;
        #[cfg(feature = "tokio")]
        use tokio::io::BufReader;

        #[cfg(not(feature = "tokio"))]
        use async_fs::File;
        #[cfg(not(feature = "tokio"))]
        use iced_futures::futures::io::BufReader;

        let path = path.as_ref().to_path_buf();

        let f = async move {
            let reader = BufReader::new(File::open(path).await?);

            Self::from_reader(reader).await
        };

        Task::perform(f, std::convert::identity)
    }

    /// Decode [`Frames`] from the supplied async reader
    pub async fn from_reader<R: AsyncRead>(reader: R) -> Result<Self, Error> {
        use iced_futures::futures::pin_mut;

        pin_mut!(reader);

        let mut bytes = vec![];

        reader.read_to_end(&mut bytes).await?;

        Self::from_bytes(bytes)
    }

    /// Decode [`Frames`] from the supplied bytes
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, Error> {
        let Some(format) = Format::detect(&bytes) else {
            let hint = match infer::get(&bytes) {
                Some(kind) => image::error::ImageFormatHint::Name(kind.mime_type().into()),
                None => image::error::ImageFormatHint::Unknown,
            };
            return Err(image::ImageError::Unsupported(
                image::error::UnsupportedError::from_format_and_kind(
                    hint.clone(),
                    image::error::UnsupportedErrorKind::Format(hint),
                ),
            )
            .into());
        };

        let frames = match format {
            Format::Apng => collect_frames(png::PngDecoder::new(io::Cursor::new(bytes))?.apng()?)?,
            #[cfg(feature = "avif")]
            Format::Avif => decode_avif(&bytes)?,
            #[cfg(not(feature = "avif"))]
            Format::Avif => return Err(unsupported_feature_err(format, "avif")),
            Format::Gif => collect_frames(gif::GifDecoder::new(io::Cursor::new(bytes))?)?,
            #[cfg(feature = "jxl")]
            Format::Jxl => decode_jxl(bytes)?,
            #[cfg(not(feature = "jxl"))]
            Format::Jxl => return Err(unsupported_feature_err(format, "jxl")),
            Format::WebP => {
                let mut decoder = webp::WebPDecoder::new(io::Cursor::new(bytes))?;
                if decoder.has_animation() {
                    // `image-webp` defaults `background_color` to `None`, which skips clearing
                    // frames with `dispose = background`. Match browser behavior by clearing to
                    // transparent.
                    decoder.set_background_color(image::Rgba([0, 0, 0, 0]))?;
                }
                collect_frames(decoder)?
            }
        };

        if frames.len() < 2 {
            return Err(decode_err(format, "Image is not animated"));
        }

        let first = frames[0].clone();

        Ok(Frames {
            first,
            frames,
            pending_seek: Mutex::new(None),
        })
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
            first: self.first.clone(),
            frames: self.frames.clone(),
            pending_seek: Mutex::new(None),
        }
    }
}

#[derive(Clone)]
struct Frame {
    delay: Duration,
    handle: iced_image::Handle,
}

impl From<image::Frame> for Frame {
    fn from(frame: image::Frame) -> Self {
        let (width, height) = frame.buffer().dimensions();

        let delay = frame.delay().into();

        let handle = iced_image::Handle::from_rgba(width, height, frame.into_buffer().into_vec());

        Self { delay, handle }
    }
}

fn collect_frames<'a>(decoder: impl AnimationDecoder<'a>) -> Result<Vec<Frame>, image::ImageError> {
    decoder
        .into_frames()
        .map(|result| result.map(Frame::from))
        .collect()
}

fn decode_err(format: Format, err: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Error {
    image::ImageError::Decoding(image::error::DecodingError::new(
        image::error::ImageFormatHint::Name(format.name().into()),
        err,
    ))
    .into()
}

#[cfg(not(all(feature = "avif", feature = "jxl")))]
fn unsupported_feature_err(format: Format, feature: &str) -> Error {
    image::ImageError::Unsupported(image::error::UnsupportedError::from_format_and_kind(
        image::error::ImageFormatHint::Name(format.name().into()),
        image::error::UnsupportedErrorKind::GenericFeature(format!(
            "{} support requires the '{feature}' feature",
            format.name(),
        )),
    ))
    .into()
}

#[cfg(any(feature = "avif", feature = "jxl"))]
fn unpremultiply_rgba8(rgba: &mut [u8]) {
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a == 0 {
            px[..3].fill(0);
        } else if a < 255 {
            let a16 = u16::from(a);
            for c in &mut px[..3] {
                *c = ((u16::from(*c) * 255 + a16 / 2) / a16).min(255) as u8;
            }
        }
    }
}

#[cfg(feature = "avif")]
fn is_animated_avif_bytes(bytes: &[u8]) -> Result<bool, Error> {
    let info =
        av1oxide::avif::parse_sequence_info(bytes).map_err(|err| decode_err(Format::Avif, err))?;
    Ok(info.frame_count > 1)
}

#[cfg(feature = "avif")]
fn is_animated_avif<R: io::Read>(mut reader: R) -> Result<bool, Error> {
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    is_animated_avif_bytes(&bytes)
}

#[cfg(feature = "avif")]
fn decode_avif(bytes: &[u8]) -> Result<Vec<Frame>, Error> {
    let mut decoder = av1oxide::avif::AvifSequenceDecoder::new(bytes)
        .map_err(|err| decode_err(Format::Avif, err))?;
    if decoder.frame_count() <= 1 {
        return Ok(Vec::new());
    }

    let premultiplied = decoder.info().premultiplied_alpha;
    let mut frames = Vec::with_capacity(decoder.frame_count());

    while let Some(frame) = decoder
        .next_frame()
        .map_err(|err| decode_err(Format::Avif, err))?
    {
        let delay = Duration::try_from_secs_f64(frame.duration_sec).unwrap_or(Duration::ZERO);
        let mut rgba = frame
            .image
            .to_rgba8()
            .map_err(|err| decode_err(Format::Avif, err))?;
        if premultiplied {
            unpremultiply_rgba8(&mut rgba.pixels);
        }

        let handle = iced_image::Handle::from_rgba(rgba.width, rgba.height, rgba.pixels);
        frames.push(Frame { delay, handle });
    }

    Ok(frames)
}

#[cfg(feature = "jxl")]
fn is_animated_jxl<R: io::Read>(mut reader: R) -> Result<bool, Error> {
    let mut uninit = jxl_oxide::JxlImage::builder().build_uninit();
    let mut buf = vec![0u8; 4096];
    let mut valid = 0;

    let image = loop {
        if valid == buf.len() {
            buf.resize(buf.len() * 2, 0);
        }
        let count = reader.read(&mut buf[valid..])?;
        if count == 0 {
            return Err(decode_err(
                Format::Jxl,
                io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "reader ended before parsing image header",
                ),
            ));
        }
        valid += count;
        let consumed = uninit
            .feed_bytes(&buf[..valid])
            .map_err(|err| decode_err(Format::Jxl, err))?;
        buf.copy_within(consumed..valid, 0);
        valid -= consumed;

        match uninit
            .try_init()
            .map_err(|err| decode_err(Format::Jxl, err))?
        {
            jxl_oxide::InitializeResult::NeedMoreData(next) => {
                uninit = next;
            }
            jxl_oxide::InitializeResult::Initialized(image) => {
                break image;
            }
        }
    };

    Ok(image.image_header().metadata.animation.is_some())
}

#[cfg(feature = "jxl")]
fn decode_jxl(bytes: Vec<u8>) -> Result<Vec<Frame>, Error> {
    let mut decoder = jxl_oxide::JxlImage::builder()
        .read(io::Cursor::new(bytes))
        .map_err(|err| decode_err(Format::Jxl, err))?;

    let Some(animation) = &decoder.image_header().metadata.animation else {
        return Ok(Vec::new());
    };
    let secs_per_tick = f64::from(animation.tps_denominator) / f64::from(animation.tps_numerator);

    let alpha_associated = decoder
        .image_header()
        .metadata
        .ec_info
        .iter()
        .find_map(|ec| ec.alpha_associated())
        .unwrap_or(false);

    decoder.request_color_encoding(jxl_oxide::EnumColourEncoding::srgb(
        jxl_oxide::RenderingIntent::Relative,
    ));

    let keyframe_count = decoder.num_loaded_keyframes();
    let mut frames = Vec::with_capacity(keyframe_count);

    for idx in 0..keyframe_count {
        let render = decoder
            .render_frame(idx)
            .map_err(|err| decode_err(Format::Jxl, err))?;
        let delay = Duration::try_from_secs_f64(f64::from(render.duration()) * secs_per_tick)
            .unwrap_or(Duration::ZERO);

        let mut stream = render.stream();
        let width = stream.width();
        let height = stream.height();
        let channels = stream.channels() as usize;
        let pixel_count = width as usize * height as usize;

        let mut raw = vec![0u8; pixel_count * channels];
        stream.write_to_buffer(&mut raw);

        let mut rgba = match channels {
            4 => raw,
            3 => {
                let mut rgba = Vec::with_capacity(pixel_count * 4);
                for &[r, g, b] in raw.as_chunks::<3>().0 {
                    rgba.extend_from_slice(&[r, g, b, 255]);
                }
                rgba
            }
            2 => {
                let mut rgba = Vec::with_capacity(pixel_count * 4);
                for &[y, a] in raw.as_chunks::<2>().0 {
                    rgba.extend_from_slice(&[y, y, y, a]);
                }
                rgba
            }
            1 => {
                let mut rgba = Vec::with_capacity(pixel_count * 4);
                for &y in &raw {
                    rgba.extend_from_slice(&[y, y, y, 255]);
                }
                rgba
            }
            _ => {
                return Err(decode_err(
                    Format::Jxl,
                    format!("Unsupported JXL channel count: {channels}"),
                ));
            }
        };

        if alpha_associated {
            unpremultiply_rgba8(&mut rgba);
        }

        let handle = iced_image::Handle::from_rgba(width, height, rgba);
        frames.push(Frame { delay, handle });
    }

    Ok(frames)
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
        tree::State::new(State {
            first_handle_id: self.frames.first.handle.id(),
            index: 0,
            current: self.frames.first.clone().into(),
            paused_elapsed: self.paused.then_some(Duration::ZERO),
            ended: false,
        })
    }

    fn diff(&self, tree: &mut Tree) {
        let state = tree.state.downcast_mut::<State>();

        if state.first_handle_id != self.frames.first.handle.id() {
            *state = State {
                first_handle_id: self.frames.first.handle.id(),
                index: 0,
                current: self.frames.first.clone().into(),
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
            &self.frames.first.handle,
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

        // Pulled from iced_native::widget::<Image as Widget>::draw
        //
        // TODO: export iced_native::widget::image::draw as standalone function
        if let Some(Size { width, height }) = renderer.measure_image(&state.current.frame.handle) {
            let image_size = Size::new(width as f32, height as f32);
            let rotated_size = self.rotation.apply(image_size);

            let bounds = layout.bounds();
            let adjusted_fit = self.content_fit.fit(rotated_size, bounds.size());

            let scale = Vector::new(
                adjusted_fit.width / rotated_size.width,
                adjusted_fit.height / rotated_size.height,
            );

            let final_size = image_size * scale;

            let position = match self.content_fit {
                ContentFit::None => Point::new(
                    bounds.x + (rotated_size.width - adjusted_fit.width) / 2.0,
                    bounds.y + (rotated_size.height - adjusted_fit.height) / 2.0,
                ),
                _ => Point::new(
                    bounds.center_x() - final_size.width / 2.0,
                    bounds.center_y() - final_size.height / 2.0,
                ),
            };

            let drawing_bounds = Rectangle::new(position, final_size);

            let render = |renderer: &mut Renderer| {
                renderer.draw_image(
                    Image {
                        handle: state.current.frame.handle.clone(),
                        filter_method: self.filter_method,
                        rotation: self.rotation.radians(),
                        border_radius: self.border_radius,
                        opacity: self.opacity,
                        snap: true,
                    },
                    drawing_bounds,
                    drawing_bounds,
                );
            };

            if adjusted_fit.width > bounds.width || adjusted_fit.height > bounds.height {
                renderer.with_layer(bounds, render);
            } else {
                render(renderer);
            }
        }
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
    use std::path::PathBuf;

    use image::ImageEncoder;

    use super::*;

    fn asset_path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join(name)
    }

    fn asset_bytes(name: &str) -> Vec<u8> {
        std::fs::read(asset_path(name)).unwrap()
    }

    fn static_png_bytes() -> Vec<u8> {
        let mut bytes = Vec::new();
        png::PngEncoder::new(&mut bytes)
            .write_image(&[255, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        bytes
    }

    fn static_gif_bytes() -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = gif::GifEncoder::new(&mut bytes);
            encoder
                .encode(&[255, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
                .unwrap();
        }
        bytes
    }

    fn static_webp_bytes() -> Vec<u8> {
        let mut bytes = Vec::new();
        webp::WebPEncoder::new_lossless(&mut bytes)
            .encode(&[255, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        bytes
    }

    fn static_jxl_bytes() -> Vec<u8> {
        // Minimal valid static JPEG XL codestream.
        vec![
            0xff, 0x0a, 0x30, 0x54, 0x10, 0x09, 0x08, 0x06, 0x01, 0x00, 0x78, 0x00, 0x4b, 0x38,
            0x41, 0x3c, 0xb6, 0x3a, 0x51, 0xfe, 0x00, 0x47, 0x1e, 0xa0, 0x85, 0xb8, 0x27, 0x1a,
            0x48, 0x45, 0x84, 0x1b, 0x71, 0x4f, 0xa8, 0x3e, 0x8e, 0x30, 0x03, 0x92, 0x84, 0x01,
        ]
    }

    fn static_avif_bytes() -> Vec<u8> {
        // Minimal valid 1x1 static AVIF (from AOMediaCodec/libavif white_1x1.avif).
        vec![
            0x00, 0x00, 0x00, 0x20, 0x66, 0x74, 0x79, 0x70, 0x61, 0x76, 0x69, 0x66, 0x00, 0x00,
            0x00, 0x00, 0x61, 0x76, 0x69, 0x66, 0x6d, 0x69, 0x66, 0x31, 0x6d, 0x69, 0x61, 0x66,
            0x4d, 0x41, 0x31, 0x41, 0x00, 0x00, 0x00, 0xf2, 0x6d, 0x65, 0x74, 0x61, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x28, 0x68, 0x64, 0x6c, 0x72, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x70, 0x69, 0x63, 0x74, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x6c, 0x69, 0x62, 0x61, 0x76, 0x69, 0x66, 0x00,
            0x00, 0x00, 0x00, 0x0e, 0x70, 0x69, 0x74, 0x6d, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
            0x00, 0x00, 0x00, 0x1e, 0x69, 0x6c, 0x6f, 0x63, 0x00, 0x00, 0x00, 0x00, 0x44, 0x00,
            0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x01, 0x1a, 0x00, 0x00,
            0x00, 0x17, 0x00, 0x00, 0x00, 0x28, 0x69, 0x69, 0x6e, 0x66, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x01, 0x00, 0x00, 0x00, 0x1a, 0x69, 0x6e, 0x66, 0x65, 0x02, 0x00, 0x00, 0x00,
            0x00, 0x01, 0x00, 0x00, 0x61, 0x76, 0x30, 0x31, 0x43, 0x6f, 0x6c, 0x6f, 0x72, 0x00,
            0x00, 0x00, 0x00, 0x6a, 0x69, 0x70, 0x72, 0x70, 0x00, 0x00, 0x00, 0x4b, 0x69, 0x70,
            0x63, 0x6f, 0x00, 0x00, 0x00, 0x14, 0x69, 0x73, 0x70, 0x65, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x10, 0x70, 0x69,
            0x78, 0x69, 0x00, 0x00, 0x00, 0x00, 0x03, 0x08, 0x08, 0x08, 0x00, 0x00, 0x00, 0x0c,
            0x61, 0x76, 0x31, 0x43, 0x81, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x13, 0x63, 0x6f,
            0x6c, 0x72, 0x6e, 0x63, 0x6c, 0x78, 0x00, 0x01, 0x00, 0x0d, 0x00, 0x06, 0x80, 0x00,
            0x00, 0x00, 0x17, 0x69, 0x70, 0x6d, 0x61, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x01, 0x00, 0x01, 0x04, 0x01, 0x02, 0x83, 0x04, 0x00, 0x00, 0x00, 0x1f, 0x6d, 0x64,
            0x61, 0x74, 0x12, 0x00, 0x0a, 0x07, 0x38, 0x00, 0x06, 0x10, 0x10, 0xd0, 0x69, 0x32,
            0x0a, 0x1f, 0xf0, 0x3f, 0xff, 0xff, 0xc4, 0x00, 0x00, 0xaf, 0x70,
        ]
    }

    #[test]
    fn decode_apng() {
        let frames = Frames::from_bytes(asset_bytes("3d2.png")).unwrap();

        assert_eq!(frames.len(), 80);
        assert!(frames.duration(DEFAULT_SPEED) > Duration::ZERO);
    }

    #[test]
    #[cfg(feature = "avif")]
    fn decode_avif() {
        let frames = Frames::from_bytes(asset_bytes("colors-animated.avif")).unwrap();

        assert!(frames.len() > 1);
        assert!(frames.duration(DEFAULT_SPEED) > Duration::ZERO);
    }

    #[test]
    #[cfg(not(feature = "avif"))]
    fn avif_without_feature_returns_error() {
        let err = Frames::from_bytes(asset_bytes("colors-animated.avif")).unwrap_err();
        assert!(matches!(err, Error::Image(_)));
    }

    #[test]
    fn decode_gif() {
        let frames = Frames::from_bytes(asset_bytes("rust-lang-ferris.gif")).unwrap();

        assert!(frames.len() > 1);
        assert!(frames.duration(DEFAULT_SPEED) > Duration::ZERO);
    }

    #[test]
    #[cfg(feature = "jxl")]
    fn decode_jxl() {
        let frames = Frames::from_bytes(asset_bytes("animation_icos4d.jxl")).unwrap();

        assert!(frames.len() > 1);
        assert!(frames.duration(DEFAULT_SPEED) > Duration::ZERO);
    }

    #[test]
    #[cfg(not(feature = "jxl"))]
    fn jxl_without_feature_returns_error() {
        let err = Frames::from_bytes(asset_bytes("animation_icos4d.jxl")).unwrap_err();
        assert!(matches!(err, Error::Image(_)));
    }

    #[test]
    fn decode_webp() {
        let frames = Frames::from_bytes(asset_bytes("bouncing-beach-ball.webp")).unwrap();

        assert_eq!(frames.len(), 20);
        assert!(frames.duration(DEFAULT_SPEED) > Duration::ZERO);

        let alpha_at = |frame: &Frame, x: u32, y: u32| -> u8 {
            match &frame.handle {
                Handle::Rgba { width, pixels, .. } => pixels[((y * *width + x) * 4 + 3) as usize],
                _ => panic!("expected RGBA frame handle"),
            }
        };

        // Frame 0 draws the ball at (50, 50); by frame 10 it has bounced to the top (y < 39)
        // after frame 9 (`dispose = background`, y = 2..99), so the lower region must be cleared.
        assert!(alpha_at(&frames.frames[0], 50, 50) > 0);
        for y in 40..99 {
            for x in 30..69 {
                assert_eq!(
                    alpha_at(&frames.frames[10], x, y),
                    0,
                    "stale pixel left behind at ({x}, {y}) after WebP frame disposal"
                );
            }
        }
    }

    #[test]
    fn static_gif_returns_error() {
        let err = Frames::from_bytes(static_gif_bytes()).unwrap_err();
        assert!(matches!(err, Error::Image(_)));
    }

    #[test]
    fn static_png_returns_error() {
        let err = Frames::from_bytes(static_png_bytes()).unwrap_err();
        assert!(matches!(err, Error::Image(_)));
    }

    #[test]
    #[cfg(feature = "avif")]
    fn static_avif_returns_error() {
        let err = Frames::from_bytes(static_avif_bytes()).unwrap_err();
        assert!(matches!(err, Error::Image(_)));
    }

    #[test]
    #[cfg(feature = "jxl")]
    fn static_jxl_returns_error() {
        let err = Frames::from_bytes(static_jxl_bytes()).unwrap_err();
        assert!(matches!(err, Error::Image(_)));
    }

    #[test]
    fn static_webp_returns_error() {
        let err = Frames::from_bytes(static_webp_bytes()).unwrap_err();
        assert!(matches!(err, Error::Image(_)));
    }

    #[test]
    fn unsupported_format_returns_error() {
        let err = Frames::from_bytes(b"not an image".to_vec()).unwrap_err();
        assert!(matches!(err, Error::Image(_)));
    }

    #[test]
    fn probe_animated_assets() {
        assert!(is_animated_path(asset_path("3d2.png")).unwrap());
        assert_eq!(
            is_animated_path(asset_path("colors-animated.avif")).unwrap(),
            cfg!(feature = "avif")
        );
        assert!(is_animated_path(asset_path("rust-lang-ferris.gif")).unwrap());
        assert!(is_animated_path(asset_path("bouncing-beach-ball.webp")).unwrap());
        assert_eq!(
            is_animated_path(asset_path("animation_icos4d.jxl")).unwrap(),
            cfg!(feature = "jxl")
        );
    }

    #[test]
    fn probe_static_and_unknown() {
        assert!(!is_animated_bytes(&static_png_bytes()).unwrap());
        assert!(!is_animated_bytes(&static_avif_bytes()).unwrap());
        assert!(!is_animated_bytes(&static_gif_bytes()).unwrap());
        assert!(!is_animated_bytes(&static_webp_bytes()).unwrap());
        assert!(!is_animated_bytes(&static_jxl_bytes()).unwrap());
        assert!(!is_animated_bytes(b"not an image").unwrap());
        assert!(!is_animated_bytes(b"").unwrap());
    }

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
