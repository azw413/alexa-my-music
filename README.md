# alexa-my-music

`alexa-my-music` is a self-hosted Rust backend for an Alexa custom skill that plays music from a local library, with a bias toward classical-music queries.

## Current Status

This repository contains a working single-instance service.

Implemented today:

- Rust `axum` web service
- Alexa custom skill endpoint using `AudioPlayer.Play`
- Recursive scan of a local music directory
- Tag-aware catalog scan using `lofty`, with filesystem fallback when tags are missing
- In-memory catalog matching by track title, album, artist, composer, and path text
- Heuristic work grouping for numbered classical works such as symphonies
- Streaming of indexed `.mp3` and `.m4a` files by token
- In-memory queueing for track, work, album, and artist-style matches
- Queue controls for next, previous, resume, and shuffle
- `What's playing`, catalog query, help, and fallback responses
- Terminal logging for Alexa requests, resolution, queue state, and audio streaming
- Checked-in Alexa interaction model in [skill.json](/Users/andrew/RustRover/alexa-my-music/skill.json)

Still rough or not implemented:

- Alexa request signature verification
- deeper work and movement modeling beyond the current heuristics
- fuzzy or phonetic matching for badly mangled Alexa transcripts
- persistent queue state across restarts

## Project Stance

This project is intentionally:

- single-user
- self-hosted
- one running instance
- one local music library
- in-memory for active playback state

That is the intended shape, not a temporary compromise. The goal is not to build a multi-user streaming service or a hosted backend.

## Command Line Arguments

Arguments:

- `--bind <HOST:PORT>`
  Default: `127.0.0.1:3000`
- `--public-base-url <URL>`
  Default: `http://127.0.0.1:3000`
- `--media-root <PATH>`
  Required. Root folder to scan for audio files.
- `--sample-track <PATH>`
  Optional. Startup fallback track inside the media root.
- `--skill-name <NAME>`
  Default: `MyMusic`

Minimal run command:

```bash
cargo run -- \
  --bind 0.0.0.0:3001 \
  --public-base-url https://music.example.com \
  --media-root "/absolute/path/to/your/music/library"
```

Optional sample track:

```bash
cargo run -- \
  --bind 0.0.0.0:3001 \
  --public-base-url https://music.example.com \
  --media-root "/absolute/path/to/your/music/library" \
  --sample-track "/absolute/path/to/your/music/library/Some Artist/Some Album/01-Track.mp3"
```

Environment variable form:

```bash
export MY_MUSIC_BIND=0.0.0.0:3001
export MY_MUSIC_PUBLIC_BASE_URL=https://music.example.com
export MY_MUSIC_MEDIA_ROOT="/absolute/path/to/your/music/library"
export MY_MUSIC_SKILL_NAME=MyMusic
cargo run
```

Production-style example behind a reverse proxy:

```bash
cargo run --release -- \
  --bind 127.0.0.1:3001 \
  --public-base-url https://music.example.com \
  --media-root "/srv/music"
```

Notes:

- `MY_MUSIC_MEDIA_ROOT` or `--media-root` is required
- `MY_MUSIC_SAMPLE_TRACK` or `--sample-track` is optional
- if no sample track is specified, the scanner uses the first indexed track
- Alexa must reach the service over public HTTPS, even if the Rust server itself listens on plain HTTP behind a reverse proxy

## Alexa Console Setup

This project expects an Alexa `Custom` skill.

The checked-in interaction model lives in:

- [skill.json](/Users/andrew/RustRover/alexa-my-music/skill.json)

Suggested setup in the Alexa Developer Console:

1. Create a new `Custom` skill.
2. Choose `Provision your own` hosting.
3. Pick your locale, for example `English (UK)`.
4. Set an invocation name that does not collide with built-in Alexa features.
5. In `Build > Custom > Interfaces`, enable `AudioPlayer`.
6. In `Build > Custom > Endpoint`, set the endpoint to `https://your-public-host.example.com/api/alexa`.
7. Build the interaction model.
8. Test on a real device as well as in the simulator.

### Keeping `skill.json` And The Console In Sync

Recommended workflow:

1. Update [skill.json](/Users/andrew/RustRover/alexa-my-music/skill.json) in the repo when intents, slots, or utterances change.
2. Apply the same changes in the Alexa Developer Console.
3. Build the model in the console.
4. Test the updated behavior against the running backend.

There is no automated skill deployment flow yet, so the console is still the live source of truth.

### Endpoint Configuration

Alexa requests are handled at:

- `POST /api/alexa`

Audio is streamed from:

- `GET /audio/{token}`

Your `--public-base-url` must match the public HTTPS origin Alexa should use. Example:

```bash
--public-base-url https://music.whaley.org.uk
```

That produces stream URLs like:

```text
https://music.whaley.org.uk/audio/track-123
```

Do not set `--public-base-url` to an internal URL such as `http://127.0.0.1:3001`.

## Alexa Interaction Model

The skill uses free-text query slots.

Recommended slot for query-style intents:

- slot name: `query`
- slot type: `AMAZON.SearchQuery`

### Custom Intents To Define

#### `PlayMusicIntent`

Sample utterances:

- `play {query}`
- `play music {query}`
- `play music by {query}`
- `play track {query}`
- `play song {query}`

#### `ShuffleMusicIntent`

Sample utterances:

- `shuffle {query}`
- `shuffle songs by {query}`
- `shuffle music by {query}`
- `shuffle tracks by {query}`

#### `WhatsPlayingIntent`

No slots required.

Sample utterances:

- `what's playing`
- `what is playing`
- `what song is playing`
- `what track is playing`

The backend accepts both `WhatsPlayingIntent` and `WhatIsPlayingIntent`.

#### `CatalogQueryIntent`

Sample utterances:

- `do I have anything by {query}`
- `do I have any works by {query}`
- `what music do I have by {query}`
- `what do I have by {query}`
- `what works do I have by {query}`

The checked-in [skill.json](/Users/andrew/RustRover/alexa-my-music/skill.json) includes a broader set of catalog-query utterances than the examples listed here.

### Built-in Intents To Enable

- `AMAZON.NextIntent`
- `AMAZON.PreviousIntent`
- `AMAZON.ResumeIntent`
- `AMAZON.HelpIntent`
- `AMAZON.StopIntent`
- `AMAZON.PauseIntent`
- `AMAZON.CancelIntent`
- `AMAZON.FallbackIntent`
- `AMAZON.ShuffleOnIntent`

### Practical Notes

- `play music by Elgar` only works if Alexa maps it to `PlayMusicIntent` and fills the `query` slot
- `shuffle` with no query depends on `AMAZON.ShuffleOnIntent` and an already active queue
- `next` and `previous` are intentionally silent transport controls
- `what's playing` is the intended place to speak track metadata without changing the queue
- during active `AudioPlayer` playback, custom intents still generally need the invocation phrase, for example `Alexa, ask MyMusic what's playing`

## TLS, Certificates, and Reverse Proxying

Alexa must reach both the skill endpoint and the returned audio URLs over public HTTPS.

Practical implications:

- the endpoint should look like `https://music.example.com/api/alexa`
- audio URLs should look like `https://music.example.com/audio/track-123`
- the Rust service can still listen on plain HTTP locally, for example `127.0.0.1:3001`
- a reverse proxy can terminate TLS and forward requests to the Rust service

### Certificate Notes

- use a publicly trusted certificate, for example Let's Encrypt
- the certificate hostname must match the hostname used in `--public-base-url`
- if the certificate is wrong, expired, or for a different hostname, Alexa playback will fail

### Apache Reverse Proxy Example

```apache
<VirtualHost *:443>
    ServerName music.example.com

    SSLEngine on
    SSLCertificateFile /etc/letsencrypt/live/music.example.com/fullchain.pem
    SSLCertificateKeyFile /etc/letsencrypt/live/music.example.com/privkey.pem

    ProxyPreserveHost On
    RequestHeader set X-Forwarded-Proto "https"

    ProxyPass / http://127.0.0.1:3001/
    ProxyPassReverse / http://127.0.0.1:3001/
</VirtualHost>
```

Apache modules typically needed:

- `proxy`
- `proxy_http`
- `ssl`
- `headers`

Start the Rust service like this behind that proxy:

```bash
cargo run --release -- \
  --bind 127.0.0.1:3001 \
  --public-base-url https://music.example.com \
  --media-root "/srv/music"
```

## Operational Notes

- the current prototype does not verify Alexa request signatures yet
- the queue is intentionally in memory only, so restarting the service loses queue state
- test on a real Echo device as well as in the Alexa simulator
- the Alexa iOS app is not always a reliable proxy for real device playback behavior

## Debug Endpoints

- `GET /health`
- `GET /api/admin/search?q=...`
- `POST /api/alexa`
- `GET /audio/{token}`

## Short Roadmap

The remaining improvements most likely to matter in day-to-day use are:

- better work and movement inference for mixed classical albums
- cleaner spoken descriptions for classical tracks
- stronger matching for nicknames, catalogue numbers, and mangled Alexa transcripts
- Alexa request signature verification
- optional support for more file formats if needed
