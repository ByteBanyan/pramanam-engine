//! The engine interface and per-job routing. Code against [`Engine`] only.
//!
//! Backends: host (OS OCR / on-device models), bundled llama.cpp, and the user's
//! OpenAI-compatible endpoint. The trait is synchronous on purpose (boring, easy to test);
//! async callers run it on a blocking thread.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::pdf::PageText;
use crate::provenance::{EngineKind, ModelRef};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum JobKind {
    Ocr,
    Extract,
    Ask,
    Embed,
}

impl JobKind {
    pub const ALL: [JobKind; 4] = [JobKind::Ocr, JobKind::Extract, JobKind::Ask, JobKind::Embed];
}

/// A rendered page image.
#[derive(Clone, Debug)]
pub struct PageImage {
    pub png: Vec<u8>,
    /// 1-based page number.
    pub page: u32,
    /// The page's size in PDF points (width, height), so boxes found on the image map back
    /// onto the page.
    pub points: (f32, f32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct OcrOutput {
    /// Plain text, or Markdown when a model emits tables.
    pub text: String,
    /// The text laid out in lines and cells with page positions, when the engine gives boxes.
    pub layout: Option<PageText>,
}

pub enum ExtractInput<'a> {
    Text(&'a str),
    Image(&'a PageImage),
    /// A page as an image together with its text (text layer or OCR), for vision models.
    Page {
        image: &'a PageImage,
        text: &'a str,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextChunk {
    pub text: String,
    /// Opaque reference back to the source (file hash + page/row), echoed in answers.
    pub source: String,
}

/// What an engine says about itself; feeds provenance.
#[derive(Clone, Debug, PartialEq)]
pub struct EngineInfo {
    pub kind: EngineKind,
    pub version: String,
    pub model: ModelRef,
    /// Where jobs are sent (`127.0.0.1:port`, a URL, or `on-device`). Shown to the user.
    pub address: String,
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("this engine cannot do {0:?} jobs")]
    Unsupported(JobKind),
    #[error("engine unavailable: {0}")]
    Unavailable(String),
    #[error("engine output did not match the schema: {0}")]
    InvalidOutput(String),
    /// The answer reached its length limit; what there is of it.
    #[error("the answer was cut off at the length limit")]
    CutOff(String),
    #[error("engine failed: {0}")]
    Other(String),
    /// The model's own safety rules refused the text.
    #[error("{0}")]
    Declined(String),
    /// Given up because the user stopped reading.
    #[error("stopped by the user")]
    Stopped,
}

pub trait Engine {
    fn info(&self) -> EngineInfo;
    fn supports(&self, job: JobKind) -> bool;
    fn ocr(&self, page: &PageImage) -> Result<OcrOutput, EngineError>;
    /// Extract into JSON that matches `schema` (JSON Schema), following `instructions` (the
    /// system prompt). Callers validate the output again; models never compute.
    fn extract(
        &self,
        instructions: &str,
        input: ExtractInput<'_>,
        schema: &Value,
    ) -> Result<Value, EngineError>;
    /// [`Engine::extract`], asking `stop` about ten times a second while it waits, with the
    /// answer so far (empty from engines that do not stream): `true` gives up at once with
    /// [`EngineError::Stopped`]. Engines that cannot give up mid-way answer as `extract` does.
    fn extract_watched(
        &self,
        instructions: &str,
        input: ExtractInput<'_>,
        schema: &Value,
        stop: &mut dyn FnMut(&str) -> bool,
    ) -> Result<Value, EngineError> {
        let _ = stop;
        self.extract(instructions, input, schema)
    }
    fn ask(&self, question: &str, context: &[ContextChunk]) -> Result<String, EngineError>;
    fn embed(&self, text: &str) -> Result<Vec<f32>, EngineError>;
}

/// What a watched request shares with its waiter: a flag set when it was given up, so it can end
/// early (close its request) instead of running on unseen, and the answer so far, if it streams.
pub(crate) struct Watch {
    pub gone: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub so_far: std::sync::Arc<std::sync::Mutex<String>>,
}

/// Run `work` on a thread of its own and wait for it, asking `stop` every 100 ms with the answer
/// so far; `true` gives up at once with [`EngineError::Stopped`].
pub(crate) fn watched<T: Send + 'static>(
    stop: &mut dyn FnMut(&str) -> bool,
    work: impl FnOnce(Watch) -> Result<T, EngineError> + Send + 'static,
) -> Result<T, EngineError> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{RecvTimeoutError, channel};
    let gone = std::sync::Arc::new(AtomicBool::new(false));
    let so_far = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let watch = Watch {
        gone: gone.clone(),
        so_far: so_far.clone(),
    };
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("model-request".to_owned())
        .spawn(move || {
            let _ = tx.send(work(watch));
        })
        .map_err(|e| EngineError::Other(format!("cannot start the request: {e}")))?;
    loop {
        match rx.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(r) => return r,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(EngineError::Other(
                    "the request ended without an answer".to_owned(),
                ));
            }
            Err(RecvTimeoutError::Timeout) => {
                let text = so_far.lock().map(|t| t.clone()).unwrap_or_default();
                if stop(&text) {
                    gone.store(true, Ordering::SeqCst);
                    return Err(EngineError::Stopped);
                }
            }
        }
    }
}

/// Backends, in the order "Automatic" tries them.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum Backend {
    Host,
    Bundled,
    OpenAiCompat,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Route {
    /// Host first, then bundled.
    #[default]
    Automatic,
    Pinned(Backend),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Routing {
    pub ocr: Route,
    pub extract: Route,
    pub ask: Route,
    pub embed: Route,
    /// "Always use bundled engine": overrides automatic routing, not explicit pins.
    pub always_bundled: bool,
}

impl Routing {
    pub fn route(&self, job: JobKind) -> Route {
        match job {
            JobKind::Ocr => self.ocr,
            JobKind::Extract => self.extract,
            JobKind::Ask => self.ask,
            JobKind::Embed => self.embed,
        }
    }

    /// Backends to try for `job`, in order.
    pub fn candidates(&self, job: JobKind) -> Vec<Backend> {
        match self.route(job) {
            Route::Pinned(b) => vec![b],
            Route::Automatic if self.always_bundled => vec![Backend::Bundled],
            Route::Automatic => vec![Backend::Host, Backend::Bundled],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_gives_up_a_slow_request_at_once() {
        let started = std::time::Instant::now();
        let r: Result<(), EngineError> = watched(&mut |_| true, |_| {
            std::thread::sleep(std::time::Duration::from_secs(3));
            Ok(())
        });
        assert!(matches!(r, Err(EngineError::Stopped)));
        assert!(started.elapsed() < std::time::Duration::from_millis(600));
    }

    #[test]
    fn a_watched_request_answers_when_not_stopped() {
        let mut asked = 0;
        let r = watched(
            &mut |_| {
                asked += 1;
                false
            },
            |_| {
                std::thread::sleep(std::time::Duration::from_millis(350));
                Ok(7)
            },
        );
        assert_eq!(r.unwrap(), 7);
        assert!(asked >= 2, "asked while it waited");
    }

    #[test]
    fn automatic_is_host_then_bundled() {
        let r = Routing::default();
        for job in JobKind::ALL {
            assert_eq!(r.candidates(job), vec![Backend::Host, Backend::Bundled]);
        }
    }

    #[test]
    fn pins_win_over_always_bundled() {
        let r = Routing {
            extract: Route::Pinned(Backend::OpenAiCompat),
            always_bundled: true,
            ..Routing::default()
        };
        assert_eq!(r.candidates(JobKind::Extract), vec![Backend::OpenAiCompat]);
        assert_eq!(r.candidates(JobKind::Ocr), vec![Backend::Bundled]);
    }
}
