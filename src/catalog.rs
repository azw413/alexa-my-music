use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use lofty::file::TaggedFileExt;
use lofty::prelude::{Accessor, ItemKey};
use lofty::probe::Probe;
use mime_guess::mime;
use walkdir::WalkDir;

use crate::config::Settings;

#[derive(Debug, Clone)]
pub struct CatalogTrack {
    pub token: String,
    pub path: PathBuf,
    pub relative_path: PathBuf,
    pub artist: Option<String>,
    pub normalized_artist: Option<String>,
    pub composer: Option<String>,
    pub normalized_composer: Option<String>,
    pub album: Option<String>,
    pub normalized_album: Option<String>,
    pub normalized_group_path: String,
    pub work_label: Option<String>,
    pub normalized_work_key: Option<String>,
    pub title: String,
    pub spoken_description: String,
    pub normalized_title: String,
    pub normalized_search_blob: String,
    pub content_type: mime::Mime,
    pub file_size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchScope {
    Track,
    Work,
    Album,
    Artist,
    Path,
}

#[derive(Debug, Clone)]
pub struct PlaybackSelection {
    pub scope: MatchScope,
    pub tracks: Vec<CatalogTrack>,
}

#[derive(Debug, Clone)]
pub struct CatalogSummary {
    pub subject: String,
    pub tracks: usize,
    pub albums: usize,
    pub works: usize,
    pub examples: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Catalog {
    tracks: Vec<CatalogTrack>,
    by_token: HashMap<String, usize>,
    sample_track_token: String,
}

impl Catalog {
    pub fn scan(settings: &Settings) -> Result<Self> {
        let mut tracks = Vec::new();
        let mut by_token = HashMap::new();
        let mut sample_track_token = None;

        for entry in WalkDir::new(&settings.media_root)
            .follow_links(false)
            .sort_by_file_name()
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() {
                continue;
            }

            let path = entry.into_path();
            if !is_supported_audio_file(&path) {
                continue;
            }

            let metadata = fs::metadata(&path)
                .with_context(|| format!("failed to read metadata for {}", path.display()))?;
            let relative_path = path
                .strip_prefix(&settings.media_root)
                .with_context(|| format!("{} is outside media root", path.display()))?
                .to_path_buf();

            let tag_metadata = read_tag_metadata(&path);
            let artist = tag_metadata
                .artist
                .clone()
                .or_else(|| artist_from_relative_path(&relative_path));
            let normalized_artist = artist.as_deref().map(normalize_title);
            let composer = tag_metadata
                .composer
                .clone()
                .or_else(|| artist.clone());
            let normalized_composer = composer.as_deref().map(normalize_title);
            let album = tag_metadata
                .album
                .clone()
                .or_else(|| album_from_relative_path(&relative_path));
            let normalized_album = album.as_deref().map(normalize_title);
            let normalized_container = normalize_title(
                &relative_path
                    .parent()
                    .and_then(|value| value.file_name())
                    .and_then(|value| value.to_str())
                    .unwrap_or_default(),
            );
            let normalized_group_path = normalize_title(
                &relative_path
                    .parent()
                    .map(|value| value.to_string_lossy().to_string())
                    .unwrap_or_default(),
            );
            let title = tag_metadata
                .title
                .clone()
                .unwrap_or_else(|| track_title_from_path(&path));
            let (work_label, normalized_work_key) = infer_work_key(
                &normalize_title(&title),
                album.as_deref().map(normalize_title).as_deref(),
                Some(&normalized_container),
                Some(&normalized_group_path),
            );
            let spoken_description = build_spoken_description(
                composer.as_deref().or(artist.as_deref()),
                album.as_deref(),
                &title,
            );
            let normalized_title = normalize_title(&title);
            let normalized_search_blob = build_search_blob(
                &relative_path,
                artist.as_deref(),
                composer.as_deref(),
                album.as_deref(),
                &title,
            );
            let token = format!("track-{}", tracks.len() + 1);
            let content_type = mime_guess::from_path(&path).first_or_octet_stream();

            if settings.sample_track.as_ref() == Some(&path) {
                sample_track_token = Some(token.clone());
            }

            let track_index = tracks.len();

            tracks.push(CatalogTrack {
                token,
                path,
                relative_path,
                artist,
                normalized_artist,
                composer,
                normalized_composer,
                album,
                normalized_album,
                normalized_group_path,
                work_label,
                normalized_work_key,
                title,
                spoken_description,
                normalized_title,
                normalized_search_blob,
                content_type,
                file_size: metadata.len(),
            });
            by_token.insert(tracks[track_index].token.clone(), track_index);
        }

        let sample_track_token = sample_track_token.unwrap_or_else(|| {
            tracks
                .first()
                .map(|track| track.token.clone())
                .unwrap_or_else(|| "sample-track".to_owned())
        });

        Ok(Self {
            tracks,
            by_token,
            sample_track_token,
        })
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn sample_track(&self) -> Option<&CatalogTrack> {
        self.track_by_token(&self.sample_track_token)
    }

    pub fn sample_track_token(&self) -> &str {
        &self.sample_track_token
    }

    pub fn track_by_token(&self, token: &str) -> Option<&CatalogTrack> {
        self.by_token
            .get(token)
            .and_then(|index| self.tracks.get(*index))
    }

    pub fn track_by_title(&self, title: &str) -> Option<&CatalogTrack> {
        self.resolve_query(title)
            .and_then(|selection| selection.tracks.first().cloned())
            .and_then(|track| self.track_by_token(&track.token))
    }

    pub fn resolve_query(&self, query: &str) -> Option<PlaybackSelection> {
        let normalized = normalize_query_subject(query);
        if normalized.is_empty() {
            return None;
        }

        if let Some(work_tracks) = self.resolve_work_like_album_query(&normalized) {
            return Some(PlaybackSelection {
                scope: MatchScope::Work,
                tracks: work_tracks,
            });
        }

        let title_tracks = self.collect_tracks(|track| {
            track.normalized_title == normalized
                || search_blob_matches(&track.normalized_title, &normalized)
        });
        if !title_tracks.is_empty() {
            return Some(PlaybackSelection {
                scope: MatchScope::Track,
                tracks: title_tracks,
            });
        }

        if let Some(track) = self
            .tracks
            .iter()
            .find(|track| {
                track.normalized_title == normalized
                    || track.normalized_search_blob == normalized
            })
        {
            return Some(PlaybackSelection {
                scope: MatchScope::Track,
                tracks: vec![track.clone()],
            });
        }

        let album_tracks = self.collect_tracks(|track| {
            track.normalized_album.as_deref() == Some(normalized.as_str())
                || track.normalized_group_path == normalized
        });
        if !album_tracks.is_empty() {
            return Some(PlaybackSelection {
                scope: MatchScope::Album,
                tracks: album_tracks,
            });
        }

        let artist_tracks = self.collect_tracks(|track| {
            track.normalized_artist.as_deref() == Some(normalized.as_str())
                || track.normalized_composer.as_deref() == Some(normalized.as_str())
        });
        if !artist_tracks.is_empty() {
            return Some(PlaybackSelection {
                scope: MatchScope::Artist,
                tracks: artist_tracks,
            });
        }

        let path_tracks = self.collect_scored_tracks(|track| {
            score_track_match(track, &normalized)
        });
        if !path_tracks.is_empty() {
            return Some(PlaybackSelection {
                scope: MatchScope::Path,
                tracks: path_tracks,
            });
        }

        None
    }

    pub fn summarize_query(&self, query: &str) -> Option<CatalogSummary> {
        let normalized = normalize_query_subject(query);
        if normalized.is_empty() {
            return None;
        }

        let matches = self.collect_tracks(|track| {
            track
                .normalized_composer
                .as_deref()
                .is_some_and(|composer| composer == normalized || composer.contains(&normalized))
                || track
                    .normalized_artist
                    .as_deref()
                    .is_some_and(|artist| artist == normalized || artist.contains(&normalized))
                || track.normalized_search_blob.contains(&normalized)
        });

        if matches.is_empty() {
            return None;
        }

        let mut album_counts: HashMap<String, usize> = HashMap::new();
        let mut work_counts: HashMap<String, usize> = HashMap::new();

        for track in &matches {
            if let Some(album) = &track.album {
                *album_counts.entry(album.clone()).or_default() += 1;
            }
            if let Some(work) = &track.work_label {
                *work_counts.entry(work.clone()).or_default() += 1;
            }
        }

        let examples = top_examples(&matches, 3);

        Some(CatalogSummary {
            subject: humanize_subject(&normalized),
            tracks: matches.len(),
            albums: album_counts.len(),
            works: work_counts.len(),
            examples,
        })
    }

    fn resolve_work_like_album_query(&self, normalized: &str) -> Option<Vec<CatalogTrack>> {
        let requested_work_key = if let Some(work_key) = infer_requested_work_key(normalized) {
            Some(work_key)
        } else {
            infer_fallback_work_key(&self.tracks, normalized)
        };
        let Some(requested_work_key) = requested_work_key else {
            return None;
        };
        let work_tracks = self.collect_tracks(|track| {
            track.normalized_work_key.as_deref() == Some(requested_work_key.as_str())
                && (track.normalized_search_blob.contains(normalized)
                    || track
                        .normalized_composer
                        .as_deref()
                        .is_some_and(|composer| normalized.split_whitespace().all(|token| {
                            if token.chars().all(|c| c.is_ascii_digit()) || token == "symphony" {
                                true
                            } else {
                                composer.split_whitespace().any(|part| part == token)
                                    || track.normalized_artist.as_deref().is_some_and(|artist| {
                                        artist.split_whitespace().any(|part| part == token)
                                    })
                                    || track.normalized_group_path.contains(token)
                            }
                        })))
        });

        (!work_tracks.is_empty()).then_some(work_tracks)
    }

    fn collect_tracks<F>(&self, predicate: F) -> Vec<CatalogTrack>
    where
        F: Fn(&CatalogTrack) -> bool,
    {
        self.tracks
            .iter()
            .filter(|track| predicate(track))
            .cloned()
            .collect()
    }

    fn collect_scored_tracks<F>(&self, scorer: F) -> Vec<CatalogTrack>
    where
        F: Fn(&CatalogTrack) -> i32,
    {
        let mut scored: Vec<(i32, CatalogTrack)> = self
            .tracks
            .iter()
            .filter_map(|track| {
                let score = scorer(track);
                (score > 0).then(|| (score, track.clone()))
            })
            .collect();

        scored.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.token.cmp(&right.1.token)));
        scored.into_iter().map(|(_, track)| track).collect()
    }
}

fn infer_requested_work_key(normalized: &str) -> Option<String> {
    let tokens: Vec<&str> = normalized.split_whitespace().collect();
    detect_numbered_work_key(&tokens).map(|(work_type, number)| format!("{work_type} {number}"))
}

fn infer_fallback_work_key(tracks: &[CatalogTrack], normalized: &str) -> Option<String> {
    let query_tokens: Vec<&str> = normalized.split_whitespace().collect();
    let requested_numbers: Vec<&str> = query_tokens
        .iter()
        .copied()
        .filter(|token| token.chars().all(|c| c.is_ascii_digit()))
        .collect();
    if requested_numbers.len() != 1 {
        return None;
    }

    let query_has_explicit_work = query_tokens.iter().any(|token| {
        matches!(*token, "symphony" | "concerto" | "sonata" | "suite")
    });

    let mut candidates: Vec<(i32, String)> = tracks
        .iter()
        .filter_map(|track| {
            let work_key = track.normalized_work_key.as_ref()?;
            if !work_key.ends_with(&format!(" {}", requested_numbers[0])) {
                return None;
            }

            let mut score = 0;
            if track
                .normalized_composer
                .as_deref()
                .is_some_and(|composer| query_tokens.iter().any(|token| composer.split_whitespace().any(|part| part == *token)))
            {
                score += 30;
            }
            if track
                .normalized_artist
                .as_deref()
                .is_some_and(|artist| query_tokens.iter().any(|token| artist.split_whitespace().any(|part| part == *token)))
            {
                score += 20;
            }
            if track.normalized_group_path.contains(requested_numbers[0]) {
                score += 10;
            }
            if !query_has_explicit_work && work_key.starts_with("symphony ") {
                score += 15;
            }
            if query_has_explicit_work && normalized.contains(work_key) {
                score += 20;
            }

            (score > 0).then(|| (score, work_key.clone()))
        })
        .collect();

    candidates.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    candidates.first().map(|(_, work_key)| work_key.clone())
}

fn top_examples(tracks: &[CatalogTrack], limit: usize) -> Vec<String> {
    let mut examples = Vec::new();
    for track in tracks {
        let example = track
            .work_label
            .clone()
            .or_else(|| track.album.clone())
            .unwrap_or_else(|| track.title.clone());
        if !examples.iter().any(|existing| existing == &example) {
            examples.push(example);
        }
        if examples.len() >= limit {
            break;
        }
    }
    examples
}

fn normalize_query_subject(query: &str) -> String {
    let normalized = normalize_title(query);
    for prefix in [
        "works by ",
        "work by ",
        "songs by ",
        "song by ",
        "music by ",
        "tracks by ",
        "track by ",
        "anything by ",
        "albums by ",
        "album by ",
        "some songs by ",
        "some music by ",
        "by ",
    ] {
        if let Some(rest) = normalized.strip_prefix(prefix) {
            return rest.trim().to_owned();
        }
    }
    normalized
}

fn humanize_subject(normalized: &str) -> String {
    normalized
        .split_whitespace()
        .map(|word| {
            let mut chars = word.chars();
            let Some(first) = chars.next() else {
                return String::new();
            };
            let mut out = String::new();
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
            out
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn infer_work_key(
    normalized_title: &str,
    normalized_album: Option<&str>,
    normalized_container: Option<&str>,
    normalized_group_path: Option<&str>,
) -> (Option<String>, Option<String>) {
    for source in [
        Some(normalized_title),
        normalized_album,
        normalized_container,
        normalized_group_path,
    ]
    .into_iter()
    .flatten()
    {
        let tokens: Vec<&str> = source.split_whitespace().collect();
        if let Some((work_type, number)) = detect_numbered_work_key(&tokens) {
            let label = format!("{work_type} {number}");
            return (Some(label.clone()), Some(label));
        }
    }

    (None, None)
}

fn detect_numbered_work_key<'a>(tokens: &'a [&'a str]) -> Option<(&'a str, &'a str)> {
    let work_keywords = ["symphony", "concerto", "sonata", "suite"];
    for (index, token) in tokens.iter().enumerate() {
        if !work_keywords.contains(token) {
            continue;
        }

        for candidate in tokens.iter().take(index).rev().take(3) {
            if candidate.chars().all(|c| c.is_ascii_digit()) {
                return Some((token, candidate));
            }
        }

        for candidate in tokens.iter().skip(index + 1).take(4) {
            if candidate.chars().all(|c| c.is_ascii_digit()) {
                return Some((token, candidate));
            }
        }
    }

    None
}

fn is_supported_audio_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|value| value.to_str()),
        Some("mp3" | "MP3" | "m4a" | "M4A")
    )
}

fn track_title_from_path(path: &Path) -> String {
    path.file_stem()
        .and_then(|value| value.to_str())
        .map(cleanup_display_text)
        .unwrap_or_else(|| "unknown track".to_owned())
}

fn artist_from_relative_path(path: &Path) -> Option<String> {
    path.components()
        .next()
        .and_then(|component| component.as_os_str().to_str())
        .map(cleanup_display_text)
        .filter(|value| !value.is_empty())
}

fn album_from_relative_path(path: &Path) -> Option<String> {
    path.parent()
        .and_then(|value| value.file_name())
        .and_then(|value| value.to_str())
        .map(cleanup_display_text)
        .filter(|value| !value.is_empty())
}

fn cleanup_display_text(value: &str) -> String {
    let trimmed = value.trim();
    let without_prefix = trimmed
        .trim_start_matches(|c: char| c.is_ascii_digit() || c == ' ' || c == '-' || c == '.' || c == '_')
        .trim();
    let collapsed = without_prefix
        .chars()
        .map(|c| match c {
            '_' | '/' => ' ',
            _ => c,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    if collapsed.is_empty() {
        return trimmed.to_owned();
    }

    if looks_like_shouting(&collapsed) {
        title_case(&collapsed)
    } else {
        collapsed
    }
}

fn build_spoken_description(artist: Option<&str>, album: Option<&str>, title: &str) -> String {
    match (artist, album) {
        (Some(artist), Some(album)) => format!("{title} by {artist}, from {album}"),
        (Some(artist), None) => format!("{title} by {artist}"),
        _ => title.to_owned(),
    }
}

fn build_search_blob(
    relative_path: &Path,
    artist: Option<&str>,
    composer: Option<&str>,
    album: Option<&str>,
    title: &str,
) -> String {
    let mut parts = Vec::new();
    push_search_part(&mut parts, title);
    if let Some(artist) = artist {
        push_search_part(&mut parts, artist);
    }
    if let Some(composer) = composer {
        push_search_part(&mut parts, composer);
    }
    if let Some(album) = album {
        push_search_part(&mut parts, album);
    }
    push_search_part(&mut parts, &relative_path.to_string_lossy());
    parts.join(" ")
}

fn push_search_part(parts: &mut Vec<String>, value: &str) {
    let normalized = normalize_title(value);
    if !normalized.is_empty() {
        parts.push(normalized);
    }
}

fn search_blob_matches(blob: &str, query: &str) -> bool {
    let blob_tokens: Vec<&str> = blob.split_whitespace().collect();
    let query_tokens: Vec<&str> = query.split_whitespace().collect();
    !query_tokens.is_empty()
        && query_tokens.iter().all(|token| {
            if token.chars().all(|c| c.is_ascii_digit()) {
                blob_tokens.iter().any(|candidate| candidate == token)
            } else {
                blob_tokens
                    .iter()
                    .any(|candidate| token_matches(candidate, token))
            }
        })
}

fn score_track_match(track: &CatalogTrack, query: &str) -> i32 {
    let blob_tokens: Vec<&str> = track.normalized_search_blob.split_whitespace().collect();
    let query_tokens: Vec<&str> = query.split_whitespace().collect();
    if query_tokens.is_empty() {
        return 0;
    }

    let mut score = 0;

    if track.normalized_search_blob.contains(query) {
        score += 80;
    }

    for token in &query_tokens {
        if blob_tokens.iter().any(|candidate| candidate == token) {
            score += if token.chars().all(|c| c.is_ascii_digit()) { 40 } else { 12 };
        } else if token.len() > 3
            && blob_tokens
                .iter()
                .any(|candidate| token_matches(candidate, token))
        {
            score += 4;
        } else {
            return 0;
        }
    }

    if track
        .normalized_composer
        .as_deref()
        .is_some_and(|composer| query_tokens.iter().any(|token| composer.split_whitespace().any(|part| part == *token)))
    {
        score += 20;
    }

    if track
        .normalized_album
        .as_deref()
        .is_some_and(|album| query_tokens.iter().any(|token| album.split_whitespace().any(|part| part == *token)))
    {
        score += 15;
    }

    if track.normalized_title.contains("symphony")
        && query_tokens.iter().any(|token| *token == "symphony")
    {
        score += 10;
    }

    score
}

#[derive(Debug, Default, Clone)]
struct TagMetadata {
    title: Option<String>,
    artist: Option<String>,
    composer: Option<String>,
    album: Option<String>,
}

fn read_tag_metadata(path: &Path) -> TagMetadata {
    let Ok(tagged_file) = Probe::open(path).and_then(|probe| probe.read()) else {
        return TagMetadata::default();
    };

    let Some(tag) = tagged_file.primary_tag().or_else(|| tagged_file.first_tag()) else {
        return TagMetadata::default();
    };

    TagMetadata {
        title: tag.title().as_deref().map(cleanup_display_text),
        artist: tag
            .artist()
            .as_deref()
            .map(cleanup_display_text)
            .or_else(|| tag.get_string(&ItemKey::TrackArtist).map(cleanup_display_text))
            .or_else(|| tag.get_string(&ItemKey::AlbumArtist).map(cleanup_display_text)),
        composer: tag
            .get_string(&ItemKey::Composer)
            .map(cleanup_display_text)
            .or_else(|| tag.get_string(&ItemKey::Conductor).map(cleanup_display_text)),
        album: tag.album().as_deref().map(cleanup_display_text),
    }
}

fn looks_like_shouting(value: &str) -> bool {
    let has_letters = value.chars().any(|c| c.is_ascii_alphabetic());
    has_letters && !value.chars().any(|c| c.is_ascii_lowercase())
}

fn title_case(value: &str) -> String {
    value
        .split_whitespace()
        .map(|word| {
            let mut chars = word.chars();
            let Some(first) = chars.next() else {
                return String::new();
            };
            let mut output = String::new();
            output.extend(first.to_uppercase());
            output.push_str(&chars.as_str().to_ascii_lowercase());
            output
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn normalize_title(value: &str) -> String {
    let lowered = value.to_ascii_lowercase();
    let collapsed = lowered
        .replace("'s", "")
        .replace("’s", "")
        .replace('#', " number ")
        .replace("symphonien", "symphony")
        .replace("symphonie", "symphony")
        .replace("no.", "number")
        .replace("nr.", "number")
        .replace("1st", "1")
        .replace("2nd", "2")
        .replace("3rd", "3")
        .replace("4th", "4")
        .replace("5th", "5")
        .replace("6th", "6")
        .replace("7th", "7")
        .replace("8th", "8")
        .replace("9th", "9")
        .replace("first", "1")
        .replace("second", "2")
        .replace("third", "3")
        .replace("fourth", "4")
        .replace("fifth", "5")
        .replace("sixth", "6")
        .replace("seventh", "7")
        .replace("eighth", "8")
        .replace("ninth", "9");

    split_letter_digit_boundaries(&collapsed)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c.is_whitespace() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn token_matches(candidate: &str, token: &str) -> bool {
    if candidate == token || candidate.contains(token) {
        return true;
    }

    let candidate_singular = singularize_token(candidate);
    let token_singular = singularize_token(token);
    candidate_singular == token_singular
        || candidate_singular.contains(&token_singular)
}

fn singularize_token(token: &str) -> String {
    if token.len() > 4 && token.ends_with('s') {
        token[..token.len() - 1].to_owned()
    } else {
        token.to_owned()
    }
}

fn split_letter_digit_boundaries(value: &str) -> String {
    let mut output = String::with_capacity(value.len() + 8);
    let mut prev_kind = None;

    for ch in value.chars() {
        let kind = if ch.is_ascii_alphabetic() {
            Some('a')
        } else if ch.is_ascii_digit() {
            Some('d')
        } else if ch.is_whitespace() {
            Some('w')
        } else {
            Some('o')
        };

        if matches!((prev_kind, kind), (Some('a'), Some('d')) | (Some('d'), Some('a'))) {
            output.push(' ');
        }

        output.push(ch);
        prev_kind = kind;
    }

    output
}

#[cfg(test)]
mod tests {
    use super::{normalize_query_subject, normalize_title, search_blob_matches};

    #[test]
    fn normalizes_number_markers_and_letter_digit_boundaries() {
        assert_eq!(
            normalize_title("Symphonie Nr.3 Es-dur op.55"),
            "symphony number 3 es dur op 55"
        );
        assert_eq!(normalize_title("Symphony #3"), "symphony number 3");
        assert_eq!(normalize_title("Op125"), "op 125");
    }

    #[test]
    fn matches_simple_plural_differences() {
        assert!(search_blob_matches("kenco classic fm classic collection", "kenco classics"));
    }

    #[test]
    fn does_not_match_query_against_shorter_catalog_tokens() {
        assert!(!search_blob_matches("blue rondo a la turk", "abba"));
    }

    #[test]
    fn strips_playback_query_wrapper_phrases() {
        assert_eq!(normalize_query_subject("songs by bob Dylan"), "bob dylan");
        assert_eq!(normalize_query_subject("shuffle music by Abba"), "shuffle music by abba");
        assert_eq!(normalize_query_subject("music by Abba"), "abba");
    }
}
