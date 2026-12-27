//! Print a PDF's text as Pramanam lays it out: `cargo run -p pramanam-engine --example pagetext -- file.pdf`
fn main() {
    let path = std::env::args().nth(1).expect("usage: pagetext <file.pdf>");
    let bytes = std::fs::read(path).expect("read");
    let pdf = pramanam_engine::pdf::Pdf::get().expect("pdfium");
    for p in pdf.text_pages(&bytes).expect("text") {
        println!("--- page {} ({}x{})", p.page, p.width, p.height);
        for l in &p.lines {
            let cells: Vec<String> = l
                .cells
                .iter()
                .map(|c| format!("[{:.0}-{:.0} {}]", c.x0, c.x1, c.text))
                .collect();
            println!("{:6.1} {}", l.top, cells.join(" "));
        }
    }
}
