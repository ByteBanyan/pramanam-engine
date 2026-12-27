//! `pramanam` — the Pramanam engine from the terminal.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use pramanam_engine::ingest::{Limits, Report};
use pramanam_engine::library::Readers;
use pramanam_engine::llama::Bundled;
use pramanam_engine::models::{EMBEDDER, ModelSpec, ModelState, Models, READER};
use pramanam_engine::platform;
use pramanam_engine::secrets::KeychainSecrets;
use pramanam_engine::sniff::FileKind;
use pramanam_engine::vault::{DerivationKind, FileEntry, Vault};
use pramanam_engine::vision::VisionOcr;

#[derive(Parser)]
#[command(
    name = "pramanam",
    version,
    about = "Your documents, understood: read, name, file and question them on your own computer"
)]
struct Cli {
    /// Vault folder. Any folder you choose; everything Pramanam keeps lives inside it.
    #[arg(long, global = true, env = "PRAMANAM_VAULT")]
    vault: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Add files or folders. Archives are unpacked; a locked PDF is opened automatically only when
    /// its institution is recognised and you saved a password for it.
    Add {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// List files in the vault.
    Ls,
    /// Open a locked file by typing its password (asked for, not echoed).
    Unlock {
        /// File id as shown by `ls` (a unique prefix is enough).
        id: String,
        /// Save the password for this institution (OS keychain) and use it on its other files.
        #[arg(long)]
        remember_for: Option<String>,
    },
    /// Try saved passwords again on locked files whose institution is recognised.
    Retry,
    /// Passwords saved per institution (stored in the OS keychain).
    #[command(subcommand)]
    Passwords(PasswordsCmd),
    /// Reading engines: OCR on this machine and the bundled model. `--fetch` downloads the
    /// pinned model (about 3 GB) and checks it.
    Engines {
        #[arg(long)]
        fetch: bool,
    },
    /// Read files not read yet (or read by older rules), with OCR and the model when present.
    Read,
    /// List the documents read, by the name each one gets.
    Docs,
    /// Show what was read from one document, and the page each value is on.
    Show {
        /// Document id as shown by `docs` (a unique prefix is enough).
        id: String,
    },
    /// What the packs expect and the vault does not have, year by year.
    Missing,
    /// Totals the packs ask for, added up in code from the values read.
    Totals,
    /// Update the search index (with the search model when it is downloaded).
    Index,
    /// Ask a question about your documents; the answer cites them.
    Ask { question: String },
    /// Make a layout twin of a PDF to contribute: the same layout with made-up values. You check
    /// it beside the original first. Nothing is sent.
    Contribute {
        file: PathBuf,
        /// What it is, when the tool can't tell: a type id from packs, such as brokerage-statement.
        #[arg(long = "type")]
        doc_type: Option<String>,
        /// Folder to save the twin in.
        #[arg(long, default_value = ".")]
        out: PathBuf,
    },
    /// Check layout twins others offer: that every word in them is a known form phrase or one
    /// this program makes up.
    CheckTwin {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Packs (domain knowledge): list the installed ones, or check a folder of them.
    Packs {
        #[command(subcommand)]
        cmd: Option<PacksCmd>,
    },
}

#[derive(Subcommand)]
enum PacksCmd {
    /// Check a folder of packs (a domain, its implementations and add-ons): every file parses
    /// and every reference resolves. For pack authors.
    Check { root: PathBuf },
}

#[derive(Subcommand)]
enum PasswordsCmd {
    /// List institutions with a saved password (passwords are not shown).
    Ls,
    /// Forget the password saved for an institution.
    Forget { institution: String },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    // Opened only by the commands that need it: a Linux computer may have no password store.
    let keychain = || KeychainSecrets::new(&KeychainSecrets::default_account());

    // Saved passwords live in the keychain, not in a vault.
    if let Command::Passwords(cmd) = cli.command {
        let keychain = keychain()?;
        let mut s = keychain.load()?;
        match cmd {
            PasswordsCmd::Ls => s.institutions().iter().for_each(|i| println!("{i}")),
            PasswordsCmd::Forget { institution } => {
                s.forget(&institution);
                keychain.save(&s)?;
            }
        }
        return Ok(());
    }

    if let Command::Engines { fetch } = cli.command {
        return engines(fetch);
    }
    if let Command::Packs { cmd } = cli.command {
        return packs_cmd(cmd);
    }

    if let Command::Contribute {
        file,
        doc_type,
        out,
    } = cli.command
    {
        return contribute(&file, doc_type.as_deref(), &out);
    }
    if let Command::CheckTwin { files } = cli.command {
        return check_twins(&files);
    }

    let Some(dir) = cli.vault else {
        bail!("choose a vault folder with --vault <folder> or PRAMANAM_VAULT");
    };

    match cli.command {
        Command::Add { paths } => {
            let mut vault = open_or_create(&dir)?;
            let secrets = saved_passwords();
            let report = vault.ingest(&paths, &secrets, Limits::default())?;
            print_report(&vault, &report)?;
        }
        Command::Ls => {
            let vault = open_existing(&dir)?;
            for f in vault.files()? {
                println!(
                    "{}  {:>10}  {}  {:<5}  {}{}",
                    &f.hash.to_hex()[..12],
                    f.size,
                    f.added_at.format("%Y-%m-%d"),
                    f.kind.as_str(),
                    f.names.join(" | "),
                    tags(&f)
                );
            }
        }
        Command::Unlock { id, remember_for } => {
            let mut vault = open_existing(&dir)?;
            let hash = vault
                .resolve_prefix(&id)?
                .with_context(|| format!("no single file matches {id:?}"))?;
            let password = rpassword::prompt_password("Password: ")?;
            if vault.unlock_with_password(&hash, &password)? {
                println!("unlocked");
                if let Some(inst) = remember_for {
                    let keychain = keychain()?;
                    let mut secrets = keychain.load()?;
                    secrets.save_for(&inst, &password);
                    keychain.save(&secrets)?;
                    let r = vault.retry_locked(&secrets)?;
                    println!("password saved for {inst}");
                    print_report(&vault, &r)?;
                }
            } else {
                bail!("that password does not open this file");
            }
        }
        Command::Retry => {
            let mut vault = open_existing(&dir)?;
            let secrets = keychain()?.load()?;
            let report = vault.retry_locked(&secrets)?;
            print_report(&vault, &report)?;
        }
        Command::Read => {
            let mut vault = open_existing(&dir)?;
            let saved = saved_passwords().institutions();
            let readers = readers();
            for r in vault.read_unread(&saved, &readers, &mut |_, _, _| {})? {
                println!(
                    "{}  {:<10} {:<20} {}",
                    &r.hash.to_hex()[..12],
                    r.status.as_str(),
                    r.doc_type.as_str(),
                    r.institution.as_deref().unwrap_or("-")
                );
            }
        }
        Command::Docs => {
            let vault = open_existing(&dir)?;
            for d in vault.documents()? {
                println!(
                    "{}  {}",
                    &d.hash.to_hex()[..12],
                    vault.document_file_name(&d.hash)?
                );
            }
        }
        Command::Show { id } => show(&open_existing(&dir)?, &id)?,
        Command::Missing => {
            let missing = open_existing(&dir)?.missing(chrono::Local::now().date_naive())?;
            if missing.is_empty() {
                println!("nothing the installed packs expect is missing");
            }
            for m in missing {
                let subject = m.subject.map(|s| format!(" · {s}")).unwrap_or_default();
                println!("{}  {}{subject}: {}", m.year, m.title, m.detail);
            }
        }
        Command::Totals => {
            for f in open_existing(&dir)?.figures()? {
                println!(
                    "{}  {}: {} {} ({} value(s))",
                    f.year,
                    f.title,
                    f.currency.unwrap_or_default(),
                    f.total,
                    f.items.len()
                );
            }
        }
        Command::Index => {
            let mut vault = open_existing(&dir)?;
            let e = embedder();
            let n = vault.index_all(
                e.as_ref()
                    .map(|b| b as &(dyn pramanam_engine::engine::Engine + Send + Sync)),
                e.as_ref().map(|_| EMBEDDER.id),
            )?;
            println!(
                "indexed {n} document(s){}",
                if e.is_some() {
                    ""
                } else {
                    " (text only: no search model)"
                }
            );
        }
        Command::Ask { question } => {
            let mut vault = open_existing(&dir)?;
            let e = embedder();
            vault.index_all(
                e.as_ref()
                    .map(|b| b as &(dyn pramanam_engine::engine::Engine + Send + Sync)),
                e.as_ref().map(|_| EMBEDDER.id),
            )?;
            let qv = match &e {
                Some(b) => Some(pramanam_engine::engine::Engine::embed(
                    b,
                    &pramanam_engine::index::query_text(&question),
                )?),
                None => None,
            };
            drop(e);
            let hits = vault.search(&question, qv.as_deref(), 8)?;
            let computed = vault.computed_for(&question)?;
            let llm = models()
                .ok()
                .and_then(|m| Bundled::new(&m, READER))
                .context("the reading model is not downloaded (pramanam engines --fetch)")?;
            let name_of = |h: &str| {
                h.parse()
                    .ok()
                    .and_then(|h| vault.document_file_name(&h).ok())
                    .unwrap_or_else(|| h[..12].to_owned())
            };
            let a = pramanam_engine::ask::answer(&llm, &question, &hits, &computed, &name_of)?;
            println!("{}\n", a.text);
            for s in &a.sources {
                let page = if s.page > 0 {
                    format!(", page {}", s.page)
                } else {
                    String::new()
                };
                println!("[{}] {}{page}", s.n, s.name);
            }
        }
        Command::Passwords(_)
        | Command::Engines { .. }
        | Command::Packs { .. }
        | Command::Contribute { .. }
        | Command::CheckTwin { .. } => {
            unreachable!("handled above")
        }
    }
    Ok(())
}

fn show(vault: &Vault, id: &str) -> Result<()> {
    let hash = vault
        .resolve_prefix(id)?
        .with_context(|| format!("no single file matches {id:?}"))?;
    let doc = vault
        .document(&hash)?
        .context("not read yet (run `pramanam read`)")?;
    println!("{}", vault.document_file_name(&hash)?);
    println!("type    {}", doc.doc_type.as_str());
    if let Some(p) = &doc.pack {
        println!("pack    {p}");
    }
    for f in vault.facts(&hash)? {
        println!(
            "{:<28} {}{}",
            f.label,
            f.printed,
            f.page.map(|p| format!("  (page {p})")).unwrap_or_default()
        );
    }
    for t in vault.meta(&hash)?.map(|m| m.tables).unwrap_or_default() {
        println!(
            "\n{}  (page {})\n{}",
            t.title.as_deref().unwrap_or("Table"),
            t.page,
            t.columns.join(" | ")
        );
        for r in &t.rows {
            println!("{}", r.join(" | "));
        }
    }
    Ok(())
}

/// Make a twin, show it beside the original, and save it only when the user says so.
fn contribute(file: &Path, doc_type: Option<&str>, out: &Path) -> Result<()> {
    use pramanam_engine::{pdf::Pdf, twin};
    use std::io::Write;

    let bytes = std::fs::read(file).with_context(|| format!("cannot read {}", file.display()))?;
    let pdf = Pdf::get()?;
    if pdf.lock_state(&bytes)? == pramanam_engine::pdf::LockState::Locked {
        bail!("this PDF is locked; save a copy without its password first");
    }
    let pages = pdf.text_pages(&bytes)?;
    let packs = packs();
    let mut known = pramanam_engine::read::Knowledge::default();
    if let Some(id) = doc_type {
        let Some(t) = packs.all().iter().find_map(|p| p.type_def(id)) else {
            let mut ids: Vec<&str> = packs
                .all()
                .iter()
                .flat_map(|p| p.types.iter().map(|t| t.id.as_str()))
                .collect();
            ids.sort_unstable();
            ids.dedup();
            bail!("no type {id:?}; the packs know: {}", ids.join(", "));
        };
        known.doc_type = Some(pramanam_engine::model::DocumentType::from_id(&t.id));
    }
    let t = twin::make(&pages, &packs, &known)?;
    let images = (0..t.pages.len())
        .map(|i| pdf.render_png(&bytes, i as u32, 1000))
        .collect::<Result<Vec<_>, _>>()?;

    // The preview holds the original: a private folder, gone when this function ends.
    const PREVIEW: &str = "pramanam-twin-";
    // One left by a run that was interrupted.
    for e in std::fs::read_dir(std::env::temp_dir())?.flatten() {
        if e.file_name().to_string_lossy().starts_with(PREVIEW) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
    let private = tempfile::Builder::new().prefix(PREVIEW).tempdir()?;
    #[cfg(unix)]
    std::fs::set_permissions(
        private.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )?;
    let page = private.path().join("check-the-twin.html");
    std::fs::write(&page, twin::preview(&t, &images))?;
    println!("Opening the twin beside your document: {}", page.display());
    if !platform::open(&page) {
        println!("It did not open by itself: open that file in your browser.");
    }
    println!("Black words were kept from your document. Green ones are made up.");
    print!("Is everything real gone? Type yes to save the twin: ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if !answer.trim().eq_ignore_ascii_case("yes") {
        println!("Nothing was saved.");
        return Ok(());
    }

    std::fs::create_dir_all(out)?;
    let mut f = tempfile::Builder::new()
        .prefix(&format!("{}-", t.document_type))
        .suffix(".json")
        .rand_bytes(8)
        .tempfile_in(out)?;
    // One line a file, which is how Hugging Face shows a file as one row.
    serde_json::to_writer(&mut f, &t)?;
    writeln!(f)?;
    let (_, saved) = f.keep()?;
    println!("Saved {}. Nothing was sent.", saved.display());

    println!();
    println!("To share it, upload it to {DATASET}");
    println!("You need a free Hugging Face account. What you upload is public straight away.");
    print!("Open the upload page and show the file now? Type yes: ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if answer.trim().eq_ignore_ascii_case("yes") {
        let upload = format!("{DATASET}/upload/main/layouts");
        platform::reveal(&saved);
        if !platform::open(&upload) {
            println!("Open {upload} in your browser.");
        }
        println!("Drag the file onto the page, choose to open a pull request, and submit.");
    }
    Ok(())
}

/// Where layout twins are collected.
const DATASET: &str = "https://huggingface.co/datasets/bytebanyan/pramanam-layouts";

fn check_twins(files: &[PathBuf]) -> Result<()> {
    let packs = packs();
    let mut bad = 0;
    for f in files {
        let json =
            std::fs::read_to_string(f).with_context(|| format!("cannot read {}", f.display()))?;
        let problems = pramanam_engine::twin::check(&json, &packs);
        println!(
            "{}  {}",
            if problems.is_empty() { "ok " } else { "BAD" },
            f.display()
        );
        for p in &problems {
            println!("     {p}");
        }
        bad += usize::from(!problems.is_empty());
    }
    if bad > 0 {
        bail!("{bad} of {} file(s) should not be accepted", files.len());
    }
    Ok(())
}

fn tags(f: &FileEntry) -> String {
    let mut t = Vec::new();
    if f.kind == FileKind::Zip && f.extracted > 0 {
        t.push(format!("{} extracted", f.extracted));
    }
    if f.needs_password() {
        t.push("locked".into());
    } else if f.locked {
        t.push("locked original".into());
    }
    for d in &f.derived_from {
        let from = &d.parent.to_hex()[..12];
        t.push(match d.kind {
            DerivationKind::Unzipped => format!("from {from}"),
            DerivationKind::Unlocked => format!("unlocked from {from} ({})", d.detail),
        });
    }
    if let Some(n) = &f.note {
        if !f.locked {
            t.push(n.clone());
        }
    }
    if t.is_empty() {
        String::new()
    } else {
        format!("  [{}]", t.join("; "))
    }
}

fn print_report(vault: &Vault, r: &Report) -> Result<()> {
    println!(
        "{} new, {} already in vault, {} extracted from archives, {} unlocked",
        r.added, r.duplicates, r.extracted, r.unlocked
    );
    for p in &r.problems {
        println!("  ! {p}");
    }
    if !r.needs_password.is_empty() {
        println!("{} file(s) need a password:", r.needs_password.len());
        for h in &r.needs_password {
            let name = vault
                .file(h)?
                .and_then(|f| f.names.first().cloned())
                .unwrap_or_default();
            println!("  {}  {name}", &h.to_hex()[..12]);
        }
        println!("Run `pramanam unlock <id> --remember-for <institution>`.");
    }
    Ok(())
}

fn open_existing(dir: &Path) -> Result<Vault> {
    if !Vault::exists(dir) {
        bail!("no vault at {} (add a file to create one)", dir.display());
    }
    let mut v = Vault::open(dir)?;
    v.use_packs(packs());
    Ok(v)
}

fn packs_cmd(cmd: Option<PacksCmd>) -> Result<()> {
    match cmd {
        None => {
            let (packs, problems) = pramanam_engine::pack::load_installed();
            for p in &packs.packs {
                println!(
                    "{}  {}  {}  ({} types, {} expectations, {} figures, {} law notes){}",
                    p.manifest.id,
                    p.manifest.version,
                    p.manifest.name,
                    p.types.len(),
                    p.expect.len(),
                    p.figures.len(),
                    p.law.len(),
                    p.addons
                        .iter()
                        .map(|a| format!(
                            "\n  + {} {} {}",
                            a.manifest.id, a.manifest.version, a.manifest.name
                        ))
                        .collect::<String>()
                );
            }
            if packs.is_empty() {
                println!("no packs installed: documents are described, not typed");
            }
            for p in problems {
                eprintln!("not loaded: {p}");
            }
        }
        Some(PacksCmd::Check { root }) => {
            let (packs, problems) = pramanam_engine::pack::Packs::load(&[root.clone()]);
            for p in &packs.packs {
                println!(
                    "ok  {} {}: {} categories, {} types, {} expectations, {} figures, {} law notes{}",
                    p.manifest.id,
                    p.manifest.version,
                    p.categories.len(),
                    p.types.len(),
                    p.expect.len(),
                    p.figures.len(),
                    p.law.len(),
                    p.addons
                        .iter()
                        .map(|a| format!(" (with {})", a.manifest.id))
                        .collect::<String>()
                );
            }
            for p in &problems {
                eprintln!("problem: {p}");
            }
            if !problems.is_empty() {
                bail!("{} problem(s) in {}", problems.len(), root.display());
            }
            if packs.is_empty() {
                bail!("no implementation packs in {}", root.display());
            }
        }
    }
    Ok(())
}

/// Saved passwords, or none where there is no password store: files can still be added and read.
fn saved_passwords() -> pramanam_engine::secrets::Secrets {
    KeychainSecrets::new(&KeychainSecrets::default_account())
        .and_then(|k| k.load())
        .unwrap_or_else(|e| {
            eprintln!("saved passwords can't be read, so locked files stay locked: {e}");
            Default::default()
        })
}

/// Installed packs (problems go to stderr).
fn packs() -> std::sync::Arc<pramanam_engine::pack::Packs> {
    let (packs, problems) = pramanam_engine::pack::load_installed();
    for p in problems {
        eprintln!("pack not loaded: {p}");
    }
    std::sync::Arc::new(packs)
}

fn open_or_create(dir: &Path) -> Result<Vault> {
    let existed = Vault::exists(dir);
    let mut vault = Vault::create(dir)?;
    vault.use_packs(packs());
    if !existed {
        eprintln!("created vault at {}", dir.display());
    }
    Ok(vault)
}

fn models() -> Result<Models> {
    Models::standard().context("no home folder to keep models in; set PRAMANAM_MODELS")
}

fn embedder() -> Option<Bundled> {
    models().ok().and_then(|m| Bundled::new(&m, EMBEDDER))
}

fn readers() -> Readers {
    let mut r = Readers::default();
    if let Some(v) = VisionOcr::new() {
        r.ocr = Some(Arc::new(v));
    }
    if let Some(b) = models().ok().and_then(|m| Bundled::new(&m, READER)) {
        r.extract = Some(Arc::new(b));
    }
    r
}

fn engines(fetch: bool) -> Result<()> {
    let m = models()?;
    println!(
        "OCR      {}",
        match pramanam_engine::vision::locate_helper() {
            Some(p) => format!("macOS Vision ({})", p.display()),
            None => "no macOS Vision here; the reading model reads scans".to_owned(),
        }
    );
    println!(
        "runtime  {}",
        match pramanam_engine::llama::locate_server() {
            Some(p) => p.display().to_string(),
            None => "llama-server not found (run runtime/fetch-llama.sh)".to_owned(),
        }
    );
    let show = |m: &Models, spec: &ModelSpec| match m.state(spec) {
        ModelState::Ready => format!("{} ready in {}", spec.label, m.hub().display()),
        ModelState::Missing { have, total } => format!(
            "{} not downloaded ({} of {} MB here)",
            spec.label,
            have / 1_000_000,
            total / 1_000_000
        ),
    };
    for spec in [&READER, &EMBEDDER] {
        println!("model    {}", show(&m, spec));
    }
    if fetch {
        for spec in [&READER, &EMBEDDER] {
            let cancel = AtomicBool::new(false);
            let mut last = 0;
            m.fetch(spec, &cancel, &mut |done, total| {
                let pct = done * 100 / total.max(1);
                if pct != last {
                    last = pct;
                    eprint!("\r{pct:>3}%");
                }
            })?;
            eprintln!();
            println!("model    {}", show(&m, spec));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        super::Cli::command().debug_assert();
    }
}
