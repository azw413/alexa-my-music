use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex as StdMutex;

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
    Playlist,
    Path,
}

#[derive(Debug, Clone)]
pub struct PlaybackSelection {
    pub scope: MatchScope,
    pub tracks: Vec<CatalogTrack>,
    pub playlist_name: Option<String>,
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
pub struct CatalogPlaylist {
    pub name: String,
    pub path: PathBuf,
    pub normalized_name: String,
    pub tokens: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct PlaylistSummary {
    pub name: String,
    pub path: PathBuf,
    pub tracks: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaylistAddStatus {
    Added,
    AlreadyPresent,
    Created,
}

#[derive(Debug, Clone)]
pub struct PlaylistAddResult {
    pub playlist_name: String,
    pub track_title: String,
    pub status: PlaylistAddStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaylistRemoveStatus {
    Removed,
    NotPresent,
}

#[derive(Debug, Clone)]
pub struct PlaylistRemoveResult {
    pub playlist_name: String,
    pub track_title: String,
    pub status: PlaylistRemoveStatus,
}

#[derive(Debug, Clone)]
pub struct PlaylistDeleteResult {
    pub playlist_name: String,
    pub path: PathBuf,
}

#[derive(Debug)]
pub struct Catalog {
    tracks: Vec<CatalogTrack>,
    playlists: StdMutex<Vec<CatalogPlaylist>>,
    by_token: HashMap<String, usize>,
    sample_track_token: String,
}

impl Catalog {
    pub fn scan(settings: &Settings) -> Result<Self> {
        let mut tracks = Vec::new();
        let mut by_token = HashMap::new();
        let mut by_path = HashMap::new();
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
            let composer = tag_metadata.composer.clone().or_else(|| artist.clone());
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
            by_path.insert(
                tracks[track_index].path.clone(),
                tracks[track_index].token.clone(),
            );
        }

        let playlists = scan_playlists(settings, &by_path)?;

        let sample_track_token = sample_track_token.unwrap_or_else(|| {
            tracks
                .first()
                .map(|track| track.token.clone())
                .unwrap_or_else(|| "sample-track".to_owned())
        });

        Ok(Self {
            tracks,
            playlists: StdMutex::new(playlists),
            by_token,
            sample_track_token,
        })
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn playlist_len(&self) -> usize {
        self.playlists
            .lock()
            .map(|playlists| playlists.len())
            .unwrap_or_default()
    }

    pub fn playlist_summaries(&self) -> Vec<PlaylistSummary> {
        self.playlists
            .lock()
            .map(|playlists| {
                playlists
                    .iter()
                    .map(|playlist| PlaylistSummary {
                        name: playlist.name.clone(),
                        path: playlist.path.clone(),
                        tracks: playlist.tokens.len(),
                    })
                    .collect()
            })
            .unwrap_or_default()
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

        if let Some(playlist_tracks) = self.resolve_playlist_query(&normalized) {
            return Some(PlaybackSelection {
                scope: MatchScope::Playlist,
                tracks: playlist_tracks,
                playlist_name: self.resolve_playlist_name(&normalized),
            });
        }

        if let Some(work_tracks) = self.resolve_work_like_album_query(&normalized) {
            return Some(PlaybackSelection {
                scope: MatchScope::Work,
                tracks: work_tracks,
                playlist_name: None,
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
                playlist_name: None,
            });
        }

        if let Some(track) = self.tracks.iter().find(|track| {
            track.normalized_title == normalized || track.normalized_search_blob == normalized
        }) {
            return Some(PlaybackSelection {
                scope: MatchScope::Track,
                tracks: vec![track.clone()],
                playlist_name: None,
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
                playlist_name: None,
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
                playlist_name: None,
            });
        }

        let path_tracks = self.collect_scored_tracks(|track| score_track_match(track, &normalized));
        if !path_tracks.is_empty() {
            return Some(PlaybackSelection {
                scope: MatchScope::Path,
                tracks: path_tracks,
                playlist_name: None,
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

    pub fn add_track_to_playlist(
        &self,
        settings: &Settings,
        playlist_query: &str,
        track: &CatalogTrack,
    ) -> Result<PlaylistAddResult> {
        let playlist_root = settings
            .playlist_root
            .as_deref()
            .context("playlist root is not configured")?;
        fs::create_dir_all(playlist_root)
            .with_context(|| format!("failed to create {}", playlist_root.display()))?;

        let normalized_name = normalize_playlist_subject(&normalize_query_subject(playlist_query));
        if normalized_name.is_empty() {
            anyhow::bail!("playlist name is empty");
        }

        let mut playlists = self
            .playlists
            .lock()
            .map_err(|_| anyhow::anyhow!("playlist index lock was poisoned"))?;

        let existing_index = find_playlist_index(&playlists, &normalized_name, true);
        let (playlist_index, status_if_added) = if let Some(index) = existing_index {
            (index, PlaylistAddStatus::Added)
        } else {
            let name = humanize_subject(&normalized_name);
            let path = unused_playlist_path(playlist_root, &name);
            fs::write(&path, "#EXTM3U\n")
                .with_context(|| format!("failed to create playlist {}", path.display()))?;
            playlists.push(CatalogPlaylist {
                name,
                path,
                normalized_name: normalized_name.clone(),
                tokens: Vec::new(),
            });
            (playlists.len() - 1, PlaylistAddStatus::Created)
        };

        let playlist = &mut playlists[playlist_index];
        if playlist.tokens.iter().any(|token| token == &track.token) {
            return Ok(PlaylistAddResult {
                playlist_name: playlist.name.clone(),
                track_title: track.title.clone(),
                status: PlaylistAddStatus::AlreadyPresent,
            });
        }

        append_track_to_m3u(&playlist.path, &settings.media_root, track)
            .with_context(|| format!("failed to update playlist {}", playlist.path.display()))?;
        playlist.tokens.push(track.token.clone());

        Ok(PlaylistAddResult {
            playlist_name: playlist.name.clone(),
            track_title: track.title.clone(),
            status: status_if_added,
        })
    }

    pub fn remove_track_from_playlist(
        &self,
        settings: &Settings,
        playlist_name: &str,
        track: &CatalogTrack,
    ) -> Result<PlaylistRemoveResult> {
        let _playlist_root = settings
            .playlist_root
            .as_deref()
            .context("playlist root is not configured")?;
        let normalized_name = normalize_playlist_subject(&normalize_query_subject(playlist_name));
        if normalized_name.is_empty() {
            anyhow::bail!("playlist name is empty");
        }

        let mut playlists = self
            .playlists
            .lock()
            .map_err(|_| anyhow::anyhow!("playlist index lock was poisoned"))?;
        let index = find_playlist_index(&playlists, &normalized_name, true)
            .context("playlist was not found")?;
        let playlist = &mut playlists[index];
        if !playlist.tokens.iter().any(|token| token == &track.token) {
            return Ok(PlaylistRemoveResult {
                playlist_name: playlist.name.clone(),
                track_title: track.title.clone(),
                status: PlaylistRemoveStatus::NotPresent,
            });
        }

        remove_track_from_m3u(&playlist.path, &settings.media_root, track)
            .with_context(|| format!("failed to update playlist {}", playlist.path.display()))?;
        playlist.tokens.retain(|token| token != &track.token);

        Ok(PlaylistRemoveResult {
            playlist_name: playlist.name.clone(),
            track_title: track.title.clone(),
            status: PlaylistRemoveStatus::Removed,
        })
    }

    pub fn resolve_playlist_display_name(&self, playlist_query: &str) -> Option<String> {
        let normalized_name = normalize_playlist_subject(&normalize_query_subject(playlist_query));
        if normalized_name.is_empty() {
            return None;
        }

        let playlists = self.playlists.lock().ok()?;
        find_playlist_index(&playlists, &normalized_name, true)
            .and_then(|index| playlists.get(index))
            .map(|playlist| playlist.name.clone())
    }

    pub fn delete_playlist(
        &self,
        settings: &Settings,
        playlist_name: &str,
    ) -> Result<PlaylistDeleteResult> {
        let _playlist_root = settings
            .playlist_root
            .as_deref()
            .context("playlist root is not configured")?;
        let normalized_name = normalize_playlist_subject(&normalize_query_subject(playlist_name));
        if normalized_name.is_empty() {
            anyhow::bail!("playlist name is empty");
        }

        let playlist = {
            let mut playlists = self
                .playlists
                .lock()
                .map_err(|_| anyhow::anyhow!("playlist index lock was poisoned"))?;
            let index = find_playlist_index(&playlists, &normalized_name, true)
                .context("playlist was not found")?;
            playlists.remove(index)
        };

        fs::remove_file(&playlist.path)
            .with_context(|| format!("failed to delete playlist {}", playlist.path.display()))?;

        Ok(PlaylistDeleteResult {
            playlist_name: playlist.name,
            path: playlist.path,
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
                        .is_some_and(|composer| {
                            normalized.split_whitespace().all(|token| {
                                if token.chars().all(|c| c.is_ascii_digit()) || token == "symphony"
                                {
                                    true
                                } else {
                                    composer.split_whitespace().any(|part| part == token)
                                        || track.normalized_artist.as_deref().is_some_and(
                                            |artist| {
                                                artist.split_whitespace().any(|part| part == token)
                                            },
                                        )
                                        || track.normalized_group_path.contains(token)
                                }
                            })
                        }))
        });

        (!work_tracks.is_empty()).then_some(work_tracks)
    }

    fn resolve_playlist_query(&self, normalized: &str) -> Option<Vec<CatalogTrack>> {
        let playlist_name = normalize_playlist_subject(normalized);
        let requires_playlist = playlist_name != normalized;
        if playlist_name.is_empty() {
            return None;
        }

        let playlist = {
            let playlists = self.playlists.lock().ok()?;
            find_playlist_index(&playlists, &playlist_name, requires_playlist)
                .and_then(|index| playlists.get(index).cloned())
        }?;

        let tracks = playlist
            .tokens
            .iter()
            .filter_map(|token| self.track_by_token(token).cloned())
            .collect::<Vec<_>>();

        (!tracks.is_empty()).then_some(tracks)
    }

    fn resolve_playlist_name(&self, normalized: &str) -> Option<String> {
        let playlist_name = normalize_playlist_subject(normalized);
        let requires_playlist = playlist_name != normalized;
        let playlists = self.playlists.lock().ok()?;
        find_playlist_index(&playlists, &playlist_name, requires_playlist)
            .and_then(|index| playlists.get(index))
            .map(|playlist| playlist.name.clone())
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

        scored.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| left.1.token.cmp(&right.1.token))
        });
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

    let query_has_explicit_work = query_tokens
        .iter()
        .any(|token| matches!(*token, "symphony" | "concerto" | "sonata" | "suite"));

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
                .is_some_and(|composer| {
                    query_tokens
                        .iter()
                        .any(|token| composer.split_whitespace().any(|part| part == *token))
                })
            {
                score += 30;
            }
            if track.normalized_artist.as_deref().is_some_and(|artist| {
                query_tokens
                    .iter()
                    .any(|token| artist.split_whitespace().any(|part| part == *token))
            }) {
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

fn scan_playlists(
    settings: &Settings,
    by_path: &HashMap<PathBuf, String>,
) -> Result<Vec<CatalogPlaylist>> {
    let Some(playlist_root) = settings.playlist_root.as_deref() else {
        return Ok(Vec::new());
    };

    let mut playlists = Vec::new();

    for entry in WalkDir::new(playlist_root)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_map(Result::ok)
    {
        if !entry.file_type().is_file() {
            continue;
        }

        let path = entry.into_path();
        if !is_supported_playlist_file(&path) {
            continue;
        }

        let tokens = parse_m3u_playlist(&path, &settings.media_root, by_path)
            .with_context(|| format!("failed to parse playlist {}", path.display()))?;
        if tokens.is_empty() {
            continue;
        }

        let name = playlist_name_from_path(&path);
        playlists.push(CatalogPlaylist {
            normalized_name: normalize_title(&name),
            name,
            path,
            tokens,
        });
    }

    Ok(playlists)
}

fn parse_m3u_playlist(
    playlist_path: &Path,
    media_root: &Path,
    by_path: &HashMap<PathBuf, String>,
) -> Result<Vec<String>> {
    let content = fs::read_to_string(playlist_path)?;
    let playlist_parent = playlist_path.parent().unwrap_or_else(|| Path::new(""));
    let mut tokens = Vec::new();

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || looks_like_url(line) {
            continue;
        }

        let candidates = playlist_entry_candidates(line, playlist_parent, media_root);
        if let Some(token) = candidates
            .into_iter()
            .filter_map(|candidate| candidate.canonicalize().ok())
            .find_map(|candidate| by_path.get(&candidate).cloned())
        {
            tokens.push(token);
        }
    }

    Ok(tokens)
}

fn playlist_entry_candidates(
    line: &str,
    playlist_parent: &Path,
    media_root: &Path,
) -> Vec<PathBuf> {
    let path = PathBuf::from(line);
    if path.is_absolute() {
        vec![path]
    } else {
        vec![media_root.join(&path), playlist_parent.join(&path)]
    }
}

fn looks_like_url(value: &str) -> bool {
    value.starts_with("http://") || value.starts_with("https://")
}

fn playlist_name_from_path(path: &Path) -> String {
    path.file_stem()
        .and_then(|value| value.to_str())
        .map(cleanup_display_text)
        .unwrap_or_else(|| "playlist".to_owned())
}

fn is_supported_playlist_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|value| value.to_str()),
        Some("m3u" | "M3U" | "m3u8" | "M3U8")
    )
}

fn find_playlist_index(
    playlists: &[CatalogPlaylist],
    normalized: &str,
    requires_playlist: bool,
) -> Option<usize> {
    playlists
        .iter()
        .position(|playlist| playlist.normalized_name == normalized)
        .or_else(|| {
            playlists.iter().position(|playlist| {
                requires_playlist && search_blob_matches(&playlist.normalized_name, normalized)
            })
        })
        .or_else(|| best_playlist_match(playlists, normalized, requires_playlist))
}

fn normalize_playlist_subject(normalized: &str) -> String {
    let mut subject = normalized.trim().to_owned();
    for prefix in [
        "playlist ",
        "the playlist ",
        "my playlist ",
        "new playlist ",
        "a new playlist ",
    ] {
        if let Some(rest) = subject.strip_prefix(prefix) {
            subject = rest.trim().to_owned();
            break;
        }
    }
    for suffix in [" playlist"] {
        if let Some(rest) = subject.strip_suffix(suffix) {
            subject = rest.trim().to_owned();
            break;
        }
    }
    subject
}

fn best_playlist_match(
    playlists: &[CatalogPlaylist],
    normalized: &str,
    requires_playlist: bool,
) -> Option<usize> {
    let query_tokens: Vec<&str> = normalized.split_whitespace().collect();
    if query_tokens.is_empty() {
        return None;
    }

    let mut scored = playlists
        .iter()
        .enumerate()
        .filter_map(|(index, playlist)| {
            let playlist_tokens: Vec<&str> = playlist.normalized_name.split_whitespace().collect();
            let mut score = 0;

            for token in &query_tokens {
                if playlist_tokens.iter().any(|candidate| candidate == token) {
                    score += 12;
                } else if token.len() > 3
                    && playlist_tokens
                        .iter()
                        .any(|candidate| token_matches(candidate, token))
                {
                    score += 4;
                } else {
                    return None;
                }
            }

            if playlist.normalized_name.contains(normalized) {
                score += 20;
            }
            if requires_playlist {
                score += 10;
            }

            Some((score, index, &playlist.normalized_name))
        })
        .collect::<Vec<_>>();

    scored.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.2.cmp(right.2)));
    scored.first().map(|(_, index, _)| *index)
}

fn append_track_to_m3u(path: &Path, media_root: &Path, track: &CatalogTrack) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(file, "#EXTINF:-1,{}", track.spoken_description)?;
    writeln!(file, "{}", playlist_track_path(media_root, track))?;
    Ok(())
}

fn remove_track_from_m3u(path: &Path, media_root: &Path, track: &CatalogTrack) -> Result<()> {
    let content = fs::read_to_string(path)?;
    let target = playlist_track_path(media_root, track);
    let mut output = Vec::new();
    let mut pending_extinf = None;

    for raw_line in content.lines() {
        let line = raw_line.trim_end();
        if line.starts_with("#EXTINF:") {
            pending_extinf = Some(raw_line.to_owned());
            continue;
        }

        if line == target || PathBuf::from(line) == track.path {
            pending_extinf = None;
            continue;
        }

        if let Some(extinf) = pending_extinf.take() {
            output.push(extinf);
        }
        output.push(raw_line.to_owned());
    }

    if let Some(extinf) = pending_extinf {
        output.push(extinf);
    }

    let mut rewritten = output.join("\n");
    rewritten.push('\n');
    fs::write(path, rewritten)?;
    Ok(())
}

fn playlist_track_path(media_root: &Path, track: &CatalogTrack) -> String {
    track
        .path
        .strip_prefix(media_root)
        .unwrap_or(&track.path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn unused_playlist_path(playlist_root: &Path, name: &str) -> PathBuf {
    let file_stem = sanitize_playlist_file_stem(name);
    let mut path = playlist_root.join(format!("{file_stem}.m3u8"));
    let mut counter = 2;
    while path.exists() {
        path = playlist_root.join(format!("{file_stem}-{counter}.m3u8"));
        counter += 1;
    }
    path
}

fn sanitize_playlist_file_stem(name: &str) -> String {
    let stem = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == ' ' || ch == '-' || ch == '_' {
                ch
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    if stem.is_empty() {
        "Playlist".to_owned()
    } else {
        stem
    }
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
        .trim_start_matches(|c: char| {
            c.is_ascii_digit() || c == ' ' || c == '-' || c == '.' || c == '_'
        })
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
            score += if token.chars().all(|c| c.is_ascii_digit()) {
                40
            } else {
                12
            };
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
        .is_some_and(|composer| {
            query_tokens
                .iter()
                .any(|token| composer.split_whitespace().any(|part| part == *token))
        })
    {
        score += 20;
    }

    if track.normalized_album.as_deref().is_some_and(|album| {
        query_tokens
            .iter()
            .any(|token| album.split_whitespace().any(|part| part == *token))
    }) {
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

    let Some(tag) = tagged_file
        .primary_tag()
        .or_else(|| tagged_file.first_tag())
    else {
        return TagMetadata::default();
    };

    TagMetadata {
        title: tag.title().as_deref().map(cleanup_display_text),
        artist: tag
            .artist()
            .as_deref()
            .map(cleanup_display_text)
            .or_else(|| {
                tag.get_string(&ItemKey::TrackArtist)
                    .map(cleanup_display_text)
            })
            .or_else(|| {
                tag.get_string(&ItemKey::AlbumArtist)
                    .map(cleanup_display_text)
            }),
        composer: tag
            .get_string(&ItemKey::Composer)
            .map(cleanup_display_text)
            .or_else(|| {
                tag.get_string(&ItemKey::Conductor)
                    .map(cleanup_display_text)
            }),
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
    candidate_singular == token_singular || candidate_singular.contains(&token_singular)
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

        if matches!(
            (prev_kind, kind),
            (Some('a'), Some('d')) | (Some('d'), Some('a'))
        ) {
            output.push(' ');
        }

        output.push(ch);
        prev_kind = kind;
    }

    output
}

#[cfg(test)]
mod tests {
    use super::{
        normalize_playlist_subject, normalize_query_subject, normalize_title, search_blob_matches,
    };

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
        assert!(search_blob_matches(
            "kenco classic fm classic collection",
            "kenco classics"
        ));
    }

    #[test]
    fn does_not_match_query_against_shorter_catalog_tokens() {
        assert!(!search_blob_matches("blue rondo a la turk", "abba"));
    }

    #[test]
    fn strips_playback_query_wrapper_phrases() {
        assert_eq!(normalize_query_subject("songs by bob Dylan"), "bob dylan");
        assert_eq!(
            normalize_query_subject("shuffle music by Abba"),
            "shuffle music by abba"
        );
        assert_eq!(normalize_query_subject("music by Abba"), "abba");
    }

    #[test]
    fn strips_playlist_words_from_playlist_queries() {
        assert_eq!(
            normalize_playlist_subject("playlist dinner music"),
            "dinner music"
        );
        assert_eq!(
            normalize_playlist_subject("the playlist driving"),
            "driving"
        );
        assert_eq!(normalize_playlist_subject("driving playlist"), "driving");
    }
}
