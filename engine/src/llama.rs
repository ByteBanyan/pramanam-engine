//! The bundled llama.cpp engine: `llama-server` started on demand as a child process, bound to
//! 127.0.0.1 on a random port with a per-session token, and stopped when idle. It loads one
//! pinned, verified model ([`crate::models`]); requests never leave this machine.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};

use crate::engine::{
    ContextChunk, Engine, EngineError, EngineInfo, ExtractInput, JobKind, OcrOutput, PageImage,
};
use crate::memory::Memory;
use crate::models::{ModelSpec, Models};
use crate::provenance::{EngineKind, ModelRef};

const SERVER: &str = if cfg!(windows) {
    "llama-server.exe"
} else {
    "llama-server"
};

/// `llama-server`: `PRAMANAM_LLAMA` (the binary or its folder), the app's resources, or
/// `runtime/bin/llama/<platform>` in a development checkout.
pub fn locate_server() -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("PRAMANAM_LLAMA").map(PathBuf::from) {
        if p.is_file() {
            return Some(p);
        }
        dirs.push(p);
    }
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_owned))
    {
        dirs.push(exe_dir.join("../Helpers"));
        dirs.push(exe_dir.join("../Resources/llama"));
        dirs.push(exe_dir.join("llama"));
    }
    if let Some(platform) = crate::platform::runtime_folder() {
        dirs.push(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../runtime/bin/llama")
                .join(platform),
        );
    }
    dirs.into_iter()
        .map(|d| d.join(SERVER))
        .find(|p| p.is_file())
}

/// The pinned build of the server at `server`: noted beside it, or in the app's Resources when
/// programs are kept apart from them.
pub fn build_of(server: &Path) -> Option<String> {
    let d = server.parent()?;
    std::fs::read_to_string(d.join("VERSION.pinned"))
        .or_else(|_| std::fs::read_to_string(d.join("../Resources/llama/VERSION.pinned")))
        .ok()
        .map(|s| s.trim().to_owned())
}

const MIB: u64 = 1024 * 1024;

/// Left free for the rest of the computer when a server starts.
const RESERVE: u64 = 3 * 1024 * MIB;

/// A low-memory restart only happens after this many requests, so a computer that is short of
/// memory because of other apps does not reload the model for every page.
const RESTART_AFTER: u32 = 20;

/// About what a server needs with this model: its files, its context (some 150 kB a token for
/// the pinned models) and working buffers.
fn needs(spec: &ModelSpec) -> u64 {
    spec.weights.size
        + spec.mmproj.as_ref().map_or(0, |m| m.size)
        + u64::from(spec.context) * 150_000
        + 512 * MIB
}

/// How much memory (MiB) the server may use to keep earlier prompts. Left alone it keeps up to
/// 8 GiB, and a page read with its image takes some 700 MB: that is what filled the memory
/// when many documents were read. Half of what is free beyond the model and the reserve, 2 GiB
/// at most; nothing when that is less than 1 GiB, or when the free memory is not known.
fn prompt_cache_mib(memory: Option<Memory>, needs: u64) -> u64 {
    let spare = memory.map_or(0, |m| m.available.saturating_sub(needs + RESERVE));
    match spare / 2 / MIB {
        0..1024 => 0,
        mib => mib.min(2048),
    }
}

struct Running {
    child: Child,
    /// Requests sent to it since it started.
    requests: u32,
    /// Stops the server if this app ends without stopping it (a crash or force quit).
    watchdog: Option<Watchdog>,
    port: u16,
    token: String,
    last_used: Instant,
}

impl Running {
    /// Stop the server, and its watchdog first (so it never signals a reused process id).
    fn end(&mut self) {
        #[cfg(unix)]
        if let Some(mut w) = self.watchdog.take() {
            let _ = w.kill();
            let _ = w.wait();
        }
        // Closing it ends the server too.
        #[cfg(windows)]
        drop(self.watchdog.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(unix)]
type Watchdog = Child;
#[cfg(windows)]
type Watchdog = std::os::windows::io::OwnedHandle;

/// A small process that stops the server if this app ends without stopping it (a crash or a
/// force quit): it checks every two seconds that the app is alive. The app stops the server
/// itself on a normal quit.
#[cfg(unix)]
fn watchdog(server: &Child) -> Option<Watchdog> {
    let server = server.id();
    let app = std::process::id();
    Command::new("/bin/sh")
        .arg("-c")
        .arg(r#"while kill -0 "$1" 2>/dev/null && kill -0 "$2" 2>/dev/null; do sleep 2; done; kill "$2" 2>/dev/null"#)
        .arg("pramanam-watchdog")
        .arg(app.to_string())
        .arg(server.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| log::warn!("llama: no watchdog: {e}"))
        .ok()
}

/// Windows ends the server itself when this app ends, however it ends.
#[cfg(windows)]
fn watchdog(server: &Child) -> Option<Watchdog> {
    crate::win::end_with_us(server)
        .map_err(|e| log::warn!("llama: no watchdog: {e}"))
        .ok()
}

/// The bundled engine for one model.
pub struct Bundled {
    server: PathBuf,
    weights: PathBuf,
    mmproj: Option<PathBuf>,
    spec: ModelSpec,
    version: String,
    idle: Duration,
    running: Mutex<Option<Running>>,
    /// Closed for good (the app is quitting, or another engine took over): never started again.
    closed: std::sync::atomic::AtomicBool,
    http: reqwest::blocking::Client,
}

impl Bundled {
    /// `None` until the server binary is present and the model is downloaded and verified.
    pub fn new(models: &Models, spec: ModelSpec) -> Option<Self> {
        let server = locate_server()?;
        let (weights, mmproj) = models.ready_paths(&spec)?;
        let build = build_of(&server).unwrap_or_else(|| "unknown build".to_owned());
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(900))
            .no_proxy()
            .build()
            .ok()?;
        Some(Self {
            server,
            weights,
            mmproj,
            spec,
            version: format!("llama.cpp {build}"),
            idle: Duration::from_secs(300),
            running: Mutex::new(None),
            closed: std::sync::atomic::AtomicBool::new(false),
            http,
        })
    }

    pub fn spec(&self) -> &ModelSpec {
        &self.spec
    }

    /// Engine and model, for provenance and the log.
    pub fn describe(&self) -> String {
        format!("{}; {}", self.version, self.spec.provenance())
    }

    /// Stop the server after `idle` without requests. The watcher ends when the engine is dropped.
    pub fn watch_idle(self: &Arc<Self>) {
        let weak: Weak<Self> = Arc::downgrade(self);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(20));
                let Some(me) = weak.upgrade() else { return };
                let mut guard = me.running.lock().unwrap_or_else(|e| e.into_inner());
                if guard
                    .as_ref()
                    .is_some_and(|r| r.last_used.elapsed() > me.idle)
                {
                    if let Some(mut r) = guard.take() {
                        log::info!("llama: stopping idle server");
                        r.end();
                    }
                }
            }
        });
    }

    /// Stop the server and never start it again.
    pub fn close(&self) {
        self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        self.stop();
    }

    /// The server is running on `port` (not stopped or replaced since, and not ended by the
    /// system for want of memory).
    fn serving(&self, port: u16) -> bool {
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .is_some_and(|r| r.port == port && matches!(r.child.try_wait(), Ok(None)))
    }

    /// The free memory to start with. A model stopped just before gives its memory back within
    /// moments: wait for that, 10 seconds at most, then start with what there is.
    fn room(&self) -> Option<Memory> {
        let needs = needs(&self.spec);
        let started = Instant::now();
        loop {
            let memory = Memory::now()?;
            if memory.available >= needs {
                return Some(memory);
            }
            if started.elapsed() > Duration::from_secs(10)
                || self.closed.load(std::sync::atomic::Ordering::SeqCst)
            {
                log::warn!(
                    "llama: {} MiB free, the model needs about {}; starting anyway",
                    memory.available / MIB,
                    needs / MIB
                );
                return Some(memory);
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    pub fn stop(&self) {
        let mut guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut r) = guard.take() {
            log::info!("llama: stopping server");
            r.end();
        }
    }

    /// Start the server if it is not running; return its port and token. Asked before every
    /// request: when memory has run low, the server is stopped (its memory is given back
    /// before this goes on) and started again.
    fn ensure(&self) -> Result<(u16, String), EngineError> {
        if self.closed.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(EngineError::Unavailable(
                "the model server was closed".into(),
            ));
        }
        let mut guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = guard.as_mut() {
            if matches!(r.child.try_wait(), Ok(None)) {
                let low = r.requests >= RESTART_AFTER && Memory::now().is_some_and(|m| m.is_low());
                if !low {
                    r.requests += 1;
                    r.last_used = Instant::now();
                    return Ok((r.port, r.token.clone()));
                }
                log::warn!(
                    "llama: memory is low after {} request(s); starting the server again",
                    r.requests
                );
            } else {
                log::warn!("llama: server had exited; starting again");
            }
            if let Some(mut r) = guard.take() {
                r.end();
            }
        }
        let memory = self.room();
        let cache = prompt_cache_mib(memory, needs(&self.spec));
        let started = Instant::now();
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map(|a| a.port())
            .map_err(|e| EngineError::Unavailable(format!("no free local port: {e}")))?;
        let mut raw = [0u8; 24];
        getrandom::fill(&mut raw).map_err(|e| EngineError::Other(e.to_string()))?;
        let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        // The token goes in a private file, not the command line, so other processes cannot
        // read it from the process list. The file is deleted once the server has read it.
        let key_file = std::env::temp_dir().join(format!("pramanam-llama-{}.key", &token[..8]));
        write_private(&key_file, &token)?;
        let mut child = Command::new(&self.server)
            .args(["--host", "127.0.0.1", "--port", &port.to_string()])
            .arg("--api-key-file")
            .arg(&key_file)
            .arg("-m")
            .arg(&self.weights)
            .args(
                self.mmproj
                    .iter()
                    .flat_map(|m| [std::ffi::OsStr::new("--mmproj"), m.as_os_str()]),
            )
            .args(["-c", &self.spec.context.to_string()])
            .args(["-np", "1", "--no-webui", "--offline"])
            .args(["--cache-ram", &cache.to_string()])
            .args(if self.spec.embedding {
                // Qwen3-Embedding: last-token pooling; a whole chunk in one batch.
                vec![
                    "--embedding",
                    "--pooling",
                    "last",
                    "-ub",
                    "8192",
                    "-b",
                    "8192",
                ]
            } else {
                vec!["-rea", "off", "--image-max-tokens", "2560"]
            })
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                let _ = std::fs::remove_file(&key_file);
                EngineError::Unavailable(format!("cannot start {SERVER}: {e}"))
            })?;
        log::info!(
            "llama: starting {} on 127.0.0.1:{port} with {}; {} MiB free, prompt cache {cache} MiB",
            self.version,
            self.spec.label,
            memory.map_or("unknown".to_owned(), |m| (m.available / MIB).to_string())
        );
        let health = format!("http://127.0.0.1:{port}/health");
        let ready = loop {
            if let Ok(Some(status)) = child.try_wait() {
                break Err(EngineError::Unavailable(format!(
                    "{SERVER} exited while loading the model ({status})"
                )));
            }
            if started.elapsed() > Duration::from_secs(180) {
                let _ = child.kill();
                let _ = child.wait();
                break Err(EngineError::Unavailable(format!(
                    "{SERVER} did not get ready in 3 minutes"
                )));
            }
            let ok = self
                .http
                .get(&health)
                .bearer_auth(&token)
                .timeout(Duration::from_secs(2))
                .send()
                .is_ok_and(|r| r.status().is_success());
            if ok {
                break Ok(());
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        let _ = std::fs::remove_file(&key_file);
        ready?;
        log::info!("llama: ready in {} ms", started.elapsed().as_millis());
        let watchdog = watchdog(&child);
        *guard = Some(Running {
            child,
            requests: 1,
            watchdog,
            port,
            token: token.clone(),
            last_used: Instant::now(),
        });
        Ok((port, token))
    }

    fn touch(&self) {
        if let Some(r) = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            r.last_used = Instant::now();
        }
    }

    /// One chat completion; returns the assistant message text.
    /// If the server is stopped while it answers (another model took its place, or the app is
    /// quitting), the question is asked once more of a new server, unless the app is quitting.
    fn chat(&self, body: Value) -> Result<String, EngineError> {
        let mut tries = 0;
        loop {
            tries += 1;
            let (port, token) = self.ensure()?;
            let started = Instant::now();
            let resp = self
                .http
                .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
                .bearer_auth(&token)
                .json(&body)
                .send();
            self.touch();
            match resp {
                Ok(r) => return chat_content(SERVER, r, started),
                Err(e) if tries < 2 && !self.serving(port) => {
                    log::warn!("llama: the server was stopped during a request; asking again");
                    let _ = e;
                }
                Err(e) => {
                    return Err(if self.serving(port) {
                        EngineError::Other(format!("request to {SERVER} failed: {e}"))
                    } else {
                        EngineError::Unavailable(format!("{SERVER} was stopped: {e}"))
                    });
                }
            }
        }
    }
}

impl Drop for Bundled {
    fn drop(&mut self) {
        self.stop();
    }
}

fn write_private(path: &Path, contents: &str) -> Result<(), EngineError> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(path)
        .map_err(|e| EngineError::Other(format!("cannot write the server key: {e}")))?;
    f.write_all(contents.as_bytes())
        .map_err(|e| EngineError::Other(format!("cannot write the server key: {e}")))
}

fn image_part(img: &PageImage) -> Value {
    let b64 = base64::engine::general_purpose::STANDARD.encode(&img.png);
    json!({"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{b64}")}})
}

/// The body of an OpenAI-compatible JSON response, or the error it reports.
pub(crate) fn response_json(
    who: &str,
    resp: reqwest::blocking::Response,
) -> Result<Value, EngineError> {
    let status = resp.status();
    let v: Value = resp
        .json()
        .map_err(|e| EngineError::InvalidOutput(format!("not JSON from {who}: {e}")))?;
    if !status.is_success() {
        let msg = v["error"]["message"]
            .as_str()
            .or(v["error"].as_str())
            .unwrap_or("no message");
        return Err(EngineError::Other(format!("{who} said {status}: {msg}")));
    }
    Ok(v)
}

/// The assistant's text from a chat completion response.
pub(crate) fn chat_content(
    who: &str,
    resp: reqwest::blocking::Response,
    started: Instant,
) -> Result<String, EngineError> {
    let v = response_json(who, resp)?;
    log::info!(
        "{who}: {} prompt + {} generated tokens in {} ms (finish: {})",
        v["usage"]["prompt_tokens"],
        v["usage"]["completion_tokens"],
        started.elapsed().as_millis(),
        v["choices"][0]["finish_reason"]
    );
    if v["choices"][0]["finish_reason"] == "length" {
        let so_far = v["choices"][0]["message"]["content"].as_str();
        return Err(EngineError::CutOff(so_far.unwrap_or_default().to_owned()));
    }
    v["choices"][0]["message"]["content"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| EngineError::InvalidOutput("no message content".to_owned()))
}

/// The error of an answer given up because the model kept writing the same thing.
const LOOPING: &str = "the model kept repeating itself";

/// The text ends in one stretch (24 to 600 bytes) written four times running: the model is
/// looping. Legitimate repeats (keys, dates, a row's shape) are shorter or not identical.
fn looping(text: &str) -> bool {
    let b = text.as_bytes();
    let n = b.len();
    (24..=600usize).filter(|l| l * 4 <= n).any(|l| {
        let last = &b[n - l..];
        (2..=4).all(|k| &b[n - k * l..n - (k - 1) * l] == last)
    })
}

/// One streamed chat completion: the assistant's text, put together from the pieces as they
/// come (also into `so_far`, for whoever watches). Once `gone` is set (the user stopped reading)
/// it closes the request, which makes the server stop generating.
fn stream_chat(
    http: &reqwest::blocking::Client,
    port: u16,
    token: &str,
    body: &Value,
    gone: &std::sync::atomic::AtomicBool,
    so_far: &std::sync::Mutex<String>,
) -> Result<String, EngineError> {
    use std::io::BufRead;
    use std::sync::atomic::Ordering;
    let started = Instant::now();
    let resp = http
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .bearer_auth(token)
        .json(body)
        .send()
        .map_err(|e| EngineError::Unavailable(format!("request to {SERVER} failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(match response_json(SERVER, resp) {
            Err(e) => e,
            Ok(_) => EngineError::Other(format!("{SERVER} refused the request")),
        });
    }
    let mut text = String::new();
    let mut finish = Value::Null;
    let mut usage = Value::Null;
    for line in std::io::BufReader::new(resp).lines() {
        if gone.load(Ordering::SeqCst) {
            log::info!(
                "llama: request given up after {} ms; closed",
                started.elapsed().as_millis()
            );
            return Err(EngineError::Stopped);
        }
        let line =
            line.map_err(|e| EngineError::Unavailable(format!("reading from {SERVER}: {e}")))?;
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            continue;
        };
        if data == "[DONE]" {
            break;
        }
        let v: Value = serde_json::from_str(data)
            .map_err(|e| EngineError::InvalidOutput(format!("not JSON from {SERVER}: {e}")))?;
        if let Some(err) = v.get("error") {
            let msg = err["message"].as_str().unwrap_or("no message");
            return Err(EngineError::Other(format!("{SERVER} said: {msg}")));
        }
        let choice = &v["choices"][0];
        if let Some(piece) = choice["delta"]["content"].as_str() {
            text.push_str(piece);
            if let Ok(mut s) = so_far.lock() {
                s.push_str(piece);
            }
            // Checked every 256 bytes or so; closing the request stops the server.
            if text.len() / 256 != (text.len() - piece.len()) / 256 && looping(&text) {
                log::warn!(
                    "llama: the answer repeats itself after {} bytes; closed",
                    text.len()
                );
                return Err(EngineError::InvalidOutput(LOOPING.to_owned()));
            }
        }
        if !choice["finish_reason"].is_null() {
            finish = choice["finish_reason"].clone();
        }
        if v.get("usage").is_some_and(|u| !u.is_null()) {
            usage = v["usage"].clone();
        }
    }
    log::info!(
        "{SERVER}: {} prompt + {} generated tokens in {} ms (finish: {finish}, streamed)",
        usage["prompt_tokens"],
        usage["completion_tokens"],
        started.elapsed().as_millis()
    );
    if finish == "length" {
        return Err(EngineError::CutOff(text));
    }
    Ok(text)
}

/// The vector from an embeddings response.
pub(crate) fn embedding_of(
    who: &str,
    resp: reqwest::blocking::Response,
) -> Result<Vec<f32>, EngineError> {
    let v = response_json(who, resp)?;
    v["data"][0]["embedding"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_f64())
                .map(|x| x as f32)
                .collect()
        })
        .filter(|v: &Vec<f32>| !v.is_empty())
        .ok_or_else(|| EngineError::InvalidOutput("no embedding".to_owned()))
}

/// A chat request that asks for JSON matching `schema`.
pub(crate) fn extract_request(
    instructions: &str,
    input: ExtractInput<'_>,
    schema: &Value,
) -> Value {
    let user = match input {
        ExtractInput::Text(t) => json!([{"type": "text", "text": t}]),
        ExtractInput::Image(img) => json!([image_part(img)]),
        ExtractInput::Page { image, text } => {
            json!([image_part(image), {"type": "text", "text": text}])
        }
    };
    json!({
        "messages": [
            {"role": "system", "content": instructions},
            {"role": "user", "content": user},
        ],
        "temperature": 0,
        "top_p": 1,
        "max_tokens": 8192,
        "response_format": {
            "type": "json_schema",
            "json_schema": {"name": "reading", "strict": true, "schema": schema},
        },
    })
}

/// A chat request that answers `question` from numbered sources only.
pub(crate) fn ask_request(question: &str, context: &[ContextChunk]) -> Value {
    let ctx: Vec<String> = context
        .iter()
        .map(|c| format!("Source {}\n{}", c.source, c.text))
        .collect();
    json!({
        "messages": [
            {"role": "system", "content": crate::ask::ASK_PROMPT},
            {"role": "user", "content": format!("{}\n\nQuestion: {question}", ctx.join("\n\n---\n\n"))},
        ],
        "temperature": 0,
        "max_tokens": 1024,
    })
}

impl Engine for Bundled {
    fn info(&self) -> EngineInfo {
        EngineInfo {
            kind: EngineKind::Bundled,
            version: self.version.clone(),
            model: ModelRef::Pinned {
                name: format!("{} ({})", self.spec.label, self.spec.weights.name),
                sha256: self.spec.weights.sha256.to_owned(),
            },
            address: "127.0.0.1 (this Mac)".to_owned(),
        }
    }

    fn supports(&self, job: JobKind) -> bool {
        if self.spec.embedding {
            job == JobKind::Embed
        } else {
            matches!(job, JobKind::Extract | JobKind::Ask)
        }
    }

    fn ocr(&self, _: &PageImage) -> Result<OcrOutput, EngineError> {
        Err(EngineError::Unsupported(JobKind::Ocr))
    }

    fn extract(
        &self,
        instructions: &str,
        input: ExtractInput<'_>,
        schema: &Value,
    ) -> Result<Value, EngineError> {
        let text = self.chat(extract_request(instructions, input, schema))?;
        serde_json::from_str(&text).map_err(|e| EngineError::InvalidOutput(e.to_string()))
    }

    /// Streamed, so a stop closes the request and the server stops working on it at once.
    fn extract_watched(
        &self,
        instructions: &str,
        input: ExtractInput<'_>,
        schema: &Value,
        stop: &mut dyn FnMut(&str) -> bool,
    ) -> Result<Value, EngineError> {
        let mut body = extract_request(instructions, input, schema);
        body["stream"] = json!(true);
        let mut tries = 0;
        let mut damped = false;
        let text = loop {
            tries += 1;
            let (port, token) = self.ensure()?;
            let http = self.http.clone();
            let request = body.clone();
            self.touch();
            let r = crate::engine::watched(stop, move |w| {
                stream_chat(&http, port, &token, &request, &w.gone, &w.so_far)
            });
            self.touch();
            match r {
                Err(EngineError::Unavailable(_)) if tries < 2 && !self.serving(port) => {
                    log::warn!("llama: the server was stopped during a request; asking again");
                }
                Err(EngineError::InvalidOutput(e)) if e == LOOPING && !damped => {
                    // Asked again once with the DRY sampler, which makes repeating a long run of
                    // text unlikely; short repeats (keys, dates) are untouched.
                    log::warn!("llama: the model was repeating itself; asking again with DRY");
                    damped = true;
                    tries = 0;
                    body["dry_multiplier"] = json!(0.8);
                    body["dry_base"] = json!(1.75);
                    body["dry_allowed_length"] = json!(4);
                }
                other => break other?,
            }
        };
        serde_json::from_str(&text).map_err(|e| EngineError::InvalidOutput(e.to_string()))
    }

    fn ask(&self, question: &str, context: &[ContextChunk]) -> Result<String, EngineError> {
        self.chat(ask_request(question, context))
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, EngineError> {
        if !self.spec.embedding {
            return Err(EngineError::Unsupported(JobKind::Embed));
        }
        let (port, token) = self.ensure()?;
        let resp = self
            .http
            .post(format!("http://127.0.0.1:{port}/v1/embeddings"))
            .bearer_auth(&token)
            .json(&json!({"input": text}))
            .send()
            .map_err(|e| EngineError::Other(format!("request to {SERVER} failed: {e}")));
        self.touch();
        embedding_of(SERVER, resp?)
    }
}

#[cfg(test)]
mod memory_tests {
    use super::*;
    use crate::models::READER;

    #[test]
    fn the_prompt_cache_is_capped_by_free_memory() {
        let gib = 1024 * MIB;
        let cap = |free: u64| {
            let m = Memory {
                total: 64 * gib,
                available: free * gib,
            };
            prompt_cache_mib(Some(m), needs(&READER))
        };
        assert_eq!(prompt_cache_mib(None, needs(&READER)), 0);
        assert_eq!(cap(2), 0);
        assert_eq!(cap(9), 0);
        assert!((1024..2048).contains(&cap(12)));
        assert_eq!(cap(40), 2048);
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::atomic::AtomicBool;

    /// A one-request server that answers with these server-sent events, slowly.
    fn serve(events: &'static [&'static str]) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                if line.to_ascii_lowercase().starts_with("content-length:") {
                    len = line[15..].trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut b = vec![0; len];
            r.read_exact(&mut b).unwrap();
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
            );
            for e in events {
                if write!(s, "data: {e}\n\n").and_then(|_| s.flush()).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        port
    }

    #[test]
    fn a_streamed_answer_is_put_together() {
        let port = serve(&[
            r#"{"choices":[{"delta":{"content":"{\"a\":"},"finish_reason":null}]}"#,
            r#"{"choices":[{"delta":{"content":"1}"},"finish_reason":null}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#,
            "[DONE]",
        ]);
        let http = reqwest::blocking::Client::new();
        let text = stream_chat(
            &http,
            port,
            "t",
            &json!({}),
            &AtomicBool::new(false),
            &Default::default(),
        )
        .unwrap();
        assert_eq!(text, r#"{"a":1}"#);
    }

    #[test]
    fn a_given_up_stream_is_closed() {
        let port = serve(&[r#"{"choices":[{"delta":{"content":"x"}}]}"#; 40]);
        let http = reqwest::blocking::Client::new();
        let r = stream_chat(
            &http,
            port,
            "t",
            &json!({}),
            &AtomicBool::new(true),
            &Default::default(),
        );
        assert!(matches!(r, Err(EngineError::Stopped)));
    }

    #[test]
    fn a_looping_answer_is_caught() {
        let ok = r#"{"fields":[{"label":"Name","value":"ASHA RAO"},{"label":"Place of birth","value":"PUNE"}"#;
        assert!(!looping(ok));
        let mut l = String::from(r#"{"fields":["#);
        for _ in 0..5 {
            l.push_str(r#"{"label":"Name","value":"ASHA RAO"},"#);
        }
        assert!(looping(&l));
        // Rows that share their shape but not their values are not a loop.
        let mut rows = String::new();
        for d in 1..=9 {
            rows.push_str(&format!(r#"{{"date":"0{d}/06/2024","amount":"100.00"}},"#));
        }
        assert!(!looping(&rows));
    }

    #[test]
    fn a_cut_off_stream_says_so() {
        let port = serve(&[
            r#"{"choices":[{"delta":{"content":"{"},"finish_reason":"length"}]}"#,
            "[DONE]",
        ]);
        let http = reqwest::blocking::Client::new();
        let r = stream_chat(
            &http,
            port,
            "t",
            &json!({}),
            &AtomicBool::new(false),
            &Default::default(),
        );
        assert!(matches!(r, Err(EngineError::CutOff(t)) if t == "{"));
    }
}
