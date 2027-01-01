//! Any audio file -> 16 kHz mono f32, streamed out of an ffmpeg process.

use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};

use crate::api::ApiError;

/// Plain media containers only. ffmpeg also reads playlists (HLS, concat, ...) that name other files or URLs; an
/// upload must not be able to make the server open those.
const FORMATS: &str = "aac,ac3,aiff,amr,asf,au,avi,caf,eac3,flac,matroska,mov,mp3,mpeg,mpegts,ogg,wav,w64";

pub struct Decoder {
    child: Child,
    out: ChildStdout,
    log: File,
}

impl Decoder {
    pub fn open(path: &Path) -> Result<Decoder, ApiError> {
        let fail = |e: std::io::Error| ApiError::internal(format!("cannot start ffmpeg: {e}"));
        // a file, not a pipe: a damaged upload can log more than a pipe holds while nobody reads it
        let log = tempfile::tempfile().map_err(fail)?;
        let mut child = Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-protocol_whitelist", "file", "-format_whitelist", FORMATS, "-i"])
            .arg(path)
            .args(["-map", "0:a:0", "-ac", "1", "-ar", "16000", "-f", "f32le", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(log.try_clone().map_err(fail)?)
            .spawn()
            .map_err(fail)?;
        let out = child.stdout.take().expect("stdout is piped");
        Ok(Decoder { child, out, log })
    }

    /// Up to `seconds` of samples; fewer only at the end of the audio.
    pub fn read(&mut self, seconds: usize) -> Result<Vec<f32>, ApiError> {
        let mut bytes = Vec::new();
        let max = (seconds * tinyasr::SAMPLE_RATE as usize * 4) as u64;
        (&mut self.out).take(max).read_to_end(&mut bytes).map_err(|e| ApiError::internal(format!("reading from ffmpeg: {e}")))?;
        Ok(bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect())
    }

    /// After the last `read`: whether ffmpeg decoded the file.
    pub fn finish(mut self) -> Result<(), ApiError> {
        let status = self.child.wait().map_err(|e| ApiError::internal(format!("waiting for ffmpeg: {e}")))?;
        if status.success() {
            return Ok(());
        }
        let mut log = String::new();
        let _ = self.log.rewind();
        let _ = (&mut self.log).take(2000).read_to_string(&mut log);
        eprintln!("ffmpeg could not decode an upload: {}", log.trim());
        Err(ApiError::bad_audio())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // no-ops once it has exited
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
