//! The HTTP routes, in the shapes OpenAI's API uses.

use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::multipart::{Field, MultipartError, MultipartRejection};
use axum::extract::{DefaultBodyLimit, Multipart, Path, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use tinyasr::Word;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc::Receiver;

use crate::catalog::Entry;
use crate::engine::{Engine, Job, Message};
use crate::format;

pub struct App {
    pub engine: Arc<Engine>,
    pub api_key: Option<String>,
    pub beam: usize,
}

pub fn router(app: App, max_upload: usize) -> Router {
    let app = Arc::new(app);
    Router::new()
        .route("/v1/audio/transcriptions", post(transcribe).layer(DefaultBodyLimit::max(max_upload)))
        .route("/v1/models", get(list_models))
        .route("/v1/models/{id}", get(get_model))
        .route_layer(from_fn_with_state(app.clone(), authorize))
        .route("/health", get(|| async { Json(json!({"status": "ok"})) }))
        .fallback(|| async { ApiError::new(StatusCode::NOT_FOUND, "Unknown request URL.", None, Some("unknown_url")) })
        .method_not_allowed_fallback(|| async { ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.", None, None) })
        .with_state(app)
}

// ------------------------------------------------------------------------------------------------- errors

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
    param: Option<&'static str>,
    code: Option<&'static str>,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>, param: Option<&'static str>, code: Option<&'static str>) -> ApiError {
        ApiError { status, message: message.into(), param, code }
    }

    fn invalid(param: &'static str, message: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::BAD_REQUEST, message, Some(param), None)
    }

    /// Logged in full; the client only learns that it was not its fault.
    pub fn internal(detail: String) -> ApiError {
        eprintln!("error: {detail}");
        ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "The server had an error processing the request.", None, None)
    }

    pub fn bad_audio() -> ApiError {
        ApiError::invalid("file", "The file could not be decoded as audio.")
    }

    pub fn model_not_found(model: &str) -> ApiError {
        let message = format!("The model '{model}' does not exist. Use 'tinyasr' to choose by language, or an id from /v1/models.");
        ApiError::new(StatusCode::NOT_FOUND, message, Some("model"), Some("model_not_found"))
    }

    pub fn language(language: &str, model: &str) -> ApiError {
        ApiError::invalid("language", format!("Language '{language}' is not supported by model '{model}'. See /v1/models for the codes."))
    }

    fn body(&self) -> Value {
        let kind = if self.status.is_server_error() { "server_error" } else { "invalid_request_error" };
        json!({"error": {"message": self.message, "type": kind, "param": self.param, "code": self.code}})
    }
}

impl From<MultipartError> for ApiError {
    fn from(e: MultipartError) -> ApiError {
        ApiError::new(e.status(), e.body_text(), None, None)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.body())).into_response()
    }
}

// ------------------------------------------------------------------------------------------------- routes

async fn authorize(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    if let Some(key) = &app.api_key {
        let given = req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
        if !given.is_some_and(|g| same(g.as_bytes(), key.as_bytes())) {
            return ApiError::new(StatusCode::UNAUTHORIZED, "Incorrect or missing API key.", None, Some("invalid_api_key")).into_response();
        }
    }
    next.run(req).await
}

/// Equality in a time that does not tell how much of the key was right.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

fn model_json(id: &str, languages: Vec<&String>) -> Value {
    json!({"id": id, "object": "model", "created": 0, "owned_by": "tinyasr", "languages": languages})
}

fn models_json(entries: &[Entry]) -> Vec<Value> {
    let auto = model_json("tinyasr", entries.iter().flat_map(|e| &e.languages).collect());
    std::iter::once(auto).chain(entries.iter().map(|e| model_json(&e.id, e.languages.iter().collect()))).collect()
}

async fn list_models(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!({"object": "list", "data": models_json(&app.engine.catalog.entries)}))
}

async fn get_model(State(app): State<Arc<App>>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    models_json(&app.engine.catalog.entries).into_iter().find(|m| m["id"] == *id).map(Json).ok_or_else(|| ApiError::model_not_found(&id))
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Format {
    Json,
    Text,
    Srt,
    Vtt,
    VerboseJson,
}

struct Params {
    job: Job,
    format: Format,
    stream: bool,
    words: bool,
    segments: bool,
}

async fn transcribe(State(app): State<Arc<App>>, form: Result<Multipart, MultipartRejection>) -> Result<Response, ApiError> {
    let form = form.map_err(|e| ApiError::new(e.status(), e.body_text(), None, None))?;
    let p = read_form(form, app.beam).await?;
    app.engine.catalog.select(&p.job.model)?; // before waiting for a slot
    let mut rx = app.engine.start(p.job);
    let language = match rx.recv().await {
        Some(Message::Start(l)) => l,
        Some(Message::Failed(e)) => return Err(e),
        _ => return Err(ApiError::internal("the recognizer stopped early".into())),
    };
    if p.stream {
        return Ok(stream(rx));
    }

    let mut words = Vec::new();
    let duration = loop {
        match rx.recv().await {
            Some(Message::Piece(w)) => words.extend(w.into_iter().flat_map(format::split_sentences)),
            Some(Message::Done(s)) => break s,
            Some(Message::Failed(e)) => return Err(e),
            _ => return Err(ApiError::internal("the recognizer stopped early".into())),
        }
    };
    let plain = |mime: &'static str, body: String| ([(header::CONTENT_TYPE, mime)], body).into_response();
    Ok(match p.format {
        Format::Json => Json(json!({"text": format::text(&words), "usage": usage(duration)})).into_response(),
        Format::Text => plain("text/plain; charset=utf-8", format::text(&words) + "\n"),
        Format::Srt => plain("application/x-subrip; charset=utf-8", format::srt(&words)),
        Format::Vtt => plain("text/vtt; charset=utf-8", format::vtt(&words)),
        Format::VerboseJson => Json(verbose(&words, language, duration, p.words, p.segments)).into_response(),
    })
}

fn usage(duration: f64) -> Value {
    json!({"type": "duration", "seconds": duration.ceil() as u64})
}

/// f32 times as the short decimals they are, not their f64 expansion.
fn round(s: f32) -> f64 {
    (s as f64 * 1000.0).round() / 1000.0
}

fn verbose(words: &[Word], language: Option<String>, duration: f64, with_words: bool, with_segments: bool) -> Value {
    let mut v = json!({
        "task": "transcribe", "language": language.unwrap_or_default(), "duration": duration,
        "text": format::text(words), "usage": usage(duration),
    });
    if with_words {
        v["words"] = words.iter().map(|w| json!({"word": w.text, "start": round(w.start), "end": round(w.end)})).collect();
    }
    if with_segments {
        // Typed clients require every field. TinyASR does not report the last five: fixed placeholders.
        let segment = |(i, g): (usize, &&[Word])| {
            json!({
                "id": i, "seek": 0, "start": round(g[0].start), "end": round(g[g.len() - 1].end), "text": format::text(g),
                "tokens": [], "temperature": 0.0, "avg_logprob": 0.0, "compression_ratio": 1.0, "no_speech_prob": 0.0,
            })
        };
        v["segments"] = format::segments(words).iter().enumerate().map(segment).collect();
    }
    v
}

fn stream(rx: Receiver<Message>) -> Response {
    let event = |v: Value| Some(Ok::<_, Infallible>(Event::default().data(v.to_string())));
    let events = futures_util::stream::unfold((rx, String::new()), move |(mut rx, mut text)| async move {
        // after the last message the channel is closed, which ends the stream
        let v = match rx.recv().await? {
            Message::Piece(words) => {
                let from = text.len();
                format::append(&mut text, &words);
                json!({"type": "transcript.text.delta", "delta": text[from..]})
            }
            Message::Done(s) => json!({"type": "transcript.text.done", "text": text, "usage": usage(s)}),
            Message::Failed(e) => e.body(),
            Message::Start(_) => unreachable!("sent once, before the stream"),
        };
        event(v).map(|e| (e, (rx, text)))
    });
    Sse::new(events).into_response()
}

// ------------------------------------------------------------------------------------------------- form

async fn save(mut field: Field<'_>) -> Result<tempfile::TempPath, ApiError> {
    let fail = |e: std::io::Error| ApiError::internal(format!("saving an upload: {e}"));
    let (file, path) = tempfile::NamedTempFile::new().map_err(fail)?.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    while let Some(chunk) = field.chunk().await? {
        file.write_all(&chunk).await.map_err(fail)?;
    }
    file.flush().await.map_err(fail)?;
    Ok(path)
}

async fn read_form(mut form: Multipart, beam: usize) -> Result<Params, ApiError> {
    let (mut file, mut model, mut language, mut prompt) = (None, None, None, None);
    let (mut format, mut stream, mut words, mut segments) = (Format::Json, false, false, false);
    while let Some(field) = form.next_field().await? {
        let name = field.name().unwrap_or_default().to_string();
        if name == "file" {
            file = Some(save(field).await?);
            continue;
        }
        let value = field.text().await?;
        let value = value.trim();
        match name.as_str() {
            "model" => model = Some(value.to_string()),
            "language" => language = Some(value.to_string()).filter(|v| !v.is_empty()),
            "prompt" => prompt = Some(value.to_string()).filter(|v| !v.is_empty()),
            "response_format" => {
                format = match value {
                    "" | "json" => Format::Json,
                    "text" => Format::Text,
                    "srt" => Format::Srt,
                    "vtt" => Format::Vtt,
                    "verbose_json" => Format::VerboseJson,
                    _ => return Err(ApiError::invalid("response_format", format!("Unsupported response_format '{value}'. Use json, text, srt, verbose_json or vtt."))),
                }
            }
            "stream" => {
                stream = match value.to_ascii_lowercase().as_str() {
                    "true" | "1" => true,
                    "" | "false" | "0" => false,
                    _ => return Err(ApiError::invalid("stream", "'stream' must be true or false.")),
                }
            }
            "timestamp_granularities[]" | "timestamp_granularities" => match value {
                "word" => words = true,
                "segment" => segments = true,
                _ => return Err(ApiError::invalid("timestamp_granularities", "Use 'word' or 'segment'.")),
            },
            "include[]" | "include" => return Err(ApiError::invalid("include", "'include' is not supported: TinyASR does not report log probabilities.")),
            // no effect here: decoding is never sampled, and audio is always cut by voice detection
            _ => {}
        }
    }
    let file = file.ok_or_else(|| ApiError::invalid("file", "Missing required field 'file'."))?;
    let model = model.filter(|m| !m.is_empty()).ok_or_else(|| ApiError::invalid("model", "Missing required field 'model'."))?;
    if stream && !matches!(format, Format::Json | Format::Text) {
        return Err(ApiError::invalid("response_format", "With stream=true, response_format must be json or text."));
    }
    if (words || segments) && format != Format::VerboseJson {
        return Err(ApiError::invalid("timestamp_granularities", "timestamp_granularities needs response_format=verbose_json."));
    }
    Ok(Params { job: Job { file, model, language, prompt, beam }, format, stream, words, segments: segments || !words })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use tower::ServiceExt;

    fn app(key: Option<&str>) -> Router {
        let catalog = crate::catalog::Catalog::load(&crate::default_models_dir()).unwrap();
        let engine = Arc::new(Engine::new(catalog, 1, 1, 1).unwrap());
        router(App { engine, api_key: key.map(Into::into), beam: 1 }, 200_000)
    }

    /// A second of silence.
    fn wav() -> Vec<u8> {
        let n = 32_000u32;
        let mut b = b"RIFF".to_vec();
        b.extend((36 + n).to_le_bytes());
        b.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        b.extend(16_000u32.to_le_bytes());
        b.extend(32_000u32.to_le_bytes());
        b.extend(b"\x02\0\x10\0data");
        b.extend(n.to_le_bytes());
        b.resize(44 + n as usize, 0);
        b
    }

    async fn send(app: Router, req: axum::http::request::Builder, body: Vec<u8>) -> (StatusCode, String) {
        let r = app.oneshot(req.body(Body::from(body)).unwrap()).await.unwrap();
        (r.status(), String::from_utf8(to_bytes(r.into_body(), usize::MAX).await.unwrap().to_vec()).unwrap())
    }

    async fn post_form(file: &[u8], fields: &[(&str, &str)]) -> (StatusCode, String) {
        let mut b = Vec::new();
        for (k, v) in fields {
            b.extend(format!("--X\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").bytes());
        }
        b.extend(b"--X\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a\"\r\n\r\n");
        b.extend(file);
        b.extend(b"\r\n--X--\r\n");
        let req = Request::post("/v1/audio/transcriptions").header("content-type", "multipart/form-data; boundary=X");
        send(app(None), req, b).await
    }

    #[tokio::test]
    async fn bad_requests_name_the_field() {
        let w = wav();
        for (fields, status, param) in [
            (&[][..], 400, "model"),
            (&[("model", "nope")], 404, "model"),
            (&[("model", "tinyasr"), ("language", "xx")], 400, "language"),
            (&[("model", "ja"), ("language", "en")], 400, "language"),
            (&[("model", "tinyasr"), ("response_format", "diarized_json")], 400, "response_format"),
            (&[("model", "tinyasr"), ("response_format", "srt"), ("stream", "true")], 400, "response_format"),
            (&[("model", "tinyasr"), ("timestamp_granularities[]", "word")], 400, "timestamp_granularities"),
            (&[("model", "tinyasr"), ("include[]", "logprobs")], 400, "include"),
        ] {
            let (s, b) = post_form(&w, fields).await;
            let v: Value = serde_json::from_str(&b).unwrap();
            assert_eq!((s.as_u16(), v["error"]["param"].as_str()), (status, Some(param)), "{fields:?}: {b}");
        }
    }

    #[tokio::test]
    async fn files_that_are_not_audio_are_refused() {
        // the second is a playlist naming another file: ffmpeg must not follow it
        let playlist = b"ffconcat version 1.0\nfile '/etc/hosts'\n";
        for f in [&b"not audio"[..], playlist, b""] {
            let (s, b) = post_form(f, &[("model", "tinyasr"), ("language", "en")]).await;
            assert_eq!(s, 400, "{b}");
            assert!(b.contains("could not be decoded"), "{b}");
        }
        assert_eq!(post_form(&vec![0; 300_000], &[("model", "tinyasr")]).await.0, 413);
    }

    #[tokio::test]
    async fn silence_is_empty_text() {
        for lang in [&[("model", "whisper-1")][..], &[("model", "whisper-1"), ("language", "en")]] {
            let (s, b) = post_form(&wav(), lang).await;
            assert_eq!(s, 200, "{b}");
            assert_eq!(serde_json::from_str::<Value>(&b).unwrap(), json!({"text": "", "usage": {"type": "duration", "seconds": 1}}));
        }
    }

    #[tokio::test]
    async fn the_key_guards_v1_only() {
        let get = |p: &str| Request::get(p);
        assert_eq!(send(app(Some("k")), get("/v1/models"), vec![]).await.0, 401);
        assert_eq!(send(app(Some("k")), get("/v1/models").header("authorization", "Bearer no"), vec![]).await.0, 401);
        assert_eq!(send(app(Some("k")), get("/v1/models").header("authorization", "Bearer k"), vec![]).await.0, 200);
        assert_eq!(send(app(Some("k")), get("/health"), vec![]).await.0, 200);
        assert_eq!(send(app(None), get("/v1/models/ja"), vec![]).await.0, 200);
        assert_eq!(send(app(None), get("/v1/nothing"), vec![]).await.0, 404);
    }
}
