//! The whole pipeline over the synthetic fixtures: ingest → read → file → organise → remove.
//! Needs PDFium (`runtime/fetch-pdfium.sh`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::NaiveDate;
use pramanam_engine::engine::{
    ContextChunk, Engine, EngineError, EngineInfo, ExtractInput, JobKind, OcrOutput, PageImage,
};
use pramanam_engine::ingest::Limits;
use pramanam_engine::library::{Correction, DocStatus, Readers, Stage, TxnInput};
use pramanam_engine::model::DocumentType;
use pramanam_engine::pack::{Pack, Packs};
use pramanam_engine::provenance::{EngineKind, ModelRef};
use pramanam_engine::taxyear::Jurisdiction;
use pramanam_engine::unlock::{Candidate, PasswordSource};
use pramanam_engine::vault::Vault;
use serde_json::{Value, json};

fn sample(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../samples/pdf")
        .join(name)
}

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

fn vault_with(names: &[&str]) -> (tempfile::TempDir, Vault) {
    let tmp = tempfile::tempdir().unwrap();
    let mut v = Vault::create(&tmp.path().join("v")).unwrap();
    v.use_packs(Arc::new(india()));
    let paths: Vec<PathBuf> = names.iter().map(|n| sample(n)).collect();
    v.ingest(&paths, &Vec::new(), Limits::default()).unwrap();
    (tmp, v)
}

/// A stand-in reading model: answers with the first fixed answer whose key is in the page text.
struct FakeModel(Vec<(&'static str, Value)>);

impl Engine for FakeModel {
    fn info(&self) -> EngineInfo {
        EngineInfo {
            kind: EngineKind::Bundled,
            version: "fake llama.cpp".into(),
            model: ModelRef::Pinned {
                name: "fake model".into(),
                sha256: "0123456789abcdef".into(),
            },
            address: "nowhere".into(),
        }
    }
    fn supports(&self, job: JobKind) -> bool {
        job == JobKind::Extract
    }
    fn ocr(&self, _: &PageImage) -> Result<OcrOutput, EngineError> {
        Err(EngineError::Unsupported(JobKind::Ocr))
    }
    fn extract(&self, _: &str, input: ExtractInput<'_>, _: &Value) -> Result<Value, EngineError> {
        let text = match input {
            ExtractInput::Page { text, .. } => text,
            // Ask sorts the question by itself first.
            ExtractInput::Text(q) => {
                let kind = if q.contains("poem") {
                    "other"
                } else {
                    "documents"
                };
                return Ok(json!({"kind": kind}));
            }
            ExtractInput::Image(_) => panic!("pages are sent with their text"),
        };
        Ok(self
            .0
            .iter()
            .find(|(k, _)| text.contains(k))
            .map(|(_, a)| a.clone())
            .unwrap_or_else(|| json!({"document_type": "other", "values": {}, "transactions": []})))
    }
    fn ask(&self, _: &str, context: &[ContextChunk]) -> Result<String, EngineError> {
        // Cites the last source it was given.
        Ok(format!("It is in your statement [{}].", context.len()))
    }
    fn embed(&self, _: &str) -> Result<Vec<f32>, EngineError> {
        Err(EngineError::Unsupported(JobKind::Embed))
    }
}

fn statement(month: &str, from: &str, to: &str, open: &str, close: &str) -> (&'static str, Value) {
    let key: &'static str = Box::leak(format!("01-{month}-2024").into_boxed_str());
    (
        key,
        json!({
            "document_type": "bank-statement",
            "institution": "Aranya Co-operative Bank",
            "account_number": "XXXX4321",
            "period_from": from, "period_to": to, "currency": "INR",
            "values": {"opening_balance": open, "closing_balance": close},
            "transactions": [
                {"date": from, "description": "Salary", "amount": "1,000.00", "direction": "in", "balance": null},
                {"date": to, "description": "Rent", "amount": "25,000.00", "direction": "out", "balance": null},
                {"date": to, "description": "Interest credit", "amount": "123.45", "direction": "in", "balance": null}
            ]
        }),
    )
}

fn model() -> Readers {
    let answers = vec![
        statement("Apr", "01-04-2024", "30-04-2024", "12,345.00", "71,218.45"),
        statement(
            "May",
            "01-05-2024",
            "31-05-2024",
            "71,218.45",
            "1,31,218.45",
        ),
        // The printed closing balance does not add up; nobody checks that any more.
        statement(
            "Jun",
            "01-06-2024",
            "30-06-2024",
            "1,31,218.45",
            "2,20,000.00",
        ),
        (
            "section 203",
            json!({"document_type": "form-16", "institution": "Example Employer Pvt Ltd",
                   "period_from": "01-04-2024", "period_to": "31-03-2025", "currency": "INR",
                   "values": {}, "transactions": []}),
        ),
        (
            "1099-INT",
            json!({"document_type": "other", "kind": "Form 1099-INT", "institution": "Kosh Savings Bank",
                   "period_from": "01/01/2024", "period_to": "12/31/2024", "currency": "USD",
                   "values": {}, "transactions": []}),
        ),
        (
            "Period : 01/06/2024",
            json!({"document_type": "bank-statement", "institution": null,
            "account_number": "1234 5678 8901",
            "period_from": "01/06/2024", "period_to": "30/06/2024", "currency": "INR",
            "values": {"opening_balance": "50,000.00", "closing_balance": "62,809.00",
                       "total_debits": "7,345.50"},
            "transactions": [
              {"date": "02/06/2024", "description": "Salary", "amount": "25,000.00", "direction": "in", "balance": "75,000.00"},
              {"date": "05/06/2024", "description": "Rent", "amount": "7,000.00", "direction": "out", "balance": "68,000.00"},
              {"date": "09/06/2024", "description": "Shop", "amount": "345.50", "direction": "out", "balance": "67,654.50"},
              {"date": "30/06/2024", "description": "Interest", "amount": "154.50", "direction": "in", "balance": "62,809.00"}
            ]}),
        ),
    ];
    let mut answers = answers;
    answers.push((
        "Things to bring",
        json!({"document_type": "other", "kind": "shopping list", "summary": "Things to bring on Saturday.",
               "document_date": "14-12-2024", "people": [], "references": [],
               "fields": [{"label": "Bring", "value": "Umbrella"}],
               "tables": [], "values": {}}),
    ));
    Readers {
        ocr: None,
        extract: Some(Arc::new(FakeModel(answers))),
        checkpoint: None,
        stop_now: None,
        live: None,
    }
}

fn india() -> Packs {
    let mut p = Packs::default();
    p.add(
        Pack::from_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../packs/finance-india"))
            .unwrap(),
    );
    p
}

fn read_all(v: &mut Vault) -> Vec<(FileName, DocStatus)> {
    read_all_with(v, &model())
}

fn read_all_with(v: &mut Vault, readers: &Readers) -> Vec<(FileName, DocStatus)> {
    let mut seen = Vec::new();
    let recs = v
        .read_unread(&[], readers, &mut |h, stage, _| seen.push((*h, stage)))
        .unwrap();
    assert_eq!(seen.len(), recs.len() * 2, "a start and an end per file");
    assert!(seen.iter().any(|(_, s)| *s == Stage::Done));
    recs.iter()
        .map(|r| {
            let name = v.file(&r.hash).unwrap().unwrap().names[0].clone();
            (name, r.status)
        })
        .collect()
}

type FileName = String;

#[test]
fn without_the_model_nothing_is_read_yet() {
    let (_t, mut v) = vault_with(&["statement-open.pdf", "note-unknown.pdf"]);
    let got = read_all_with(&mut v, &Readers::default());
    assert!(got.iter().all(|(_, s)| *s == DocStatus::Unsure));
    let docs = v.documents().unwrap();
    let april = docs
        .iter()
        .find(|d| d.doc_type == DocumentType::BankStatement);
    assert!(april.is_some(), "the rules still hint the kind");
    assert!(
        docs.iter()
            .all(|d| d.concerns.iter().any(|c| c.starts_with("Not read yet")))
    );
    assert!(
        v.facts(&april.unwrap().hash)
            .unwrap()
            .iter()
            .all(|f| f.field != "closing_balance")
    );
    // Once the model is there, they are read.
    assert_eq!(v.unread_files_for(false, Some("")).unwrap().len(), 2);
}

#[test]
fn without_packs_documents_are_described_but_not_typed() {
    let tmp = tempfile::tempdir().unwrap();
    let mut v = Vault::create(&tmp.path().join("v")).unwrap();
    v.ingest(
        &[sample("statement-open.pdf")],
        &Vec::new(),
        Limits::default(),
    )
    .unwrap();
    read_all(&mut v);
    let doc = &v.documents().unwrap()[0];
    assert_eq!(doc.doc_type, DocumentType::Other, "no pack, no types");
    assert_eq!(doc.institution.as_deref(), Some("Aranya Co-operative Bank"));
    assert_eq!(doc.tax_year(), None, "no pack, no tax years");
    assert!(v.accounts().unwrap().is_empty(), "no pack, no accounts");
    let issuers = v.issuers().unwrap();
    assert_eq!(issuers.len(), 1, "issuers are generic");
    assert_eq!(issuers[0].name, "Aranya Co-operative Bank");
    assert!(
        v.missing(d(2026, 12, 18)).unwrap().is_empty(),
        "no pack, nothing expected"
    );
    assert!(
        v.facts(&doc.hash)
            .unwrap()
            .iter()
            .all(|f| f.field != "closing_balance")
    );
}

#[test]
fn reads_files_and_files_them() {
    let (_t, mut v) = vault_with(&[
        "statement-open.pdf",
        "statement-may.pdf",
        "statement-bad-total.pdf",
        "form16-specimen.pdf",
        "us-1099-int-specimen.pdf",
        "note-unknown.pdf",
    ]);
    let got = read_all(&mut v);
    let status = |n: &str| got.iter().find(|(x, _)| x == n).unwrap().1;
    assert_eq!(status("statement-open.pdf"), DocStatus::Filed);
    assert_eq!(status("statement-may.pdf"), DocStatus::Filed);
    assert_eq!(
        status("statement-bad-total.pdf"),
        DocStatus::Filed,
        "documents are not judged"
    );
    assert_eq!(status("form16-specimen.pdf"), DocStatus::Filed);
    assert_eq!(status("us-1099-int-specimen.pdf"), DocStatus::Filed);
    // No pack knows a shopping list, but it is described, dated and filed.
    assert_eq!(status("note-unknown.pdf"), DocStatus::Filed);
    let note = v
        .document(&hash_of(&v, "note-unknown.pdf"))
        .unwrap()
        .unwrap();
    assert_eq!(note.kind.as_deref(), Some("shopping list"));
    assert_eq!(note.issued, Some(d(2024, 12, 14)));
    assert!(note.concerns.is_empty());
    let meta = v.meta(&note.hash).unwrap().unwrap();
    assert_eq!(meta.fields[0].value, "Umbrella");
    assert!(
        v.unread_files_for(false, model().extract_name().as_deref())
            .unwrap()
            .is_empty(),
        "nothing read twice"
    );

    let docs = v.documents().unwrap();
    let april = docs
        .iter()
        .find(|d| d.period == Some((d_(2024, 4, 1), d_(2024, 4, 30))))
        .unwrap();
    assert_eq!(april.doc_type, DocumentType::BankStatement);
    assert_eq!(
        april.institution.as_deref(),
        Some("Aranya Co-operative Bank")
    );
    assert_eq!(april.account_last4.as_deref(), Some("4321"));
    assert_eq!(
        april.tax_year().unwrap().to_string(),
        "FY 2024-25 (AY 2025-26)"
    );

    // Values keep the page and line they were found on, and the model that read them.
    let facts = v.facts(&april.hash).unwrap();
    let closing = facts.iter().find(|f| f.field == "closing_balance").unwrap();
    assert_eq!(closing.printed, "71,218.45");
    assert_eq!((closing.page, closing.line), (Some(1), Some(12)));
    assert!(closing.engine.contains("fake model"), "{}", closing.engine);
    assert_eq!(v.transactions(&april.hash).unwrap().len(), 3);
    assert!(v.checks(&april.hash).unwrap().is_empty(), "no checks");

    // The India pack knows no US forms: described and filed, but under no tax year.
    let us = docs
        .iter()
        .find(|d| d.kind.as_deref() == Some("Form 1099-INT"))
        .unwrap();
    assert_eq!(us.doc_type, DocumentType::Other);
    assert_eq!(us.tax_year(), None);

    let accounts = v.accounts().unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].statements, 3);
    assert_eq!(accounts[0].pack, "finance-india");
    // Issuers: the bank, the employer (the US form and the note name none the pack knows of).
    assert!(v.issuers().unwrap().len() >= 2);
}

fn d_(y: i32, m: u32, day: u32) -> NaiveDate {
    d(y, m, day)
}

#[test]
fn confirming_teaches_the_layout() {
    let (_t, mut v) = vault_with(&["note-unknown.pdf"]);
    read_all(&mut v);
    let h = v.documents().unwrap()[0].hash;
    let fix = Correction {
        doc_type: Some(DocumentType::Other),
        institution: Some("Household".into()),
        account_last4: None,
        period: Some((d(2024, 1, 1), d(2024, 12, 31))),
        jurisdiction: Some(Jurisdiction::India),
    };
    let doc = v.confirm(&h, &fix, &[]).unwrap();
    assert_eq!(doc.status, DocStatus::Confirmed);
    assert_eq!(doc.institution.as_deref(), Some("Household"));
    let inst = v
        .facts(&h)
        .unwrap()
        .into_iter()
        .find(|f| f.field == "institution")
        .unwrap();
    assert!(inst.confirmed);
    // Not printed on the note: it is the user's word, not the reader's.
    assert!(inst.engine.starts_with("user"));
    assert_eq!(inst.page, None);

    // Reading it again now uses what the user taught.
    let again = v.read_file_with(&h, &[], &model()).unwrap();
    assert_eq!(again.institution.as_deref(), Some("Household"));
    assert!(again.reasons.iter().any(|r| r.contains("confirmed")));
}

#[test]
fn removing_a_copy_takes_its_locked_original() {
    let tmp = tempfile::tempdir().unwrap();
    let mut v = Vault::create(&tmp.path().join("v")).unwrap();
    let pw = vec![Candidate {
        password: "ASHA3101".into(),
        source: PasswordSource::Typed,
    }];
    v.ingest(&[sample("statement-locked.pdf")], &pw, Limits::default())
        .unwrap();
    let recs = v
        .read_unread(&[], &Default::default(), &mut |_, _, _| {})
        .unwrap();
    assert_eq!(recs.len(), 1, "only the unlocked copy is read");
    let copy = recs[0].hash;
    assert_eq!(v.removal_set(&copy).unwrap().len(), 2);

    let mut disposed = Vec::new();
    let removed = v
        .remove(&copy, &mut |p, name| {
            disposed.push((p.to_owned(), name.to_owned()));
            std::fs::remove_file(p)
        })
        .unwrap();
    assert_eq!(removed.len(), 2);
    assert_eq!(disposed.len(), 2);
    assert!(disposed.iter().all(|(_, n)| n == "statement-locked.pdf"));
    assert!(v.files().unwrap().is_empty());
    assert!(v.documents().unwrap().is_empty());
}

fn hash_of(v: &Vault, name: &str) -> pramanam_engine::hash::FileHash {
    v.files()
        .unwrap()
        .into_iter()
        .find(|f| f.names.iter().any(|n| n == name))
        .unwrap()
        .hash
}

#[test]
fn the_model_reads_a_layout_the_rules_do_not_know() {
    // The bank's name is only a logo and none of the usual words are printed.
    let (_t, mut v) = vault_with(&["statement-logo.pdf"]);
    read_all(&mut v);
    let h = hash_of(&v, "statement-logo.pdf");
    let doc = v.document(&h).unwrap().unwrap();
    assert_eq!(doc.doc_type, DocumentType::BankStatement);
    assert_eq!(
        doc.status,
        DocStatus::Unsure,
        "no institution: ask the user"
    );
    assert_eq!(doc.account_last4.as_deref(), Some("8901"));
    assert_eq!(doc.period, Some((d(2024, 6, 1), d(2024, 6, 30))));
    let facts = v.facts(&h).unwrap();
    let value = |f: &str| {
        facts
            .iter()
            .find(|x| x.field == f)
            .and_then(|x| x.value.clone())
    };
    assert_eq!(value("opening_balance").as_deref(), Some("50000.00"));
    assert_eq!(value("closing_balance").as_deref(), Some("62809.00"));
    assert_eq!(v.transactions(&h).unwrap().len(), 4);
}

#[test]
fn user_edits_survive_reading_again() {
    let (_t, mut v) = vault_with(&["statement-logo.pdf"]);
    read_all(&mut v);
    let h = hash_of(&v, "statement-logo.pdf");

    // Naming the bank confirms it and reads it again: the numbers stay.
    let fix = Correction {
        institution: Some("Neem Bank".into()),
        ..Correction::default()
    };
    let doc = v.confirm(&h, &fix, &[]).unwrap();
    assert_eq!(doc.status, DocStatus::Confirmed);
    assert_eq!(doc.institution.as_deref(), Some("Neem Bank"));

    // A wrong value: the user's number is shown, and what was read is kept.
    let facts = v
        .set_fact(&h, "opening_balance", Some("50,100.00"))
        .unwrap();
    let open = facts.iter().find(|f| f.field == "opening_balance").unwrap();
    assert_eq!(open.source, "user");
    assert_eq!(open.value.as_deref(), Some("50100"));
    assert_eq!(open.read_printed.as_deref(), Some("50,000.00"));
    assert!(v.set_fact(&h, "opening_balance", Some("lots")).is_err());
    assert!(v.set_fact(&h, "not_a_field", Some("1.00")).is_err());

    // Rows: drop the interest row, add a fee row, keep the rest.
    let read = v.transactions(&h).unwrap();
    let mut rows: Vec<TxnInput> = read[..3]
        .iter()
        .map(|t| TxnInput {
            date: t.date.to_string(),
            description: t.description.clone(),
            debit: t.debit.clone(),
            credit: t.credit.clone(),
            balance: t.balance.clone(),
            from_seq: Some(t.seq),
        })
        .collect();
    rows.push(TxnInput {
        date: "2024-06-20".into(),
        description: "Card fee".into(),
        debit: Some("100".into()),
        ..TxnInput::default()
    });
    let saved = v.save_transactions(&h, Some(&rows)).unwrap();
    assert_eq!(saved.len(), 4);
    assert_eq!(saved.iter().filter(|t| t.source == "user").count(), 1);
    assert_eq!(saved[3].page, 0);

    // Reading again (a new model, or the app reopening) keeps all of it.
    v.read_file_with(&h, &[], &model()).unwrap();
    let doc = v.document(&h).unwrap().unwrap();
    assert_eq!(doc.status, DocStatus::Confirmed);
    assert_eq!(doc.institution.as_deref(), Some("Neem Bank"));
    assert_eq!(v.transactions(&h).unwrap()[3].description, "Card fee");
    let open = v.facts(&h).unwrap();
    let open = open.iter().find(|f| f.field == "opening_balance").unwrap();
    assert_eq!(open.value.as_deref(), Some("50100"));
    assert_eq!(
        v.read_transactions(&h).unwrap().len(),
        4,
        "rows as read are kept"
    );

    // Back to what was read.
    v.set_fact(&h, "opening_balance", None).unwrap();
    v.save_transactions(&h, None).unwrap();
    assert_eq!(v.transactions(&h).unwrap().len(), 4);

    // Marking a value as not on the document removes it from the shown facts' value.
    let facts = v.set_fact(&h, "total_debits", Some("")).unwrap();
    let td = facts.iter().find(|f| f.field == "total_debits").unwrap();
    assert_eq!(td.value, None);
    assert_eq!(td.read_printed.as_deref(), Some("7,345.50"));
}

#[test]
fn search_ask_and_what_the_pack_says() {
    let (_t, mut v) = vault_with(&[
        "statement-open.pdf",
        "statement-may.pdf",
        "statement-bad-total.pdf",
        "form16-specimen.pdf",
    ]);
    read_all(&mut v);
    assert_eq!(v.index_all(None, None).unwrap(), 4);
    assert_eq!(v.index_all(None, None).unwrap(), 0, "nothing indexed twice");

    // Text search finds the page that prints it, and the card of what was read.
    let hits = v.search("rent", None, 5).unwrap();
    assert!(!hits.is_empty());
    assert!(hits.iter().any(|h| h.page == 1 && h.text.contains("Rent")));
    let hits = v.search("employer form 16", None, 5).unwrap();
    assert!(hits[0].text.contains("Example Employer"), "{:?}", hits[0]);

    // Ask cites what it used; only cited sources are returned.
    let readers = model();
    let llm = readers.extract.as_ref().unwrap();
    let hits = v.search("rent", None, 3).unwrap();
    let name_of = |h: &str| v.document_file_name(&h.parse().unwrap()).unwrap();
    let a =
        pramanam_engine::ask::answer(llm.as_ref(), "How much rent?", &hits, &[], &name_of).unwrap();
    let off = pramanam_engine::ask::answer(
        llm.as_ref(),
        "Write a poem about my rent",
        &hits,
        &[],
        &name_of,
    )
    .unwrap();
    assert_eq!(off.text, pramanam_engine::ask::NO_ANSWER);
    assert!(off.sources.is_empty());
    assert_eq!(a.sources.len(), 1);
    assert_eq!(a.sources[0].n, hits.len());
    assert!(a.sources[0].name.ends_with(".pdf"));

    // Interest credited, summed in code with every row it came from.
    let figs = v.figures().unwrap();
    let interest = figs
        .iter()
        .find(|f| f.question == "savings-interest")
        .unwrap();
    assert_eq!(interest.year, "FY 2024-25", "the pack names its years");
    assert!(interest.law.iter().any(|l| l == "deduction-80tta"));
    assert_eq!(interest.total.to_string(), "370.35");
    assert_eq!(interest.items.len(), 3);
    assert!(figs.iter().all(|f| f.pack == "finance-india"));
    let computed = v
        .computed_for("What was my interest in FY 2024-25?")
        .unwrap();
    assert!(computed[0].text.starts_with("Total 370.35"));
    assert!(computed[0].url.is_none(), "a figure, not a law note");

    // A question about a rule gets the pack's note on it, with the official text's address.
    let notes = v.computed_for("Can I claim 80TTA on it?").unwrap();
    let note = notes.iter().find(|c| c.url.is_some()).unwrap();
    assert!(note.title.contains("80TTA"), "{}", note.title);
    assert!(note.text.contains("₹10,000"));

    // Missing: the statements cover April to June only; no certificate, 26AS or AIS.
    let missing = v.missing(d(2026, 12, 18)).unwrap();
    let cover = missing
        .iter()
        .find(|m| m.expectation == "statements")
        .unwrap();
    assert_eq!(cover.uncovered, vec![(d(2024, 7, 1), d(2025, 3, 31))]);
    assert_eq!(
        cover.subject.as_deref(),
        Some("Aranya Co-operative Bank ••4321")
    );
    assert!(missing.iter().all(|m| m.pack == "finance-india"));
    for e in ["interest-certificate", "form-26as", "ais"] {
        assert!(missing.iter().any(|m| m.expectation == e), "{e}");
    }
}

#[test]
fn a_year_exports_as_a_folder_for_a_ca() {
    let (_t, mut v) = vault_with(&[
        "statement-open.pdf",
        "statement-may.pdf",
        "form16-specimen.pdf",
    ]);
    read_all(&mut v);
    let docs = v.documents().unwrap();
    let st = docs
        .iter()
        .find(|d| d.doc_type == DocumentType::BankStatement)
        .unwrap();
    let key = pramanam_engine::export::year_key(st).unwrap();
    let out = tempfile::tempdir().unwrap();
    let r = v.export_year(&key, out.path(), false).unwrap();
    assert_eq!(
        r.folder.file_name().unwrap().to_string_lossy(),
        "Pramanam · FY 2024-25"
    );
    let banking = r.folder.join("02 Banking");
    let names: Vec<String> = std::fs::read_dir(&banking)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(
        names
            .iter()
            .all(|n| n.starts_with("Aranya Co-operative Bank") && n.ends_with(".pdf"))
    );
    let index = std::fs::read_to_string(r.folder.join("index.csv")).unwrap();
    assert!(
        index.lines().count() > r.documents,
        "a header and a line per document"
    );
    let figures = std::fs::read_to_string(r.folder.join("figures.csv")).unwrap();
    assert!(figures.contains("Savings interest credited"));
    // Exporting again never writes into the first folder.
    let again = v.export_year(&key, out.path(), true).unwrap();
    assert_ne!(again.folder, r.folder);
}

#[test]
fn ais_and_tis_are_filed_under_the_year_they_name() {
    let (_t, mut v) = vault_with(&["ais-specimen.pdf", "tis-specimen.pdf"]);
    // The model types them but gives no dates (they print none).
    let readers = Readers {
        ocr: None,
        extract: Some(Arc::new(FakeModel(vec![
            (
                "Annual Information Statement",
                json!({"document_type": "ais", "institution": "Income Tax Department",
                       "period_from": "2024-25", "period_to": "2024-25",
                       "values": {"pan": "ABCDE1234F"}, "transactions": []}),
            ),
            (
                "Taxpayer Information Summary",
                json!({"document_type": "tis", "institution": "Income Tax Department",
                       "period_from": null, "period_to": null,
                       "values": {"interest_savings": "2,370.35"}, "transactions": []}),
            ),
        ]))),
        checkpoint: None,
        stop_now: None,
        live: None,
    };
    read_all_with(&mut v, &readers);
    let docs = v.documents().unwrap();
    let ais = docs.iter().find(|d| d.doc_type.as_str() == "ais").unwrap();
    let tis = docs.iter().find(|d| d.doc_type.as_str() == "tis").unwrap();
    // "Financial Year: 2024-25" on the AIS; "Assessment Year: 2025-26" on the TIS, which
    // assesses the year before.
    for x in [ais, tis] {
        assert_eq!(
            x.period,
            Some((d(2024, 4, 1), d(2025, 3, 31))),
            "{}",
            x.doc_type.as_str()
        );
        assert_eq!(v.packs().year_label(&x.tax_year().unwrap()), "FY 2024-25");
    }
    let cat = v.packs().type_def(tis.doc_type).unwrap().category.clone();
    assert_eq!(cat, "taxes-paid");
    // The TIS figure adds up its savings interest.
    let figs = v.figures().unwrap();
    let f = figs.iter().find(|f| f.question == "tis-interest").unwrap();
    assert_eq!(f.total.to_string(), "2370.35");
    // With both there, neither is missing for the year.
    let missing = v.missing(d(2026, 12, 18)).unwrap();
    assert!(
        !missing
            .iter()
            .any(|m| m.expectation == "ais" || m.expectation == "tis")
    );
}

#[test]
fn a_year_is_named_only_as_a_pair_of_following_years() {
    let p = india();
    let j = pramanam_engine::taxyear::Jurisdiction::India;
    let fy = |s: &str| {
        p.year_named(j, s)
            .map(|(y, printed)| (p.year_label(&y), printed))
    };
    assert_eq!(
        fy("Financial Year: 2024-25"),
        Some(("FY 2024-25".into(), "Financial Year: 2024-25".into()))
    );
    assert_eq!(fy("A.Y. 2025-2026").unwrap().0, "FY 2024-25");
    assert_eq!(fy("Assessment Year (2025-26)").unwrap().0, "FY 2024-25");
    assert_eq!(
        fy("Assessment Year (AY) : 2025-26").unwrap().0,
        "FY 2024-25"
    );
    assert_eq!(fy("Financial Year | 2023-24").unwrap().0, "FY 2023-24");
    assert_eq!(fy("Gross pay 2024-25"), None, "no words naming a year");
    assert_eq!(fy("Financial Year 2024-27"), None, "not one year");
    assert_eq!(fy("Holiday pay 2024-25"), None, "\"ay\" inside a word");
}

/// A model that cannot read any page.
struct BrokenModel;

impl Engine for BrokenModel {
    fn info(&self) -> EngineInfo {
        EngineInfo {
            kind: EngineKind::Host,
            version: "broken host model".into(),
            model: ModelRef::Unpinned {
                reported_name: "too-small model".into(),
            },
            address: "nowhere".into(),
        }
    }
    fn supports(&self, job: JobKind) -> bool {
        job == JobKind::Extract
    }
    fn ocr(&self, _: &PageImage) -> Result<OcrOutput, EngineError> {
        Err(EngineError::Unsupported(JobKind::Ocr))
    }
    fn extract(&self, _: &str, _: ExtractInput<'_>, _: &Value) -> Result<Value, EngineError> {
        Err(EngineError::Other(
            "the page is too long for the model".into(),
        ))
    }
    fn ask(&self, _: &str, _: &[ContextChunk]) -> Result<String, EngineError> {
        Err(EngineError::Unsupported(JobKind::Ask))
    }
    fn embed(&self, _: &str) -> Result<Vec<f32>, EngineError> {
        Err(EngineError::Unsupported(JobKind::Embed))
    }
}

#[test]
fn failed_reads_are_offered_to_another_model_never_read_by_themselves() {
    let (_t, mut v) = vault_with(&["statement-open.pdf", "statement-may.pdf"]);
    let broken = Readers {
        ocr: None,
        extract: Some(Arc::new(BrokenModel)),
        checkpoint: None,
        stop_now: None,
        live: None,
    };
    let broken_name = broken.extract_name().unwrap();
    read_all_with(&mut v, &broken);
    // The same model does not try them again by itself.
    assert!(
        v.unread_files_for(false, Some(&broken_name))
            .unwrap()
            .is_empty()
    );
    // Another model does not either: they are offered, and read when the user asks.
    let good = model();
    let good_name = good.extract_name().unwrap();
    assert!(
        v.unread_files_for(false, Some(&good_name))
            .unwrap()
            .is_empty()
    );
    let offered = v.rereadable_files(false, Some(&good_name)).unwrap();
    assert_eq!(offered.len(), 2);
    assert!(
        v.rereadable_files(false, Some(&broken_name))
            .unwrap()
            .is_empty(),
        "the model that failed is not offered them again"
    );
    for h in &offered {
        v.read_file_with(h, &[], &good).unwrap();
    }
    assert!(
        v.unread_files_for(false, Some(&good_name))
            .unwrap()
            .is_empty()
    );
    // Read well by one model: switching back reads nothing by itself, but "re-read with this
    // model" lists them.
    assert!(
        v.unread_files_for(false, Some(&broken_name))
            .unwrap()
            .is_empty()
    );
    assert_eq!(v.read_by_other_models(&broken_name).unwrap().len(), 2);
    assert!(v.read_by_other_models(&good_name).unwrap().is_empty());
}

#[test]
fn removing_a_document_deletes_everything_made_from_it() {
    let (_t, mut v) = vault_with(&["statement-open.pdf", "form16-specimen.pdf"]);
    read_all(&mut v);
    assert_eq!(v.index_all(None, None).unwrap(), 2);
    let form16 = v
        .search("employer form 16", None, 5)
        .unwrap()
        .first()
        .map(|h| h.hash.parse::<pramanam_engine::hash::FileHash>().unwrap())
        .unwrap();
    v.remove(&form16, &mut |p, _| std::fs::remove_file(p))
        .unwrap();

    // Nothing of it is left to find: no chunk, no keyword match, no page text, no vector.
    assert!(
        v.search("Example Employer", None, 10)
            .unwrap()
            .iter()
            .all(|h| h.hash != form16.to_hex())
    );
    assert_eq!(v.leftovers(&form16).unwrap(), 0);
    // The other document is untouched and still searchable.
    assert!(!v.search("rent", None, 5).unwrap().is_empty());
    assert_eq!(v.documents().unwrap().len(), 1);
}

#[test]
fn documents_are_counted_as_a_person_would() {
    let tmp = tempfile::tempdir().unwrap();
    let mut v = Vault::create(&tmp.path().join("v")).unwrap();
    // A locked statement and its unlocked copy count once; a duplicate does not count.
    let pw = vec![Candidate {
        password: "ASHA3101".into(),
        source: PasswordSource::Typed,
    }];
    v.ingest(
        &[
            sample("statement-locked.pdf"),
            sample("statement-open.pdf"),
            sample("statement-open.pdf"),
        ],
        &pw,
        Limits::default(),
    )
    .unwrap();
    assert_eq!(v.files().unwrap().len(), 3);
    assert_eq!(v.document_count().unwrap(), 2);

    // A ZIP counts as the documents inside it.
    let zip_path = tmp.path().join("two.zip");
    let mut z = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
    for name in ["form16-specimen.pdf", "statement-may.pdf"] {
        z.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut z, &std::fs::read(sample(name)).unwrap()).unwrap();
    }
    z.finish().unwrap();
    let before: std::collections::HashSet<_> = v.files().unwrap().iter().map(|f| f.hash).collect();
    v.ingest(&[zip_path.clone()], &pw, Limits::default())
        .unwrap();
    assert_eq!(v.document_count().unwrap(), 4);

    // Taking an add back leaves the vault as it was; adding it again works.
    assert_eq!(
        v.take_back(&before).unwrap(),
        3,
        "the ZIP and the two documents in it"
    );
    assert_eq!(v.document_count().unwrap(), 2);
    assert_eq!(v.files().unwrap().len(), 3);
    v.ingest(&[zip_path], &pw, Limits::default()).unwrap();
    assert_eq!(v.document_count().unwrap(), 4);
}

#[test]
fn a_stopped_read_stores_nothing_and_leaves_the_document_as_it_was() {
    let (_t, mut v) = vault_with(&["statement-open.pdf"]);
    read_all(&mut v);
    let h = v.documents().unwrap()[0].hash;
    let before = v.document(&h).unwrap().unwrap().engine;
    let mut stop = model();
    stop.checkpoint = Some(Arc::new(|| true));
    let job = v.read_job(&h, &[]).unwrap();
    let out = job.run(&stop, &mut |_, _| {});
    assert!(
        out.stopped(),
        "the checkpoint stops it before the first page"
    );
    // Nothing was read, so nothing is stored: the document is unchanged.
    assert_eq!(v.document(&h).unwrap().unwrap().engine, before);
    // A checkpoint that says go on reads as usual.
    let mut go = model();
    go.checkpoint = Some(Arc::new(|| false));
    let out = v.read_job(&h, &[]).unwrap().run(&go, &mut |_, _| {});
    assert!(!out.stopped());
}

fn packs_named(ids: &[&str]) -> Arc<Packs> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../packs");
    let (p, problems) = Packs::load_selected(&[root], &|id| ids.contains(&id));
    assert!(problems.is_empty(), "{problems:?}");
    Arc::new(p)
}

/// Reads one specimen with a model that says only its type (and `period`, when given).
fn read_specimen(
    packs: &Arc<Packs>,
    file: &Path,
    id: &str,
    period: Option<(&str, &str)>,
) -> (tempfile::TempDir, Vault) {
    let tmp = tempfile::tempdir().unwrap();
    let mut v = Vault::create(&tmp.path().join("v")).unwrap();
    v.use_packs(packs.clone());
    v.ingest(&[file.to_owned()], &Vec::new(), Limits::default())
        .unwrap();
    let answer = json!({"document_type": id, "values": {}, "transactions": [],
        "institution": "Specimen Issuer",
        "period_from": period.map(|p| p.0), "period_to": period.map(|p| p.1)});
    let readers = Readers {
        ocr: None,
        extract: Some(Arc::new(FakeModel(vec![("SPECIMEN", answer)]))),
        checkpoint: None,
        stop_now: None,
        live: None,
    };
    read_all_with(&mut v, &readers);
    (tmp, v)
}

#[test]
fn every_us_and_canadian_type_has_a_specimen_filed_in_its_country_and_year() {
    let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../samples");
    let all = packs_named(&["finance-india", "finance-usa", "finance-canada"]);
    for (pack, dir, country) in [
        ("finance-usa", "us", Jurisdiction::UnitedStates),
        ("finance-canada", "ca", Jurisdiction::Canada),
    ] {
        let one = packs_named(&[pack]);
        for t in &one.all()[0].types {
            let file = samples.join(dir).join(format!("{}.pdf", t.id));
            assert!(file.is_file(), "{pack}: no specimen for {}", t.id);
            let (_tmp, v) = read_specimen(&one, &file, &t.id, None);
            let doc = v.documents().unwrap().remove(0);
            assert_eq!(doc.doc_type.as_str(), t.id);
            if !t.titles.is_empty() && !t.any_country {
                // Even when the model calls it something else.
                let (_tmp, v) = read_specimen(&all, &file, "brokerage-statement", None);
                let doc = v.documents().unwrap().remove(0);
                assert_eq!(doc.doc_type.as_str(), t.id, "its title settles it");
                assert_eq!(doc.jurisdiction, Some(country), "{pack} {}", t.id);
            }
            if t.year_by_name {
                let year = doc.tax_year().map(|y| one.year_label(&y));
                assert_eq!(year.as_deref(), Some("TY 2024"), "{pack} {}", t.id);
            }
            // Statements are types every country has: with all packs on, the page says whose.
            if ["bank-statement", "brokerage-statement"].contains(&t.id.as_str()) {
                let (_tmp, v) = read_specimen(&all, &file, &t.id, None);
                let doc = v.documents().unwrap().remove(0);
                assert_eq!(doc.jurisdiction, Some(country), "{pack} {}", t.id);
            }
        }
    }
}

#[test]
fn a_pack_expects_only_its_own_countrys_documents() {
    let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../samples");
    let all = packs_named(&["finance-india", "finance-usa", "finance-canada"]);
    let today = d(2026, 12, 18);

    // A US statement: US gaps only. No Form 26AS, no Notice of Assessment.
    let stub = samples.join("us/bank-statement.pdf");
    let days = Some(("03/01/2024", "03/31/2024"));
    let (_tmp, v) = read_specimen(&all, &stub, "bank-statement", days);
    let missing = v.missing(today).unwrap();
    for e in ["statements", "bank-1099-int", "form-1040"] {
        assert!(missing.iter().any(|m| m.expectation == e), "{e}");
    }
    assert!(
        missing.iter().all(|m| m.pack == "finance-usa"),
        "{missing:?}"
    );
    assert!(
        !missing.iter().any(|m| m.expectation == "w2"),
        "a bank is not an employer"
    );

    // An Indian AIS: no Form 1040.
    let (_tmp, v) = read_specimen(&all, &sample("ais-specimen.pdf"), "ais", None);
    let missing = v.missing(today).unwrap();
    assert!(!missing.is_empty());
    assert!(
        missing.iter().all(|m| m.pack == "finance-india"),
        "{missing:?}"
    );
}

/// One vault, one year, statements from three countries, every pack on: each is read as its own
/// country's, and stored in one form, so nothing after that needs to know the country.
#[test]
fn statements_of_three_countries_live_in_one_vault() {
    let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../samples");
    let all = packs_named(&["finance-india", "finance-usa", "finance-canada"]);
    let tmp = tempfile::tempdir().unwrap();
    let mut v = Vault::create(&tmp.path().join("v")).unwrap();
    v.use_packs(all.clone());
    v.ingest(
        &[
            sample("statement-open.pdf"),
            samples.join("us/bank-statement.pdf"),
            samples.join("ca/bank-statement.pdf"),
        ],
        &Vec::new(),
        Limits::default(),
    )
    .unwrap();
    let answer = |country: &str, issuer: &str, days: [&str; 3], row: &str, amount: &str| {
        json!({"country": country, "document_type": "bank-statement", "institution": issuer,
            "account_number": "XXXX1234", "period_from": days[0], "period_to": days[1],
            "currency": null, "values": {"closing_balance": amount},
            "transactions": [{"date": days[2], "description": row, "amount": amount,
                              "direction": "in", "balance": null}]})
    };
    let readers = Readers {
        ocr: None,
        extract: Some(Arc::new(FakeModel(vec![
            (
                "Coral Bank",
                answer(
                    "US",
                    "Coral Bank",
                    ["03/01/2024", "03/31/2024", "03/04"],
                    "Interest payment",
                    "2,390.00",
                ),
            ),
            (
                "Bank of Lakeview",
                answer(
                    "CA",
                    "Bank of Lakeview",
                    ["2024-03-01", "2024-03-31", "2024-03-04"],
                    "Interest",
                    "2 174,00 $",
                ),
            ),
            (
                "01-Apr-2024",
                answer(
                    "IN",
                    "Aranya Co-operative Bank",
                    ["01/04/2024", "30/04/2024", "03/04/2024"],
                    "Interest credit",
                    "1,23,456.00",
                ),
            ),
        ]))),
        checkpoint: None,
        stop_now: None,
        live: None,
    };
    read_all_with(&mut v, &readers);
    let docs = v.documents().unwrap();
    assert_eq!(docs.len(), 3);
    for (j, pack, currency, year, day, amount) in [
        (
            Jurisdiction::India,
            "finance-india",
            "INR",
            "FY 2024-25",
            d(2024, 4, 3),
            "123456.00",
        ),
        (
            Jurisdiction::UnitedStates,
            "finance-usa",
            "USD",
            "TY 2024",
            d(2024, 3, 4),
            "2390.00",
        ),
        (
            Jurisdiction::Canada,
            "finance-canada",
            "CAD",
            "TY 2024",
            d(2024, 3, 4),
            "2174.00",
        ),
    ] {
        let doc = docs.iter().find(|x| x.jurisdiction == Some(j)).unwrap();
        assert!(doc.pack.as_deref().unwrap().starts_with(pack), "{doc:?}");
        assert_eq!(doc.currency.as_deref(), Some(currency), "{pack}");
        assert_eq!(all.year_label(&doc.tax_year().unwrap()), year);
        let rows = v.transactions(&doc.hash).unwrap();
        assert_eq!(rows.len(), 1, "{pack}");
        assert_eq!(rows[0].date, day, "{pack}");
        assert_eq!(rows[0].credit.as_deref(), Some(amount), "{pack}");
    }
    // Money per account keeps its own currency; no total mixes two.
    let money = v.money_by_month().unwrap();
    assert_eq!(money.len(), 3);
    for f in v.figures().unwrap() {
        for i in &f.items {
            let doc = docs.iter().find(|x| x.hash.to_hex() == i.hash).unwrap();
            assert_eq!(doc.currency, f.currency, "{}", f.question);
        }
    }

    // Saying it is from another country gives it to that country's pack, so it is read again.
    let ca = docs
        .iter()
        .find(|x| x.jurisdiction == Some(Jurisdiction::Canada))
        .unwrap();
    let fix = Correction {
        jurisdiction: Some(Jurisdiction::UnitedStates),
        ..Correction::default()
    };
    v.confirm(&ca.hash, &fix, &[]).unwrap();
    assert!(
        v.unread_files_for(false, Some("fake model"))
            .unwrap()
            .contains(&ca.hash)
    );
    read_all_with(&mut v, &readers);
    let doc = v.document(&ca.hash).unwrap().unwrap();
    assert_eq!(doc.jurisdiction, Some(Jurisdiction::UnitedStates));
    assert!(doc.pack.unwrap().starts_with("finance-usa"));
}

#[test]
fn switching_on_a_countrys_pack_offers_its_documents_read_by_another() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../samples/us/bank-statement.pdf");
    let days = Some(("03/01/2024", "03/31/2024"));
    // Only the India pack is on, and the statement is still American.
    let india_only = packs_named(&["finance-india"]);
    let (_tmp, mut v) = read_specimen(&india_only, &file, "bank-statement", days);
    let doc = v.documents().unwrap().remove(0);
    assert_eq!(doc.jurisdiction, Some(Jurisdiction::UnitedStates));
    assert_eq!(doc.tax_year(), None, "no US calendar without the US pack");
    v.use_packs(packs_named(&["finance-india", "finance-usa"]));
    let offered = |v: &Vault, id: &str| v.read_by_packs(id, &[]).unwrap();
    assert_eq!(offered(&v, "finance-usa"), [doc.hash]);
    assert!(offered(&v, "finance-india").is_empty());
}

#[test]
fn a_statement_of_no_known_country_is_not_given_one() {
    let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../samples");
    let all = packs_named(&["finance-india", "finance-usa", "finance-canada"]);
    let tmp = tempfile::tempdir().unwrap();
    let mut v = Vault::create(&tmp.path().join("v")).unwrap();
    v.use_packs(all);
    v.ingest(
        &[samples.join("us/bank-statement.pdf")],
        &Vec::new(),
        Limits::default(),
    )
    .unwrap();
    let answer = json!({"country": "other", "document_type": "bank-statement",
        "institution": "Coral Bank", "period_from": "2024-03-01", "period_to": "2024-03-31",
        "values": {}, "transactions": []});
    let readers = Readers {
        ocr: None,
        extract: Some(Arc::new(FakeModel(vec![("Coral Bank", answer)]))),
        checkpoint: None,
        stop_now: None,
        live: None,
    };
    read_all_with(&mut v, &readers);
    let doc = v.documents().unwrap().remove(0);
    assert_eq!(doc.jurisdiction, None);
    assert_eq!(doc.tax_year(), None);
    assert!(
        doc.concerns.iter().any(|c| c.contains("country")),
        "{doc:?}"
    );
}

/// Fails the test if it is asked to recognise a document.
struct NoRecognise(FakeModel);

impl Engine for NoRecognise {
    fn info(&self) -> EngineInfo {
        self.0.info()
    }
    fn supports(&self, job: JobKind) -> bool {
        self.0.supports(job)
    }
    fn ocr(&self, i: &PageImage) -> Result<OcrOutput, EngineError> {
        self.0.ocr(i)
    }
    fn extract(&self, i: &str, x: ExtractInput<'_>, s: &Value) -> Result<Value, EngineError> {
        assert!(
            s["properties"]["values"].is_object(),
            "asked what it is, though the page says so"
        );
        self.0.extract(i, x, s)
    }
    fn ask(&self, q: &str, c: &[ContextChunk]) -> Result<String, EngineError> {
        self.0.ask(q, c)
    }
    fn embed(&self, t: &str) -> Result<Vec<f32>, EngineError> {
        self.0.embed(t)
    }
}

fn read_sample(
    packs: Packs,
    model: Arc<dyn Engine + Send + Sync>,
    file: &str,
) -> (tempfile::TempDir, Vault) {
    let tmp = tempfile::tempdir().unwrap();
    let mut v = Vault::create(&tmp.path().join("v")).unwrap();
    v.use_packs(Arc::new(packs));
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../samples")
        .join(file);
    v.ingest(&[file], &Vec::new(), Limits::default()).unwrap();
    let readers = Readers {
        ocr: None,
        extract: Some(model),
        checkpoint: None,
        stop_now: None,
        live: None,
    };
    read_all_with(&mut v, &readers);
    (tmp, v)
}

#[test]
fn a_listed_institution_saves_the_recognise_call() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../packs");
    let mut packs = Packs::default();
    packs.add(Pack::from_dir(&root.join("finance-india")).unwrap());
    let mut us = Pack::from_dir(&root.join("finance-usa")).unwrap();
    // The samples' banks are invented: list one.
    us.institutions.push("Coral Bank".into());
    packs.add(us);
    let answer = json!({"document_type": "bank-statement", "institution": "Coral Bank",
        "period_from": "03/01/2024", "period_to": "03/31/2024", "values": {}, "transactions": []});
    let model = Arc::new(NoRecognise(FakeModel(vec![("Coral Bank", answer)])));
    let (_tmp, v) = read_sample(packs, model, "us/bank-statement.pdf");
    let doc = v.documents().unwrap().remove(0);
    assert_eq!(doc.doc_type, DocumentType::BankStatement);
    assert_eq!(doc.jurisdiction, Some(Jurisdiction::UnitedStates));
    assert!(doc.pack.unwrap().starts_with("finance-usa"));
}

#[test]
fn an_institution_named_only_in_its_logo_corrects_the_country() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../packs");
    let (packs, _) = Packs::load(&[root]);
    // The model guesses the USA, then reads a Canadian bank's name off the logo.
    let answer = json!({"country": "US", "document_type": "bank-statement",
        "institution": "Royal Bank of Canada", "period_from": "2024-03-01",
        "period_to": "2024-03-31", "values": {}, "transactions": []});
    let model = Arc::new(FakeModel(vec![("Coral Bank", answer)]));
    let (_tmp, v) = read_sample(packs, model, "us/bank-statement.pdf");
    let doc = v.documents().unwrap().remove(0);
    assert_eq!(doc.jurisdiction, Some(Jurisdiction::Canada));
    assert!(doc.pack.unwrap().starts_with("finance-canada"));
}
