//! Scorecard: read the evaluation statements (`samples/eval`) through the whole pipeline and
//! compare with their hand-written truth files, field by field and row by row.
//!
//!   cargo run --release -p pramanam-engine --example scorecard            # rules only
//!   cargo run --release -p pramanam-engine --example scorecard -- --full  # + Vision OCR + model
//!   cargo run --release -p pramanam-engine --example scorecard -- --apple # + Vision OCR + Apple's model
//!
//! "wrong" counts values that were read but differ from the truth: the number that matters most,
//! since a missing value is visible to the user and a wrong one is not.

use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;

use pramanam_engine::apple::AppleModel;
use pramanam_engine::ingest::Limits;
use pramanam_engine::library::Readers;
use pramanam_engine::llama::Bundled;
use pramanam_engine::models::{Models, READER};
use pramanam_engine::vault::Vault;
use pramanam_engine::vision::VisionOcr;
use rust_decimal::Decimal;
use serde_json::Value;

#[derive(Default, Clone, Copy)]
struct Score {
    ok: u32,
    missing: u32,
    wrong: u32,
}

impl Score {
    fn add(&mut self, o: Score) {
        self.ok += o.ok;
        self.missing += o.missing;
        self.wrong += o.wrong;
    }
    fn of(&mut self, truth: Option<&str>, got: Option<&str>, same: impl Fn(&str, &str) -> bool) {
        match (truth, got) {
            (Some(t), Some(g)) if same(t, g) => self.ok += 1,
            (Some(_), None) => self.missing += 1,
            (Some(_), Some(_)) => self.wrong += 1,
            (None, Some(_)) => self.wrong += 1,
            (None, None) => {}
        }
    }
}

fn dec(s: &str) -> Option<Decimal> {
    Decimal::from_str(s).ok()
}

fn same_num(a: &str, b: &str) -> bool {
    dec(a).is_some() && dec(a) == dec(b)
}

fn same_name(a: &str, b: &str) -> bool {
    let c = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    c(a) == c(b)
}

struct Stderr;
impl log::Log for Stderr {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Info
            || (m.target() == "answer" && std::env::args().any(|a| a == "-vv"))
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            eprintln!("  {}", r.args());
        }
    }
    fn flush(&self) {}
}

fn main() {
    let apple = std::env::args().any(|a| a == "--apple");
    let full = apple || std::env::args().any(|a| a == "--full");
    if std::env::args().any(|a| a == "-v" || a == "-vv") {
        let _ = log::set_logger(&Stderr);
        log::set_max_level(log::LevelFilter::Trace);
    }
    let only: Option<String> =
        std::env::args().find_map(|a| a.strip_prefix("--only=").map(str::to_owned));
    let mut readers = Readers::default();
    if full {
        readers.ocr = VisionOcr::new().map(|v| Arc::new(v) as _);
        let models = Models::new(Models::default_dir().expect("models folder"));
        readers.extract = if apple {
            let status = AppleModel::status();
            assert!(
                status.available,
                "Apple's model is not available: {:?}",
                status.reason
            );
            AppleModel::new().map(|m| Arc::new(m.with_os(status.os)) as _)
        } else {
            Bundled::new(&models, READER).map(|b| Arc::new(b) as _)
        };
        assert!(
            readers.ocr.is_some() && readers.extract.is_some(),
            "--full needs the Vision helper and the downloaded model"
        );
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../samples/eval");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("samples/eval")
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter_map(|n| n.strip_suffix(".truth.json").map(str::to_owned))
        .collect();
    names.sort();
    if let Some(o) = &only {
        names.retain(|n| n == o);
    }

    println!(
        "Mode: {}\n",
        if apple {
            "rules + macOS Vision OCR + Apple on-device model (Foundation Models)"
        } else if full {
            "rules + macOS Vision OCR + Qwen3-VL 4B (llama.cpp)"
        } else {
            "rules only"
        }
    );
    println!(
        "| Statement | Type | Institution | Account | Period | Values ok/miss/wrong | Rows ok/miss/wrong | Status | Time |"
    );
    println!("|---|---|---|---|---|---|---|---|---|");
    let (mut vals_all, mut rows_all, mut ident_all) =
        (Score::default(), Score::default(), Score::default());
    for name in &names {
        let truth: Value = serde_json::from_slice(
            &std::fs::read(dir.join(format!("{name}.truth.json"))).expect("truth"),
        )
        .expect("truth json");
        let tmp = tempfile::tempdir().expect("tmp");
        let mut v = Vault::create(&tmp.path().join("v")).expect("vault");
        v.use_packs(std::sync::Arc::new(
            pramanam_engine::pack::load_installed().0,
        ));
        v.ingest(
            &[dir.join(format!("{name}.pdf"))],
            &Vec::new(),
            Limits::default(),
        )
        .expect("ingest");
        let started = Instant::now();
        let rec = v
            .read_unread(&[], &readers, &mut |_, _, _| {})
            .expect("read")
            .pop()
            .expect("one document");
        let secs = started.elapsed().as_secs_f32();
        let facts = v.facts(&rec.hash).expect("facts");
        let txns = v.transactions(&rec.hash).expect("txns");

        let mut ident = Score::default();
        let mark = |s: &Score| {
            if s.ok == 1 {
                "✓"
            } else if s.missing == 1 {
                "–"
            } else {
                "✗"
            }
        };
        let mut one = |t: Option<&str>, g: Option<&str>, f: &dyn Fn(&str, &str) -> bool| {
            let mut s = Score::default();
            s.of(t, g, f);
            ident.add(s);
            mark(&s)
        };
        let ty = one(
            truth["doc_type"].as_str(),
            Some(rec.doc_type.as_str()),
            &|a, b| a == b,
        );
        let inst = one(
            truth["institution"].as_str(),
            rec.institution.as_deref(),
            &same_name,
        );
        let acct = one(
            truth["account_last4"].as_str(),
            rec.account_last4.as_deref(),
            &|a, b| a == b,
        );
        let period_t = truth["period"].as_array().map(|p| {
            format!(
                "{}..{}",
                p[0].as_str().unwrap_or(""),
                p[1].as_str().unwrap_or("")
            )
        });
        let period_g = rec.period.map(|(a, b)| format!("{a}..{b}"));
        let per = one(period_t.as_deref(), period_g.as_deref(), &|a, b| a == b);

        let mut vals = Score::default();
        for (field, want) in truth["values"].as_object().into_iter().flatten() {
            let got = facts
                .iter()
                .find(|f| &f.field == field)
                .and_then(|f| f.value.clone());
            vals.of(want.as_str(), got.as_deref(), same_num);
        }

        let mut rows = Score::default();
        let mut pool: Vec<(String, [Option<Decimal>; 3])> = txns
            .iter()
            .map(|t| {
                (
                    t.date.to_string(),
                    [
                        t.debit.as_deref().and_then(dec).map(|d| d.abs()),
                        t.credit.as_deref().and_then(dec).map(|d| d.abs()),
                        t.balance.as_deref().and_then(dec),
                    ],
                )
            })
            .collect();
        for row in truth["transactions"].as_array().into_iter().flatten() {
            let r = row.as_array().expect("row");
            let key = (
                r[0].as_str().unwrap_or("").to_owned(),
                [
                    r[1].as_str().and_then(dec),
                    r[2].as_str().and_then(dec),
                    r[3].as_str().and_then(dec),
                ],
            );
            if let Some(i) = pool.iter().position(|p| *p == key) {
                pool.remove(i);
                rows.ok += 1;
            } else {
                rows.missing += 1;
            }
        }
        // Rows read that match no true row are wrong (made up, or misread).
        rows.wrong = u32::try_from(pool.len()).unwrap_or(0);
        if rows.wrong > 0 && rows.missing > 0 {
            // A misread row shows as one missing and one wrong; count it once, as wrong.
            let both = rows.wrong.min(rows.missing);
            rows.missing -= both;
        }

        println!(
            "| {name} | {ty} | {inst} | {acct} | {per} | {}/{}/{} | {}/{}/{} | {} | {secs:.1}s |",
            vals.ok,
            vals.missing,
            vals.wrong,
            rows.ok,
            rows.missing,
            rows.wrong,
            rec.status.as_str()
        );
        vals_all.add(vals);
        rows_all.add(rows);
        ident_all.add(ident);
    }
    println!(
        "\nIdentity (type, institution, account, period): {} ok, {} missing, {} wrong",
        ident_all.ok, ident_all.missing, ident_all.wrong
    );
    println!(
        "Values: {} ok, {} missing, {} wrong",
        vals_all.ok, vals_all.missing, vals_all.wrong
    );
    println!(
        "Rows: {} ok, {} missing, {} wrong",
        rows_all.ok, rows_all.missing, rows_all.wrong
    );
}
