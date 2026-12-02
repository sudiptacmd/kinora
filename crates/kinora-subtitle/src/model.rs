//! Data model: cues, styled text, ASS styles and the time-indexed [`Track`].

/// Microseconds (matches `kinora_core::Micros`).
pub type Micros = i64;

/// Default duration given to cues that have a start but no usable end time.
pub const DEFAULT_CUE_DURATION: Micros = 2_000_000;

/// 8-bit RGBA colour; `a == 255` is opaque.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgba {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
    /// Alpha (255 = opaque).
    pub a: u8,
}

impl Rgba {
    /// Opaque white.
    pub const WHITE: Rgba = Rgba::rgb(255, 255, 255);
    /// Opaque black.
    pub const BLACK: Rgba = Rgba::rgb(0, 0, 0);

    /// Opaque colour from components.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }
}

/// Inline styling of a run of text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TextStyle {
    /// Bold.
    pub bold: bool,
    /// Italic.
    pub italic: bool,
    /// Underline.
    pub underline: bool,
    /// Strike-through.
    pub strike: bool,
    /// Explicit colour; `None` means "use the default / ASS style colour".
    pub color: Option<Rgba>,
}

/// A run of text sharing one [`TextStyle`]. Newlines inside `text` are hard line breaks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    /// The text.
    pub text: String,
    /// Its style.
    pub style: TextStyle,
}

/// Styled plain-text cue body (SRT / WebVTT).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextCue {
    /// Styled runs.
    pub spans: Vec<Span>,
    /// Numpad-style alignment 1-9 if the source requested one (e.g. `{\an8}`).
    pub alignment: Option<u8>,
}

/// A parsed ASS/SSA dialogue event.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AssEvent {
    /// Layer (z-order).
    pub layer: i32,
    /// Name of the [`AssStyle`] this event uses.
    pub style: String,
    /// Speaker / name field.
    pub name: String,
    /// Left margin override (0 = use style).
    pub margin_l: i32,
    /// Right margin override (0 = use style).
    pub margin_r: i32,
    /// Vertical margin override (0 = use style).
    pub margin_v: i32,
    /// Effect field (unparsed).
    pub effect: String,
    /// Text runs after override-tag processing (unsupported tags stripped).
    pub spans: Vec<Span>,
    /// `\an` / `\a` override, numpad-style 1-9.
    pub alignment: Option<u8>,
    /// `\pos(x,y)` (or the start point of `\move`), in script resolution coordinates.
    pub pos: Option<(f32, f32)>,
}

/// Cue payload.
#[derive(Debug, Clone, PartialEq)]
pub enum CueContent {
    /// Styled plain text.
    Text(TextCue),
    /// ASS/SSA event.
    Ass(AssEvent),
}

/// One subtitle cue. Times are in microseconds, unshifted by the track delay.
#[derive(Debug, Clone, PartialEq)]
pub struct Cue {
    /// Start time (may be negative in malformed files).
    pub start: Micros,
    /// End time, always `> start` for cues produced by the parsers.
    pub end: Micros,
    /// Body.
    pub content: CueContent,
}

impl Cue {
    /// Styled spans of the body.
    pub fn spans(&self) -> &[Span] {
        match &self.content {
            CueContent::Text(t) => &t.spans,
            CueContent::Ass(a) => &a.spans,
        }
    }

    /// Body text with all styling removed; lines separated by `\n`.
    pub fn plain_text(&self) -> String {
        self.spans().iter().map(|s| s.text.as_str()).collect()
    }
}

/// ASS/SSA style definition (`[V4+ Styles]` / `[V4 Styles]`).
#[derive(Debug, Clone, PartialEq)]
pub struct AssStyle {
    /// Style name.
    pub name: String,
    /// Font family.
    pub font: String,
    /// Font size in script pixels.
    pub size: f32,
    /// Primary (fill) colour.
    pub primary: Rgba,
    /// Secondary (karaoke) colour.
    pub secondary: Rgba,
    /// Outline colour.
    pub outline_color: Rgba,
    /// Shadow/back colour.
    pub back: Rgba,
    /// Bold.
    pub bold: bool,
    /// Italic.
    pub italic: bool,
    /// Underline.
    pub underline: bool,
    /// Strike-out.
    pub strike: bool,
    /// Horizontal scale in percent.
    pub scale_x: f32,
    /// Vertical scale in percent.
    pub scale_y: f32,
    /// Letter spacing in pixels.
    pub spacing: f32,
    /// Rotation in degrees.
    pub angle: f32,
    /// 1 = outline + shadow, 3 = opaque box.
    pub border_style: u8,
    /// Outline width.
    pub outline: f32,
    /// Shadow depth.
    pub shadow: f32,
    /// Numpad alignment 1-9 (SSA values are converted).
    pub alignment: u8,
    /// Left margin.
    pub margin_l: i32,
    /// Right margin.
    pub margin_r: i32,
    /// Vertical margin.
    pub margin_v: i32,
}

impl Default for AssStyle {
    fn default() -> Self {
        Self {
            name: "Default".into(),
            font: "Arial".into(),
            size: 20.0,
            primary: Rgba::WHITE,
            secondary: Rgba::rgb(255, 0, 0),
            outline_color: Rgba::BLACK,
            back: Rgba {
                r: 0,
                g: 0,
                b: 0,
                a: 128,
            },
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            scale_x: 100.0,
            scale_y: 100.0,
            spacing: 0.0,
            angle: 0.0,
            border_style: 1,
            outline: 2.0,
            shadow: 2.0,
            alignment: 2,
            margin_l: 10,
            margin_r: 10,
            margin_v: 10,
        }
    }
}

/// Subtitle file format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    /// SubRip.
    Srt,
    /// WebVTT.
    WebVtt,
    /// Advanced SubStation Alpha.
    Ass,
    /// SubStation Alpha (v4).
    Ssa,
}

impl Format {
    /// Map a file extension (without dot, any case) to a format.
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.trim_start_matches('.').to_ascii_lowercase().as_str() {
            "srt" => Some(Self::Srt),
            "vtt" | "webvtt" => Some(Self::WebVtt),
            "ass" => Some(Self::Ass),
            "ssa" => Some(Self::Ssa),
            _ => None,
        }
    }
}

/// A parsed subtitle track: cues sorted by start time, with an O(log n) time lookup.
#[derive(Debug, Clone)]
pub struct Track {
    format: Format,
    cues: Vec<Cue>,
    /// `prefix_max_end[i]` = max `end` over `cues[..=i]`; enables the lookup to stop early.
    prefix_max_end: Vec<Micros>,
    styles: Vec<AssStyle>,
    play_res: Option<(u32, u32)>,
    delay: Micros,
}

impl Track {
    /// Build a track; cues are stably sorted by `(start, end)`.
    pub fn new(format: Format, mut cues: Vec<Cue>) -> Self {
        cues.sort_by_key(|c| (c.start, c.end));
        let mut prefix_max_end = Vec::with_capacity(cues.len());
        let mut max = Micros::MIN;
        for c in &cues {
            max = max.max(c.end);
            prefix_max_end.push(max);
        }
        Self {
            format,
            cues,
            prefix_max_end,
            styles: Vec::new(),
            play_res: None,
            delay: 0,
        }
    }

    /// Attach ASS styles and script resolution (`PlayResX/Y`).
    pub fn with_ass_info(mut self, styles: Vec<AssStyle>, play_res: Option<(u32, u32)>) -> Self {
        self.styles = styles;
        self.play_res = play_res;
        self
    }

    /// Source format.
    pub fn format(&self) -> Format {
        self.format
    }

    /// All cues, sorted by start time (not shifted by the delay).
    pub fn cues(&self) -> &[Cue] {
        &self.cues
    }

    /// Number of cues.
    pub fn len(&self) -> usize {
        self.cues.len()
    }

    /// True if there are no cues.
    pub fn is_empty(&self) -> bool {
        self.cues.is_empty()
    }

    /// ASS styles (empty for SRT/WebVTT).
    pub fn styles(&self) -> &[AssStyle] {
        &self.styles
    }

    /// Look up an ASS style by name (case-insensitive).
    pub fn style(&self, name: &str) -> Option<&AssStyle> {
        self.styles
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    }

    /// Script resolution `(PlayResX, PlayResY)` if declared.
    pub fn play_res(&self) -> Option<(u32, u32)> {
        self.play_res
    }

    /// Current delay. Positive values make subtitles appear *later*.
    pub fn delay(&self) -> Micros {
        self.delay
    }

    /// Set the delay (µs). Positive = subtitles appear later.
    pub fn set_delay(&mut self, delay: Micros) {
        self.delay = delay;
    }

    /// Cue `start`/`end` after applying the delay (saturating).
    pub fn shifted(&self, cue: &Cue) -> (Micros, Micros) {
        (
            cue.start.saturating_add(self.delay),
            cue.end.saturating_add(self.delay),
        )
    }

    /// Cues visible at playback time `t` (µs), in start-time order. Handles overlapping cues.
    /// Cost is O(log n + k) where k is the number of cues inspected near `t`.
    pub fn active_at(&self, t: Micros) -> impl Iterator<Item = &Cue> + '_ {
        let t = t.saturating_sub(self.delay);
        let hi = self.cues.partition_point(|c| c.start <= t);
        let mut lo = hi;
        while lo > 0 && self.prefix_max_end[lo - 1] > t {
            lo -= 1;
        }
        self.cues[lo..hi].iter().filter(move |c| c.end > t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cue(s: Micros, e: Micros, t: &str) -> Cue {
        Cue {
            start: s,
            end: e,
            content: CueContent::Text(TextCue {
                spans: vec![Span {
                    text: t.into(),
                    style: TextStyle::default(),
                }],
                alignment: None,
            }),
        }
    }

    fn texts(t: &Track, at: Micros) -> Vec<String> {
        t.active_at(at).map(Cue::plain_text).collect()
    }

    #[test]
    fn lookup_basic_and_boundaries() {
        let t = Track::new(Format::Srt, vec![cue(2000, 4000, "b"), cue(0, 1000, "a")]);
        assert_eq!(texts(&t, 0), ["a"]);
        assert_eq!(texts(&t, 999), ["a"]);
        assert!(texts(&t, 1000).is_empty());
        assert_eq!(texts(&t, 2000), ["b"]);
        assert!(texts(&t, 4000).is_empty());
        assert!(texts(&t, -5).is_empty());
    }

    #[test]
    fn lookup_overlapping_and_long_early_cue() {
        let t = Track::new(
            Format::Srt,
            vec![
                cue(0, 100_000, "long"),
                cue(10, 20, "x"),
                cue(15, 30, "y"),
                cue(50, 60, "z"),
            ],
        );
        assert_eq!(texts(&t, 17), ["long", "x", "y"]);
        assert_eq!(texts(&t, 40), ["long"]);
        assert_eq!(texts(&t, 55), ["long", "z"]);
        assert!(texts(&t, 100_000).is_empty());
    }

    #[test]
    fn delay_shifts_lookup() {
        let mut t = Track::new(Format::Srt, vec![cue(1000, 2000, "a")]);
        t.set_delay(500);
        assert!(texts(&t, 1000).is_empty());
        assert_eq!(texts(&t, 1500), ["a"]);
        t.set_delay(-500);
        assert_eq!(texts(&t, 600), ["a"]);
        t.set_delay(Micros::MIN);
        assert!(texts(&t, Micros::MAX).is_empty());
        assert_eq!(
            t.shifted(&t.cues()[0]),
            (1000 + Micros::MIN, 2000 + Micros::MIN)
        );
    }

    #[test]
    fn empty_track() {
        let t = Track::new(Format::Ass, vec![]);
        assert!(t.is_empty());
        assert_eq!(t.active_at(0).count(), 0);
    }
}
