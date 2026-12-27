//! PDF access through PDFium (pdfium-render): lock detection, unlocking, page text with layout,
//! and page images for previews.
//!
//! PDFium is a native library shipped beside the app (see `runtime/fetch-pdfium.sh`). It is bound
//! once per process; the binding holds no user data.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use pdfium_render::prelude::*;

#[derive(Debug, thiserror::Error)]
pub enum PdfError {
    #[error("PDFium library not found; run runtime/fetch-pdfium.sh or set PRAMANAM_PDFIUM")]
    LibraryMissing,
    #[error("could not load PDFium from {path}: {reason}")]
    LibraryLoad { path: PathBuf, reason: String },
    #[error("not a readable PDF: {0}")]
    Unreadable(String),
}

/// Whether a PDF needs a password to open. Owner-only restrictions (no printing, no copying)
/// do not count: the document opens and can be read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LockState {
    Open,
    Locked,
}

pub struct Pdf {
    pdfium: Pdfium,
    version: String,
}

static PDF: OnceLock<Result<Pdf, String>> = OnceLock::new();

impl Pdf {
    /// The process-wide PDFium binding, loaded on first use from [`locate_library`].
    pub fn get() -> Result<&'static Pdf, PdfError> {
        let loaded = PDF.get_or_init(|| {
            let lib = locate_library().ok_or_else(|| PdfError::LibraryMissing.to_string())?;
            Pdf::load(&lib).map_err(|e| e.to_string())
        });
        loaded.as_ref().map_err(|e| {
            if e == &PdfError::LibraryMissing.to_string() {
                PdfError::LibraryMissing
            } else {
                PdfError::LibraryLoad {
                    path: PathBuf::new(),
                    reason: e.clone(),
                }
            }
        })
    }

    fn load(lib: &Path) -> Result<Pdf, PdfError> {
        let bindings = Pdfium::bind_to_library(lib).map_err(|e| PdfError::LibraryLoad {
            path: lib.to_owned(),
            reason: e.to_string(),
        })?;
        let build = build_of(lib).unwrap_or_else(|| "unknown build".to_owned());
        Ok(Pdf {
            pdfium: Pdfium::new(bindings),
            version: format!("pdfium {build}"),
        })
    }

    /// Engine name and build, for provenance.
    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn lock_state(&self, bytes: &[u8]) -> Result<LockState, PdfError> {
        match self.pdfium.load_pdf_from_byte_slice(bytes, None) {
            Ok(_) => Ok(LockState::Open),
            Err(e) if is_password_error(&e) => Ok(LockState::Locked),
            Err(e) => Err(PdfError::Unreadable(e.to_string())),
        }
    }

    /// Open with `password` and return an unencrypted copy, or `None` if the password is wrong.
    ///
    /// The copy is a new document with every page imported, so page content is exact; document
    /// extras (bookmarks, metadata, attachments) are not carried over. The locked original stays
    /// in the vault as the proof.
    pub fn unlock(&self, bytes: &[u8], password: &str) -> Result<Option<Vec<u8>>, PdfError> {
        let src = match self.pdfium.load_pdf_from_byte_slice(bytes, Some(password)) {
            Ok(d) => d,
            Err(e) if is_password_error(&e) => return Ok(None),
            Err(e) => return Err(PdfError::Unreadable(e.to_string())),
        };
        let mut out = self.pdfium.create_new_pdf().map_err(unreadable)?;
        out.pages_mut().append(&src).map_err(unreadable)?;
        if out.pages().len() != src.pages().len() {
            return Err(PdfError::Unreadable(
                "page count changed while unlocking".into(),
            ));
        }
        out.save_to_bytes().map(Some).map_err(unreadable)
    }

    pub fn page_count(&self, bytes: &[u8]) -> Result<u32, PdfError> {
        let doc = self
            .pdfium
            .load_pdf_from_byte_slice(bytes, None)
            .map_err(unreadable)?;
        u32::try_from(doc.pages().len())
            .map_err(|_| PdfError::Unreadable("negative page count".into()))
    }
}

impl Pdf {
    /// Text of every page as lines of cells, in reading order. Cells are runs of text separated
    /// by a wide gap, which is how printed tables come out of text PDFs. Coordinates are points
    /// from the page's top-left. Returns `Ok(vec![])` pages for scans (no text layer).
    pub fn text_pages(&self, bytes: &[u8]) -> Result<Vec<PageText>, PdfError> {
        let doc = self
            .pdfium
            .load_pdf_from_byte_slice(bytes, None)
            .map_err(unreadable)?;
        let mut out = Vec::new();
        for (i, page) in doc.pages().iter().enumerate() {
            let height = page.height().value;
            let text = page.text().map_err(unreadable)?;
            let mut glyphs = Vec::new();
            for c in text.chars().iter() {
                let Some(ch) = c.unicode_char() else { continue };
                let Ok(b) = c.loose_bounds() else { continue };
                glyphs.push(Glyph {
                    ch,
                    x0: b.left().value,
                    x1: b.right().value,
                    top: height - b.top().value,
                    bottom: height - b.bottom().value,
                });
            }
            out.push(PageText {
                page: u32::try_from(i + 1).unwrap_or(u32::MAX),
                width: page.width().value,
                height,
                lines: layout_lines(glyphs),
            });
        }
        Ok(out)
    }

    /// Where each page (in order) has pictures: the bounds of its image objects, in points from
    /// the top-left. A scan under a typed header, a pasted screenshot, a stamp: text in these is
    /// not in the text layer.
    pub fn image_areas(&self, bytes: &[u8]) -> Result<Vec<Vec<Area>>, PdfError> {
        let doc = self
            .pdfium
            .load_pdf_from_byte_slice(bytes, None)
            .map_err(unreadable)?;
        let mut out = Vec::new();
        for page in doc.pages().iter() {
            let height = page.height().value;
            let mut areas = Vec::new();
            for object in page.objects().iter() {
                if object.object_type() != PdfPageObjectType::Image {
                    continue;
                }
                let Ok(q) = object.bounds() else { continue };
                areas.push(Area {
                    x0: q.left().value,
                    x1: q.right().value,
                    top: height - q.top().value,
                    bottom: height - q.bottom().value,
                });
            }
            out.push(areas);
        }
        Ok(out)
    }

    /// Width and height of one page (0-based), in points.
    pub fn page_size(&self, bytes: &[u8], page: u32) -> Result<(f32, f32), PdfError> {
        let doc = self
            .pdfium
            .load_pdf_from_byte_slice(bytes, None)
            .map_err(unreadable)?;
        let index = PdfPageIndex::try_from(page)
            .map_err(|_| PdfError::Unreadable("page number out of range".into()))?;
        let p = doc.pages().get(index).map_err(unreadable)?;
        Ok((p.width().value, p.height().value))
    }

    /// Render one page (0-based) as a PNG `width` pixels wide, for previews.
    pub fn render_png(&self, bytes: &[u8], page: u32, width: u32) -> Result<Vec<u8>, PdfError> {
        let doc = self
            .pdfium
            .load_pdf_from_byte_slice(bytes, None)
            .map_err(unreadable)?;
        let index = PdfPageIndex::try_from(page)
            .map_err(|_| PdfError::Unreadable("page number out of range".into()))?;
        let page = doc.pages().get(index).map_err(unreadable)?;
        let config = PdfRenderConfig::new()
            .set_target_width(Pixels::try_from(width).unwrap_or(800))
            .render_form_data(true);
        let bitmap = page.render_with_config(&config).map_err(unreadable)?;
        let (w, h) = (bitmap.width(), bitmap.height());
        let rgba = bitmap.as_rgba_bytes();
        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(
                &mut png_bytes,
                u32::try_from(w).unwrap_or(0),
                u32::try_from(h).unwrap_or(0),
            );
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc
                .write_header()
                .map_err(|e| PdfError::Unreadable(e.to_string()))?;
            writer
                .write_image_data(&rgba)
                .map_err(|e| PdfError::Unreadable(e.to_string()))?;
        }
        Ok(png_bytes)
    }
}

/// A rectangle on a page, in points from the top-left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x0: f32,
    pub x1: f32,
    pub top: f32,
    pub bottom: f32,
}

impl Area {
    fn clip(self, width: f32, height: f32) -> Self {
        Self {
            x0: self.x0.clamp(0.0, width),
            x1: self.x1.clamp(0.0, width),
            top: self.top.clamp(0.0, height),
            bottom: self.bottom.clamp(0.0, height),
        }
    }

    fn size(self) -> f32 {
        (self.x1 - self.x0).max(0.0) * (self.bottom - self.top).max(0.0)
    }

    fn holds(self, x: f32, y: f32) -> bool {
        (self.x0..=self.x1).contains(&x) && (self.top..=self.bottom).contains(&y)
    }
}

/// Pictures smaller than this share of a page (a logo, a signature) are not read for text.
pub const PICTURE_SHARE: f32 = 0.15;

impl PageText {
    /// The share of the page that `areas` cover (overlaps counted once, roughly: capped at 1).
    pub fn picture_share(&self, areas: &[Area]) -> f32 {
        let page = self.width * self.height;
        if page <= 0.0 {
            return 0.0;
        }
        let covered: f32 = areas
            .iter()
            .map(|a| a.clip(self.width, self.height).size())
            .sum();
        (covered / page).min(1.0)
    }

    /// Add what OCR read inside the pictures (`areas`) that the text layer does not already
    /// have: a cell that overlaps a text-layer cell on the same line is the same text (a
    /// searchable scan) and is left out. Returns how many lines were added or grew.
    pub fn add_from_pictures(&mut self, ocr: &PageText, areas: &[Area]) -> usize {
        let mut added = 0;
        for line in &ocr.lines {
            let mid_y = (line.top + line.bottom) / 2.0;
            let cells: Vec<Cell> = line
                .cells
                .iter()
                .filter(|c| areas.iter().any(|a| a.holds((c.x0 + c.x1) / 2.0, mid_y)))
                .filter(|c| !self.has_text_at(line, c))
                .cloned()
                .collect();
            if cells.is_empty() {
                continue;
            }
            added += 1;
            self.lines.push(Line {
                top: line.top,
                bottom: line.bottom,
                cells,
            });
        }
        if added > 0 {
            self.lines.sort_by(|a, b| a.top.total_cmp(&b.top));
        }
        added
    }

    /// The text layer already has text where `cell` of `line` sits.
    fn has_text_at(&self, line: &Line, cell: &Cell) -> bool {
        self.lines.iter().any(|l| {
            let v = l.bottom.min(line.bottom) - l.top.max(line.top);
            let h = (l.bottom - l.top).min(line.bottom - line.top).max(0.1);
            v > h * 0.5
                && l.cells
                    .iter()
                    .any(|t| t.x1.min(cell.x1) - t.x0.max(cell.x0) > 0.0)
        })
    }
}

/// One page's text, as laid out.
#[derive(Clone, Debug, PartialEq)]
pub struct PageText {
    /// 1-based page number.
    pub page: u32,
    pub width: f32,
    pub height: f32,
    pub lines: Vec<Line>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// Top of the line, in points from the top of the page.
    pub top: f32,
    pub bottom: f32,
    pub cells: Vec<Cell>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub x0: f32,
    pub x1: f32,
    pub text: String,
}

impl Line {
    /// The whole line, cells joined by two spaces.
    pub fn text(&self) -> String {
        self.cells
            .iter()
            .map(|c| c.text.as_str())
            .collect::<Vec<_>>()
            .join("  ")
    }
}

impl PageText {
    pub fn text(&self) -> String {
        self.lines
            .iter()
            .map(Line::text)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Clone, Copy, Debug)]
struct Glyph {
    ch: char,
    x0: f32,
    x1: f32,
    top: f32,
    bottom: f32,
}

/// Group glyphs into lines (by vertical overlap) and lines into cells (by horizontal gaps).
fn layout_lines(mut glyphs: Vec<Glyph>) -> Vec<Line> {
    glyphs.retain(|g| g.x1 >= g.x0 && g.bottom >= g.top);
    glyphs.sort_by(|a, b| a.top.total_cmp(&b.top).then(a.x0.total_cmp(&b.x0)));
    let mut rows: Vec<Vec<Glyph>> = Vec::new();
    for g in glyphs {
        let mid = (g.top + g.bottom) / 2.0;
        match rows.iter_mut().rev().take(3).find(|r| {
            let (t, b) = span(r);
            mid > t && mid < b
        }) {
            Some(r) => r.push(g),
            None => rows.push(vec![g]),
        }
    }
    let mut lines: Vec<Line> = rows.into_iter().filter_map(cells_of).collect();
    lines.sort_by(|a, b| a.top.total_cmp(&b.top));
    lines
}

fn span(r: &[Glyph]) -> (f32, f32) {
    let t = r.iter().map(|g| g.top).fold(f32::MAX, f32::min);
    let b = r.iter().map(|g| g.bottom).fold(f32::MIN, f32::max);
    (t, b)
}

fn cells_of(mut row: Vec<Glyph>) -> Option<Line> {
    row.sort_by(|a, b| a.x0.total_cmp(&b.x0));
    let (top, bottom) = span(&row);
    let size = (bottom - top).max(1.0);
    let mut cells: Vec<Cell> = Vec::new();
    let mut cur: Option<Cell> = None;
    let mut last_x1 = f32::MIN;
    for g in row {
        if g.ch.is_whitespace() || g.ch.is_control() {
            continue;
        }
        let gap = g.x0 - last_x1;
        match cur.as_mut() {
            // A gap wider than about one character height starts a new cell.
            Some(c) if gap < size * 0.9 => {
                if gap > size * 0.15 {
                    c.text.push(' ');
                }
                c.text.push(g.ch);
                c.x1 = g.x1;
            }
            _ => {
                if let Some(c) = cur.take() {
                    cells.push(c);
                }
                cur = Some(Cell {
                    x0: g.x0,
                    x1: g.x1,
                    text: g.ch.to_string(),
                });
            }
        }
        last_x1 = g.x1;
    }
    cells.extend(cur);
    (!cells.is_empty()).then_some(Line { top, bottom, cells })
}

fn is_password_error(e: &PdfiumError) -> bool {
    matches!(
        e,
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError)
    )
}

fn unreadable(e: PdfiumError) -> PdfError {
    PdfError::Unreadable(e.to_string())
}

/// The pinned build of the library at `lib`, noted in the folder above it, or in the app's
/// Resources when libraries are kept apart from them.
pub fn build_of(lib: &Path) -> Option<String> {
    let d = lib.parent()?;
    std::fs::read_to_string(d.join("../VERSION.pinned"))
        .or_else(|_| std::fs::read_to_string(d.join("../Resources/pdfium/VERSION.pinned")))
        .ok()
        .map(|s| s.trim().to_owned())
}

/// Where to find the PDFium library, in order:
/// 1. `PRAMANAM_PDFIUM` (the library file or its folder);
/// 2. beside the executable, or in the macOS bundle's `Resources`;
/// 3. the development copy under `runtime/bin/pdfium/<platform>/lib`.
pub fn locate_library() -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("PRAMANAM_PDFIUM").map(PathBuf::from) {
        if p.is_file() {
            return Some(p);
        }
        dirs.push(p);
    }
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_owned))
    {
        dirs.push(exe_dir.clone());
        dirs.push(exe_dir.join("../Frameworks"));
        dirs.push(exe_dir.join("../Resources"));
        dirs.push(exe_dir.join("../Resources/pdfium/lib"));
    }
    if let Some(platform) = dev_platform() {
        dirs.push(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../runtime/bin/pdfium")
                .join(platform)
                .join("lib"),
        );
    }
    dirs.into_iter()
        .map(|d| Pdfium::pdfium_platform_library_name_at_path(&d))
        .find(|p| p.is_file())
}

fn dev_platform() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("mac-arm64")
    } else {
        None
    }
}

/// A block of a simple text report written by [`Pdf::write_report`].
#[derive(Clone, Debug, PartialEq)]
pub enum ReportBlock {
    Title(String),
    Subtitle(String),
    Heading(String),
    Text(String),
    Bullet(String),
    /// Rows of cells; the first row is the header.
    Table(Vec<Vec<String>>),
    Rule,
}

/// What the built-in fonts can print: ₹ as "Rs", other characters outside Latin-1 as "?".
fn printable(s: &str) -> String {
    s.chars()
        .flat_map(|c| match c {
            '₹' => "Rs ".chars().collect::<Vec<_>>(),
            '–' | '—' => vec!['-'],
            '‘' | '’' => vec!['\''],
            '“' | '”' => vec!['"'],
            '•' => vec!['-'],
            c if (c as u32) < 256 => vec![c],
            _ => vec!['?'],
        })
        .collect()
}

struct Placed {
    x: f32,
    y: f32,
    text: String,
    bold: bool,
    size: f32,
    grey: bool,
}

impl Pdf {
    /// Writes a plain A4 report: `header` at the top of every page, `footer` and "Page n of N"
    /// at the bottom, then the blocks, wrapped and paged. Built-in fonts only (nothing embedded).
    pub fn write_report(
        &self,
        header_left: &str,
        header_right: &str,
        footer: &str,
        blocks: &[ReportBlock],
        out: &Path,
    ) -> Result<(), PdfError> {
        let fail = |e: PdfiumError| PdfError::Unreadable(format!("writing {}: {e}", out.display()));
        let mut doc = self.pdfium.create_new_pdf().map_err(fail)?;
        let regular = doc.fonts_mut().helvetica();
        let bold = doc.fonts_mut().helvetica_bold();
        let (w, h, m) = (595.0_f32, 842.0_f32, 50.0_f32);
        let width = |text: &str, b: bool, size: f32| -> f32 {
            PdfPageTextObject::new(
                &doc,
                text,
                if b { bold } else { regular },
                PdfPoints::new(size),
            )
            .and_then(|o| o.bounds())
            .map(|q| q.width().value)
            .unwrap_or(text.len() as f32 * size * 0.5)
        };
        let wrap = |text: &str, b: bool, size: f32, max: f32| -> Vec<String> {
            let mut lines = Vec::new();
            for para in printable(text).split('\n') {
                let mut line = String::new();
                for word in para.split_whitespace() {
                    let next = if line.is_empty() {
                        word.to_owned()
                    } else {
                        format!("{line} {word}")
                    };
                    if !line.is_empty() && width(&next, b, size) > max {
                        lines.push(std::mem::take(&mut line));
                        line = word.to_owned();
                    } else {
                        line = next;
                    }
                }
                lines.push(line);
            }
            lines
        };

        // Lay out into pages first, so the footer can say "of N".
        let (top, bottom) = (h - m - 28.0, m + 24.0);
        let mut pages: Vec<Vec<Placed>> = vec![Vec::new()];
        let mut y = top;
        let put = |pages: &mut Vec<Vec<Placed>>, y: &mut f32, need: f32| {
            if *y - need < bottom {
                pages.push(Vec::new());
                *y = top;
            }
        };
        for b in blocks {
            let (lines, bold_, size, gap_before, indent, grey) = match b {
                ReportBlock::Title(t) => (
                    wrap(t, true, 18.0, w - 2.0 * m),
                    true,
                    18.0,
                    4.0,
                    0.0,
                    false,
                ),
                ReportBlock::Subtitle(t) => (
                    wrap(t, false, 10.0, w - 2.0 * m),
                    false,
                    10.0,
                    2.0,
                    0.0,
                    true,
                ),
                ReportBlock::Heading(t) => (
                    wrap(t, true, 12.0, w - 2.0 * m),
                    true,
                    12.0,
                    14.0,
                    0.0,
                    false,
                ),
                ReportBlock::Text(t) => (
                    wrap(t, false, 9.5, w - 2.0 * m),
                    false,
                    9.5,
                    3.0,
                    0.0,
                    false,
                ),
                ReportBlock::Bullet(t) => (
                    wrap(t, false, 9.5, w - 2.0 * m - 12.0),
                    false,
                    9.5,
                    2.0,
                    12.0,
                    false,
                ),
                ReportBlock::Rule => {
                    y -= 6.0;
                    continue;
                }
                ReportBlock::Table(rows) => {
                    let cols = rows.iter().map(Vec::len).max().unwrap_or(0).max(1);
                    let cw = (w - 2.0 * m) / cols as f32;
                    y -= 4.0;
                    for (r, row) in rows.iter().enumerate() {
                        let cells: Vec<Vec<String>> =
                            row.iter().map(|c| wrap(c, r == 0, 8.5, cw - 6.0)).collect();
                        let n = cells.iter().map(Vec::len).max().unwrap_or(1);
                        let need = n as f32 * 11.0 + 4.0;
                        put(&mut pages, &mut y, need);
                        let page = pages.last_mut().expect("page");
                        for (c, cl) in cells.iter().enumerate() {
                            for (k, l) in cl.iter().enumerate() {
                                page.push(Placed {
                                    x: m + c as f32 * cw,
                                    y: y - 9.0 - k as f32 * 11.0,
                                    text: l.clone(),
                                    bold: r == 0,
                                    size: 8.5,
                                    grey: false,
                                });
                            }
                        }
                        y -= need;
                    }
                    continue;
                }
            };
            y -= gap_before;
            let lh = size * 1.35;
            for (k, l) in lines.iter().enumerate() {
                put(&mut pages, &mut y, lh);
                let page = pages.last_mut().expect("page");
                if k == 0 && matches!(b, ReportBlock::Bullet(_)) {
                    page.push(Placed {
                        x: m + 2.0,
                        y: y - size,
                        text: "-".into(),
                        bold: false,
                        size,
                        grey: false,
                    });
                }
                page.push(Placed {
                    x: m + indent,
                    y: y - size,
                    text: l.clone(),
                    bold: bold_,
                    size,
                    grey,
                });
                y -= lh;
            }
        }

        let total = pages.len();
        let hr = printable(header_right);
        let hw = width(&hr, false, 9.0);
        let labels: Vec<(String, f32)> = (1..=total)
            .map(|i| {
                let pg = format!("Page {i} of {total}");
                let pw = width(&pg, false, 8.0);
                (pg, pw)
            })
            .collect();
        let green = PdfColor::new(31, 90, 60, 255);
        let grey = PdfColor::new(110, 110, 110, 255);
        for (i, items) in pages.iter().enumerate() {
            let mut page = doc
                .pages_mut()
                .create_page_at_end(PdfPagePaperSize::a4())
                .map_err(fail)?;
            let objs = page.objects_mut();
            let mut text = |x: f32,
                            y: f32,
                            t: &str,
                            b: bool,
                            size: f32,
                            color: Option<PdfColor>|
             -> Result<(), PdfError> {
                let mut o = objs
                    .create_text_object(
                        PdfPoints::new(x),
                        PdfPoints::new(y),
                        printable(t),
                        if b { bold } else { regular },
                        PdfPoints::new(size),
                    )
                    .map_err(fail)?;
                if let Some(c) = color {
                    o.set_fill_color(c).map_err(fail)?;
                }
                Ok(())
            };
            text(m, h - m, header_left, true, 13.0, Some(green))?;
            text(w - m - hw, h - m, &hr, false, 9.0, Some(grey))?;
            for p in items {
                text(p.x, p.y, &p.text, p.bold, p.size, p.grey.then_some(grey))?;
            }
            let (pg, pw) = &labels[i];
            text(m, m - 6.0, footer, false, 8.0, Some(grey))?;
            text(w - m - pw, m - 6.0, pg, false, 8.0, Some(grey))?;
            let objs = page.objects_mut();
            objs.create_path_object_line(
                PdfPoints::new(m),
                PdfPoints::new(h - m - 10.0),
                PdfPoints::new(w - m),
                PdfPoints::new(h - m - 10.0),
                green,
                PdfPoints::new(0.8),
            )
            .map_err(fail)?;
            objs.create_path_object_line(
                PdfPoints::new(m),
                PdfPoints::new(m + 8.0),
                PdfPoints::new(w - m),
                PdfPoints::new(m + 8.0),
                grey,
                PdfPoints::new(0.4),
            )
            .map_err(fail)?;
        }
        doc.save_to_file(out).map_err(fail)?;
        Ok(())
    }
}
