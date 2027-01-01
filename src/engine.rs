//! Loaded models and the recognition of one file.

use std::path::Path;
use std::sync::{Arc, Mutex};

use tinyasr::{Files, Models, Transcription, Word, lid};
use tokio::sync::{Semaphore, mpsc};

use crate::api::ApiError;
use crate::audio::Decoder;
use crate::catalog::{Catalog, Entry, find_language, gunzip};

/// Audio handed to the recognizer at a time (s).
const STEP: usize = 10;
/// Audio the language is detected from (s): what tinylid's documentation recommends.
const DETECT: usize = 60;

pub struct Engine {
    pub catalog: Catalog,
    vad: Vec<u8>,
    lid: lid::Model,
    /// Most recently used last.
    loaded: Mutex<Vec<(String, Arc<Models>)>>,
    max_loaded: usize,
    threads: usize,
    jobs: Arc<Semaphore>,
}

pub struct Job {
    pub file: tempfile::TempPath,
    pub model: String,
    pub language: Option<String>,
    pub prompt: Option<String>,
    pub beam: usize,
}

/// What a job reports, in order: `Start`, pieces, `Done`; or `Failed` at any point, which is then the last.
pub enum Message {
    /// The language code; None if none was given and no speech was found to detect it from.
    Start(Option<String>),
    Piece(Vec<Word>),
    /// Seconds of audio.
    Done(f64),
    Failed(ApiError),
}

impl Engine {
    pub fn new(catalog: Catalog, threads: usize, max_loaded: usize, jobs: usize) -> Result<Engine, String> {
        let vad = catalog.support_file("silero_vad.onnx")?;
        let mut lid = lid::Model::from_bytes(&catalog.support_file("tinylid.bin")?)?;
        lid.set_vad(&vad)?;
        lid.set_threads(threads);
        Ok(Engine { catalog, vad, lid, loaded: Mutex::default(), max_loaded, threads, jobs: Arc::new(Semaphore::new(jobs)) })
    }

    /// Runs the job on a blocking thread once a slot is free. Dropping the receiver cancels it.
    pub fn start(self: &Arc<Self>, job: Job) -> mpsc::Receiver<Message> {
        let (tx, rx) = mpsc::channel(16);
        let engine = self.clone();
        tokio::spawn(async move {
            let permit = tokio::select! {
                p = engine.jobs.clone().acquire_owned() => p.expect("the semaphore is never closed"),
                _ = tx.closed() => return,
            };
            let work = tokio::task::spawn_blocking({
                let tx = tx.clone();
                move || {
                    let _permit = permit;
                    if let Err(e) = engine.run(job, &tx) {
                        let _ = tx.blocking_send(Message::Failed(e));
                    }
                }
            });
            if work.await.is_err() {
                let _ = tx.send(Message::Failed(ApiError::internal("the recognizer crashed".into()))).await;
            }
        });
        rx
    }

    fn run(&self, job: Job, tx: &mpsc::Sender<Message>) -> Result<(), ApiError> {
        let entries = self.catalog.select(&job.model)?;
        let mut audio = Decoder::open(&job.file)?;
        let given = match &job.language {
            Some(l) => Some(find_language(entries, l).ok_or_else(|| ApiError::language(l, &job.model))?),
            None => None,
        };
        let mut pcm = audio.read(if given.is_some() { STEP } else { DETECT })?;
        if pcm.is_empty() {
            audio.finish()?;
            return Err(ApiError::bad_audio());
        }
        let Some((entry, code)) = given.or_else(|| self.detect(entries, &pcm)) else {
            // no speech at the start: the rest is only read for its length
            let mut samples = 0;
            while !pcm.is_empty() {
                samples += pcm.len();
                pcm = audio.read(DETECT)?;
            }
            audio.finish()?;
            let _ = tx.blocking_send(Message::Start(None));
            let _ = tx.blocking_send(Message::Done(seconds(samples)));
            return Ok(());
        };

        let models = self.models(entry)?;
        let mut t = Transcription::new(&models, code, job.beam).map_err(ApiError::internal)?;
        if let Some(p) = &job.prompt {
            t.set_context(&[(p.as_str(), 1.0)], 0.0); // 0: the library's default strength
        }
        if tx.blocking_send(Message::Start(Some(code.into()))).is_err() {
            return Ok(());
        }
        let mut samples = 0;
        loop {
            if pcm.is_empty() {
                audio.finish()?;
                t.finish();
                break;
            }
            samples += pcm.len();
            t.push(&pcm);
            if !send_pieces(&mut t, tx) {
                return Ok(());
            }
            pcm = audio.read(STEP)?;
        }
        if send_pieces(&mut t, tx) {
            let _ = tx.blocking_send(Message::Done(seconds(samples)));
        }
        Ok(())
    }

    fn detect<'a>(&self, entries: &'a [Entry], pcm: &[f32]) -> Option<(&'a Entry, &'a str)> {
        let codes: Vec<&str> = entries.iter().flat_map(|e| &e.languages).map(String::as_str).collect();
        let (code, _) = self.lid.detect(pcm, &codes)?;
        find_language(entries, &code)
    }

    fn models(&self, entry: &Entry) -> Result<Arc<Models>, ApiError> {
        // held while loading (~0.2 s), so that two requests do not load the same file
        let mut loaded = self.loaded.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = loaded.iter().position(|(id, _)| *id == entry.id) {
            let hit = loaded.remove(i);
            loaded.push(hit);
        } else {
            let m = self.load(&entry.path).map_err(ApiError::internal)?;
            if loaded.len() >= self.max_loaded {
                loaded.remove(0);
            }
            loaded.push((entry.id.clone(), Arc::new(m)));
        }
        Ok(loaded.last().expect("just pushed").1.clone())
    }

    fn load(&self, path: &Path) -> Result<Models, String> {
        let mut m = Models::load(Files { asr: &gunzip(path)?, vad: &self.vad })?;
        m.set_threads(self.threads);
        Ok(m)
    }
}

fn seconds(samples: usize) -> f64 {
    samples as f64 / tinyasr::SAMPLE_RATE as f64
}

/// Sends what the recognizer can decode so far; false if nobody is listening any more.
fn send_pieces(t: &mut Transcription, tx: &mpsc::Sender<Message>) -> bool {
    loop {
        if tx.is_closed() {
            return false;
        }
        match t.next() {
            Some(words) if words.is_empty() => {}
            Some(words) => {
                if tx.blocking_send(Message::Piece(words)).is_err() {
                    return false;
                }
            }
            None => return true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every code the manifest promises must be one its file accepts. Loads all the models: run with --ignored.
    #[test]
    #[ignore]
    fn manifest_codes_match_the_files() {
        let e = Engine::new(Catalog::load(&crate::default_models_dir()).unwrap(), 1, 1, 1).unwrap();
        for entry in &e.catalog.entries {
            let m = e.load(&entry.path).unwrap();
            for l in &entry.languages {
                let t = Transcription::new(&m, l, 1).unwrap();
                assert_eq!(t.lang().to_lowercase().replace('_', "-"), l.to_lowercase(), "{}", entry.id);
            }
        }
    }
}
