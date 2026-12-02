//! Release / file-name parsing (`The.Show.S02E05.1080p.WEB-DL.x264-GRP.mkv`).

/// Information extracted from a release or file name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReleaseInfo {
    /// Title with separators normalised to spaces; may be empty.
    pub title: String,
    /// Release year.
    pub year: Option<u32>,
    /// Season (TV).
    pub season: Option<u32>,
    /// Episode (TV); the first one for multi-episode files.
    pub episode: Option<u32>,
    /// Scene / release group (`-GRP` suffix or `[Group]` prefix).
    pub release_group: Option<String>,
}

const EXTS: &[&str] = &[
    "mkv", "mp4", "avi", "mov", "wmv", "flv", "webm", "m4v", "ts", "m2ts", "mpg", "mpeg", "ogv",
    "srt", "ass", "ssa", "vtt", "sub", "idx", "nfo",
];

const MARKERS: &[&str] = &[
    "480p",
    "576p",
    "720p",
    "1080p",
    "1080i",
    "2160p",
    "4k",
    "uhd",
    "bluray",
    "bdrip",
    "brrip",
    "webrip",
    "web",
    "webdl",
    "hdtv",
    "dvdrip",
    "dvd",
    "hdrip",
    "remux",
    "x264",
    "x265",
    "h264",
    "h265",
    "hevc",
    "xvid",
    "divx",
    "proper",
    "repack",
    "internal",
    "extended",
    "unrated",
    "remastered",
    "hdr",
    "hdr10",
    "dv",
    "amzn",
    "nf",
    "hmax",
    "dsnp",
    "atvp",
    "hulu",
];

fn is_year(t: &str) -> Option<u32> {
    if t.len() == 4 && t.bytes().all(|b| b.is_ascii_digit()) {
        t.parse().ok().filter(|y| (1900..=2099).contains(y))
    } else {
        None
    }
}

fn leading_digits(s: &str) -> (&str, &str) {
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    s.split_at(n)
}

/// `S01E02`, `s1e2e3`, `S01` -> (season, episode)
fn season_episode(tok: &str) -> Option<(u32, Option<u32>)> {
    let lower = tok.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix('s') {
        let (sd, rest) = leading_digits(rest);
        if (1..=3).contains(&sd.len()) {
            let season = sd.parse().ok()?;
            if rest.is_empty() {
                return Some((season, None));
            }
            if let Some(rest) = rest.strip_prefix('e') {
                let (ed, _) = leading_digits(rest);
                if (1..=4).contains(&ed.len()) {
                    return Some((season, ed.parse().ok()));
                }
            }
        }
    }
    // 1x02
    let (sd, rest) = leading_digits(&lower);
    if (1..=2).contains(&sd.len())
        && let Some(rest) = rest.strip_prefix('x')
    {
        let (ed, tail) = leading_digits(rest);
        if (2..=3).contains(&ed.len()) && tail.is_empty() {
            return Some((sd.parse().ok()?, ed.parse().ok()));
        }
    }
    None
}

/// Parse a release/file name. Accepts paths (only the last component is used) and strips known
/// video/subtitle extensions. Never panics; unknown names yield a best-effort title.
pub fn parse_release_name(filename: &str) -> ReleaseInfo {
    let mut name = filename.rsplit(['/', '\\']).next().unwrap_or("").trim();
    if let Some((stem, ext)) = name.rsplit_once('.')
        && EXTS.contains(&ext.to_ascii_lowercase().as_str())
    {
        name = stem;
    }
    let mut info = ReleaseInfo::default();

    // Anime-style `[Group] Title - 01`.
    if let Some(rest) = name.strip_prefix('[')
        && let Some((group, rest)) = rest.split_once(']')
    {
        if !group.is_empty() {
            info.release_group = Some(group.to_owned());
        }
        name = rest.trim();
    }
    // Scene-style `...x264-GRP`.
    if info.release_group.is_none()
        && let Some((head, group)) = name.rsplit_once('-')
        && (2..=16).contains(&group.len())
        && group.bytes().all(|b| b.is_ascii_alphanumeric())
        && !head.is_empty()
        && !group.bytes().all(|b| b.is_ascii_digit())
    {
        info.release_group = Some(group.to_owned());
        name = head;
    }

    let tokens: Vec<&str> = name
        .split(['.', '_', ' ', '[', ']', '(', ')'])
        .filter(|t| !t.is_empty())
        .collect();
    let strong = tokens.iter().enumerate().position(|(i, t)| {
        i > 0
            && (season_episode(t).is_some()
                || MARKERS.contains(&t.to_ascii_lowercase().replace('-', "").as_str()))
    });
    let limit = strong.unwrap_or(tokens.len());
    if let Some(m) = strong
        && let Some((s, e)) = season_episode(tokens[m])
    {
        info.season = Some(s);
        info.episode = e;
    }
    // Last plausible year before the first strong marker (title may itself contain a number).
    let year_idx = (1..limit).rev().find(|&i| is_year(tokens[i]).is_some());
    let title_end = match year_idx {
        Some(i) => {
            info.year = is_year(tokens[i]);
            i
        }
        None => limit,
    };
    info.title = tokens[..title_end].join(" ");
    // A trailing standalone "-" token (`Show - S01E01`) is noise.
    info.title = info.title.trim_end_matches([' ', '-']).to_owned();
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> ReleaseInfo {
        parse_release_name(s)
    }

    #[test]
    fn movie() {
        let r = p("Blade.Runner.2049.2017.2160p.UHD.BluRay.x265-TERMINAL.mkv");
        assert_eq!(r.title, "Blade Runner 2049");
        assert_eq!(r.year, Some(2017));
        assert_eq!(r.release_group.as_deref(), Some("TERMINAL"));
        assert_eq!((r.season, r.episode), (None, None));
    }

    #[test]
    fn episode() {
        let r = p("/media/tv/The.Show.S02E05.1080p.WEB-DL.DDP5.1.x264-GRP.mkv");
        assert_eq!(r.title, "The Show");
        assert_eq!((r.season, r.episode), (Some(2), Some(5)));
        assert_eq!(r.release_group.as_deref(), Some("GRP"));
    }

    #[test]
    fn episode_with_year_and_spaces() {
        let r = p("Some Show (2019) s1e12.mp4");
        assert_eq!(r.title, "Some Show");
        assert_eq!(r.year, Some(2019));
        assert_eq!((r.season, r.episode), (Some(1), Some(12)));
    }

    #[test]
    fn alt_episode_forms() {
        assert_eq!(p("Show.Name.3x07.HDTV.avi").episode, Some(7));
        assert_eq!(p("Show.Name.S01E01E02.mkv").episode, Some(1));
        let r = p("Show.Name.S04.COMPLETE.1080p.BluRay");
        assert_eq!((r.season, r.episode), (Some(4), None));
        assert_eq!(p("Movie.1920x1080.mkv").season, None);
    }

    #[test]
    fn anime_and_windows_path() {
        let r = p("C:\\Videos\\[SubGroup] Cool Anime - S01E03 [1080p].mkv");
        assert_eq!(r.release_group.as_deref(), Some("SubGroup"));
        assert_eq!(r.title, "Cool Anime");
        assert_eq!((r.season, r.episode), (Some(1), Some(3)));
    }

    #[test]
    fn hyphenated_titles_and_junk() {
        let r = p("Spider-Man.2002.720p.BluRay.x264-YIFY.srt");
        assert_eq!(r.title, "Spider-Man");
        assert_eq!(r.year, Some(2002));
        assert_eq!(r.release_group.as_deref(), Some("YIFY"));
        assert_eq!(p("").title, "");
        assert_eq!(p("....").title, "");
        assert_eq!(p("2012.mkv").title, "2012");
        assert_eq!(p("-").title, "");
        let _ = p("S99999999999999999999E1");
    }
}
