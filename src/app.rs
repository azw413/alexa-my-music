use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use rand::seq::SliceRandom;
use serde::Deserialize;
use tokio::fs::File;
use tokio::sync::Mutex;
use tokio_util::io::ReaderStream;
use tower_http::trace::TraceLayer;
use tracing::{info, warn};

use crate::alexa::{AlexaRequest, AlexaRequestEnvelope, AlexaResponseEnvelope};
use crate::catalog::{
    Catalog, CatalogTrack, MatchScope, PlaybackSelection, PlaylistAddResult, PlaylistAddStatus,
    PlaylistDeleteResult, PlaylistRemoveResult, PlaylistRemoveStatus,
};
use crate::config::Settings;

#[derive(Clone)]
pub struct AppState {
    settings: Arc<Settings>,
    catalog: Arc<Catalog>,
    queue: Arc<Mutex<Option<PlaybackQueue>>>,
    pending_confirmation: Arc<Mutex<Option<PendingConfirmation>>>,
}

#[derive(Debug, Clone)]
struct PlaybackQueue {
    query: String,
    scope: MatchScope,
    tokens: Vec<String>,
    current_index: usize,
    playlist_name: Option<String>,
}

#[derive(Debug, Clone)]
enum PendingConfirmation {
    DeletePlaylist { playlist_name: String },
}

pub fn build_router(settings: Settings, catalog: Catalog) -> Router {
    let state = AppState {
        settings: Arc::new(settings),
        catalog: Arc::new(catalog),
        queue: Arc::new(Mutex::new(None)),
        pending_confirmation: Arc::new(Mutex::new(None)),
    };

    Router::new()
        .route("/health", get(health))
        .route("/api/alexa", post(handle_alexa))
        .route("/api/admin/search", get(search_tracks))
        .route("/audio/{token}", get(stream_audio))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn health(State(state): State<AppState>) -> impl IntoResponse {
    let queue = state.queue.lock().await;
    let current_queue = queue.as_ref().map(|queue| {
        serde_json::json!({
            "query": queue.query,
            "scope": format!("{:?}", queue.scope),
            "current_index": queue.current_index,
            "length": queue.tokens.len(),
            "current_token": queue.current_token(),
            "next_token": queue.peek_next_token(),
            "playlist_name": queue.playlist_name,
        })
    });
    let playlists = state
        .catalog
        .playlist_summaries()
        .into_iter()
        .map(|playlist| {
            serde_json::json!({
                "name": playlist.name,
                "path": playlist.path,
                "tracks": playlist.tracks,
            })
        })
        .collect::<Vec<_>>();

    Json(serde_json::json!({
        "status": "ok",
        "skill_name": state.settings.skill_name,
        "media_root": state.settings.media_root,
        "playlist_root": state.settings.playlist_root,
        "sample_track": state.settings.sample_track,
        "sample_track_token": state.catalog.sample_track_token(),
        "sample_track_title": state.catalog.sample_track().map(|track| track.title.clone()),
        "tracks_indexed": state.catalog.len(),
        "playlists_indexed": state.catalog.playlist_len(),
        "playlists": playlists,
        "queue": current_queue,
    }))
}

#[derive(Debug, Deserialize)]
struct SearchQuery {
    q: String,
}

async fn search_tracks(
    State(state): State<AppState>,
    Query(query): Query<SearchQuery>,
) -> impl IntoResponse {
    info!(query = %query.q, "admin search request");
    match state.catalog.track_by_title(&query.q) {
        Some(track) => Json(serde_json::json!({
            "query": query.q,
            "match": {
                "token": track.token,
                "artist": track.artist,
                "composer": track.composer,
                "album": track.album,
                "title": track.title,
                "spoken_description": track.spoken_description,
                "normalized_title": track.normalized_title,
                "relative_path": track.relative_path,
            }
        })),
        None => Json(serde_json::json!({
            "query": query.q,
            "match": serde_json::Value::Null,
        })),
    }
}

async fn handle_alexa(
    State(state): State<AppState>,
    Json(payload): Json<AlexaRequestEnvelope>,
) -> Json<AlexaResponseEnvelope> {
    let settings = &state.settings;
    let catalog = &state.catalog;
    let request_version = payload.version.as_deref().unwrap_or("unknown");

    let response = match payload.request {
        AlexaRequest::LaunchRequest {} => {
            info!(alexa_version = %request_version, "received LaunchRequest");
            AlexaResponseEnvelope::welcome(&settings.skill_name)
        }
        AlexaRequest::IntentRequest { intent } => {
            let requested_title = intent
                .slots
                .get("track")
                .and_then(|slot| slot.value.as_deref())
                .or_else(|| {
                    intent
                        .slots
                        .get("query")
                        .and_then(|slot| slot.value.as_deref())
                });
            info!(
                alexa_version = %request_version,
                intent = %intent.name,
                requested_title = requested_title.unwrap_or(""),
                slot_count = intent.slots.len(),
                "received IntentRequest"
            );
            match intent.name.as_str() {
                "PlayMusicIntent" | "PlayPlaylistIntent" => {
                    let Some(query) = requested_title else {
                        warn!(intent = %intent.name, "PlayMusicIntent arrived without a query slot value");
                        return Json(AlexaResponseEnvelope::plain_text(
                            &settings.skill_name,
                            "Tell me what track to play. For example, say play Greensleeves.",
                            false,
                        ));
                    };

                    let resolved_selection = catalog.resolve_query(query);

                    match resolved_selection {
                        Some(selection) => {
                            let Some(track) = selection.tracks.first() else {
                                warn!(query = %query, "resolved selection had no tracks");
                                return Json(AlexaResponseEnvelope::plain_text(
                                    &settings.skill_name,
                                    &format!("I couldn't find {}", query),
                                    true,
                                ));
                            };

                            {
                                let mut queue = state.queue.lock().await;
                                *queue = Some(PlaybackQueue::from_selection(query, &selection));
                            }

                            info!(
                                intent = %intent.name,
                                query = %query,
                                match_scope = ?selection.scope,
                                queue_len = selection.tracks.len(),
                                selected_token = %track.token,
                                selected_title = %track.title,
                                selected_path = %track.relative_path.display(),
                                "resolved playback track from query"
                            );
                            AlexaResponseEnvelope::play(
                                &settings.skill_name,
                                &playback_announcement(
                                    track,
                                    selection.scope,
                                    selection.tracks.len(),
                                ),
                                format!("{}/audio/{}", settings.public_base_url, track.token),
                                track.token.clone(),
                            )
                        }
                        None => {
                            warn!(query = %query, "no catalog match for requested title");
                            AlexaResponseEnvelope::plain_text(
                                &settings.skill_name,
                                &format!("I couldn't find {}", query),
                                true,
                            )
                        }
                    }
                }
                "CatalogQueryIntent" => {
                    let Some(query) = requested_title else {
                        warn!(intent = %intent.name, "CatalogQueryIntent arrived without a query slot value");
                        return Json(AlexaResponseEnvelope::plain_text(
                            &settings.skill_name,
                            "Ask about a composer or work. For example, say do I have anything by Mozart.",
                            false,
                        ));
                    };

                    match catalog.summarize_query(query) {
                        Some(summary) => {
                            info!(
                                intent = %intent.name,
                                query = %query,
                                tracks = summary.tracks,
                                albums = summary.albums,
                                works = summary.works,
                                "summarized catalog query"
                            );
                            AlexaResponseEnvelope::plain_text(
                                &settings.skill_name,
                                &catalog_summary_text(&summary),
                                true,
                            )
                        }
                        None => {
                            warn!(intent = %intent.name, query = %query, "no matches for catalog query");
                            AlexaResponseEnvelope::plain_text(
                                &settings.skill_name,
                                &format!("I couldn't find anything matching {}", query),
                                true,
                            )
                        }
                    }
                }
                "AddToPlaylistIntent" => {
                    let Some(playlist_name) = requested_title else {
                        warn!(intent = %intent.name, "AddToPlaylistIntent arrived without a query slot value");
                        return Json(AlexaResponseEnvelope::plain_text(
                            &settings.skill_name,
                            "Tell me which playlist to add this track to.",
                            false,
                        ));
                    };

                    let current_track = {
                        let queue = state.queue.lock().await;
                        queue
                            .as_ref()
                            .and_then(|queue| queue.current_token())
                            .and_then(|token| catalog.track_by_token(token))
                            .cloned()
                    };

                    let Some(track) = current_track else {
                        warn!(intent = %intent.name, playlist = %playlist_name, "add to playlist requested with no current track");
                        return Json(AlexaResponseEnvelope::plain_text(
                            &settings.skill_name,
                            "There is no current track to add.",
                            true,
                        ));
                    };

                    match catalog.add_track_to_playlist(settings, playlist_name, &track) {
                        Ok(result) => {
                            info!(
                                intent = %intent.name,
                                playlist = %result.playlist_name,
                                track = %result.track_title,
                                status = ?result.status,
                                "added current track to playlist"
                            );
                            AlexaResponseEnvelope::plain_text(
                                &settings.skill_name,
                                &playlist_add_text(&result),
                                true,
                            )
                        }
                        Err(error) => {
                            warn!(%error, intent = %intent.name, playlist = %playlist_name, "failed to add current track to playlist");
                            AlexaResponseEnvelope::plain_text(
                                &settings.skill_name,
                                "I couldn't update that playlist.",
                                true,
                            )
                        }
                    }
                }
                "RemoveFromPlaylistIntent" => {
                    let current = {
                        let queue = state.queue.lock().await;
                        queue.as_ref().and_then(|queue| {
                            let playlist_name = queue.playlist_name.clone()?;
                            let token = queue.current_token()?.to_owned();
                            Some((playlist_name, token))
                        })
                    };

                    let Some((playlist_name, token)) = current else {
                        warn!(intent = %intent.name, "remove from playlist requested without an active playlist queue");
                        return Json(AlexaResponseEnvelope::plain_text(
                            &settings.skill_name,
                            "This only works while a playlist is playing.",
                            true,
                        ));
                    };

                    let Some(track) = catalog.track_by_token(&token).cloned() else {
                        warn!(intent = %intent.name, token = %token, "current playlist track token was not found");
                        return Json(AlexaResponseEnvelope::plain_text(
                            &settings.skill_name,
                            "I couldn't find the current track.",
                            true,
                        ));
                    };

                    match catalog.remove_track_from_playlist(settings, &playlist_name, &track) {
                        Ok(result) => {
                            info!(
                                intent = %intent.name,
                                playlist = %result.playlist_name,
                                track = %result.track_title,
                                status = ?result.status,
                                "removed current track from playlist"
                            );
                            AlexaResponseEnvelope::plain_text(
                                &settings.skill_name,
                                &playlist_remove_text(&result),
                                true,
                            )
                        }
                        Err(error) => {
                            warn!(%error, intent = %intent.name, playlist = %playlist_name, "failed to remove current track from playlist");
                            AlexaResponseEnvelope::plain_text(
                                &settings.skill_name,
                                "I couldn't update that playlist.",
                                true,
                            )
                        }
                    }
                }
                "DeletePlaylistIntent" => {
                    let playlist_name = if let Some(query) = requested_title {
                        catalog.resolve_playlist_display_name(query)
                    } else {
                        let queue = state.queue.lock().await;
                        queue.as_ref().and_then(|queue| queue.playlist_name.clone())
                    };

                    let Some(playlist_name) = playlist_name else {
                        warn!(intent = %intent.name, "delete playlist requested without a resolvable playlist");
                        return Json(AlexaResponseEnvelope::plain_text(
                            &settings.skill_name,
                            "Which playlist should I delete?",
                            false,
                        ));
                    };

                    {
                        let mut pending = state.pending_confirmation.lock().await;
                        *pending = Some(PendingConfirmation::DeletePlaylist {
                            playlist_name: playlist_name.clone(),
                        });
                    }

                    info!(
                        intent = %intent.name,
                        playlist = %playlist_name,
                        "requesting confirmation before deleting playlist"
                    );
                    AlexaResponseEnvelope::plain_text(
                        &settings.skill_name,
                        &format!(
                            "Are you sure you want to delete the playlist {}?",
                            playlist_name
                        ),
                        false,
                    )
                }
                "AMAZON.YesIntent" => {
                    let pending = {
                        let mut pending = state.pending_confirmation.lock().await;
                        pending.take()
                    };

                    match pending {
                        Some(PendingConfirmation::DeletePlaylist { playlist_name }) => {
                            match catalog.delete_playlist(settings, &playlist_name) {
                                Ok(result) => {
                                    {
                                        let mut queue = state.queue.lock().await;
                                        if let Some(queue) = queue.as_mut() {
                                            queue.clear_playlist_if_name(&result.playlist_name);
                                        }
                                    }
                                    info!(
                                        intent = %intent.name,
                                        playlist = %result.playlist_name,
                                        path = %result.path.display(),
                                        "deleted playlist after confirmation"
                                    );
                                    AlexaResponseEnvelope::plain_text(
                                        &settings.skill_name,
                                        &playlist_delete_text(&result),
                                        true,
                                    )
                                }
                                Err(error) => {
                                    warn!(%error, intent = %intent.name, playlist = %playlist_name, "failed to delete playlist after confirmation");
                                    AlexaResponseEnvelope::plain_text(
                                        &settings.skill_name,
                                        "I couldn't delete that playlist.",
                                        true,
                                    )
                                }
                            }
                        }
                        None => AlexaResponseEnvelope::plain_text(
                            &settings.skill_name,
                            "There is nothing waiting for confirmation.",
                            true,
                        ),
                    }
                }
                "AMAZON.NoIntent" => {
                    let pending = {
                        let mut pending = state.pending_confirmation.lock().await;
                        pending.take()
                    };

                    if pending.is_some() {
                        info!(intent = %intent.name, "cancelled pending confirmation");
                        AlexaResponseEnvelope::plain_text(&settings.skill_name, "Cancelled.", true)
                    } else {
                        AlexaResponseEnvelope::plain_text(
                            &settings.skill_name,
                            "There is nothing to cancel.",
                            true,
                        )
                    }
                }
                "AMAZON.HelpIntent" => {
                    info!(intent = %intent.name, "responding with help");
                    AlexaResponseEnvelope::plain_text(
                        &settings.skill_name,
                        "You can say play Beethoven's fifth, shuffle songs by Abba, next, previous, what's playing, add this track to playlist favourites, or do I have anything by Mozart.",
                        false,
                    )
                }
                "ShuffleMusicIntent" | "ShufflePlaylistIntent" | "AMAZON.ShuffleOnIntent" => {
                    if let Some(query) = requested_title {
                        let resolved_selection = catalog.resolve_query(query);

                        match resolved_selection {
                            Some(mut selection) => {
                                shuffle_tracks(&mut selection.tracks);
                                let Some(track) = selection.tracks.first() else {
                                    warn!(query = %query, "shuffled selection had no tracks");
                                    return Json(AlexaResponseEnvelope::plain_text(
                                        &settings.skill_name,
                                        &format!("I couldn't find {}", query),
                                        true,
                                    ));
                                };

                                {
                                    let mut queue = state.queue.lock().await;
                                    *queue = Some(PlaybackQueue::from_selection(query, &selection));
                                }

                                info!(
                                    intent = %intent.name,
                                    query = %query,
                                    match_scope = ?selection.scope,
                                    queue_len = selection.tracks.len(),
                                    selected_token = %track.token,
                                    selected_title = %track.title,
                                    selected_path = %track.relative_path.display(),
                                    "resolved shuffled playback track from query"
                                );
                                AlexaResponseEnvelope::speak_and_play(
                                    shuffle_announcement(
                                        track,
                                        selection.scope,
                                        selection.tracks.len(),
                                    ),
                                    format!("{}/audio/{}", settings.public_base_url, track.token),
                                    track.token.clone(),
                                )
                            }
                            None => {
                                warn!(query = %query, "no catalog match for shuffled query");
                                AlexaResponseEnvelope::plain_text(
                                    &settings.skill_name,
                                    &format!("I couldn't find {}", query),
                                    true,
                                )
                            }
                        }
                    } else {
                        let shuffle_result = {
                            let mut queue = state.queue.lock().await;
                            queue.as_mut().map(|queue| {
                                (
                                    queue.shuffle_remaining(),
                                    queue.current_token().map(str::to_owned),
                                    queue.query.clone(),
                                )
                            })
                        };

                        match shuffle_result {
                            Some((remaining, Some(current_token), query)) => {
                                info!(
                                    intent = %intent.name,
                                    queue_query = %query,
                                    remaining_after_current = remaining,
                                    current_token = %current_token,
                                    "shuffled remaining queue"
                                );
                                if remaining == 0 {
                                    AlexaResponseEnvelope::plain_text(
                                        &settings.skill_name,
                                        "There was nothing left to shuffle in the current queue.",
                                        true,
                                    )
                                } else {
                                    AlexaResponseEnvelope::plain_text(
                                        &settings.skill_name,
                                        "Shuffled the rest of the current queue.",
                                        true,
                                    )
                                }
                            }
                            _ => {
                                warn!(intent = %intent.name, "shuffle requested with no active queue and no query");
                                AlexaResponseEnvelope::plain_text(
                                    &settings.skill_name,
                                    "Tell me what to shuffle. For example, say shuffle songs by Abba.",
                                    false,
                                )
                            }
                        }
                    }
                }
                "AMAZON.ResumeIntent" => {
                    let current_track = {
                        let queue = state.queue.lock().await;
                        queue
                            .as_ref()
                            .and_then(|queue| queue.current_token())
                            .and_then(|token| catalog.track_by_token(token))
                            .cloned()
                    };

                    match current_track.or_else(|| catalog.sample_track().cloned()) {
                        Some(track) => {
                            info!(
                                intent = %intent.name,
                                selected_token = %track.token,
                                selected_title = %track.title,
                                selected_path = %track.relative_path.display(),
                                "resolved playback track for resume"
                            );
                            AlexaResponseEnvelope::play(
                                &settings.skill_name,
                                &track.spoken_description,
                                format!("{}/audio/{}", settings.public_base_url, track.token),
                                track.token.clone(),
                            )
                        }
                        None => {
                            warn!("no playable tracks available in catalog");
                            AlexaResponseEnvelope::plain_text(
                                &settings.skill_name,
                                "I couldn't find any playable tracks in your music library.",
                                true,
                            )
                        }
                    }
                }
                "AMAZON.NextIntent" => {
                    let next_track = {
                        let mut queue = state.queue.lock().await;
                        queue
                            .as_mut()
                            .and_then(|queue| queue.advance())
                            .and_then(|token| catalog.track_by_token(token))
                            .cloned()
                    };

                    match next_track {
                        Some(track) => {
                            info!(
                                intent = %intent.name,
                                selected_token = %track.token,
                                selected_title = %track.title,
                                selected_path = %track.relative_path.display(),
                                "advanced playback queue"
                            );
                            AlexaResponseEnvelope::play_silent(
                                format!("{}/audio/{}", settings.public_base_url, track.token),
                                track.token.clone(),
                            )
                        }
                        None => {
                            warn!(intent = %intent.name, "no next track available");
                            AlexaResponseEnvelope::plain_text(
                                &settings.skill_name,
                                "There is no next track in the current queue.",
                                true,
                            )
                        }
                    }
                }
                "AMAZON.PreviousIntent" => {
                    let previous_track = {
                        let mut queue = state.queue.lock().await;
                        queue
                            .as_mut()
                            .and_then(|queue| queue.rewind())
                            .and_then(|token| catalog.track_by_token(token))
                            .cloned()
                    };

                    match previous_track {
                        Some(track) => {
                            info!(
                                intent = %intent.name,
                                selected_token = %track.token,
                                selected_title = %track.title,
                                selected_path = %track.relative_path.display(),
                                "rewound playback queue"
                            );
                            AlexaResponseEnvelope::play_silent(
                                format!("{}/audio/{}", settings.public_base_url, track.token),
                                track.token.clone(),
                            )
                        }
                        None => {
                            warn!(intent = %intent.name, "no previous track available");
                            AlexaResponseEnvelope::plain_text(
                                &settings.skill_name,
                                "There is no previous track in the current queue.",
                                true,
                            )
                        }
                    }
                }
                "WhatsPlayingIntent" | "WhatIsPlayingIntent" => {
                    let current_track = {
                        let queue = state.queue.lock().await;
                        queue
                            .as_ref()
                            .and_then(|queue| queue.current_token())
                            .and_then(|token| catalog.track_by_token(token))
                            .cloned()
                    };

                    match current_track {
                        Some(track) => {
                            info!(
                                intent = %intent.name,
                                selected_token = %track.token,
                                selected_title = %track.title,
                                selected_path = %track.relative_path.display(),
                                "reported currently playing track"
                            );
                            AlexaResponseEnvelope::plain_text(
                                &settings.skill_name,
                                &format!("Currently playing {}", track.spoken_description),
                                true,
                            )
                        }
                        None => {
                            warn!(intent = %intent.name, "no current track available");
                            AlexaResponseEnvelope::plain_text(
                                &settings.skill_name,
                                "Nothing is currently queued.",
                                true,
                            )
                        }
                    }
                }
                "AMAZON.StopIntent" | "AMAZON.PauseIntent" | "AMAZON.CancelIntent" => {
                    info!(intent = %intent.name, "received playback stop request");
                    AlexaResponseEnvelope::stopped(&settings.skill_name)
                }
                "AMAZON.FallbackIntent" => {
                    warn!("received AMAZON.FallbackIntent");
                    AlexaResponseEnvelope::plain_text(
                        &settings.skill_name,
                        "I didn't understand that. Try saying play Greensleeves.",
                        false,
                    )
                }
                other => AlexaResponseEnvelope::not_supported(&settings.skill_name, other),
            }
        }
        AlexaRequest::AudioPlayerPlaybackStarted {
            token,
            offset_in_milliseconds,
        } => {
            {
                let mut queue = state.queue.lock().await;
                if let Some(queue) = queue.as_mut() {
                    queue.set_current_to_token(&token);
                }
            }
            info!(
                alexa_version = %request_version,
                token = %token,
                offset_in_milliseconds,
                "received AudioPlayer.PlaybackStarted"
            );
            AlexaResponseEnvelope::session_ended()
        }
        AlexaRequest::AudioPlayerPlaybackFinished {
            token,
            offset_in_milliseconds,
        } => {
            info!(
                alexa_version = %request_version,
                token = %token,
                offset_in_milliseconds,
                "received AudioPlayer.PlaybackFinished"
            );
            AlexaResponseEnvelope::session_ended()
        }
        AlexaRequest::AudioPlayerPlaybackStopped {
            token,
            offset_in_milliseconds,
        } => {
            info!(
                alexa_version = %request_version,
                token = %token,
                offset_in_milliseconds,
                "received AudioPlayer.PlaybackStopped"
            );
            AlexaResponseEnvelope::session_ended()
        }
        AlexaRequest::AudioPlayerPlaybackNearlyFinished {
            token,
            offset_in_milliseconds,
        } => {
            info!(
                alexa_version = %request_version,
                token = %token,
                offset_in_milliseconds,
                "received AudioPlayer.PlaybackNearlyFinished"
            );

            let next_track = {
                let mut queue = state.queue.lock().await;
                queue
                    .as_mut()
                    .and_then(|queue| queue.enqueue_next_after(&token))
                    .and_then(|next_token| catalog.track_by_token(next_token))
                    .cloned()
            };

            match next_track {
                Some(track) => {
                    info!(
                        current_token = %token,
                        next_token = %track.token,
                        next_title = %track.title,
                        next_path = %track.relative_path.display(),
                        "enqueued next track for queue continuation"
                    );
                    AlexaResponseEnvelope::enqueue(
                        format!("{}/audio/{}", settings.public_base_url, track.token),
                        track.token.clone(),
                        token,
                    )
                }
                None => {
                    info!(current_token = %token, "no further track available to enqueue");
                    AlexaResponseEnvelope::session_ended()
                }
            }
        }
        AlexaRequest::AudioPlayerPlaybackFailed {
            token,
            offset_in_milliseconds,
            error,
        } => {
            warn!(
                alexa_version = %request_version,
                token = %token,
                offset_in_milliseconds,
                error_type = error.as_ref().and_then(|error| error.r#type.as_deref()).unwrap_or("unknown"),
                error_message = error.as_ref().and_then(|error| error.message.as_deref()).unwrap_or(""),
                "received AudioPlayer.PlaybackFailed"
            );
            AlexaResponseEnvelope::session_ended()
        }
        AlexaRequest::SessionEndedRequest {} => {
            info!(alexa_version = %request_version, "received SessionEndedRequest");
            AlexaResponseEnvelope::session_ended()
        }
    };

    Json(response)
}

async fn stream_audio(
    State(state): State<AppState>,
    AxumPath(token): AxumPath<String>,
) -> Response {
    let Some(track) = state.catalog.track_by_token(&token) else {
        warn!(requested_token = %token, "audio request for unknown token");
        return (StatusCode::NOT_FOUND, "unknown token").into_response();
    };

    info!(
        token = %track.token,
        title = %track.title,
        path = %track.relative_path.display(),
        size = track.file_size,
        "streaming audio track"
    );
    match open_stream_response(track).await {
        Ok(response) => response,
        Err(error) => {
            warn!(%error, token = %track.token, path = %track.path.display(), "failed to open track");
            (StatusCode::INTERNAL_SERVER_ERROR, "failed to read track").into_response()
        }
    }
}

async fn open_stream_response(track: &CatalogTrack) -> anyhow::Result<Response> {
    let file = File::open(&track.path).await?;

    let body = Body::from_stream(ReaderStream::new(file));
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(track.content_type.as_ref())?,
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&track.file_size.to_string())?,
    );
    response
        .headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!(
            "inline; filename=\"{}\"",
            sanitize_header_filename(&track.title)
        ))?,
    );

    Ok(response)
}

fn sanitize_header_filename(value: &str) -> String {
    value.replace('"', "")
}

impl PlaybackQueue {
    fn from_selection(query: &str, selection: &PlaybackSelection) -> Self {
        Self {
            query: query.to_owned(),
            scope: selection.scope,
            tokens: selection
                .tracks
                .iter()
                .map(|track| track.token.clone())
                .collect(),
            current_index: 0,
            playlist_name: selection.playlist_name.clone(),
        }
    }

    fn current_token(&self) -> Option<&str> {
        self.tokens.get(self.current_index).map(String::as_str)
    }

    fn peek_next_token(&self) -> Option<&str> {
        self.tokens.get(self.current_index + 1).map(String::as_str)
    }

    fn advance(&mut self) -> Option<&str> {
        if self.current_index + 1 >= self.tokens.len() {
            return None;
        }

        self.current_index += 1;
        self.current_token()
    }

    fn rewind(&mut self) -> Option<&str> {
        if self.current_index == 0 {
            return None;
        }

        self.current_index -= 1;
        self.current_token()
    }

    fn enqueue_next_after(&mut self, token: &str) -> Option<&str> {
        let index = self
            .tokens
            .iter()
            .position(|candidate| candidate == token)?;
        self.current_index = index;
        self.peek_next_token()
    }

    fn set_current_to_token(&mut self, token: &str) -> bool {
        let Some(index) = self.tokens.iter().position(|candidate| candidate == token) else {
            return false;
        };

        self.current_index = index;
        true
    }

    fn clear_playlist_if_name(&mut self, playlist_name: &str) {
        if self.playlist_name.as_deref() == Some(playlist_name) {
            self.playlist_name = None;
        }
    }

    fn shuffle_remaining(&mut self) -> usize {
        let next_index = self.current_index.saturating_add(1);
        let Some(remaining) = self.tokens.get_mut(next_index..) else {
            return 0;
        };

        let mut rng = rand::rng();
        remaining.shuffle(&mut rng);
        remaining.len()
    }
}

fn playback_announcement(track: &CatalogTrack, scope: MatchScope, queue_len: usize) -> String {
    match scope {
        MatchScope::Track => track.spoken_description.clone(),
        MatchScope::Work if queue_len > 1 => {
            let work = track.work_label.as_deref().unwrap_or("that work");
            format!(
                "{} I queued {} tracks from {}.",
                ensure_sentence(&track.spoken_description),
                queue_len,
                work
            )
        }
        MatchScope::Album if queue_len > 1 => {
            let album = track.album.as_deref().unwrap_or("this album");
            format!(
                "{} I queued {} tracks from {}.",
                ensure_sentence(&track.spoken_description),
                queue_len,
                album
            )
        }
        MatchScope::Artist if queue_len > 1 => {
            let artist = track.artist.as_deref().unwrap_or("that artist");
            format!(
                "{} I queued {} tracks by {}.",
                ensure_sentence(&track.spoken_description),
                queue_len,
                artist
            )
        }
        MatchScope::Playlist if queue_len > 1 => {
            format!(
                "{} I queued {} tracks from that playlist.",
                ensure_sentence(&track.spoken_description),
                queue_len
            )
        }
        MatchScope::Path if queue_len > 1 => {
            format!(
                "{} I queued {} matching tracks.",
                ensure_sentence(&track.spoken_description),
                queue_len
            )
        }
        _ => track.spoken_description.clone(),
    }
}

fn shuffle_announcement(track: &CatalogTrack, scope: MatchScope, queue_len: usize) -> String {
    match scope {
        MatchScope::Track => format!("Shuffling {}", track.spoken_description),
        MatchScope::Work if queue_len > 1 => {
            let work = track.work_label.as_deref().unwrap_or("that work");
            format!(
                "Starting shuffled playback with {} I queued {} shuffled tracks from {}.",
                ensure_sentence(&track.spoken_description),
                queue_len,
                work
            )
        }
        MatchScope::Album if queue_len > 1 => {
            let album = track.album.as_deref().unwrap_or("this album");
            format!(
                "Starting shuffled playback with {} I queued {} shuffled tracks from {}.",
                ensure_sentence(&track.spoken_description),
                queue_len,
                album
            )
        }
        MatchScope::Artist if queue_len > 1 => {
            let artist = track.artist.as_deref().unwrap_or("that artist");
            format!(
                "Starting shuffled playback with {} I queued {} shuffled tracks by {}.",
                ensure_sentence(&track.spoken_description),
                queue_len,
                artist
            )
        }
        MatchScope::Playlist if queue_len > 1 => format!(
            "Starting shuffled playback with {} I queued {} shuffled tracks from that playlist.",
            ensure_sentence(&track.spoken_description),
            queue_len
        ),
        MatchScope::Path if queue_len > 1 => format!(
            "Starting shuffled playback with {} I queued {} shuffled matching tracks.",
            ensure_sentence(&track.spoken_description),
            queue_len
        ),
        _ => format!(
            "Starting shuffled playback with {}",
            ensure_sentence(&track.spoken_description)
        ),
    }
}

fn shuffle_tracks(tracks: &mut [CatalogTrack]) {
    let mut rng = rand::rng();
    tracks.shuffle(&mut rng);
}

fn catalog_summary_text(summary: &crate::catalog::CatalogSummary) -> String {
    let mut text = format!(
        "Yes. You have {} {}",
        summary.tracks,
        pluralize(summary.tracks, "track", "tracks")
    );

    if summary.albums > 0 {
        text.push_str(&format!(
            " across {} {}",
            summary.albums,
            pluralize(summary.albums, "album", "albums")
        ));
    }
    if summary.works > 0 {
        text.push_str(&format!(
            " and {} inferred {}",
            summary.works,
            pluralize(summary.works, "work", "works")
        ));
    }
    text.push_str(&format!(" matching {}.", summary.subject));

    if !summary.examples.is_empty() {
        text.push_str(&format!(
            " Examples include {}.",
            join_examples(&summary.examples)
        ));
    }

    text
}

fn playlist_add_text(result: &PlaylistAddResult) -> String {
    match result.status {
        PlaylistAddStatus::Added => {
            format!(
                "Added {} to playlist {}.",
                result.track_title, result.playlist_name
            )
        }
        PlaylistAddStatus::Created => format!(
            "Created playlist {} and added {}.",
            result.playlist_name, result.track_title
        ),
        PlaylistAddStatus::AlreadyPresent => format!(
            "{} is already in playlist {}.",
            result.track_title, result.playlist_name
        ),
    }
}

fn playlist_remove_text(result: &PlaylistRemoveResult) -> String {
    match result.status {
        PlaylistRemoveStatus::Removed => format!(
            "Removed {} from playlist {}.",
            result.track_title, result.playlist_name
        ),
        PlaylistRemoveStatus::NotPresent => format!(
            "{} was not in playlist {}.",
            result.track_title, result.playlist_name
        ),
    }
}

fn playlist_delete_text(result: &PlaylistDeleteResult) -> String {
    format!("Deleted playlist {}.", result.playlist_name)
}

fn join_examples(examples: &[String]) -> String {
    match examples {
        [] => String::new(),
        [one] => one.clone(),
        [one, two] => format!("{one} and {two}"),
        _ => {
            let mut parts = examples[..examples.len() - 1].join(", ");
            parts.push_str(", and ");
            parts.push_str(&examples[examples.len() - 1]);
            parts
        }
    }
}

fn pluralize<'a>(count: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 { singular } else { plural }
}

fn ensure_sentence(value: &str) -> String {
    if value.ends_with('.') || value.ends_with('!') || value.ends_with('?') {
        value.to_owned()
    } else {
        format!("{value}.")
    }
}
