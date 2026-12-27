//! Show what Pramanam reads from a PDF: `cargo run -p pramanam-engine --example readdoc -- file.pdf`
fn main() {
    let pdf = pramanam_engine::pdf::Pdf::get().expect("pdfium");
    for path in std::env::args().skip(1) {
        let bytes = std::fs::read(&path).expect("read");
        let pages = pdf.text_pages(&bytes).expect("text");
        let r = pramanam_engine::read::read(&pages, &Default::default());
        println!("== {path}");
        println!(
            "{:?} {:?} jur={:?} cur={:?} inst={:?} acct={:?} kind={:?} period={:?}",
            r.doc_type,
            r.confidence,
            r.jurisdiction,
            r.currency.as_ref().map(|c| c.to_string()),
            r.institution.as_ref().map(|f| &f.value),
            r.account_last4.as_ref().map(|f| &f.value),
            r.account_kind,
            r.period.as_ref().map(|f| f.value)
        );
        println!("reasons {:?}\nconcerns {:?}", r.reasons, r.concerns);
        for f in &r.facts {
            println!(
                "  fact {} = {} (p{} l{})",
                f.field, f.printed, f.at.page, f.at.line
            );
        }
        for t in &r.transactions {
            println!(
                "  txn {} {:?} dr={:?} cr={:?} bal={:?}",
                t.date,
                t.description,
                t.debit.as_ref().map(|x| x.value),
                t.credit.as_ref().map(|x| x.value),
                t.balance.as_ref().map(|x| x.value)
            );
        }
        for c in &r.checks {
            println!("  check {} {} — {}", c.name, c.ok, c.detail);
        }
    }
}
