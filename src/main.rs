//! An OpenAI-compatible transcription server for TinyASR.

mod api;
mod audio;
mod catalog;
mod engine;
mod format;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;

use clap::Parser;

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Address to listen on. Set an API key before using one that other machines can reach.
    #[arg(long, env = "TINYASR_LISTEN", default_value = "127.0.0.1:8000")]
    listen: SocketAddr,
    /// Folder with the .tzf.gz models; models.json is in it or beside it.
    #[arg(long, env = "TINYASR_MODELS", default_value_os_t = default_models_dir())]
    models: PathBuf,
    /// Require "Authorization: Bearer <key>" on /v1 routes.
    #[arg(long, env = "TINYASR_API_KEY", hide_env_values = true)]
    api_key: Option<String>,
    /// CPU threads for one transcription.
    #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u16).range(1..))]
    threads: u16,
    /// Transcriptions at the same time; further requests wait.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..))]
    jobs: u16,
    /// Model files kept in memory; the least recently used is dropped.
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u16).range(1..))]
    max_loaded: u16,
    /// Beam width; 1 is fastest.
    #[arg(long, default_value_t = tinyasr::DEFAULT_BEAM as u16, value_parser = clap::value_parser!(u16).range(1..=32))]
    beam: u16,
    /// Largest upload, in MB.
    #[arg(long, default_value_t = 100)]
    max_upload_mb: usize,
}

/// The models of the TinyASR checkout this was built against.
fn default_models_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../tinyasr/models")
}

#[tokio::main]
async fn main() -> ExitCode {
    match serve(Args::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn serve(a: Args) -> Result<(), String> {
    Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("ffmpeg is needed to decode audio and could not be run: {e}"))?;
    let api_key = a.api_key.filter(|k| !k.is_empty());
    if api_key.is_none() && !a.listen.ip().is_loopback() {
        eprintln!("warning: listening on {} without an API key", a.listen);
    }
    let catalog = catalog::Catalog::load(&a.models)?;
    let (files, languages) = (catalog.entries.len(), catalog.entries.iter().map(|e| e.languages.len()).sum::<usize>());
    let engine = Arc::new(engine::Engine::new(catalog, a.threads.into(), a.max_loaded.into(), a.jobs.into())?);
    let app = api::router(api::App { engine, api_key, beam: a.beam.into() }, a.max_upload_mb.saturating_mul(1_000_000));
    let listener = tokio::net::TcpListener::bind(a.listen).await.map_err(|e| format!("cannot listen on {}: {e}", a.listen))?;
    println!("listening on http://{}/v1 ({files} models, {languages} language codes)", a.listen);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|e| e.to_string())
}

/// Ctrl-C, or SIGTERM: what `docker stop` and service managers send.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = ctrl_c => {}
                _ = term.recv() => {}
            }
        } else {
            ctrl_c.await;
        }
    }
    #[cfg(not(unix))]
    ctrl_c.await;
}
