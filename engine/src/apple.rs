//! Apple's on-device language model (Foundation Models, macOS 26+), through the small
//! `pramanam-apple` helper (`runtime/apple/main.swift`). Requests go to the helper on stdin and
//! answers come back on stdout; nothing is written to disk and nothing leaves the machine.
//!
//! The model reads text only (scans are read by macOS Vision first) and has a small context
//! window (4,096 tokens on macOS 26), so long text is trimmed and asked again. Its language check
//! rejects text that is mostly numbers, so the page text goes in after a line of plain English.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::engine::{
    ContextChunk, Engine, EngineError, EngineInfo, ExtractInput, JobKind, OcrOutput, PageImage,
};
use crate::provenance::{EngineKind, ModelRef};

const HELPER: &str = "pramanam-apple";

/// Plain English before the page text: Apple's language check rejects text that is mostly
/// numbers and codes, as statement pages are.
const PREAMBLE: &str = "Below is the text of one page of a document, in English. Read it and fill in the requested fields. Write an empty string for any value that is not printed on the page.\n\n";

/// How many times long text is trimmed and asked again.
const TRIES: usize = 3;

/// The helper: `PRAMANAM_APPLE`, next to the app, in its resources, or `runtime/bin/apple` in a
/// development checkout.
pub fn locate_helper() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("PRAMANAM_APPLE").map(PathBuf::from) {
        return p.is_file().then_some(p);
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_owned))
    {
        dirs.push(exe_dir.clone());
        dirs.push(exe_dir.join("../Helpers"));
        dirs.push(exe_dir.join("../Resources/apple"));
    }
    dirs.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../runtime/bin/apple"));
    dirs.into_iter()
        .map(|d| d.join(HELPER))
        .find(|p| p.is_file())
}

/// Whether Apple's model can be used on this Mac, and if not, why.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppleStatus {
    pub available: bool,
    /// `deviceNotEligible`, `appleIntelligenceNotEnabled`, `modelNotReady`, or why the helper
    /// could not run.
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub context_size: Option<u32>,
    /// The macOS version, which is the model's version.
    #[serde(default)]
    pub os: Option<String>,
}

impl AppleStatus {
    /// What to tell the user when it is not available.
    pub fn explain(&self) -> Option<&'static str> {
        if self.available {
            return None;
        }
        Some(match self.reason.as_deref() {
            Some("appleIntelligenceNotEnabled") => {
                "Turn on Apple Intelligence in System Settings to use it."
            }
            Some("modelNotReady") => "Apple Intelligence is still downloading its model.",
            Some("deviceNotEligible") => "This Mac does not support Apple Intelligence.",
            _ => "Needs macOS 26 or later with Apple Intelligence.",
        })
    }
}

#[derive(Deserialize)]
struct Reply {
    text: Option<String>,
    json: Option<String>,
    error: Option<String>,
    message: Option<String>,
}

/// Apple's on-device model, as an [`Engine`] that reads text and answers questions.
pub struct AppleModel {
    helper: PathBuf,
    os: String,
}

impl AppleModel {
    /// `None` when the helper is missing (not macOS, or not built).
    pub fn new() -> Option<Self> {
        locate_helper().map(|helper| Self {
            helper,
            os: std::env::consts::OS.to_owned(),
        })
    }

    /// Ask the helper whether the model is available. Never fails: a helper that cannot run
    /// means "not available".
    pub fn status() -> AppleStatus {
        let Some(helper) = locate_helper() else {
            return AppleStatus {
                reason: Some("not installed".to_owned()),
                ..AppleStatus::default()
            };
        };
        match Command::new(&helper).arg("status").output() {
            Ok(out) if out.status.success() => {
                serde_json::from_slice(&out.stdout).unwrap_or_else(|e| AppleStatus {
                    reason: Some(format!("unreadable status: {e}")),
                    ..AppleStatus::default()
                })
            }
            Ok(out) => AppleStatus {
                reason: Some(String::from_utf8_lossy(&out.stderr).trim().to_owned()),
                ..AppleStatus::default()
            },
            Err(e) => AppleStatus {
                reason: Some(e.to_string()),
                ..AppleStatus::default()
            },
        }
    }

    /// With the macOS version known, the name recorded on every fact it reads.
    pub fn with_os(mut self, os: Option<String>) -> Self {
        if let Some(v) = os {
            self.os = format!("macOS {v}");
        }
        self
    }

    fn run(&self, request: &Value) -> Result<Reply, EngineError> {
        let mut child = Command::new(&self.helper)
            .arg("run")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| EngineError::Unavailable(format!("cannot start {HELPER}: {e}")))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(request.to_string().as_bytes())
                .map_err(|e| EngineError::Other(e.to_string()))?;
        }
        let out = child
            .wait_with_output()
            .map_err(|e| EngineError::Other(e.to_string()))?;
        if !out.status.success() {
            return Err(EngineError::Other(format!(
                "{HELPER}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        serde_json::from_slice(&out.stdout).map_err(|e| EngineError::InvalidOutput(e.to_string()))
    }

    /// Send a request built from `text`; when the model says it is too long, trim `text` and try
    /// again. Returns the reply and whether the text was trimmed.
    fn fitted(
        &self,
        text: &str,
        build: &dyn Fn(&str) -> Value,
    ) -> Result<(Reply, bool), EngineError> {
        let mut text = text.to_owned();
        for attempt in 0..TRIES {
            let reply = self.run(&build(&text))?;
            match reply.error.as_deref() {
                None => return Ok((reply, attempt > 0)),
                Some("context") if attempt + 1 < TRIES => {
                    text = trim_to(&text, text.len() * 3 / 5);
                    log::warn!(
                        "apple: text too long for the model; trying {} bytes",
                        text.len()
                    );
                }
                Some(kind) => return Err(error_of(kind, reply.message.as_deref())),
            }
        }
        Err(error_of("context", None))
    }
}

fn error_of(kind: &str, message: Option<&str>) -> EngineError {
    let m = message.unwrap_or(kind).to_owned();
    match kind {
        "unavailable" => EngineError::Unavailable(m),
        "schema" => EngineError::InvalidOutput(m),
        "context" => EngineError::Other(
            "the page is too long for Apple's on-device model, even trimmed".to_owned(),
        ),
        "language" => EngineError::Other(
            "Apple's on-device model does not read this language; choose another engine in Settings → Reading Engine".to_owned(),
        ),
        "guardrail" => EngineError::Declined(
            "Apple's on-device model declined this text (its safety guardrails)".to_owned(),
        ),
        _ => EngineError::Other(m),
    }
}

/// At most `max` bytes of `text`, cut at a line break when there is one, on a char boundary.
pub fn trim_to(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = &text[..end];
    cut.rfind('\n')
        .filter(|&i| i > max / 2)
        .map_or(cut, |i| &cut[..i])
        .to_owned()
}

/// Make the model's answer what strict JSON Schema output would be: a nullable value it wrote as
/// empty ("", "null", "none", "n/a") becomes `null`, and a key it left out is put back.
pub fn fill_nulls(value: &mut Value, schema: &Value) {
    let nullable = schema["type"]
        .as_array()
        .is_some_and(|t| t.iter().any(|x| x == "null"));
    if nullable {
        if let Some(s) = value.as_str() {
            let t = s.trim().to_ascii_lowercase();
            if matches!(t.as_str(), "" | "null" | "none" | "n/a" | "not printed") {
                *value = Value::Null;
                return;
            }
        }
    }
    match (value, schema["type"].as_str()) {
        (Value::Object(map), _) => {
            let Some(props) = schema["properties"].as_object() else {
                return;
            };
            for (key, sub) in props {
                match map.get_mut(key) {
                    Some(v) => fill_nulls(v, sub),
                    None => {
                        let empty = match sub["type"].as_str() {
                            Some("array") => json!([]),
                            _ => Value::Null,
                        };
                        map.insert(key.clone(), empty);
                    }
                }
            }
        }
        (Value::Array(items), Some("array")) => {
            for v in items {
                fill_nulls(v, &schema["items"]);
            }
        }
        _ => {}
    }
}

impl Engine for AppleModel {
    fn info(&self) -> EngineInfo {
        EngineInfo {
            kind: EngineKind::Host,
            version: format!("Apple Foundation Models ({})", self.os),
            model: ModelRef::Unpinned {
                reported_name: format!("Apple on-device model ({})", self.os),
            },
            address: "on-device".to_owned(),
        }
    }

    fn supports(&self, job: JobKind) -> bool {
        matches!(job, JobKind::Extract | JobKind::Ask)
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
        let text = match input {
            ExtractInput::Text(t) | ExtractInput::Page { text: t, .. } => t,
            // Text only: a page with no text needs OCR first.
            ExtractInput::Image(_) => return Err(EngineError::Unsupported(JobKind::Extract)),
        };
        let (reply, trimmed) = self.fitted(text, &|t| {
            json!({"instructions": instructions, "prompt": format!("{PREAMBLE}{t}"), "schema": schema})
        })?;
        if trimmed {
            log::warn!("apple: read only the first part of a long page");
        }
        let raw = reply
            .json
            .ok_or_else(|| EngineError::InvalidOutput("no JSON in the reply".to_owned()))?;
        let mut v: Value =
            serde_json::from_str(&raw).map_err(|e| EngineError::InvalidOutput(e.to_string()))?;
        fill_nulls(&mut v, schema);
        Ok(v)
    }

    fn ask(&self, question: &str, context: &[ContextChunk]) -> Result<String, EngineError> {
        let sources: Vec<String> = context
            .iter()
            .map(|c| format!("Source {}\n{}", c.source, c.text))
            .collect();
        let joined = sources.join("\n\n---\n\n");
        let (reply, trimmed) = self.fitted(&joined, &|t| {
            json!({
                "instructions": crate::ask::ASK_PROMPT,
                "prompt": format!("The sources below are in English.\n\n{t}\n\nQuestion: {question}"),
            })
        })?;
        if trimmed {
            log::warn!("apple: answered from the first part of the sources only");
        }
        reply
            .text
            .ok_or_else(|| EngineError::InvalidOutput("no answer in the reply".to_owned()))
    }

    fn embed(&self, _: &str) -> Result<Vec<f32>, EngineError> {
        Err(EngineError::Unsupported(JobKind::Embed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_nullable_values_come_back_as_null() {
        let schema = json!({"type": "object", "properties": {
            "issuer": {"type": ["string", "null"]},
            "values": {"type": "object", "properties": {"ifsc": {"type": ["string", "null"]}}},
            "rows": {"type": "array", "items": {"type": "object", "properties": {
                "date": {"type": "string"}, "memo": {"type": ["string", "null"]}}}}
        }});
        let mut v =
            json!({"issuer": "", "values": {"ifsc": "null"}, "rows": [{"date": "2024-04-03"}]});
        fill_nulls(&mut v, &schema);
        assert_eq!(
            v,
            json!({"issuer": null, "values": {"ifsc": null},
                   "rows": [{"date": "2024-04-03", "memo": null}]})
        );
        let mut none = json!({});
        fill_nulls(&mut none, &schema);
        assert_eq!(none["rows"], json!([]));
    }

    #[test]
    fn trimming_cuts_at_a_line_and_a_char_boundary() {
        let text = "line one\nline two ₹100\nline three";
        assert_eq!(trim_to(text, 100), text);
        // Too close to the start to cut at a line: cut mid-line, never inside a character.
        assert_eq!(trim_to(text, 22), "line one\nline two ₹1");
        assert_eq!(trim_to(text, 25), "line one\nline two ₹100");
        let t = trim_to("₹₹₹₹", 5);
        assert_eq!(t, "₹");
    }

    /// Runs only where Apple's model is available: `cargo test -p pramanam-engine apple -- --ignored`.
    #[test]
    #[ignore]
    fn reads_a_synthetic_statement_line_on_device() {
        let status = AppleModel::status();
        if !status.available {
            eprintln!("skipped: {:?}", status.reason);
            return;
        }
        let m = AppleModel::new().unwrap().with_os(status.os);
        let schema = json!({"type": "object", "properties": {
            "issuer": {"type": ["string", "null"]},
            "account_last4": {"type": ["string", "null"]}},
            "required": ["issuer", "account_last4"]});
        let v = m
            .extract(
                "Fill the schema from the text. Use null for anything not printed.",
                ExtractInput::Text(
                    "Aranya Co-operative Bank. Statement of account 01-04-2024 to 30-04-2024. A/c ****4321. Opening balance 1,00,000.00",
                ),
                &schema,
            )
            .unwrap();
        assert_eq!(v["issuer"], "Aranya Co-operative Bank");
        // How well it reads is measured by the scorecard (`examples/scorecard.rs --engine apple`),
        // not asserted here.
        assert!(v.get("account_last4").is_some());
    }
}
