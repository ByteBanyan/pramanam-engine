//! Text in pictures on pages that also have a text layer: which pages are read for it, and how
//! what OCR finds is added without repeating the text layer. Synthetic samples only.

use std::path::Path;

use pramanam_engine::pdf::{Area, Cell, Line, PICTURE_SHARE, PageText, Pdf};

fn pdf() -> &'static Pdf {
    Pdf::get().expect("PDFium missing: run runtime/fetch-pdfium.sh")
}

fn sample(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../samples/pdf")
            .join(name),
    )
    .unwrap()
}

#[test]
fn a_page_with_text_over_a_picture_is_read_for_its_pictures() {
    let bytes = sample("statement-mixed.pdf");
    let pages = pdf().text_pages(&bytes).unwrap();
    let areas = pdf().image_areas(&bytes).unwrap();
    assert!(!pages[0].lines.is_empty(), "it has a text layer");
    assert_eq!(areas[0].len(), 1, "and one picture");
    assert!(pages[0].picture_share(&areas[0]) >= PICTURE_SHARE);
}

#[test]
fn a_page_without_pictures_is_not() {
    let bytes = sample("statement-open.pdf");
    let pages = pdf().text_pages(&bytes).unwrap();
    let areas = pdf().image_areas(&bytes).unwrap();
    assert_eq!(pages[0].picture_share(&areas[0]), 0.0);
}

fn line(top: f32, cells: &[(f32, f32, &str)]) -> Line {
    Line {
        top,
        bottom: top + 10.0,
        cells: cells
            .iter()
            .map(|&(x0, x1, t)| Cell {
                x0,
                x1,
                text: t.to_owned(),
            })
            .collect(),
    }
}

fn page(lines: Vec<Line>) -> PageText {
    PageText {
        page: 1,
        width: 600.0,
        height: 800.0,
        lines,
    }
}

#[test]
fn only_what_the_text_layer_lacks_is_added_and_only_from_the_pictures() {
    // Text layer: a typed header. Picture: the lower part of the page.
    let mut p = page(vec![line(40.0, &[(50.0, 300.0, "Statement of account")])]);
    let picture = [Area {
        x0: 40.0,
        x1: 560.0,
        top: 200.0,
        bottom: 700.0,
    }];
    let ocr = page(vec![
        // The header again (OCR reads the whole page): already in the text layer.
        line(40.0, &[(50.0, 300.0, "Statement of account")]),
        // In the picture: new.
        line(
            300.0,
            &[(60.0, 140.0, "03/06/2024"), (400.0, 480.0, "20,000.00")],
        ),
        // Outside the picture and not in the text layer: a smudge OCR misread; left out.
        line(760.0, &[(50.0, 90.0, "~~")]),
    ]);
    assert_eq!(p.add_from_pictures(&ocr, &picture), 1);
    let texts: Vec<String> = p.lines.iter().map(Line::text).collect();
    assert_eq!(texts, ["Statement of account", "03/06/2024  20,000.00"]);
}

#[test]
fn a_searchable_scan_adds_nothing() {
    // The text layer already holds the picture's text (an OCR'd scan): nothing doubles.
    let mut p = page(vec![line(300.0, &[(60.0, 140.0, "03/06/2024")])]);
    let picture = [Area {
        x0: 0.0,
        x1: 600.0,
        top: 0.0,
        bottom: 800.0,
    }];
    let ocr = page(vec![line(301.0, &[(61.0, 139.0, "03/06/2024")])]);
    assert_eq!(p.add_from_pictures(&ocr, &picture), 0);
    assert_eq!(p.lines.len(), 1);
}
