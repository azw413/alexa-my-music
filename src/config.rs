use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Parser;

#[derive(Debug, Clone, Parser)]
#[command(
    name = "alexa-my-music",
    about = "Minimal Alexa-compatible music backend"
)]
pub struct Cli {
    #[arg(long, env = "MY_MUSIC_BIND", default_value = "127.0.0.1:3000")]
    pub bind: SocketAddr,

    #[arg(
        long,
        env = "MY_MUSIC_PUBLIC_BASE_URL",
        default_value = "http://127.0.0.1:3000"
    )]
    pub public_base_url: String,

    #[arg(long, env = "MY_MUSIC_MEDIA_ROOT")]
    pub media_root: PathBuf,

    #[arg(long, env = "MY_MUSIC_SAMPLE_TRACK")]
    pub sample_track: Option<PathBuf>,

    #[arg(long, env = "MY_MUSIC_PLAYLIST_ROOT")]
    pub playlist_root: Option<PathBuf>,

    #[arg(long, env = "MY_MUSIC_SKILL_NAME", default_value = "MyMusic")]
    pub skill_name: String,
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub bind: SocketAddr,
    pub public_base_url: String,
    pub media_root: PathBuf,
    pub sample_track: Option<PathBuf>,
    pub playlist_root: Option<PathBuf>,
    pub skill_name: String,
}

impl Cli {
    pub fn into_settings(self) -> Result<Settings> {
        if !self.media_root.exists() {
            bail!("media root does not exist: {}", self.media_root.display());
        }

        let media_root = self
            .media_root
            .canonicalize()
            .with_context(|| format!("failed to canonicalize {}", self.media_root.display()))?;

        let sample_track = self
            .sample_track
            .map(|sample_track| -> Result<PathBuf> {
                if !sample_track.exists() {
                    bail!("sample track does not exist: {}", sample_track.display());
                }

                let sample_track = sample_track.canonicalize().with_context(|| {
                    format!("failed to canonicalize {}", sample_track.display())
                })?;

                if !sample_track.starts_with(&media_root) {
                    bail!(
                        "sample track {} is not inside media root {}",
                        sample_track.display(),
                        media_root.display()
                    );
                }

                Ok(sample_track)
            })
            .transpose()?;

        let playlist_root = self
            .playlist_root
            .map(|playlist_root| -> Result<PathBuf> {
                if !playlist_root.exists() {
                    bail!("playlist root does not exist: {}", playlist_root.display());
                }

                playlist_root
                    .canonicalize()
                    .with_context(|| format!("failed to canonicalize {}", playlist_root.display()))
            })
            .transpose()?;

        Ok(Settings {
            bind: self.bind,
            public_base_url: self.public_base_url.trim_end_matches('/').to_owned(),
            media_root,
            sample_track,
            playlist_root,
            skill_name: self.skill_name,
        })
    }
}
