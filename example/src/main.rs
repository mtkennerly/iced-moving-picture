use std::path::PathBuf;

use iced::{
    alignment,
    widget::{button, checkbox, column, container, pick_list, row, slider, text},
    window, Element, Length, Rectangle, Size, Task,
};
use iced_moving_picture::widget::moving_picture;

fn main() {
    iced::application(App::new, App::update, App::view)
        .window(window::Settings {
            size: Size::new(540.0, 320.0),
            ..Default::default()
        })
        .title(App::title)
        .run()
        .unwrap()
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Speed(f64);

impl std::fmt::Display for Speed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}x", self.0)
    }
}

impl From<Speed> for f64 {
    fn from(speed: Speed) -> Self {
        speed.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sample {
    Gif,
    Apng,
    WebP,
    Jxl,
    Avif,
}

impl std::fmt::Display for Sample {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let label = match self {
            Self::Gif => "GIF",
            Self::Apng => "APNG",
            Self::WebP => "WebP",
            Self::Jxl => "JXL",
            Self::Avif => "AVIF",
        };
        label.fmt(f)
    }
}

#[derive(Debug, Clone)]
enum Message {
    Loaded(
        Sample,
        Result<moving_picture::Frames, moving_picture::Error>,
    ),
    ToggledPause,
    ToggledLoop,
    SetSpeed(Speed),
    SetExpand(bool),
    SetCrop(bool),
    SetScale(f32),
    SetBorderRadius(f32),
    NewFrame(usize),
    LastFrame,
    Seeked(usize),
    Sample(Sample),
}

struct App {
    gif: Option<moving_picture::Frames>,
    apng: Option<moving_picture::Frames>,
    webp: Option<moving_picture::Frames>,
    jxl: Option<moving_picture::Frames>,
    avif: Option<moving_picture::Frames>,
    paused: bool,
    looping: bool,
    expand: bool,
    cropped: bool,
    scale: f32,
    border_radius: f32,
    frame_index: usize,
    sample: Sample,
    speed: Speed,
}

impl Default for App {
    fn default() -> Self {
        Self {
            gif: None,
            apng: None,
            webp: None,
            jxl: None,
            avif: None,
            paused: false,
            looping: true,
            expand: false,
            cropped: false,
            scale: 1.0,
            border_radius: 0.0,
            frame_index: 0,
            sample: Sample::Gif,
            speed: Speed(moving_picture::DEFAULT_SPEED),
        }
    }
}

impl App {
    fn new() -> (Self, Task<Message>) {
        let gif = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../assets/rust-lang-ferris.gif");
        let apng = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../assets/3d2.png");
        let webp =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../assets/bouncing-beach-ball.webp");
        let jxl = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../assets/animation_icos4d.jxl");
        let avif = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../assets/colors-animated.avif");

        (
            App::default(),
            Task::batch([
                window::latest().and_then(window::gain_focus),
                moving_picture::Frames::load_from_path(gif)
                    .map(|res| Message::Loaded(Sample::Gif, res)),
                moving_picture::Frames::load_from_path(apng)
                    .map(|res| Message::Loaded(Sample::Apng, res)),
                moving_picture::Frames::load_from_path(webp)
                    .map(|res| Message::Loaded(Sample::WebP, res)),
                moving_picture::Frames::load_from_path(jxl)
                    .map(|res| Message::Loaded(Sample::Jxl, res)),
                moving_picture::Frames::load_from_path(avif)
                    .map(|res| Message::Loaded(Sample::Avif, res)),
            ]),
        )
    }

    fn title(&self) -> String {
        "Moving picture".into()
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Loaded(sample, frames) => {
                if let Ok(frames) = frames {
                    match sample {
                        Sample::Apng => {
                            self.apng = Some(frames);
                        }
                        Sample::Avif => {
                            self.avif = Some(frames);
                        }
                        Sample::Gif => {
                            self.gif = Some(frames);
                        }
                        Sample::Jxl => {
                            self.jxl = Some(frames);
                        }
                        Sample::WebP => {
                            self.webp = Some(frames);
                        }
                    }
                }
            }
            Message::ToggledPause => {
                self.paused = !self.paused;
            }
            Message::ToggledLoop => {
                self.looping = !self.looping;
            }
            Message::SetSpeed(speed) => {
                self.speed = speed;
            }
            Message::SetExpand(expand) => {
                self.expand = expand;
            }
            Message::SetCrop(cropped) => {
                self.cropped = cropped;
            }
            Message::SetScale(scale) => {
                self.scale = scale;
            }
            Message::SetBorderRadius(border_radius) => {
                self.border_radius = border_radius;
            }
            Message::NewFrame(index) => {
                self.frame_index = index;
            }
            Message::LastFrame => {
                println!("played last frame");
            }
            Message::Seeked(index) => {
                self.frame_index = index;

                let frames = match self.sample {
                    Sample::Apng => self.apng.as_ref(),
                    Sample::Avif => self.avif.as_ref(),
                    Sample::Gif => self.gif.as_ref(),
                    Sample::Jxl => self.jxl.as_ref(),
                    Sample::WebP => self.webp.as_ref(),
                };

                if let Some(frames) = frames {
                    frames.seek(moving_picture::Position::Frame(index));
                }
            }
            Message::Sample(sample) => {
                self.sample = sample;
                self.frame_index = 0;

                let frames = match sample {
                    Sample::Apng => self.apng.as_mut(),
                    Sample::Avif => self.avif.as_mut(),
                    Sample::Gif => self.gif.as_mut(),
                    Sample::Jxl => self.jxl.as_mut(),
                    Sample::WebP => self.webp.as_mut(),
                };

                if let Some(frames) = frames {
                    frames.seek(moving_picture::Position::Frame(0));
                }
            }
        }

        Task::none()
    }

    fn view(&self) -> Element<Message> {
        let frames = match self.sample {
            Sample::Apng => self.apng.as_ref(),
            Sample::Avif => self.avif.as_ref(),
            Sample::Gif => self.gif.as_ref(),
            Sample::Jxl => self.jxl.as_ref(),
            Sample::WebP => self.webp.as_ref(),
        };

        if let Some(frames) = frames {
            let total = frames.len();
            let speed = f64::from(self.speed);

            let mut image = moving_picture(frames)
                .expand(self.expand)
                .scale(self.scale)
                .border_radius(self.border_radius)
                .paused(self.paused)
                .looping(self.looping)
                .speed(speed)
                .on_new_frame(Message::NewFrame)
                .on_last_frame(|| Message::LastFrame);

            if self.cropped {
                image = image.crop(Rectangle {
                    x: 16,
                    y: 16,
                    width: 64,
                    height: 64,
                });
            }

            column![
                row![
                    pick_list(
                        vec![
                            Sample::Gif,
                            Sample::Apng,
                            Sample::WebP,
                            Sample::Jxl,
                            Sample::Avif,
                        ],
                        Some(self.sample),
                        Message::Sample
                    ),
                    pick_list(
                        vec![Speed(0.5), Speed(moving_picture::DEFAULT_SPEED), Speed(2.0)],
                        Some(self.speed),
                        Message::SetSpeed
                    ),
                    button(text(if self.paused { "Resume" } else { "Pause" }))
                        .on_press(Message::ToggledPause),
                    button(text(if self.looping {
                        "Stop loop"
                    } else {
                        "Start loop"
                    }))
                    .on_press(Message::ToggledLoop),
                    checkbox(self.expand)
                        .label("Expand")
                        .on_toggle(Message::SetExpand),
                    checkbox(self.cropped)
                        .label("Crop")
                        .on_toggle(Message::SetCrop),
                ]
                .spacing(8)
                .align_y(alignment::Vertical::Center),
                row![
                    row![
                        text(format!("scale: {:.2}x", self.scale)),
                        slider(0.25..=2.0, self.scale, Message::SetScale)
                            .step(0.05_f32)
                            .width(Length::Fill),
                    ]
                    .spacing(6)
                    .align_y(alignment::Vertical::Center)
                    .width(Length::Fill),
                    row![
                        text(format!("radius: {:.0}", self.border_radius)),
                        slider(0.0..=32.0, self.border_radius, Message::SetBorderRadius)
                            .step(1.0_f32)
                            .width(Length::Fill),
                    ]
                    .spacing(6)
                    .align_y(alignment::Vertical::Center)
                    .width(Length::Fill),
                ]
                .spacing(16)
                .align_y(alignment::Vertical::Center),
                row![
                    text(format!("frame: {}/{}", self.frame_index + 1, total)),
                    text(format!(
                        "time: {:.2}/{:.2}",
                        frames.duration_at(self.frame_index, speed).as_secs_f64(),
                        frames.duration(speed).as_secs_f64()
                    )),
                ]
                .spacing(8),
                slider(0.0..=((total - 1) as f64), self.frame_index as f64, |v| {
                    Message::Seeked(v as usize)
                })
                .width(Length::Fill),
                container(image)
                    .center_x(Length::Fill)
                    .center_y(Length::Fill),
            ]
            .spacing(8)
            .padding(4)
            .into()
        } else {
            row![].into()
        }
    }
}
