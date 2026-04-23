use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
pub struct AlexaRequestEnvelope {
    #[serde(default)]
    pub version: Option<String>,
    pub request: AlexaRequest,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
pub enum AlexaRequest {
    LaunchRequest {},
    IntentRequest {
        intent: AlexaIntent,
    },
    #[serde(rename = "AudioPlayer.PlaybackStarted")]
    AudioPlayerPlaybackStarted {
        token: String,
        #[serde(rename = "offsetInMilliseconds", default)]
        offset_in_milliseconds: u64,
    },
    #[serde(rename = "AudioPlayer.PlaybackFinished")]
    AudioPlayerPlaybackFinished {
        token: String,
        #[serde(rename = "offsetInMilliseconds", default)]
        offset_in_milliseconds: u64,
    },
    #[serde(rename = "AudioPlayer.PlaybackStopped")]
    AudioPlayerPlaybackStopped {
        token: String,
        #[serde(rename = "offsetInMilliseconds", default)]
        offset_in_milliseconds: u64,
    },
    #[serde(rename = "AudioPlayer.PlaybackNearlyFinished")]
    AudioPlayerPlaybackNearlyFinished {
        token: String,
        #[serde(rename = "offsetInMilliseconds", default)]
        offset_in_milliseconds: u64,
    },
    #[serde(rename = "AudioPlayer.PlaybackFailed")]
    AudioPlayerPlaybackFailed {
        token: String,
        #[serde(rename = "offsetInMilliseconds", default)]
        offset_in_milliseconds: u64,
        #[serde(default)]
        error: Option<AlexaPlaybackError>,
    },
    SessionEndedRequest {},
}

#[derive(Debug, Deserialize)]
pub struct AlexaIntent {
    pub name: String,
    #[serde(default)]
    pub slots: HashMap<String, AlexaSlot>,
}

#[derive(Debug, Deserialize)]
pub struct AlexaSlot {
    #[serde(default)]
    pub value: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AlexaPlaybackError {
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub r#type: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AlexaResponseEnvelope {
    pub version: &'static str,
    pub response: AlexaResponse,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlexaResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_speech: Option<OutputSpeech>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub directives: Vec<Directive>,
    pub should_end_session: bool,
}

#[derive(Debug, Serialize)]
pub struct OutputSpeech {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub text: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type")]
pub enum Directive {
    #[serde(rename = "AudioPlayer.Play")]
    AudioPlayerPlay {
        #[serde(rename = "playBehavior")]
        play_behavior: &'static str,
        #[serde(rename = "audioItem")]
        audio_item: AudioItem,
    },
    #[serde(rename = "AudioPlayer.Stop")]
    AudioPlayerStop {},
}

#[derive(Debug, Serialize)]
pub struct AudioItem {
    pub stream: AudioStream,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioStream {
    pub token: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_previous_token: Option<String>,
    pub offset_in_milliseconds: u64,
}

impl AlexaResponseEnvelope {
    pub fn plain_text(skill_name: &str, text: &str, should_end_session: bool) -> Self {
        Self {
            version: "1.0",
            response: AlexaResponse {
                output_speech: Some(OutputSpeech {
                    kind: "PlainText",
                    text: format!("{skill_name}: {text}"),
                }),
                directives: Vec::new(),
                should_end_session,
            },
        }
    }

    pub fn welcome(skill_name: &str) -> Self {
        Self {
            version: "1.0",
            response: AlexaResponse {
                output_speech: Some(OutputSpeech {
                    kind: "PlainText",
                    text: format!("Welcome to {skill_name}. Ask me to play music."),
                }),
                directives: Vec::new(),
                should_end_session: false,
            },
        }
    }

    pub fn play(skill_name: &str, title: &str, url: String, token: String) -> Self {
        Self {
            version: "1.0",
            response: AlexaResponse {
                output_speech: Some(OutputSpeech {
                    kind: "PlainText",
                    text: format!("{skill_name} is playing {}", ensure_sentence(title)),
                }),
                directives: vec![Directive::AudioPlayerPlay {
                    play_behavior: "REPLACE_ALL",
                    audio_item: AudioItem {
                        stream: AudioStream {
                            token,
                            url,
                            expected_previous_token: None,
                            offset_in_milliseconds: 0,
                        },
                    },
                }],
                should_end_session: true,
            },
        }
    }

    pub fn play_silent(url: String, token: String) -> Self {
        Self {
            version: "1.0",
            response: AlexaResponse {
                output_speech: None,
                directives: vec![Directive::AudioPlayerPlay {
                    play_behavior: "REPLACE_ALL",
                    audio_item: AudioItem {
                        stream: AudioStream {
                            token,
                            url,
                            expected_previous_token: None,
                            offset_in_milliseconds: 0,
                        },
                    },
                }],
                should_end_session: true,
            },
        }
    }

    pub fn speak_and_play(text: String, url: String, token: String) -> Self {
        Self {
            version: "1.0",
            response: AlexaResponse {
                output_speech: Some(OutputSpeech {
                    kind: "PlainText",
                    text: ensure_sentence(&text),
                }),
                directives: vec![Directive::AudioPlayerPlay {
                    play_behavior: "REPLACE_ALL",
                    audio_item: AudioItem {
                        stream: AudioStream {
                            token,
                            url,
                            expected_previous_token: None,
                            offset_in_milliseconds: 0,
                        },
                    },
                }],
                should_end_session: true,
            },
        }
    }

    pub fn stopped(skill_name: &str) -> Self {
        Self {
            version: "1.0",
            response: AlexaResponse {
                output_speech: Some(OutputSpeech {
                    kind: "PlainText",
                    text: format!("{skill_name} stopped playback."),
                }),
                directives: vec![Directive::AudioPlayerStop {}],
                should_end_session: true,
            },
        }
    }

    pub fn not_supported(skill_name: &str, intent_name: &str) -> Self {
        Self {
            version: "1.0",
            response: AlexaResponse {
                output_speech: Some(OutputSpeech {
                    kind: "PlainText",
                    text: format!("{skill_name} does not support {intent_name} yet."),
                }),
                directives: Vec::new(),
                should_end_session: true,
            },
        }
    }

    pub fn session_ended() -> Self {
        Self {
            version: "1.0",
            response: AlexaResponse {
                output_speech: None,
                directives: Vec::new(),
                should_end_session: true,
            },
        }
    }

    pub fn enqueue(url: String, token: String, expected_previous_token: String) -> Self {
        Self {
            version: "1.0",
            response: AlexaResponse {
                output_speech: None,
                directives: vec![Directive::AudioPlayerPlay {
                    play_behavior: "ENQUEUE",
                    audio_item: AudioItem {
                        stream: AudioStream {
                            token,
                            url,
                            expected_previous_token: Some(expected_previous_token),
                            offset_in_milliseconds: 0,
                        },
                    },
                }],
                should_end_session: true,
            },
        }
    }
}

fn ensure_sentence(value: &str) -> String {
    if value.ends_with('.') || value.ends_with('!') || value.ends_with('?') {
        value.to_owned()
    } else {
        format!("{value}.")
    }
}
