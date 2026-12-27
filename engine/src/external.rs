//! The user's own OpenAI-compatible endpoint (llama.cpp, Ollama, LM Studio, a hosted service…).
//!
//! Using one is the user's call: Pramanam sends it what reading and answering need (page text,
//! page images, questions with the passages found) and shows the address in Settings. Its models
//! are known only by the name the endpoint reports, so facts it reads are marked unpinned.
//! The API key, when there is one, is kept in the OS keychain, never in settings or the vault.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::engine::{
    ContextChunk, Engine, EngineError, EngineInfo, ExtractInput, JobKind, OcrOutput, PageImage,
};
use crate::llama::{ask_request, chat_content, embedding_of, extract_request, response_json};
use crate::provenance::{EngineKind, ModelRef};

/// Where an external endpoint is and which of its models to use. Contains no secret.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Endpoint {
    /// The API base, e.g. `http://127.0.0.1:8080/v1` or `https://api.example.com/v1`.
    pub base_url: String,
    /// The model that reads documents and answers questions.
    #[serde(default)]
    pub model: String,
    /// The model for search vectors; none means the built-in search model (or word search).
    #[serde(default)]
    pub embedding_model: Option<String>,
}

impl Endpoint {
    /// The base URL without a trailing slash; `/v1` is added when the user left it out.
    pub fn base(&self) -> String {
        let b = self.base_url.trim().trim_end_matches('/');
        if b.ends_with("/v1") || b.contains("/v1/") {
            b.to_owned()
        } else {
            format!("{b}/v1")
        }
    }

    /// The host the jobs go to, as shown to the user.
    pub fn address(&self) -> String {
        let b = self.base();
        let rest = b.split("://").nth(1).unwrap_or(&b);
        rest.split('/').next().unwrap_or(rest).to_owned()
    }
}

fn client(timeout: Duration) -> Result<reqwest::blocking::Client, EngineError> {
    reqwest::blocking::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|e| EngineError::Other(format!("cannot make an HTTP client: {e}")))
}

fn with_key(
    req: reqwest::blocking::RequestBuilder,
    key: Option<&str>,
) -> reqwest::blocking::RequestBuilder {
    match key.filter(|k| !k.is_empty()) {
        Some(k) => req.bearer_auth(k),
        None => req,
    }
}

/// The models an endpoint lists (`GET /models`), sorted. Called only when the user asks.
pub fn list_models(base_url: &str, key: Option<&str>) -> Result<Vec<String>, EngineError> {
    let ep = Endpoint {
        base_url: base_url.to_owned(),
        ..Endpoint::default()
    };
    let url = format!("{}/models", ep.base());
    let resp = with_key(client(Duration::from_secs(20))?.get(&url), key)
        .send()
        .map_err(|e| EngineError::Unavailable(format!("cannot reach {}: {e}", ep.address())))?;
    let v = response_json(&ep.address(), resp)?;
    // OpenAI shape: {"data": [{"id": …}]}; Ollama's native shape: {"models": [{"name": …}]}.
    let mut names: Vec<String> = v["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["id"].as_str())
        .chain(
            v["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m["name"].as_str().or(m["model"].as_str())),
        )
        .map(str::to_owned)
        .collect();
    names.sort();
    names.dedup();
    Ok(names)
}

/// An engine backed by the user's endpoint. Reads and answers with `model`; embeds with
/// `embedding_model` when one is chosen.
#[derive(Clone)]
pub struct External {
    endpoint: Endpoint,
    key: Option<String>,
    http: reqwest::blocking::Client,
}

impl External {
    pub fn new(endpoint: Endpoint, key: Option<String>) -> Result<Self, EngineError> {
        if endpoint.base_url.trim().is_empty() {
            return Err(EngineError::Unavailable("no endpoint address".to_owned()));
        }
        Ok(Self {
            endpoint,
            key: key.filter(|k| !k.is_empty()),
            // Reading a long page on a slow machine can take minutes.
            http: client(Duration::from_secs(600))?,
        })
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// An engine for search vectors, when the user chose an embedding model.
    pub fn embedder(&self) -> Option<Self> {
        let m = self.endpoint.embedding_model.clone()?;
        Some(Self {
            endpoint: Endpoint {
                model: m,
                embedding_model: Some(String::new()),
                ..self.endpoint.clone()
            },
            key: self.key.clone(),
            http: self.http.clone(),
        })
    }

    fn is_embedder(&self) -> bool {
        self.endpoint.embedding_model.as_deref() == Some("")
    }

    fn post(
        &self,
        path: &str,
        mut body: Value,
    ) -> Result<reqwest::blocking::Response, EngineError> {
        body["model"] = json!(self.endpoint.model);
        with_key(
            self.http
                .post(format!("{}/{path}", self.endpoint.base()))
                .json(&body),
            self.key.as_deref(),
        )
        .send()
        .map_err(|e| {
            EngineError::Unavailable(format!("cannot reach {}: {e}", self.endpoint.address()))
        })
    }

    fn chat(&self, body: Value) -> Result<String, EngineError> {
        if self.endpoint.model.is_empty() {
            return Err(EngineError::Unavailable(
                "choose a model for the external engine in Settings".to_owned(),
            ));
        }
        let started = Instant::now();
        let resp = self.post("chat/completions", body)?;
        chat_content(&self.endpoint.address(), resp, started)
    }
}

impl Engine for External {
    fn info(&self) -> EngineInfo {
        EngineInfo {
            kind: EngineKind::OpenAiCompat,
            version: format!("external endpoint {}", self.endpoint.address()),
            model: ModelRef::Unpinned {
                reported_name: self.endpoint.model.clone(),
            },
            address: self.endpoint.address(),
        }
    }

    fn supports(&self, job: JobKind) -> bool {
        if self.is_embedder() {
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
        json_reply(&text)
    }

    /// The request runs on its own thread; a stop gives up waiting for it at once (the server
    /// may still finish it, unseen).
    fn extract_watched(
        &self,
        instructions: &str,
        input: ExtractInput<'_>,
        schema: &Value,
        stop: &mut dyn FnMut(&str) -> bool,
    ) -> Result<Value, EngineError> {
        let me = self.clone();
        let body = extract_request(instructions, input, schema);
        let text = crate::engine::watched(stop, move |_| me.chat(body))?;
        json_reply(&text)
    }

    fn ask(&self, question: &str, context: &[ContextChunk]) -> Result<String, EngineError> {
        self.chat(ask_request(question, context))
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, EngineError> {
        if !self.is_embedder() {
            return Err(EngineError::Unsupported(JobKind::Embed));
        }
        let resp = self.post("embeddings", json!({"input": text}))?;
        embedding_of(&self.endpoint.address(), resp)
    }
}

/// JSON from a reply. Some servers wrap JSON in a code fence even when asked for a schema.
fn json_reply(text: &str) -> Result<Value, EngineError> {
    let t = text.trim();
    let t = t
        .strip_prefix("```json")
        .or_else(|| t.strip_prefix("```"))
        .map(|r| r.trim_end_matches("```").trim())
        .unwrap_or(t);
    serde_json::from_str(t).map_err(|e| EngineError::InvalidOutput(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    /// A one-request HTTP server that records the request and returns `body`.
    fn serve_once(body: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = format!("http://{}", l.local_addr().unwrap());
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut head = String::new();
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                if line.to_ascii_lowercase().starts_with("content-length:") {
                    len = line[15..].trim().parse().unwrap();
                }
                head.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            let mut b = vec![0; len];
            r.read_exact(&mut b).unwrap();
            write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            head + &String::from_utf8(b).unwrap()
        });
        (addr, h)
    }

    #[test]
    fn base_and_address() {
        let e = |u: &str| Endpoint {
            base_url: u.into(),
            ..Endpoint::default()
        };
        assert_eq!(
            e("http://127.0.0.1:8080").base(),
            "http://127.0.0.1:8080/v1"
        );
        assert_eq!(
            e("http://127.0.0.1:8080/v1/").base(),
            "http://127.0.0.1:8080/v1"
        );
        assert_eq!(e("https://api.example.com/v1").address(), "api.example.com");
    }

    #[test]
    fn lists_models_with_the_key() {
        let (addr, h) = serve_once(r#"{"data":[{"id":"qwen3-vl"},{"id":"embed-small"}]}"#);
        let names = list_models(&addr, Some("sk-test")).unwrap();
        assert_eq!(names, vec!["embed-small", "qwen3-vl"]);
        let req = h.join().unwrap();
        assert!(req.starts_with("GET /v1/models"));
        assert!(
            req.to_ascii_lowercase()
                .contains("authorization: bearer sk-test")
        );
    }

    #[test]
    fn lists_ollama_models() {
        let (addr, h) = serve_once(r#"{"models":[{"name":"llama3:8b"}]}"#);
        assert_eq!(list_models(&addr, None).unwrap(), vec!["llama3:8b"]);
        assert!(
            !h.join()
                .unwrap()
                .to_ascii_lowercase()
                .contains("authorization")
        );
    }

    #[test]
    fn asks_with_the_chosen_model_and_is_unpinned() {
        let (addr, h) = serve_once(
            r#"{"choices":[{"message":{"content":"It is 5 [1]."},"finish_reason":"stop"}]}"#,
        );
        let e = External::new(
            Endpoint {
                base_url: addr,
                model: "my-model".into(),
                embedding_model: None,
            },
            None,
        )
        .unwrap();
        let a = e
            .ask(
                "how much?",
                &[ContextChunk {
                    text: "5".into(),
                    source: "1".into(),
                }],
            )
            .unwrap();
        assert_eq!(a, "It is 5 [1].");
        assert!(h.join().unwrap().contains(r#""model":"my-model""#));
        assert!(matches!(e.info().model, ModelRef::Unpinned { .. }));
        assert!(e.embedder().is_none());
    }

    #[test]
    fn embeds_with_the_embedding_model() {
        let (addr, h) = serve_once(r#"{"data":[{"embedding":[0.5,0.25]}]}"#);
        let e = External::new(
            Endpoint {
                base_url: addr,
                model: "reader".into(),
                embedding_model: Some("embedder".into()),
            },
            None,
        )
        .unwrap();
        let emb = e.embedder().unwrap();
        assert!(emb.supports(JobKind::Embed) && !emb.supports(JobKind::Ask));
        assert_eq!(emb.embed("hello").unwrap(), vec![0.5, 0.25]);
        let req = h.join().unwrap();
        assert!(req.starts_with("POST /v1/embeddings") && req.contains(r#""model":"embedder""#));
    }
}
