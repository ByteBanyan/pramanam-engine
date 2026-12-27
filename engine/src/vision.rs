//! Host OCR on macOS: Apple's Vision framework, through the small `pramanam-vision` helper
//! (`runtime/vision/main.swift`). The page image goes to the helper on stdin and its text comes
//! back on stdout; nothing is written to disk and nothing leaves the machine.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Deserialize;
use serde_json::Value;

use crate::engine::{
    ContextChunk, Engine, EngineError, EngineInfo, ExtractInput, JobKind, OcrOutput, PageImage,
};
use crate::pdf::{Cell, Line, PageText};
use crate::provenance::{EngineKind, ModelRef};

const HELPER: &str = "pramanam-vision";

/// The helper: `PRAMANAM_VISION`, next to the app, in its resources, or `runtime/bin/vision` in a
/// development checkout.
pub fn locate_helper() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("PRAMANAM_VISION").map(PathBuf::from) {
        return p.is_file().then_some(p);
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_owned))
    {
        dirs.push(exe_dir.clone());
        dirs.push(exe_dir.join("../Helpers"));
        dirs.push(exe_dir.join("../Resources/vision"));
    }
    dirs.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../runtime/bin/vision"));
    dirs.into_iter()
        .map(|d| d.join(HELPER))
        .find(|p| p.is_file())
}

#[derive(Deserialize)]
struct HelperOutput {
    width: u32,
    height: u32,
    engine: String,
    runs: Vec<Run>,
}

/// One run of text Vision found, boxed in fractions of the image (origin top-left).
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Run {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub confidence: f32,
}

/// macOS Vision, as an [`Engine`] that only does OCR.
pub struct VisionOcr {
    helper: PathBuf,
    version: String,
}

impl VisionOcr {
    /// `None` when the helper is not installed (not macOS, or not built).
    pub fn new() -> Option<Self> {
        locate_helper().map(|helper| Self {
            helper,
            version: "macOS Vision".to_owned(),
        })
    }

    fn run(&self, png: &[u8]) -> Result<HelperOutput, EngineError> {
        let mut child = Command::new(&self.helper)
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| EngineError::Unavailable(format!("cannot start {HELPER}: {e}")))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(png)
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
}

impl Engine for VisionOcr {
    fn info(&self) -> EngineInfo {
        EngineInfo {
            kind: EngineKind::Host,
            version: self.version.clone(),
            model: ModelRef::None,
            address: "on-device".to_owned(),
        }
    }

    fn supports(&self, job: JobKind) -> bool {
        job == JobKind::Ocr
    }

    fn ocr(&self, page: &PageImage) -> Result<OcrOutput, EngineError> {
        let out = self.run(&page.png)?;
        log::debug!(
            "vision: page {}: {} run(s), {}x{} px, {}",
            page.page,
            out.runs.len(),
            out.width,
            out.height,
            out.engine
        );
        let layout = lines_from_runs(page.page, page.points.0, page.points.1, &out.runs);
        Ok(OcrOutput {
            text: layout.text(),
            layout: Some(layout),
        })
    }

    fn extract(&self, _: &str, _: ExtractInput<'_>, _: &Value) -> Result<Value, EngineError> {
        Err(EngineError::Unsupported(JobKind::Extract))
    }

    fn ask(&self, _: &str, _: &[ContextChunk]) -> Result<String, EngineError> {
        Err(EngineError::Unsupported(JobKind::Ask))
    }

    fn embed(&self, _: &str) -> Result<Vec<f32>, EngineError> {
        Err(EngineError::Unsupported(JobKind::Embed))
    }
}

/// Group runs into lines (runs whose vertical centres fall within each other's height), left to
/// right, as the PDF text layer would give them. `width`/`height` are the page size in points.
pub fn lines_from_runs(page: u32, width: f32, height: f32, runs: &[Run]) -> PageText {
    let mut runs: Vec<&Run> = runs.iter().filter(|r| !r.text.trim().is_empty()).collect();
    runs.sort_by(|a, b| (a.y + a.h / 2.0).total_cmp(&(b.y + b.h / 2.0)));
    let mut groups: Vec<Vec<&Run>> = Vec::new();
    for r in runs {
        let mid = r.y + r.h / 2.0;
        match groups.last_mut() {
            Some(g)
                if g.iter().any(|o| {
                    let half = o.h.max(r.h) / 2.0;
                    (o.y + o.h / 2.0 - mid).abs() <= half * 0.8
                }) =>
            {
                g.push(r)
            }
            _ => groups.push(vec![r]),
        }
    }
    let lines = groups
        .into_iter()
        .map(|mut g| {
            g.sort_by(|a, b| a.x.total_cmp(&b.x));
            let top = g.iter().map(|r| r.y).fold(f32::MAX, f32::min) * height;
            let bottom = g.iter().map(|r| r.y + r.h).fold(0.0, f32::max) * height;
            Line {
                top,
                bottom,
                cells: g
                    .iter()
                    .map(|r| Cell {
                        x0: r.x * width,
                        x1: (r.x + r.w) * width,
                        text: r.text.trim().to_owned(),
                    })
                    .collect(),
            }
        })
        .collect();
    PageText {
        page,
        width,
        height,
        lines,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, x: f32, y: f32) -> Run {
        Run {
            text: text.to_owned(),
            x,
            y,
            w: 0.1,
            h: 0.02,
            confidence: 1.0,
        }
    }

    #[test]
    fn runs_on_one_baseline_make_one_line_left_to_right() {
        let page = lines_from_runs(
            1,
            600.0,
            800.0,
            &[
                run("70,000.00", 0.8, 0.231),
                run("03/06/2024", 0.1, 0.233),
                run("NEFT-ACME LTD", 0.3, 0.229),
                run("10/06/2024", 0.1, 0.25),
            ],
        );
        assert_eq!(page.lines.len(), 2);
        assert_eq!(page.lines[0].text(), "03/06/2024  NEFT-ACME LTD  70,000.00");
        assert_eq!(page.lines[1].text(), "10/06/2024");
        assert!((page.lines[0].cells[0].x0 - 60.0).abs() < 0.01);
    }
}
