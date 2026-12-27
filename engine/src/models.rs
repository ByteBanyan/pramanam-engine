//! Models Pramanam downloads: pinned files (source commit, size, SHA-256), fetched on the user's
//! request, resumable, and checked before use. Nothing unverified is ever loaded.
//!
//! They are kept in the Hugging Face cache (`~/.cache/huggingface/hub`), laid out as its own tools
//! do, so a model another app already downloaded is used as it is, and ours can be used by others.
//! What was checked, and whether Pramanam downloaded it, is noted in the program's own folder; only
//! files Pramanam downloaded are ever removed.
//!
//! This is one of the only network calls Pramanam makes on its own .

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;
use sha2::{Digest, Sha256};

/// One pinned file.
#[derive(Clone, Copy, Debug)]
pub struct ModelFile {
    pub name: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

/// A model: its weights and, for vision models, the image projector.
#[derive(Clone, Copy, Debug)]
pub struct ModelSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub license: &'static str,
    pub source: &'static str,
    /// Download base, pinned to a commit; a file's URL is `<base>/<name>`.
    pub base_url: &'static str,
    pub weights: ModelFile,
    /// The vision projector, for models that read images.
    pub mmproj: Option<ModelFile>,
    /// An embedding model (server started with `--embedding`).
    pub embedding: bool,
    /// Context size the server is started with.
    pub context: u32,
}

impl ModelSpec {
    pub fn files(&self) -> Vec<ModelFile> {
        std::iter::once(self.weights).chain(self.mmproj).collect()
    }

    /// The Hugging Face repository ("Qwen/…-GGUF") and commit in the download address.
    fn repo_and_commit(&self) -> (&'static str, &'static str) {
        self.base_url
            .trim_start_matches("https://huggingface.co/")
            .split_once("/resolve/")
            .expect("a pinned Hugging Face address")
    }

    pub fn total_size(&self) -> u64 {
        self.files().iter().map(|f| f.size).sum()
    }

    /// Name and weights hash, for provenance.
    pub fn provenance(&self) -> String {
        format!(
            "{} {} sha256:{}",
            self.label,
            self.weights.name,
            &self.weights.sha256[..12]
        )
    }
}

/// The reading model: Qwen3-VL 4B Instruct (Apache-2.0), 4-bit weights, 8-bit projector.
pub const READER: ModelSpec = ModelSpec {
    id: "qwen3-vl-4b-instruct-q4km",
    label: "Qwen3-VL 4B Instruct",
    license: "Apache-2.0",
    source: "huggingface.co/Qwen/Qwen3-VL-4B-Instruct-GGUF @ 1cd86afb",
    base_url: "https://huggingface.co/Qwen/Qwen3-VL-4B-Instruct-GGUF/resolve/1cd86afb9a95c410a6038ab3b40d8b578c892266",
    weights: ModelFile {
        name: "Qwen3VL-4B-Instruct-Q4_K_M.gguf",
        size: 2_497_281_664,
        sha256: "66358cb18bb6b3b1b6675aa412c7a88ef01d228f481184d13668e5201c730a0a",
    },
    mmproj: Some(ModelFile {
        name: "mmproj-Qwen3VL-4B-Instruct-Q8_0.gguf",
        size: 453_974_304,
        sha256: "30ba2c7dd3127a4561b6cba9d13d0f711c91bdb38742e2f56d73c8cb596bd06d",
    }),
    embedding: false,
    context: 16384,
};

/// The search model: turns text into vectors for finding documents by meaning.
pub const EMBEDDER: ModelSpec = ModelSpec {
    id: "qwen3-embedding-0.6b-q8",
    label: "Qwen3-Embedding 0.6B",
    license: "Apache-2.0",
    source: "huggingface.co/Qwen/Qwen3-Embedding-0.6B-GGUF @ 370f27d7",
    base_url: "https://huggingface.co/Qwen/Qwen3-Embedding-0.6B-GGUF/resolve/370f27d7550e0def9b39c1f16d3fbaa13aa67728",
    weights: ModelFile {
        name: "Qwen3-Embedding-0.6B-Q8_0.gguf",
        size: 639_150_592,
        sha256: "06507c7b42688469c4e7298b0a1e16deff06caf291cf0a5b278c308249c3e439",
    },
    mmproj: None,
    embedding: true,
    context: 8192,
};

fn url_of(spec: &ModelSpec, f: &ModelFile) -> String {
    format!("{}/{}", spec.base_url, f.name)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "state")]
pub enum ModelState {
    /// Every file is present and was verified.
    Ready,
    /// Not (fully) downloaded; `have` bytes so far of `total`.
    Missing { have: u64, total: u64 },
}

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("download failed: {0}")]
    Http(String),
    #[error("{0} did not match its pinned checksum; the download was deleted")]
    Checksum(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("cancelled")]
    Cancelled,
}

/// Where models are: the shared Hugging Face cache, and the app's folder with the notes on them.
#[derive(Clone, Debug)]
pub struct Models {
    /// The app's own folder: a note per checked file. Files may also be kept here whole
    /// too, and those are still used.
    dir: PathBuf,
    /// The Hugging Face cache.
    hub: PathBuf,
}

/// A checked file in the cache: its size and time then (a file changed since is checked again),
/// and whether Pramanam downloaded it.
struct Note {
    sha256: String,
    len: u64,
    mtime: u128,
    ours: bool,
}

impl Note {
    fn parse(s: &str) -> Option<Self> {
        let mut w = s.split_whitespace();
        Some(Self {
            sha256: w.next()?.to_owned(),
            len: w.next()?.parse().ok()?,
            mtime: w.next()?.parse().ok()?,
            ours: w.next()? == "downloaded",
        })
    }

    fn matches(&self, f: &ModelFile, path: &Path) -> bool {
        self.sha256 == f.sha256 && self.len == f.size && stat(path) == Some((self.len, self.mtime))
    }
}

/// Size and modification time of a file, following links.
fn stat(path: &Path) -> Option<(u64, u128)> {
    let m = fs::metadata(path).ok()?;
    let t = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some((m.len(), t.as_nanos()))
}

fn remove_if_there(p: &Path) -> std::io::Result<()> {
    match fs::remove_file(p) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The Hugging Face cache, found as its own tools find it.
fn hub_dir(home: &Path) -> PathBuf {
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    var("HF_HUB_CACHE")
        .or_else(|| var("HUGGINGFACE_HUB_CACHE"))
        .or_else(|| var("HF_HOME").map(|p| p.join("hub")))
        .or_else(|| var("XDG_CACHE_HOME").map(|p| p.join("huggingface/hub")))
        .unwrap_or_else(|| home.join(".cache/huggingface/hub"))
}

impl Models {
    /// Shared by the app and the CLI, outside any vault. The notes are in the app's data folder
    /// (on macOS `~/Library/Application Support/com.bytebanyan.pramanam-engine/models`, on Windows
    /// `%LOCALAPPDATA%`, elsewhere `$XDG_DATA_HOME` or `~/.local/share`), the models in the Hugging Face cache. With
    /// `PRAMANAM_MODELS` set, everything is kept in that folder.
    pub fn standard() -> Option<Self> {
        if let Some(p) = std::env::var_os("PRAMANAM_MODELS") {
            return Some(Self::new(PathBuf::from(p)));
        }
        let home = crate::platform::home()?;
        Some(Self {
            dir: Self::default_dir()?,
            hub: hub_dir(&home),
        })
    }

    /// The app's own models folder.
    pub fn default_dir() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("PRAMANAM_MODELS") {
            return Some(PathBuf::from(p));
        }
        Some(crate::platform::data_folder()?.join("com.bytebanyan.pramanam-engine/models"))
    }

    /// Everything in one folder.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        let hub = dir.join("hub");
        Self { dir, hub }
    }

    /// Where the models are downloaded to.
    pub fn hub(&self) -> &Path {
        &self.hub
    }

    /// The model's folder in the cache: `models--<owner>--<name>`.
    fn repo(&self, spec: &ModelSpec) -> PathBuf {
        let (repo, _) = spec.repo_and_commit();
        self.hub
            .join(format!("models--{}", repo.replace('/', "--")))
    }

    /// The cache names a file's content by its SHA-256.
    fn blob(&self, spec: &ModelSpec, f: &ModelFile) -> PathBuf {
        self.repo(spec).join("blobs").join(f.sha256)
    }

    fn snapshot(&self, spec: &ModelSpec, f: &ModelFile) -> PathBuf {
        let (_, commit) = spec.repo_and_commit();
        self.repo(spec).join("snapshots").join(commit).join(f.name)
    }

    /// Ours alone: other tools' unfinished downloads are never touched.
    fn part(&self, spec: &ModelSpec, f: &ModelFile) -> PathBuf {
        self.repo(spec)
            .join("blobs")
            .join(format!("{}.pramanam-part", f.sha256))
    }

    /// Files in the cache that look like this one (by size), under its name first.
    fn cached(&self, spec: &ModelSpec, f: &ModelFile) -> Vec<PathBuf> {
        [self.snapshot(spec, f), self.blob(spec, f)]
            .into_iter()
            .filter(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == f.size))
            .collect()
    }

    fn note_of(&self, f: &ModelFile) -> PathBuf {
        self.dir.join(format!("{}.checked", f.name))
    }

    fn note(&self, f: &ModelFile) -> Option<Note> {
        Note::parse(&fs::read_to_string(self.note_of(f)).ok()?)
    }

    fn write_note(&self, f: &ModelFile, path: &Path, ours: bool) -> std::io::Result<()> {
        let (len, mtime) = stat(path).ok_or(std::io::ErrorKind::NotFound)?;
        let by = if ours { "downloaded" } else { "found" };
        fs::create_dir_all(&self.dir)?;
        fs::write(
            self.note_of(f),
            format!("{} {len} {mtime} {by}\n", f.sha256),
        )
    }

    /// A file kept whole in the program's own folder, with a `.sha256` stamp.
    fn older(&self, f: &ModelFile) -> Option<PathBuf> {
        let p = self.dir.join(f.name);
        let stamp = self.dir.join(format!("{}.sha256", f.name));
        (fs::metadata(&p).is_ok_and(|m| m.len() == f.size)
            && fs::read_to_string(stamp).is_ok_and(|s| s.trim() == f.sha256))
        .then_some(p)
    }

    /// Where a checked file is.
    fn verified(&self, spec: &ModelSpec, f: &ModelFile) -> Option<PathBuf> {
        self.older(f).or_else(|| {
            let note = self.note(f)?;
            self.cached(spec, f)
                .into_iter()
                .find(|p| note.matches(f, p))
        })
    }

    pub fn state(&self, spec: &ModelSpec) -> ModelState {
        let mut ready = true;
        let mut have = 0;
        for f in spec.files() {
            if self.verified(spec, &f).is_some() {
                have += f.size;
                continue;
            }
            ready = false;
            have += if self.cached(spec, &f).is_empty() {
                fs::metadata(self.part(spec, &f)).map_or(0, |m| m.len())
            } else {
                f.size // here, and only to be checked
            };
        }
        if ready {
            return ModelState::Ready;
        }
        ModelState::Missing {
            have,
            total: spec.total_size(),
        }
    }

    /// Whether Pramanam downloaded any of this model's files, so that it may remove them.
    pub fn ours(&self, spec: &ModelSpec) -> bool {
        spec.files().iter().any(|f| {
            self.older(f).is_some()
                || (self.verified(spec, f).is_some() && self.note(f).is_some_and(|n| n.ours))
        })
    }

    /// Paths of the weights and projector, when both are verified.
    pub fn ready_paths(&self, spec: &ModelSpec) -> Option<(PathBuf, Option<PathBuf>)> {
        let weights = self.verified(spec, &spec.weights)?;
        match &spec.mmproj {
            Some(m) => Some((weights, Some(self.verified(spec, m)?))),
            None => Some((weights, None)),
        }
    }

    /// Use what another app already downloaded: check files of this model found in the cache
    /// against their pinned SHA-256. No network. True when something new can be used.
    pub fn adopt(&self, spec: &ModelSpec, cancel: &AtomicBool) -> Result<bool, FetchError> {
        let mut found = false;
        for f in spec.files() {
            if self.verified(spec, &f).is_none() {
                found |= self.adopt_file(spec, &f, cancel)?;
            }
        }
        Ok(found)
    }

    fn adopt_file(
        &self,
        spec: &ModelSpec,
        f: &ModelFile,
        cancel: &AtomicBool,
    ) -> Result<bool, FetchError> {
        for p in self.cached(spec, f) {
            if sha256_file(&p, cancel)? == f.sha256 {
                self.write_note(f, &p, false)?;
                log::info!("models: {} was already in the Hugging Face cache", f.name);
                return Ok(true);
            }
            log::warn!(
                "models: {} in the Hugging Face cache is not the pinned file",
                f.name
            );
        }
        Ok(false)
    }

    /// Download what is missing, resuming partial files, and verify each file's SHA-256.
    /// `progress(done, total)` is called as bytes arrive. Setting `cancel` stops at the next
    /// chunk; the partial file is kept for next time.
    pub fn fetch(
        &self,
        spec: &ModelSpec,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(), FetchError> {
        fs::create_dir_all(self.repo(spec).join("blobs"))?;
        let total = spec.total_size();
        let mut done_before = 0;
        let client = reqwest::blocking::Client::builder()
            .user_agent(concat!("Pramanam/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(std::time::Duration::from_secs(30))
            .timeout(None)
            .build()
            .map_err(|e| FetchError::Http(e.to_string()))?;
        for f in spec.files() {
            if self.verified(spec, &f).is_some() || self.adopt_file(spec, &f, cancel)? {
                done_before += f.size;
                progress(done_before, total);
                continue;
            }
            let part = self.part(spec, &f);
            // A download an older version left unfinished goes on from where it was.
            let older_part = self.dir.join(format!("{}.part", f.name));
            if older_part.exists() && !part.exists() {
                let _ = fs::rename(&older_part, &part);
            }
            let mut have = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            if have > f.size {
                fs::remove_file(&part)?;
                have = 0;
            }
            if have < f.size {
                let url = url_of(spec, &f);
                log::info!(
                    "models: fetching {} ({} of {} bytes already here)",
                    f.name,
                    have,
                    f.size
                );
                let mut req = client.get(&url);
                if have > 0 {
                    req = req.header(reqwest::header::RANGE, format!("bytes={have}-"));
                }
                let mut resp = req.send().map_err(|e| FetchError::Http(e.to_string()))?;
                let status = resp.status();
                if have > 0 && status != reqwest::StatusCode::PARTIAL_CONTENT {
                    // The server ignored the range: start over.
                    have = 0;
                }
                if !status.is_success() {
                    return Err(FetchError::Http(format!("{} for {}", status, f.name)));
                }
                let mut out = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .append(have > 0)
                    .truncate(have == 0)
                    .open(&part)?;
                let mut buf = vec![0u8; 1 << 20];
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(FetchError::Cancelled);
                    }
                    let n = resp.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    out.write_all(&buf[..n])?;
                    have += n as u64;
                    progress(done_before + have, total);
                }
                out.sync_all()?;
            }
            let got = sha256_file(&part, cancel)?;
            if got != f.sha256 {
                fs::remove_file(&part)?;
                return Err(FetchError::Checksum(f.name.to_owned()));
            }
            let path = self.place(spec, &f, &part)?;
            self.write_note(&f, &path, true)?;
            log::info!("models: {} verified", f.name);
            done_before += f.size;
            progress(done_before, total);
        }
        Ok(())
    }

    /// Put a finished download where Hugging Face's tools look: the content under its SHA-256, and
    /// its name in the commit's folder linking to it.
    fn place(&self, spec: &ModelSpec, f: &ModelFile, part: &Path) -> std::io::Result<PathBuf> {
        let blob = self.blob(spec, f);
        let named = self.snapshot(spec, f);
        fs::rename(part, &blob)?;
        if let Some(p) = named.parent() {
            fs::create_dir_all(p)?;
        }
        #[cfg(unix)]
        if fs::symlink_metadata(&named).is_err() {
            std::os::unix::fs::symlink(Path::new("../../blobs").join(f.sha256), &named)?;
        }
        // Windows keeps symbolic links for administrators. A second name for the same file needs
        // no rights; without it the model still works here, only other tools won't find it.
        #[cfg(windows)]
        if !named.exists() {
            let _ = fs::hard_link(&blob, &named);
        }
        Ok(blob)
    }

    /// Whether another version of the model in the cache uses this content too.
    fn shared(&self, spec: &ModelSpec, f: &ModelFile) -> bool {
        let blob = self.blob(spec, f);
        let own = self.snapshot(spec, f);
        fs::read_dir(self.repo(spec).join("snapshots"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|d| fs::read_dir(d.path()).ok())
            .flatten()
            .flatten()
            .map(|e| e.path())
            .any(|p| p != own && same_file(&p, &blob))
    }

    /// Delete what Pramanam downloaded of a model, finished or not. Files other apps put in the
    /// cache, and any another version there still uses, stay.
    pub fn remove(&self, spec: &ModelSpec) -> Result<(), std::io::Error> {
        for f in spec.files() {
            for end in ["", ".part", ".sha256"] {
                remove_if_there(&self.dir.join(format!("{}{end}", f.name)))?;
            }
            remove_if_there(&self.part(spec, &f))?;
            let blob = self.blob(spec, &f);
            if self
                .note(&f)
                .is_some_and(|n| n.ours && n.matches(&f, &blob))
            {
                if self.shared(spec, &f) {
                    self.write_note(&f, &blob, false)?;
                    continue;
                }
                let named = self.snapshot(spec, &f);
                if fs::symlink_metadata(&named).is_ok_and(|m| m.is_symlink())
                    || (cfg!(windows) && same_file(&named, &blob))
                {
                    remove_if_there(&named)?;
                }
                remove_if_there(&blob)?;
                remove_if_there(&self.note_of(&f))?;
            }
        }
        // Folders go only when nothing is left in them.
        let repo = self.repo(spec);
        let commit = self
            .snapshot(spec, &spec.weights)
            .parent()
            .map(Path::to_path_buf);
        for d in commit
            .into_iter()
            .chain([repo.join("snapshots"), repo.join("blobs"), repo])
        {
            let _ = fs::remove_dir(d);
        }
        Ok(())
    }
}

/// Whether both names lead to one file. On Windows the second is a hard link, which shows as the
/// same size and the same moment of writing.
fn same_file(a: &Path, b: &Path) -> bool {
    let real = |p: &Path| fs::canonicalize(p).ok();
    if real(a).is_some() && real(a) == real(b) {
        return true;
    }
    let what = |p: &Path| {
        let m = fs::metadata(p).ok()?;
        Some((m.len(), m.modified().ok()?))
    };
    cfg!(windows) && what(a).is_some() && what(a) == what(b)
}

fn sha256_file(path: &Path, cancel: &AtomicBool) -> Result<String, FetchError> {
    let mut f = File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(FetchError::Cancelled);
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_pinned_to_a_commit() {
        for f in READER.files() {
            let url = url_of(&READER, &f);
            assert!(url.contains("/resolve/1cd86afb"), "{url}");
            assert!(url.ends_with(f.name));
            assert_eq!(f.sha256.len(), 64);
        }
    }

    const BODY: &[u8] = b"a small stand-in for a model";
    const SMALL: ModelSpec = ModelSpec {
        weights: ModelFile {
            name: "small.gguf",
            size: BODY.len() as u64,
            sha256: "a480af08581ad6a29617857dac36e9500419f28984880060a222271aee12290b",
        },
        ..EMBEDDER
    };

    /// A file as another Hugging Face tool leaves it in the cache.
    fn put(m: &Models, body: &[u8], commit: &str) {
        let blob = m.blob(&SMALL, &SMALL.weights);
        fs::create_dir_all(blob.parent().unwrap()).unwrap();
        fs::write(&blob, body).unwrap();
        let snap = m.repo(&SMALL).join("snapshots").join(commit);
        fs::create_dir_all(&snap).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            Path::new("../../blobs").join(SMALL.weights.sha256),
            snap.join(SMALL.weights.name),
        )
        .unwrap();
        #[cfg(windows)]
        fs::hard_link(&blob, snap.join(SMALL.weights.name)).unwrap();
    }

    /// What a download leaves, without the network.
    fn downloaded(m: &Models) {
        let part = m.part(&SMALL, &SMALL.weights);
        fs::create_dir_all(part.parent().unwrap()).unwrap();
        fs::write(&part, BODY).unwrap();
        // Everything is here already, so fetching only checks it and puts it in place.
        m.fetch(&SMALL, &AtomicBool::new(false), &mut |_, _| {})
            .unwrap();
    }

    #[test]
    fn a_partial_download_is_not_ready() {
        let dir = tempfile::tempdir().unwrap();
        let m = Models::new(dir.path());
        assert!(matches!(
            m.state(&READER),
            ModelState::Missing { have: 0, .. }
        ));
        let part = m.part(&READER, &READER.mmproj.unwrap());
        fs::create_dir_all(part.parent().unwrap()).unwrap();
        fs::write(part, b"abc").unwrap();
        assert!(matches!(
            m.state(&READER),
            ModelState::Missing { have: 3, .. }
        ));
        assert!(m.ready_paths(&READER).is_none());
    }

    #[test]
    fn the_cache_is_laid_out_as_hugging_face_does() {
        let dir = tempfile::tempdir().unwrap();
        let m = Models::new(dir.path());
        downloaded(&m);
        let repo = m.hub().join("models--Qwen--Qwen3-Embedding-0.6B-GGUF");
        let named = repo
            .join("snapshots/370f27d7550e0def9b39c1f16d3fbaa13aa67728")
            .join("small.gguf");
        assert_eq!(fs::read(&named).unwrap(), BODY);
        assert!(same_file(
            &named,
            &repo.join("blobs").join(SMALL.weights.sha256)
        ));
        assert_eq!(m.ready_paths(&SMALL).unwrap().0, named);
        assert!(m.ours(&SMALL));
        m.remove(&SMALL).unwrap();
        assert!(!repo.exists());
        assert!(matches!(
            m.state(&SMALL),
            ModelState::Missing { have: 0, .. }
        ));
    }

    #[test]
    fn a_model_another_app_downloaded_is_checked_used_and_never_removed() {
        let dir = tempfile::tempdir().unwrap();
        let m = Models::new(dir.path());
        put(&m, BODY, "another-commit");
        assert_ne!(
            m.state(&SMALL),
            ModelState::Ready,
            "not before it is checked"
        );
        assert!(m.adopt(&SMALL, &AtomicBool::new(false)).unwrap());
        assert_eq!(m.state(&SMALL), ModelState::Ready);
        assert!(!m.ours(&SMALL));
        m.remove(&SMALL).unwrap();
        assert_eq!(m.state(&SMALL), ModelState::Ready);
    }

    #[test]
    fn a_wrong_or_changed_file_in_the_cache_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let m = Models::new(dir.path());
        let mut wrong = BODY.to_vec();
        wrong[0] ^= 1;
        put(&m, &wrong, "c");
        assert!(!m.adopt(&SMALL, &AtomicBool::new(false)).unwrap());
        assert_ne!(m.state(&SMALL), ModelState::Ready);

        let dir = tempfile::tempdir().unwrap();
        let m = Models::new(dir.path());
        downloaded(&m);
        let blob = m.blob(&SMALL, &SMALL.weights);
        std::thread::sleep(std::time::Duration::from_millis(10));
        fs::write(&blob, &wrong).unwrap();
        assert_ne!(m.state(&SMALL), ModelState::Ready);
        m.remove(&SMALL).unwrap();
        assert!(blob.exists(), "changed by someone else, so not ours");
    }

    #[test]
    fn a_download_another_version_uses_too_stays() {
        let dir = tempfile::tempdir().unwrap();
        let m = Models::new(dir.path());
        downloaded(&m);
        put(&m, BODY, "newer-commit");
        // `put` wrote the content again: note it as ours, as after a download.
        let blob = m.blob(&SMALL, &SMALL.weights);
        m.write_note(&SMALL.weights, &blob, true).unwrap();
        m.remove(&SMALL).unwrap();
        assert!(blob.exists());
        assert!(!m.ours(&SMALL));
    }

    /// Real network: put all but the end of the search model at `<PRAMANAM_MODELS>`'s part file
    /// first, and only the rest is downloaded.
    #[test]
    #[ignore = "downloads from Hugging Face"]
    fn downloads_and_checks_the_search_model() {
        let m = Models::standard().unwrap();
        println!("before: {:?}", m.state(&EMBEDDER));
        m.fetch(&EMBEDDER, &AtomicBool::new(false), &mut |_, _| {})
            .unwrap();
        assert_eq!(m.state(&EMBEDDER), ModelState::Ready);
        assert!(m.ours(&EMBEDDER));
        println!("at {:?}", m.ready_paths(&EMBEDDER).unwrap().0);
        // llama.cpp opens it from the cache, and meaning beats a shared word.
        use crate::engine::Engine;
        let e = crate::llama::Bundled::new(&m, EMBEDDER).unwrap();
        let v = |t: &str| e.embed(t).unwrap();
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
        let q = v(&crate::index::query_text(
            "How much did my employer pay me?",
        ));
        let (pay, rent) = (
            v("Payslip. Net salary credited 82,400."),
            v("Rent receipt for the house in May."),
        );
        println!("payslip {} rent {}", dot(&q, &pay), dot(&q, &rent));
        assert!(dot(&q, &pay) > dot(&q, &rent));
    }

    #[test]
    fn models_of_older_versions_are_still_used() {
        let dir = tempfile::tempdir().unwrap();
        let m = Models::new(dir.path());
        fs::write(dir.path().join("small.gguf"), BODY).unwrap();
        fs::write(dir.path().join("small.gguf.sha256"), SMALL.weights.sha256).unwrap();
        assert_eq!(m.state(&SMALL), ModelState::Ready);
        assert!(m.ours(&SMALL));
        m.remove(&SMALL).unwrap();
        assert!(!dir.path().join("small.gguf").exists());
    }
}
