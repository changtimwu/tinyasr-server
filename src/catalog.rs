//! Which model file serves which language, from TinyASR's `models.json`.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::api::ApiError;

/// Model names that OpenAI clients send by default: the file is then chosen by language.
const AUTO: [&str; 5] = ["tinyasr", "whisper-1", "gpt-4o-transcribe", "gpt-4o-mini-transcribe", "auto"];

#[derive(Deserialize)]
struct ManifestEntry {
    languages: Vec<String>,
    model: String,
}

pub struct Entry {
    /// File name without `.tzf.gz`, also the API's model id.
    pub id: String,
    pub languages: Vec<String>,
    pub path: PathBuf,
}

pub struct Catalog {
    pub entries: Vec<Entry>,
    dir: PathBuf,
}

fn norm(code: &str) -> String {
    let code = code.trim().replace('_', "-").to_lowercase();
    match code.as_str() {
        // regions that imply a script
        "zh-tw" | "zh-hk" | "zh-mo" => "zh-hant".into(),
        _ => code,
    }
}

fn base(code: &str) -> &str {
    code.split('-').next().unwrap_or(code)
}

impl Catalog {
    /// `dir` holds the `.tzf.gz` files; `models.json` is in it or beside it.
    pub fn load(dir: &Path) -> Result<Catalog, String> {
        let manifest = [dir.join("models.json"), dir.join("../models.json")]
            .into_iter()
            .find(|p| p.is_file())
            .ok_or_else(|| format!("no models.json in or beside {}", dir.display()))?;
        let text = std::fs::read(&manifest).map_err(|e| format!("{}: {e}", manifest.display()))?;
        let all: Vec<ManifestEntry> = serde_json::from_slice(&text).map_err(|e| format!("{}: {e}", manifest.display()))?;
        let mut entries = Vec::new();
        for m in all {
            let file = m.model.rsplit('/').next().unwrap_or_default();
            let Some(id) = file.strip_suffix(".tzf.gz") else { continue };
            let path = dir.join(file);
            if path.is_file() {
                entries.push(Entry { id: id.into(), languages: m.languages, path });
            } else {
                eprintln!("warning: {} is missing; {} not available", path.display(), m.languages.join(", "));
            }
        }
        if entries.is_empty() {
            return Err(format!("no .tzf.gz models in {}", dir.display()));
        }
        Ok(Catalog { entries, dir: dir.into() })
    }

    /// The entries a request's `model` allows: one file, or all of them.
    pub fn select(&self, model: &str) -> Result<&[Entry], ApiError> {
        if AUTO.contains(&model) {
            return Ok(&self.entries);
        }
        match self.entries.iter().position(|e| e.id == model) {
            Some(i) => Ok(&self.entries[i..=i]),
            None => Err(ApiError::model_not_found(model)),
        }
    }

    /// An unpacked support file of the library (`silero_vad.onnx`, `tinylid.bin`).
    pub fn support_file(&self, name: &str) -> Result<Vec<u8>, String> {
        gunzip(&self.dir.join(format!("{name}.gz")))
    }
}

/// The entry and its own code for a requested language: the exact code, else a variant of it ("zh" -> "zh-Hans"),
/// else its plain language ("en-US" -> "en").
pub fn find_language<'a>(entries: &'a [Entry], language: &str) -> Option<(&'a Entry, &'a str)> {
    let want = norm(language);
    let codes = || entries.iter().flat_map(|e| e.languages.iter().map(move |l| (e, l.as_str(), norm(l))));
    codes()
        .find(|(_, _, c)| *c == want)
        .or_else(|| codes().find(|(_, _, c)| base(c) == base(&want)))
        .map(|(e, l, _)| (e, l))
}

pub fn gunzip(path: &Path) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(std::io::BufReader::new(file))
        .read_to_end(&mut out)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_resolve_to_the_right_file() {
        let c = Catalog::load(&crate::default_models_dir()).unwrap();
        let find = |l: &str| find_language(&c.entries, l).map(|(e, l)| (e.id.as_str(), l));
        assert_eq!(find("en"), Some(("en-ru-uk", "en")));
        assert_eq!(find("EN_us"), Some(("en-ru-uk", "en")));
        assert_eq!(find("zh"), Some(("zh", "zh-Hans")));
        assert_eq!(find("zh-TW"), Some(("zh", "zh-Hant")));
        assert_eq!(find("no"), Some(("nl-sv-no-da-is-af", "no-Bokmål")));
        assert_eq!(find("xx"), None);
        assert_eq!(find(""), None);
    }
}
