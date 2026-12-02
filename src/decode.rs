use std::{io, path::Path, time::Duration};

use iced_widget::core::image as iced_image;
use image::{
    codecs::{gif, png, webp},
    AnimationDecoder,
};

use crate::widget::moving_picture::Error;

const DEFAULT_FRAME_DELAY: Duration = Duration::from_millis(100);
const MIN_GIF_DELAY: Duration = Duration::from_millis(20);

fn normalize_delay(format: Format, delay: Duration) -> Duration {
    match format {
        // Match browser behavior: GIF delays of 0ms or 10ms default to 100ms.
        Format::Gif if delay < MIN_GIF_DELAY => DEFAULT_FRAME_DELAY,
        _ if delay.is_zero() => DEFAULT_FRAME_DELAY,
        _ => delay,
    }
}

#[derive(Clone)]
pub(crate) struct Frame {
    pub(crate) delay: Duration,
    pub(crate) handle: iced_image::Handle,
}

impl Frame {
    fn from_image(format: Format, frame: image::Frame) -> Self {
        let (width, height) = frame.buffer().dimensions();
        let delay = normalize_delay(format, frame.delay().into());
        let handle = iced_image::Handle::from_rgba(width, height, frame.into_buffer().into_vec());

        Self { delay, handle }
    }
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

    fn error(self, err: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Error {
        image::ImageError::Decoding(image::error::DecodingError::new(
            image::error::ImageFormatHint::Name(self.name().into()),
            err,
        ))
        .into()
    }

    #[cfg(not(all(feature = "avif", feature = "jxl")))]
    fn unsupported_feature(self, feature: &str) -> Error {
        image::ImageError::Unsupported(image::error::UnsupportedError::from_format_and_kind(
            image::error::ImageFormatHint::Name(self.name().into()),
            image::error::UnsupportedErrorKind::GenericFeature(format!(
                "{} support requires the '{feature}' feature",
                self.name(),
            )),
        ))
        .into()
    }
}

/// Checks whether the file at `path` is a supported animated image without decoding the full animation.
///
/// Note: when the `avif` feature is enabled, probing an AVIF file currently reads the file into
/// memory because `av1oxide` parses from `&[u8]`.
pub fn is_animated_path(path: impl AsRef<Path>) -> Result<bool, Error> {
    let file = std::fs::File::open(path)?;
    is_animated_reader(io::BufReader::new(file))
}

/// Checks whether `reader` contains a supported animated image without decoding the full animation.
///
/// Note: when the `avif` feature is enabled, probing an AVIF stream currently reads it to EOF
/// because `av1oxide` parses from `&[u8]`.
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
        Some(Format::Apng) => {
            let decoder = png::PngDecoder::new(reader)?;
            Ok(decoder.is_apng()? && has_multiple_frames(decoder.apng()?)?)
        }
        #[cfg(feature = "avif")]
        Some(Format::Avif) => avif::is_animated(reader),
        #[cfg(not(feature = "avif"))]
        Some(Format::Avif) => Ok(false),
        Some(Format::Gif) => Ok(has_multiple_frames(gif::GifDecoder::new(reader)?)?),
        #[cfg(feature = "jxl")]
        Some(Format::Jxl) => jxl::is_animated(reader),
        #[cfg(not(feature = "jxl"))]
        Some(Format::Jxl) => Ok(false),
        Some(Format::WebP) => {
            let decoder = webp::WebPDecoder::new(reader)?;
            Ok(decoder.has_animation() && has_multiple_frames(decoder)?)
        }
        None => Ok(false),
    }
}

/// Checks whether `bytes` contains a supported animated image without decoding the full animation.
pub fn is_animated_bytes(bytes: &[u8]) -> Result<bool, Error> {
    // AVIF parsing requires `&[u8]` rather than `io::Read`; handle it directly
    // to avoid copying `bytes` into a `Vec` inside `is_animated_reader`.
    #[cfg(feature = "avif")]
    if Format::detect(bytes) == Some(Format::Avif) {
        return avif::is_animated_bytes(bytes);
    }

    is_animated_reader(io::Cursor::new(bytes))
}

pub(crate) fn frames(bytes: &[u8]) -> Result<Vec<Frame>, Error> {
    let Some(format) = Format::detect(bytes) else {
        let hint = match infer::get(bytes) {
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
        Format::Apng => collect_frames(
            format,
            png::PngDecoder::new(io::Cursor::new(bytes))?.apng()?,
        )?,
        #[cfg(feature = "avif")]
        Format::Avif => avif::frames(bytes)?,
        #[cfg(not(feature = "avif"))]
        Format::Avif => return Err(format.unsupported_feature("avif")),
        Format::Gif => collect_frames(format, gif::GifDecoder::new(io::Cursor::new(bytes))?)?,
        #[cfg(feature = "jxl")]
        Format::Jxl => jxl::frames(bytes)?,
        #[cfg(not(feature = "jxl"))]
        Format::Jxl => return Err(format.unsupported_feature("jxl")),
        Format::WebP => {
            let mut decoder = webp::WebPDecoder::new(io::Cursor::new(bytes))?;
            if decoder.has_animation() {
                // `image-webp` defaults `background_color` to `None`, which skips clearing
                // frames with `dispose = background`. Match browser behavior by clearing to
                // transparent.
                decoder.set_background_color(image::Rgba([0, 0, 0, 0]))?;
            }
            collect_frames(format, decoder)?
        }
    };

    if frames.len() < 2 {
        return Err(format.error("Image is not animated"));
    }

    Ok(frames)
}

fn has_multiple_frames<'a>(decoder: impl AnimationDecoder<'a>) -> Result<bool, image::ImageError> {
    let mut frames = decoder.into_frames();
    Ok(frames.next().transpose()?.is_some() && frames.next().transpose()?.is_some())
}

fn collect_frames<'a>(
    format: Format,
    decoder: impl AnimationDecoder<'a>,
) -> Result<Vec<Frame>, image::ImageError> {
    decoder
        .into_frames()
        .map(|result| result.map(|frame| Frame::from_image(format, frame)))
        .collect()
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
mod avif {
    use std::{io, time::Duration};

    use iced_widget::core::image as iced_image;

    use super::{normalize_delay, unpremultiply_rgba8, Error, Format, Frame};

    pub(super) fn is_animated_bytes(bytes: &[u8]) -> Result<bool, Error> {
        let info =
            av1oxide::avif::parse_sequence_info(bytes).map_err(|err| Format::Avif.error(err))?;
        Ok(info.frame_count > 1)
    }

    pub(super) fn is_animated<R: io::Read>(mut reader: R) -> Result<bool, Error> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes)?;
        is_animated_bytes(&bytes)
    }

    pub(super) fn frames(bytes: &[u8]) -> Result<Vec<Frame>, Error> {
        let mut decoder = av1oxide::avif::AvifSequenceDecoder::new(bytes)
            .map_err(|err| Format::Avif.error(err))?;
        if decoder.frame_count() <= 1 {
            return Ok(Vec::new());
        }

        let premultiplied = decoder.info().premultiplied_alpha;
        let mut frames = Vec::with_capacity(decoder.frame_count());

        while let Some(frame) = decoder
            .next_frame()
            .map_err(|err| Format::Avif.error(err))?
        {
            let delay = normalize_delay(
                Format::Avif,
                Duration::try_from_secs_f64(frame.duration_sec).unwrap_or(Duration::ZERO),
            );
            let mut rgba = frame
                .image
                .to_rgba8()
                .map_err(|err| Format::Avif.error(err))?;
            if premultiplied {
                unpremultiply_rgba8(&mut rgba.pixels);
            }

            let handle = iced_image::Handle::from_rgba(rgba.width, rgba.height, rgba.pixels);
            frames.push(Frame { delay, handle });
        }

        Ok(frames)
    }
}

#[cfg(feature = "jxl")]
mod jxl {
    use std::{io, time::Duration};

    use iced_widget::core::image as iced_image;

    use super::{normalize_delay, unpremultiply_rgba8, Error, Format, Frame};

    pub(super) fn is_animated<R: io::Read>(mut reader: R) -> Result<bool, Error> {
        fn read_more(
            reader: &mut impl io::Read,
            buf: &mut Vec<u8>,
            valid: &mut usize,
        ) -> io::Result<usize> {
            if *valid == buf.len() {
                buf.resize(buf.len() * 2, 0);
            }
            let count = reader.read(&mut buf[*valid..])?;
            *valid += count;
            Ok(count)
        }

        fn feed(
            buf: &mut [u8],
            valid: &mut usize,
            f: impl FnOnce(&[u8]) -> jxl_oxide::Result<usize>,
        ) -> Result<(), Error> {
            let consumed = f(&buf[..*valid]).map_err(|err| Format::Jxl.error(err))?;
            buf.copy_within(consumed..*valid, 0);
            *valid -= consumed;
            Ok(())
        }

        let mut uninit = jxl_oxide::JxlImage::builder().build_uninit();
        let mut buf = vec![0u8; 4096];
        let mut valid = 0;

        let mut image = loop {
            if read_more(&mut reader, &mut buf, &mut valid)? == 0 {
                return Err(Format::Jxl.error(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "reader ended before parsing image header",
                )));
            }
            feed(&mut buf, &mut valid, |data| uninit.feed_bytes(data))?;

            match uninit.try_init().map_err(|err| Format::Jxl.error(err))? {
                jxl_oxide::InitializeResult::NeedMoreData(next) => {
                    uninit = next;
                }
                jxl_oxide::InitializeResult::Initialized(image) => {
                    break image;
                }
            }
        };

        if image.image_header().metadata.animation.is_none() {
            return Ok(false);
        }

        if valid > 0 {
            feed(&mut buf, &mut valid, |data| image.feed_bytes(data))?;
        }

        while !image.is_loading_done() && image.num_loaded_keyframes() < 2 {
            if read_more(&mut reader, &mut buf, &mut valid)? == 0 {
                break;
            }
            feed(&mut buf, &mut valid, |data| image.feed_bytes(data))?;
        }

        Ok(image.num_loaded_keyframes() >= 2)
    }

    pub(super) fn frames(bytes: &[u8]) -> Result<Vec<Frame>, Error> {
        let mut decoder = jxl_oxide::JxlImage::builder()
            .read(io::Cursor::new(bytes))
            .map_err(|err| Format::Jxl.error(err))?;

        let Some(animation) = &decoder.image_header().metadata.animation else {
            return Ok(Vec::new());
        };
        let secs_per_tick =
            f64::from(animation.tps_denominator) / f64::from(animation.tps_numerator);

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
                .map_err(|err| Format::Jxl.error(err))?;
            let delay = normalize_delay(
                Format::Jxl,
                Duration::try_from_secs_f64(f64::from(render.duration()) * secs_per_tick)
                    .unwrap_or(Duration::ZERO),
            );

            let mut stream = render.stream();
            let width = stream.width();
            let height = stream.height();
            let channels = stream.channels() as usize;
            let (raw_len, rgba_len) = (width as usize)
                .checked_mul(height as usize)
                .and_then(|pixels| Some((pixels.checked_mul(channels)?, pixels.checked_mul(4)?)))
                .ok_or_else(|| Format::Jxl.error("Image dimensions overflow"))?;

            let mut raw = vec![0u8; raw_len];
            stream.write_to_buffer(&mut raw);

            let mut rgba = match channels {
                4 => raw,
                3 => {
                    let mut rgba = Vec::with_capacity(rgba_len);
                    for &[r, g, b] in raw.as_chunks::<3>().0 {
                        rgba.extend_from_slice(&[r, g, b, 255]);
                    }
                    rgba
                }
                2 => {
                    let mut rgba = Vec::with_capacity(rgba_len);
                    for &[y, a] in raw.as_chunks::<2>().0 {
                        rgba.extend_from_slice(&[y, y, y, a]);
                    }
                    rgba
                }
                1 => {
                    let mut rgba = Vec::with_capacity(rgba_len);
                    for &y in &raw {
                        rgba.extend_from_slice(&[y, y, y, 255]);
                    }
                    rgba
                }
                _ => {
                    return Err(
                        Format::Jxl.error(format!("Unsupported JXL channel count: {channels}"))
                    );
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
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use iced_widget::core::image::Handle;
    use image::ImageEncoder;
    use test_case::test_case;

    use super::*;
    use crate::widget::moving_picture::{Frames, DEFAULT_SPEED};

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

    fn png_chunk(kind: [u8; 4], data: &[u8]) -> Vec<u8> {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in kind.iter().chain(data) {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        let crc = !crc;

        let mut chunk = Vec::with_capacity(12 + data.len());
        chunk.extend_from_slice(&(data.len() as u32).to_be_bytes());
        chunk.extend_from_slice(&kind);
        chunk.extend_from_slice(data);
        chunk.extend_from_slice(&crc.to_be_bytes());
        chunk
    }

    fn single_frame_apng_bytes() -> Vec<u8> {
        let png = static_png_bytes();
        // Insert `acTL` (num_frames = 1, num_plays = 0) and `fcTL` right after PNG signature + IHDR (8 + 25 bytes).
        let after_ihdr = 8 + 12 + 13;
        let actl = png_chunk(*b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]);
        #[rustfmt::skip]
        let fctl = png_chunk(*b"fcTL", &[
            0, 0, 0, 0, // sequence_number = 0
            0, 0, 0, 1, // width = 1
            0, 0, 0, 1, // height = 1
            0, 0, 0, 0, // x_offset = 0
            0, 0, 0, 0, // y_offset = 0
            0, 100,     // delay_num = 100
            3, 232,     // delay_den = 1000
            0, 0,       // dispose_op = 0, blend_op = 0
        ]);

        let mut apng = Vec::with_capacity(png.len() + actl.len() + fctl.len());
        apng.extend_from_slice(&png[..after_ihdr]);
        apng.extend_from_slice(&actl);
        apng.extend_from_slice(&fctl);
        apng.extend_from_slice(&png[after_ihdr..]);
        apng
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
        let frames = frames(&asset_bytes("bouncing-beach-ball.webp")).unwrap();

        assert_eq!(frames.len(), 20);
        assert!(frames.iter().map(|f| f.delay).sum::<Duration>() > Duration::ZERO);

        let alpha_at = |frame: &Frame, x: u32, y: u32| -> u8 {
            match &frame.handle {
                Handle::Rgba { width, pixels, .. } => pixels[((y * *width + x) * 4 + 3) as usize],
                _ => panic!("expected RGBA frame handle"),
            }
        };

        // Frame 0 draws the ball at (50, 50); by frame 10 it has bounced to the top (y < 39)
        // after frame 9 (`dispose = background`, y = 2..99), so the lower region must be cleared.
        assert!(alpha_at(&frames[0], 50, 50) > 0);
        for y in 40..99 {
            for x in 30..69 {
                assert_eq!(
                    alpha_at(&frames[10], x, y),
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
        let err = Frames::from_bytes(b"not an image").unwrap_err();
        assert!(matches!(err, Error::Image(_)));
    }

    #[test_case("3d2.png", true ; "apng")]
    #[test_case("colors-animated.avif", cfg!(feature = "avif") ; "avif")]
    #[test_case("rust-lang-ferris.gif", true ; "gif")]
    #[test_case("bouncing-beach-ball.webp", true ; "webp")]
    #[test_case("animation_icos4d.jxl", cfg!(feature = "jxl") ; "jxl")]
    fn probe_animated_assets(name: &str, expected: bool) {
        assert_eq!(is_animated_path(asset_path(name)).unwrap(), expected);
    }

    #[test_case(static_png_bytes() ; "static_png")]
    #[test_case(single_frame_apng_bytes() ; "single_frame_apng")]
    #[test_case(static_avif_bytes() ; "static_avif")]
    #[test_case(static_gif_bytes() ; "static_gif")]
    #[test_case(static_webp_bytes() ; "static_webp")]
    #[test_case(static_jxl_bytes() ; "static_jxl")]
    #[test_case(b"not an image".to_vec() ; "not_an_image")]
    #[test_case(Vec::new() ; "empty")]
    fn probe_static_and_unknown(bytes: Vec<u8>) {
        assert!(!is_animated_bytes(&bytes).unwrap());
    }

    #[test_case(Format::Gif, Duration::ZERO => DEFAULT_FRAME_DELAY ; "gif_zero")]
    #[test_case(Format::Gif, Duration::from_millis(10) => DEFAULT_FRAME_DELAY ; "gif_10ms")]
    #[test_case(Format::Gif, Duration::from_millis(20) => Duration::from_millis(20) ; "gif_20ms")]
    #[test_case(Format::Apng, Duration::ZERO => DEFAULT_FRAME_DELAY ; "apng_zero")]
    #[test_case(Format::Apng, Duration::from_millis(8) => Duration::from_millis(8) ; "apng_8ms")]
    #[test_case(Format::WebP, Duration::ZERO => DEFAULT_FRAME_DELAY ; "webp_zero")]
    #[test_case(Format::Avif, Duration::ZERO => DEFAULT_FRAME_DELAY ; "avif_zero")]
    #[test_case(Format::Jxl, Duration::ZERO => DEFAULT_FRAME_DELAY ; "jxl_zero")]
    fn normalize_delay_handles_zero_and_tiny_gif_delays(
        format: Format,
        delay: Duration,
    ) -> Duration {
        normalize_delay(format, delay)
    }
}
