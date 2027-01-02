# tinyasr-server

An OpenAI-compatible `/v1/audio/transcriptions` server for [TinyASR](https://github.com/dkaraush/tinyasr). It runs offline.

> **CPU only.** TinyASR has no GPU implementation yet, so this server does not use a GPU.

## Run

Needs Rust and `ffmpeg` on the `PATH`. TinyASR's code and models must be in a folder named `tinyasr` beside this one
(a download of about 1.4 GB, for all languages):

```sh
git clone --depth 1 https://github.com/dkaraush/tinyasr.git
git clone https://github.com/changtimwu/tinyasr-server.git
cd tinyasr-server
cargo run --release
```

Tested with TinyASR commit `82df8aa`. Use `--models` to read the models from another folder. Then, with your own file:

```sh
curl http://127.0.0.1:8000/v1/audio/transcriptions -F file=@talk.mp3 -F model=tinyasr -F language=en
```

```python
from openai import OpenAI
client = OpenAI(base_url="http://127.0.0.1:8000/v1", api_key="unused")
print(client.audio.transcriptions.create(model="tinyasr", file=open("talk.mp3", "rb")).text)
```

It listens on this computer only. To open it to others, use `--listen 0.0.0.0:8000` and set a key in the
`TINYASR_API_KEY` environment variable. There is no TLS. `--help` lists the other options (threads, jobs at the same
time, models kept in memory, beam width, upload limit).

## Docker

```sh
docker run --rm -p 127.0.0.1:8000:8000 ghcr.io/changtimwu/tinyasr-server
```

The image holds the server, `ffmpeg` and the models for all languages, and needs no network to run. It is about
1.9 GB, of which 1.3 GB are the models, for `linux/amd64` and `linux/arm64`. Each
[release](https://github.com/changtimwu/tinyasr-server/releases) names its image version, such as `:0.1.0`.

To build it yourself, from this folder alone: `docker build -t tinyasr-server .`

If you already have TinyASR beside this folder, add `--build-context tinyasr=../tinyasr` to the build to use it instead
of downloading it again. It should be at the commit named in the `Dockerfile`.

- Options go at the end: `docker run ... tinyasr-server --threads 8`.
- `-p 8000:8000` would open the port to your network. Set a key first: `-e TINYASR_API_KEY=...`.
- The container runs as a non-root user and also works with `--read-only --tmpfs /tmp`.
- Memory: about 15 MB idle and 450 MB at peak in a test that ran all the models one after another on short clips, with
  the default of two kept loaded. `--max-loaded 1` lowers the peak to about 380 MB, and 4 raises it to about 600 MB.
- To use fewer languages, mount your own folder with the models you want, `models.json`, `silero_vad.onnx.gz` and
  `tinylid.bin.gz`: `-v ./my-models:/models:ro`.

This is an independent project, not affiliated with TinyASR, Telegram or OpenAI.

## Routes

| Route | |
|---|---|
| `POST /v1/audio/transcriptions` | see below |
| `GET /v1/models`, `GET /v1/models/{id}` | model files, with a `languages` list |
| `GET /health` | needs no key |

## Request fields

| Field | Behaviour |
|---|---|
| `file` | anything ffmpeg reads in a common container: mp3, m4a, mp4, wav, webm, ogg, flac, ... |
| `model` | `tinyasr` picks the file by language, and so do `whisper-1`, `gpt-4o-transcribe`, `gpt-4o-mini-transcribe` and `auto`, which clients often hard-code. An id from `/v1/models` uses that file. |
| `language` | recommended. If missing, it is detected from the first minute. One language per file: mixed speech is not split. |
| `prompt` | makes rare words and names in it more likely. It is not an instruction and does not set a style. |
| `response_format` | `json`, `text`, `srt`, `verbose_json`, `vtt` |
| `timestamp_granularities[]` | `word`, `segment`; only with `verbose_json` |
| `stream` | sends `transcript.text.delta` events, a sentence or so at a time, then `transcript.text.done` |
| `temperature`, `chunking_strategy` | accepted, no effect |
| `include[]`, `diarized_json` | refused: TinyASR has no log probabilities or speaker labels |

## Several requests at once

By default one transcription runs at a time and further requests wait their turn. `--jobs` sets how many run at once,
and `--threads` how many CPU threads each one uses.

Eight requests sent together, each with the same English recording of 2 min 13 s, on an M1 Max (8 performance cores,
single runs, not in Docker):

| Options | One request alone | All eight done | Memory afterwards |
|---|---|---|---|
| `--jobs 1 --threads 4` (default) | 2.9 s | 23.4 s | 224 MB |
| `--jobs 4 --threads 4` | 2.9 s | 11.0 s | 345 MB |
| `--jobs 4 --threads 1` | 6.2 s | 13.4 s | 437 MB |
| `--jobs 8 --threads 1` | 6.5 s | 7.9 s | 715 MB |

- For a few users at once, try `--jobs 4 --threads 4`: a single request stays as fast, and a burst is done sooner.
- For many files, try one job per performance core with `--threads 1`: the most work done overall, but each file takes longer.
- Jobs that use the same model file share one copy of it. If requests use more than two model files, raise
  `--max-loaded`, or models are loaded again and again.

Limits:

- The queue has no maximum length, and a waiting client may time out. If a client disconnects, its job is cancelled.
- Each request is a complete file. `stream` sends the text as it is recognized; live audio input is not supported.

## Several languages at once

One server handles all the languages. Each request names its own, so a Chinese and a Korean recording can be sent to
the same server together. Start it with `--jobs 2` or more, or the second one waits for the first:

```sh
curl http://127.0.0.1:8000/v1/audio/transcriptions -F file=@a.mp3 -F model=tinyasr -F language=zh-Hant &
curl http://127.0.0.1:8000/v1/audio/transcriptions -F file=@b.mp3 -F model=tinyasr -F language=ko &
wait
```

- Codes: `curl http://127.0.0.1:8000/v1/models` lists them, by model file. A region works too: `zh-TW` gives
  `zh-Hant`, `en-US` gives `en`.
- Chinese: `zh-Hant` writes traditional characters and `zh-Hans` simplified ones. `zh` and detected Chinese come out
  simplified, so send `zh-Hant` if you want traditional. Cantonese is `yue`.
- Set `--max-loaded` to the number of model files in regular use (default 2), if memory allows. Languages in the same
  file, such as English, Russian and Ukrainian, count once. Loading a file again adds about 0.2 s to a request.
- Send `language` when you know it. Detection picks one language for the whole file, from its first minute.
- Split recordings that switch language, and send each part with its own `language`. Otherwise speech in the other
  language can be missing or wrong, with no error: in a test, Chinese followed by Korean, sent as `ko`, returned only
  the Korean.

## Differences from OpenAI

- `language` in `verbose_json` is a code (`en`), not a name (`english`).
- In `verbose_json` segments, `tokens`, `temperature`, `avg_logprob`, `compression_ratio` and `no_speech_prob` are
  fixed placeholders. Do not filter on them.
- Words keep their punctuation. Japanese has no word timestamps: its "words" are sentences, and where several come
  at once their times are estimated from their length.
- No `/v1/audio/translations` and no realtime API.

## Test

```sh
cargo test --release                      # needs the models and ffmpeg
cargo test --release -- --include-ignored # also loads every model file
tests/image.sh tinyasr-server             # checks a container image; needs docker and jq
```

## Release

Set `version` in `Cargo.toml`, run `cargo check` to update `Cargo.lock`, and merge both to `main`. Then tag that commit:

```sh
git tag v0.1.0 && git push origin v0.1.0
```

The [workflow](.github/workflows/release.yml) builds the image on both platforms, tests it, publishes it, and creates the
GitHub release last. New models or a new base image also need a new version.

## License

[Apache License 2.0](LICENSE)
