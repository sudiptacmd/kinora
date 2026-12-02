//! Result ranking: hash match > release-name similarity > language preference > rating/downloads.

use super::SubtitleResult;
use crate::sidecar::normalize_language;
use std::cmp::Ordering;
use std::collections::HashSet;

/// Ranking preferences.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RankPrefs {
    /// Preferred languages, best first (ISO 639-1 codes or names).
    pub languages: Vec<String>,
    /// File name / release name of the video being played, for similarity scoring.
    pub release_name: Option<String>,
}

fn tokens(s: &str) -> HashSet<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_lowercase)
        .filter(|t| {
            !matches!(
                t.as_str(),
                "mkv" | "mp4" | "avi" | "srt" | "ass" | "vtt" | "ssa"
            )
        })
        .collect()
}

/// Jaccard similarity (0.0-1.0) of the alphanumeric tokens of two release names.
pub fn release_similarity(a: &str, b: &str) -> f64 {
    let (ta, tb) = (tokens(a), tokens(b));
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    let inter = ta.intersection(&tb).count();
    inter as f64 / (ta.len() + tb.len() - inter) as f64
}

fn lang_rank(lang: &str, prefs: &RankPrefs) -> usize {
    let norm =
        |s: &str| normalize_language(s).map_or_else(|| s.to_ascii_lowercase(), str::to_owned);
    let l = norm(lang);
    prefs
        .languages
        .iter()
        .position(|p| norm(p) == l)
        .unwrap_or(usize::MAX)
}

/// Sort results best-first. Order of precedence: video-hash match, release-name similarity
/// (bucketed to tenths so near-ties fall through to language), language preference order,
/// rating, download count. The sort is stable.
pub fn rank(results: Vec<SubtitleResult>, prefs: &RankPrefs) -> Vec<SubtitleResult> {
    struct Keyed {
        hash: bool,
        sim: u32,
        lang: usize,
        rating: f32,
        downloads: u64,
        r: SubtitleResult,
    }
    let mut keyed: Vec<Keyed> = results
        .into_iter()
        .map(|r| {
            let sim = prefs.release_name.as_deref().map_or(0.0, |n| {
                let own = if r.release.is_empty() {
                    &r.file_name
                } else {
                    &r.release
                };
                release_similarity(n, own)
            });
            Keyed {
                hash: r.hash_match,
                sim: (sim * 10.0).round() as u32,
                lang: lang_rank(&r.language, prefs),
                rating: r.rating.filter(|x| x.is_finite()).unwrap_or(0.0),
                downloads: r.downloads,
                r,
            }
        })
        .collect();
    keyed.sort_by(|a, b| {
        b.hash
            .cmp(&a.hash)
            .then(b.sim.cmp(&a.sim))
            .then(a.lang.cmp(&b.lang))
            .then_with(|| b.rating.partial_cmp(&a.rating).unwrap_or(Ordering::Equal))
            .then(b.downloads.cmp(&a.downloads))
    });
    keyed.into_iter().map(|k| k.r).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(id: &str, release: &str, lang: &str, hash: bool, rating: f32, dl: u64) -> SubtitleResult {
        SubtitleResult {
            id: id.into(),
            release: release.into(),
            language: lang.into(),
            hash_match: hash,
            rating: Some(rating),
            downloads: dl,
            ..Default::default()
        }
    }

    fn ids(v: &[SubtitleResult]) -> Vec<&str> {
        v.iter().map(|x| x.id.as_str()).collect()
    }

    #[test]
    fn similarity() {
        assert_eq!(release_similarity("A.B.C", "a b c"), 1.0);
        assert_eq!(release_similarity("a", "b"), 0.0);
        assert_eq!(release_similarity("", "b"), 0.0);
        assert!((release_similarity("a b", "a c") - 1.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn hash_beats_everything() {
        let prefs = RankPrefs {
            languages: vec!["en".into()],
            release_name: Some("Movie.2020.1080p.BluRay-GRP.mkv".into()),
        };
        let out = rank(
            vec![
                r(
                    "exact_name",
                    "Movie.2020.1080p.BluRay-GRP",
                    "en",
                    false,
                    9.0,
                    10_000,
                ),
                r("hash", "Other", "fr", true, 1.0, 1),
            ],
            &prefs,
        );
        assert_eq!(ids(&out), ["hash", "exact_name"]);
    }

    #[test]
    fn similarity_then_language_then_rating() {
        let prefs = RankPrefs {
            languages: vec!["pt".into(), "en".into()],
            release_name: Some("Movie.2020.1080p.BluRay-GRP".into()),
        };
        let out = rank(
            vec![
                r("low_sim_pt", "Totally Different", "pt", false, 9.0, 99),
                r(
                    "sim_en",
                    "Movie.2020.1080p.BluRay-GRP",
                    "eng",
                    false,
                    5.0,
                    1,
                ),
                r(
                    "sim_pt_lowrate",
                    "Movie.2020.1080p.BluRay-GRP",
                    "pt-BR",
                    false,
                    1.0,
                    1,
                ),
                r(
                    "sim_pt_highrate",
                    "Movie.2020.1080p.BluRay-GRP",
                    "pt",
                    false,
                    8.0,
                    1,
                ),
                r(
                    "sim_pt_highrate_more_dl",
                    "Movie.2020.1080p.BluRay-GRP",
                    "pt",
                    false,
                    8.0,
                    50,
                ),
            ],
            &prefs,
        );
        assert_eq!(
            ids(&out),
            [
                "sim_pt_highrate_more_dl",
                "sim_pt_highrate",
                "sim_pt_lowrate",
                "sim_en",
                "low_sim_pt"
            ]
        );
    }

    #[test]
    fn empty_and_nan_ratings() {
        assert!(rank(vec![], &RankPrefs::default()).is_empty());
        let out = rank(
            vec![
                r("a", "", "en", false, f32::NAN, 1),
                r("b", "", "en", false, 2.0, 1),
            ],
            &RankPrefs::default(),
        );
        assert_eq!(ids(&out), ["b", "a"]);
    }
}
