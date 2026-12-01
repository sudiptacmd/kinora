//! Deterministic pseudo-fuzzing: mutated and random inputs must never panic any parser.

use kinora_subtitle::{ass, detect_format, parse_any, srt, vtt};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

const SEEDS: &[&str] = &[
    "1\r\n00:00:01,000 --> 00:00:02,500\r\n<b>Hello</b> {\\an8}&amp; <font color=\"#f00\">x</font>\r\n\r\n2\r\n00:00:03,000 --> 00:00:04,000\r\n\u{4f60}\u{597d}\r\n",
    "\u{feff}WEBVTT\n\nNOTE x\n\n00:01.000 --> 00:02.000 line:0 align:start\n<v Bob><c.yellow.bg_blue>hi</c> <00:00:01.500>there</v>\n",
    "[Script Info]\nPlayResX: 1280\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, Bold, Alignment\nStyle: Default,Arial,20,&H00FFFFFF,-1,2\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\pos(1,2)\\b1\\t(0,5,\\fs9)\\c&HFF&}Hi\\Nthere{\\p1}m 0 0{\\p0}\n",
];

#[test]
fn mutated_inputs_never_panic() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for seed in SEEDS {
        let base = seed.as_bytes();
        for _ in 0..3000 {
            let mut data = base.to_vec();
            for _ in 0..=(rng.next() % 6) {
                if data.is_empty() {
                    break;
                }
                let i = (rng.next() as usize) % data.len();
                match rng.next() % 4 {
                    0 => data[i] = rng.next() as u8,
                    1 => {
                        data.remove(i);
                    }
                    2 => data.insert(i, rng.next() as u8),
                    _ => data.truncate(i),
                }
            }
            let _ = srt::parse(&data);
            let _ = vtt::parse(&data);
            let _ = ass::parse(&data);
            let _ = detect_format(&data, None);
            if let Ok(t) = parse_any(&data, Some("srt")) {
                let _ = t.active_at(1_500_000).count();
            }
        }
    }
}

#[test]
fn random_bytes_never_panic() {
    let mut rng = Rng(0x1234_5678_9ABC_DEF1);
    for _ in 0..3000 {
        let len = (rng.next() % 300) as usize;
        let data: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        let _ = srt::parse(&data);
        let _ = vtt::parse(&data);
        let _ = ass::parse(&data);
        let _ = parse_any(&data, None);
        let _ = kinora_subtitle::online::parse_release_name(&String::from_utf8_lossy(&data));
        let _ = kinora_subtitle::online::extract_subtitle_from_zip(&data, None, None);
    }
}

#[test]
fn huge_numbers_and_extremes() {
    let s = "1\n99999999999999999999:59:59,999 --> 99999999999999999999:59:59,999\nx\n\n2\n-9223372036854775808:00:00,000 --> 1:00:00,000\ny\n\n3\n9999:59:59,999 --> 10000:00:00,000\nz\n";
    let t = srt::parse(s.as_bytes()).unwrap();
    for c in t.cues() {
        assert!(c.end > c.start);
    }
    assert_eq!(t.len(), 1, "only the in-range cue survives");
    let _ = t.active_at(i64::MAX).count();
    let _ = t.active_at(i64::MIN).count();
}
