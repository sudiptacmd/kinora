use std::collections::VecDeque;
#[cfg(unix)]
use std::fs::File;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;
#[cfg(target_os = "linux")]
use std::sync::{Arc, Mutex};

use kinora_core::{
    AudioChunk, Micros, RgbaImage, SubtitleEvent, SubtitlePayload, TrackKind, VideoFrame,
};

use crate::ffmpeg::{ConfinedInput, FfmpegSource, ThumbnailExtractor};
use crate::{
    AudioDecoder, AudioTarget, InterruptHandle, MediaError, MediaSource, Result, StreamKind,
    SubtitleDecoder, TrackSwitch, VideoDecoder,
};

#[cfg(unix)]
use super::shared;
use super::shared::Ring;
use super::wire::{
    self, Audio, Blob, Command, Input, Mode, Opened, Reply, Subtitle, SubtitleData, Video,
};

fn open_file(path: &Path) -> Result<ConfinedInput> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(MediaError::Unsupported(
            "decoder input must be a regular file".into(),
        ));
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    Ok(ConfinedInput::File(file, name))
}

pub(super) fn run(parent: u32) -> io::Result<()> {
    super::policy::prepare(parent)?;
    // Cache CPU availability while OS queries are still allowed.
    crate::ffmpeg::video_threads();
    crate::ffmpeg::init().map_err(io::Error::other)?;
    let mut tx = std::io::stdout().lock();
    #[cfg(target_os = "macos")]
    let frame_memory = shared::macos::receive(std::io::stdin())?;
    #[cfg(windows)]
    let frame_memory = {
        let Command::Mapping(handle) = wire::read(&mut std::io::stdin().lock())? else {
            return Err(wire::invalid());
        };
        super::process::Mapping::receive(handle)?
    };
    let Command::Open(input, mode) = wire::read(&mut std::io::stdin().lock())? else {
        return Err(wire::invalid());
    };
    if matches!(mode, Mode::Thumbnail(_)) {
        super::process::lower_priority();
    }
    let interrupt = InterruptHandle::new();
    let (chunks_tx, chunks_rx) = crossbeam_channel::unbounded();
    let input = match input {
        Input::File(path) => open_file(&Input::path(path)),
        Input::Reader { name, size }
            if matches!(mode, Mode::Playback)
                && size.is_none_or(|s| s <= i64::MAX as u64)
                && name.as_deref().is_none_or(|n| wire::text(n, 4096)) =>
        {
            let reader = super::reader::IpcReader::new(chunks_rx, interrupt.clone(), size);
            Ok(ConfinedInput::Remote(Box::new(reader), name))
        }
        Input::LiveReader { start_us }
            if matches!(mode, Mode::Playback) && (0..=wire::MAX_TIME).contains(&start_us) =>
        {
            let reader = super::reader::IpcReader::live(chunks_rx, interrupt.clone());
            Ok(ConfinedInput::Live(Box::new(reader), start_us))
        }
        Input::LiveReader { .. } | Input::Reader { .. } => return Err(wire::invalid()),
        Input::Network(uri)
            if matches!(crate::classify_uri(&uri), crate::UriKind::Network { .. }) =>
        {
            Ok(ConfinedInput::Network {
                uri,
                ca_file: super::policy::ca_file(),
            })
        }
        Input::Network(_) => return Err(wire::invalid()),
    };
    let input = match input {
        Ok(input) => input,
        Err(error) => return send_error(&mut tx, error),
    };
    let network = matches!(&input, ConfinedInput::Network { .. });
    let ca_file = match &input {
        ConfinedInput::Network { ca_file, .. } => ca_file.as_deref(),
        _ => None,
    };
    let warning = match super::policy::restrict(network, ca_file) {
        Ok(warning) => warning,
        Err(error) => return send_error(&mut tx, error),
    };

    let (commands, rx) = crossbeam_channel::bounded(1);
    let control = interrupt.clone();
    std::thread::Builder::new()
        .name("decoder-control".into())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            while let Ok(command) = wire::read(&mut stdin) {
                if matches!(command, Command::Cancel) {
                    control.cancel_current();
                    continue;
                }
                let command = match super::reader::Chunk::from_command(command) {
                    Ok(chunk) => {
                        let _ = chunks_tx.send(chunk);
                        continue;
                    }
                    Err(command) => command,
                };
                if commands.send(command).is_err() {
                    break;
                }
            }
            // Also exits an idle worker on platforms without parent-death notification.
            std::process::exit(0);
        })?;

    let mut state = match mode {
        Mode::Playback => {
            let playback = FfmpegSource::confined(input, interrupt).and_then(Playback::new);
            match playback {
                Ok(playback) => {
                    wire::write(
                        &mut tx,
                        &Reply::Opened(Opened {
                            info: playback.source.info().clone(),
                            selected: super::KINDS.map(|kind| playback.source.selected_track(kind)),
                            warning,
                        }),
                    )?;
                    State::Playback(Box::new(playback))
                }
                Err(error) => return send_error(&mut tx, error),
            }
        }
        Mode::Thumbnail(width) if (1..=1024).contains(&width) => {
            match ThumbnailExtractor::confined(input, width, interrupt) {
                Ok(preview) => {
                    wire::write(&mut tx, &Reply::PreviewOpened(warning))?;
                    State::Thumbnail(Box::new(preview))
                }
                Err(error) => return send_error(&mut tx, error),
            }
        }
        _ => return Err(wire::invalid()),
    };
    let mut output = Output {
        pipe: tx,
        ring: Ring::default(),
        #[cfg(target_os = "macos")]
        frame_memory,
        #[cfg(windows)]
        frame_memory,
    };

    while let Ok(command) = rx.recv() {
        match state.handle(command) {
            Ok(reply) => output.reply(reply)?,
            Err(error) => send_error(&mut output.pipe, error)?,
        }
    }
    Ok(())
}

fn send_error(tx: &mut impl Write, error: impl std::fmt::Display) -> io::Result<()> {
    let mut message = error.to_string().replace('\0', "");
    if message.len() > 4096 {
        message.truncate(message.floor_char_boundary(4096));
    }
    wire::write(tx, &Reply::Error(message))
}

enum State {
    Playback(Box<Playback>),
    Thumbnail(Box<ThumbnailExtractor>),
}

enum Response {
    Control(Reply),
    Data(Decoded),
    Image(RgbaImage),
}

impl State {
    fn handle(&mut self, cmd: Command) -> Result<Response> {
        let ready = Response::Control(Reply::Ready);
        match (self, cmd) {
            (Self::Playback(p), Command::Read) => Ok(p
                .read()?
                .map_or(Response::Control(Reply::Eof), Response::Data)),
            (
                Self::Playback(p),
                Command::AudioTarget {
                    sample_rate,
                    channels,
                },
            ) => {
                let target = AudioTarget {
                    sample_rate,
                    channels,
                };
                if !wire::audio_target(target) {
                    return Err(wire::invalid().into());
                }
                p.audio = p.source.audio_decoder(target)?;
                Ok(ready)
            }
            (Self::Playback(p), Command::Seek(to, exact)) if wire::time(to) => {
                p.seek(to, exact)?;
                Ok(ready)
            }
            (Self::Playback(p), Command::Select(kind, id)) => {
                Ok(Response::Control(Reply::Track(p.select(kind, id)?)))
            }
            (Self::Thumbnail(ex), Command::Thumbnail(t)) if wire::time(t) => {
                Ok(Response::Image(ex.thumbnail_at(t)?))
            }
            (Self::Thumbnail(ex), Command::Poster) => Ok(Response::Image(ex.poster()?)),
            _ => Err(wire::invalid().into()),
        }
    }
}

struct Playback {
    source: FfmpegSource,
    video: Option<Box<dyn VideoDecoder>>,
    audio: Option<Box<dyn AudioDecoder>>,
    subtitle: Option<Box<dyn SubtitleDecoder>>,
    pending: VecDeque<Decoded>,
    video_out: Vec<VideoFrame>,
    audio_out: Vec<AudioChunk>,
    subtitle_out: Vec<SubtitleEvent>,
    ended: bool,
    #[cfg(target_os = "linux")]
    captured: Arc<Mutex<VecDeque<(File, u32)>>>,
}

enum Decoded {
    Video {
        frame: VideoFrame,
        #[cfg(target_os = "linux")]
        file: File,
        #[cfg(target_os = "linux")]
        len: u32,
    },
    Audio(AudioChunk),
    Subtitle(SubtitleEvent),
}

impl Playback {
    #[allow(unused_mut)]
    fn new(mut source: FfmpegSource) -> Result<Self> {
        #[cfg(target_os = "linux")]
        let captured = {
            let captured = Arc::new(Mutex::new(VecDeque::new()));
            let queue = Arc::clone(&captured);
            source.set_plane_writer(Arc::new(move |parts| {
                let file = shared::linux::publish(parts)?;
                let len = parts.iter().map(|s| s.len()).sum::<usize>() as u32;
                queue
                    .lock()
                    .map_err(|_| wire::invalid())?
                    .push_back((file, len));
                Ok(())
            }));
            captured
        };
        let video = source.video_decoder()?;
        Ok(Self {
            source,
            video,
            audio: None,
            subtitle: None,
            pending: VecDeque::new(),
            video_out: Vec::new(),
            audio_out: Vec::new(),
            subtitle_out: Vec::new(),
            ended: false,
            #[cfg(target_os = "linux")]
            captured,
        })
    }

    fn read(&mut self) -> Result<Option<Decoded>> {
        while self.pending.is_empty() && !self.ended {
            match self.source.read_packet()? {
                Some(packet) => match packet.stream {
                    StreamKind::Video => {
                        if let Some(decoder) = &mut self.video {
                            let result = decoder.decode(packet, &mut self.video_out);
                            self.queue_video()?;
                            result?;
                        }
                    }
                    StreamKind::Audio => {
                        if let Some(decoder) = &mut self.audio {
                            let result = decoder.decode(packet, &mut self.audio_out);
                            self.pending
                                .extend(self.audio_out.drain(..).map(Decoded::Audio));
                            result?;
                        }
                    }
                    StreamKind::Subtitle => {
                        if let Some(decoder) = &mut self.subtitle {
                            let result = decoder.decode(packet, &mut self.subtitle_out);
                            self.pending
                                .extend(self.subtitle_out.drain(..).map(Decoded::Subtitle));
                            result?;
                        }
                    }
                },
                None => {
                    self.ended = true;
                    if let Some(decoder) = &mut self.video {
                        let result = decoder.drain(&mut self.video_out);
                        self.queue_video()?;
                        result?;
                    }
                    if let Some(decoder) = &mut self.audio {
                        let result = decoder.drain(&mut self.audio_out);
                        self.pending
                            .extend(self.audio_out.drain(..).map(Decoded::Audio));
                        result?;
                    }
                }
            }
        }
        Ok(self.pending.pop_front())
    }

    fn queue_video(&mut self) -> Result<()> {
        #[cfg(target_os = "linux")]
        let mut captured = self.captured.lock().map_err(|_| wire::invalid())?;
        for frame in self.video_out.drain(..) {
            #[cfg(target_os = "linux")]
            let (file, len) = captured.pop_front().ok_or_else(wire::invalid)?;
            self.pending.push_back(Decoded::Video {
                frame,
                #[cfg(target_os = "linux")]
                file,
                #[cfg(target_os = "linux")]
                len,
            });
        }
        Ok(())
    }

    fn seek(&mut self, to: Micros, exact: bool) -> Result<()> {
        self.pending.clear();
        self.ended = false;
        if let Some(decoder) = &mut self.video {
            decoder.flush();
        }
        if let Some(decoder) = &mut self.audio {
            decoder.flush();
        }
        if let Some(decoder) = &mut self.subtitle {
            decoder.flush();
        }
        self.source.seek(to, exact)
    }

    fn select(&mut self, kind: TrackKind, id: Option<u32>) -> Result<Option<String>> {
        match self.source.select_track(kind, id)? {
            TrackSwitch::Video(video) => self.video = video,
            TrackSwitch::Audio(audio) => self.audio = audio,
            TrackSwitch::Subtitle(subtitle) => {
                self.subtitle = subtitle;
                self.pending.retain(|p| !matches!(p, Decoded::Subtitle(_)));
            }
        }
        Ok(self.subtitle.as_ref().and_then(|s| s.header()))
    }
}

struct Output<'a> {
    pipe: std::io::StdoutLock<'a>,
    ring: Ring,
    #[cfg(target_os = "macos")]
    frame_memory: File,
    #[cfg(windows)]
    frame_memory: super::process::Mapping,
}

impl Output<'_> {
    fn reply(&mut self, response: Response) -> io::Result<()> {
        match response {
            Response::Control(reply) => wire::write(&mut self.pipe, &reply),
            Response::Data(Decoded::Video {
                frame,
                #[cfg(target_os = "linux")]
                file,
                #[cfg(target_os = "linux")]
                len,
            }) => {
                let mut strides = [0; 3];
                if frame.planes.len() > strides.len() {
                    return Err(wire::invalid());
                }
                for (dst, src) in strides.iter_mut().zip(&frame.planes) {
                    *dst = src.stride;
                }
                let reply = |blob| {
                    Reply::Video(Video {
                        pts: frame.pts,
                        width: frame.width,
                        height: frame.height,
                        format: frame.format,
                        space: frame.color_space,
                        range: frame.color_range,
                        strides,
                        blob,
                    })
                };
                #[cfg(target_os = "linux")]
                {
                    self.send_file(&file, len, reply)
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let parts: Vec<_> = frame.planes.iter().map(|p| p.data.as_ref()).collect();
                    self.send_parts(&parts, reply)
                }
            }
            Response::Data(Decoded::Audio(chunk)) => {
                let AudioChunk {
                    pts,
                    sample_rate,
                    channels,
                    samples,
                } = chunk;
                wire::write(
                    &mut self.pipe,
                    &Reply::Audio(Audio {
                        pts,
                        sample_rate,
                        channels,
                        samples,
                    }),
                )
            }
            Response::Data(Decoded::Subtitle(sub)) => self.subtitle(sub),
            Response::Image(image) => self.send_parts(&[&image.data], |blob| Reply::Image {
                width: image.width,
                height: image.height,
                blob,
            }),
        }
    }

    fn subtitle(
        &mut self,
        SubtitleEvent {
            start,
            end,
            payload,
        }: SubtitleEvent,
    ) -> io::Result<()> {
        match payload {
            SubtitlePayload::Text(text, ass) => wire::write(
                &mut self.pipe,
                &Reply::Subtitle(Subtitle {
                    start,
                    end,
                    payload: SubtitleData::Text(text, ass),
                }),
            ),
            SubtitlePayload::Bitmap {
                rects,
                canvas_w,
                canvas_h,
            } => {
                let make = |blob| {
                    Reply::Subtitle(Subtitle {
                        start,
                        end,
                        payload: SubtitleData::Bitmap {
                            canvas_w,
                            canvas_h,
                            rects: rects
                                .iter()
                                .map(|r| wire::Rect {
                                    x: r.x,
                                    y: r.y,
                                    w: r.w,
                                    h: r.h,
                                })
                                .collect(),
                            blob,
                        },
                    })
                };
                if rects.is_empty() {
                    return wire::write(&mut self.pipe, &make(None));
                }
                let parts: Vec<_> = rects.iter().map(|r| r.rgba.as_slice()).collect();
                self.send_parts(&parts, |blob| make(Some(blob)))
            }
        }
    }

    fn send_parts(&mut self, parts: &[&[u8]], reply: impl FnOnce(Blob) -> Reply) -> io::Result<()> {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        if !(1..=wire::MAX_BLOB).contains(&len) {
            return Err(wire::invalid());
        }
        #[cfg(target_os = "linux")]
        {
            let file = shared::linux::publish(parts)?;
            self.send_file(&file, len as u32, reply)
        }
        #[cfg(target_os = "macos")]
        {
            let slot = self.ring.next();
            shared::macos::write(&self.frame_memory, parts)?;
            wire::write(
                &mut self.pipe,
                &reply(Blob {
                    len: len as u32,
                    slot,
                }),
            )
        }
        #[cfg(windows)]
        {
            let slot = self.ring.next();
            self.frame_memory.write(parts, len)?;
            wire::write(
                &mut self.pipe,
                &reply(Blob {
                    len: len as u32,
                    slot,
                }),
            )
        }
    }

    #[cfg(target_os = "linux")]
    fn send_file(
        &mut self,
        file: &File,
        len: u32,
        reply: impl FnOnce(Blob) -> Reply,
    ) -> io::Result<()> {
        let slot = self.ring.next();
        let reply = reply(Blob { len, slot });
        if let Reply::Video(video) = &reply {
            video.layout()?;
        }
        wire::write(&mut self.pipe, &reply)?;
        shared::linux::send(std::io::stdout(), file, slot)
    }
}
