//! On-disk store of downloaded GGUF models.
//!
//! Models live in a single directory (`~/.oxen-harness/models/` by default),
//! each as `{id}.gguf` with a `{id}.json` sidecar holding its [`ModelRef`]
//! metadata. The sidecar lets arbitrary Hugging Face / Oxen models keep their
//! display name, quant, and origin across restarts — not just the curated few.
//!
//! A split GGUF keeps its first file as `{id}.gguf` and each further file as
//! `{id}.shard{n}.gguf_file` beside it (`n` = the file's number in the split,
//! from 2). The odd extension keeps a shard, which is not a model on its own,
//! out of every `.gguf` listing; `llama-server` gets them through `--shard`.

use std::path::{Path, PathBuf};

use crate::source::ModelRef;
use crate::LocalError;

/// Progress for an in-flight download.
#[derive(Debug, Clone, Copy)]
pub struct DownloadProgress {
    /// Bytes written so far.
    pub downloaded: u64,
    /// Total bytes, if the server reported a content length.
    pub total: Option<u64>,
}

impl DownloadProgress {
    /// Fraction complete in `0.0..=1.0`, if the total size is known.
    pub fn fraction(&self) -> Option<f64> {
        self.total
            .filter(|t| *t > 0)
            .map(|t| (self.downloaded as f64 / t as f64).clamp(0.0, 1.0))
    }
}

/// The URLs one download fetches: the weights, any further split shards, and
/// the speculative drafter when the model ships one.
pub(crate) struct DownloadUrls<'a> {
    pub weights: String,
    pub shards: &'a [String],
    pub drafter: Option<String>,
}

/// Manages the directory of downloaded models.
#[derive(Debug, Clone)]
pub struct ModelStore {
    dir: PathBuf,
}

impl ModelStore {
    /// Open the default store at `~/.oxen-harness/models/` (honoring the
    /// `OXEN_HARNESS_DIR` override), creating it.
    pub fn open() -> Result<Self, LocalError> {
        let dir = harness_config::paths::models_dir()
            .map_err(|e| LocalError::Download(format!("resolving the model store dir: {e}")))?;
        Self::with_dir(dir)
    }

    /// Open a store rooted at `dir`, creating it if needed.
    pub fn with_dir(dir: impl Into<PathBuf>) -> Result<Self, LocalError> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    /// The directory models are stored in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Local path a model's GGUF occupies.
    pub fn path_for(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.gguf"))
    }

    /// Local path of file `n` (2 and up) of a split model.
    pub fn shard_path(&self, id: &str, n: usize) -> PathBuf {
        self.dir.join(format!("{id}.shard{n}{SHARD_SUFFIX}"))
    }

    /// Local path of a model's speculative-decoding drafter, when it ships one.
    pub fn drafter_path(&self, id: &str) -> PathBuf {
        self.dir.join(drafter_name(id))
    }

    /// Local path a model's metadata sidecar occupies.
    fn meta_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// Whether a model's GGUF is fully present.
    pub fn is_installed(&self, id: &str) -> bool {
        self.path_for(id).is_file()
    }

    /// Actual on-disk size of a model, if installed.
    pub fn installed_size(&self, id: &str) -> Option<u64> {
        std::fs::metadata(self.path_for(id))
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len())
    }

    /// Bytes a model occupies on disk — its weights, any shards, and its
    /// drafter. This is both what deleting the model gives back and, less
    /// anything streamed, what the memory plan counts.
    pub fn disk_bytes(&self, id: &str) -> Option<u64> {
        let aux: u64 = self
            .auxiliary_paths(id)
            .iter()
            .filter_map(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .sum();
        Some(self.installed_size(id)? + aux)
    }

    /// The files that sit beside a model's weights: its shards and its drafter.
    fn auxiliary_paths(&self, id: &str) -> Vec<PathBuf> {
        let mut paths = shards_beside(&self.path_for(id));
        let drafter = self.drafter_path(id);
        if drafter.is_file() {
            paths.push(drafter);
        }
        paths
    }

    /// Total bytes used by all model files (weights, shards, and drafters) in
    /// the store.
    pub fn total_disk_used(&self) -> u64 {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return 0;
        };
        entries
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                let name = path.file_name()?.to_str()?;
                let is_model_file = name.ends_with(".gguf") || name.ends_with(SHARD_SUFFIX);
                is_model_file
                    .then(|| e.metadata().ok().map(|m| m.len()))
                    .flatten()
            })
            .sum()
    }

    /// Every installed model, read from its sidecar. A `.gguf` without a sidecar
    /// (e.g. placed manually) still appears as a minimal entry so it's usable.
    pub fn installed(&self) -> Vec<ModelRef> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|x| x != "gguf") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Some(m) = self.installed_ref(id) {
                out.push(m);
            }
        }
        out.sort_by_key(|m| m.display.to_lowercase());
        out
    }

    /// The metadata for one installed model, if a sidecar exists.
    pub fn read_meta(&self, id: &str) -> Option<ModelRef> {
        let raw = std::fs::read_to_string(self.meta_path(id)).ok()?;
        serde_json::from_str(&raw).ok()
    }

    /// The [`ModelRef`] for one *installed* model: the sidecar when present,
    /// else a minimal entry for a `.gguf` placed by hand — `None` if the
    /// weights aren't on disk. The size always reflects the real files.
    pub fn installed_ref(&self, id: &str) -> Option<ModelRef> {
        let size = self.disk_bytes(id)?;
        Some(match self.read_meta(id) {
            Some(mut m) => {
                m.size_bytes = size;
                m
            }
            None => orphan_ref(id, size),
        })
    }

    /// Leftover `.part` files from interrupted downloads, as `(id, bytes)`
    /// pairs, so the UI can surface (and reclaim) the dead space.
    pub fn partial_downloads(&self) -> Vec<(String, u64)> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        // A split download can leave several partial files for one model.
        let mut by_model = std::collections::BTreeMap::<String, u64>::new();
        for e in entries.flatten() {
            let path = e.path();
            let Some(id) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(partial_owner)
            else {
                continue;
            };
            if let Ok(meta) = e.metadata() {
                *by_model.entry(id.to_string()).or_default() += meta.len();
            }
        }
        by_model.into_iter().collect()
    }

    /// The model's native (training) context window in tokens, or 0 if unknown.
    ///
    /// Read straight from the GGUF header — authoritative regardless of how the
    /// model was added (a Hugging Face search leaves the sidecar's `context` at
    /// 0). Falls back to the sidecar value if the file can't be parsed.
    pub fn native_context(&self, id: &str) -> u32 {
        crate::gguf::context_length(&self.path_for(id))
            .or_else(|| self.read_meta(id).map(|m| m.context).filter(|&c| c > 0))
            .unwrap_or(0)
    }

    /// How an installed model will be served within the memory `budget`: its
    /// context window and footprint, using the model's own KV cost when the
    /// catalog records one.
    pub fn load_plan(&self, id: &str, budget: u64) -> crate::fit::LoadPlan {
        let meta = self
            .read_meta(id)
            .or_else(|| crate::catalog::ref_for_store_id(id));
        let kv = meta
            .as_ref()
            .and_then(|meta| crate::catalog::kv_bytes_per_token(&meta.origin));
        let streamed = meta.map_or(0, |meta| meta.streamed_bytes);
        crate::fit::plan_load(
            budget,
            self.disk_bytes(id).unwrap_or(0).saturating_sub(streamed),
            self.native_context(id),
            kv,
        )
    }

    /// Remove a downloaded model (GGUF, shards, drafter, sidecar, and any stale
    /// `.part` from an interrupted download), returning `true` if any of them
    /// existed.
    pub fn remove(&self, id: &str) -> Result<bool, LocalError> {
        let gguf = self.path_for(id);
        let existed = gguf.is_file();
        if existed {
            std::fs::remove_file(&gguf)?;
        }
        let _ = std::fs::remove_file(self.meta_path(id));
        let mut had_aux = false;
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if is_auxiliary_of(id, name) || partial_owner(name) == Some(id) {
                    had_aux = true;
                    std::fs::remove_file(&path)?;
                }
            }
        }
        Ok(existed || had_aux)
    }

    /// Download a model's GGUF, writing its sidecar on success. `token` is an
    /// optional bearer token (Hugging Face / Oxen) for gated or private repos.
    /// Streams to a `.part` file and atomically renames, so an interrupted
    /// download never looks installed. A no-op if already present.
    ///
    /// When `cancel` fires mid-stream the download stops with
    /// [`LocalError::Cancelled`] and its `.part` file is deleted — a stopped
    /// download reclaims its bytes immediately instead of leaving dead space.
    pub async fn download<F>(
        &self,
        model: &ModelRef,
        token: Option<&str>,
        cancel: Option<&tokio_util::sync::CancellationToken>,
        on_progress: F,
    ) -> Result<PathBuf, LocalError>
    where
        F: FnMut(DownloadProgress),
    {
        let shard_urls = model.shard_urls();
        self.download_from(
            model,
            &DownloadUrls {
                weights: model.download_url(),
                shards: &shard_urls,
                drafter: model.drafter_url(),
            },
            token,
            cancel,
            on_progress,
        )
        .await
    }

    /// [`Self::download`] with explicit URLs, so tests can point it at a mock.
    ///
    /// Shards and the drafter come first and the weights last: `{id}.gguf` is
    /// what marks a model installed, so it only appears once every file it
    /// needs is here. A file already on disk is skipped, which also resumes a
    /// split download that stopped between files. Progress counts bytes across
    /// every file.
    async fn download_from<F>(
        &self,
        model: &ModelRef,
        urls: &DownloadUrls<'_>,
        token: Option<&str>,
        cancel: Option<&tokio_util::sync::CancellationToken>,
        mut on_progress: F,
    ) -> Result<PathBuf, LocalError>
    where
        F: FnMut(DownloadProgress),
    {
        let final_path = self.path_for(&model.id);
        let mut files: Vec<(&str, PathBuf)> = urls
            .shards
            .iter()
            .enumerate()
            .map(|(i, u)| (u.as_str(), self.shard_path(&model.id, i + 2)))
            .collect();
        if let Some(drafter) = urls.drafter.as_deref() {
            files.push((drafter, self.drafter_path(&model.id)));
        }
        files.push((urls.weights.as_str(), final_path.clone()));
        // A lone file's own content length is the better total; a multi-file
        // download only knows the catalog's combined figure.
        let multi_file = files.len() > 1;

        let client = harness_http::client();
        // Bytes of the files already finished (or already on disk).
        let mut done: u64 = 0;
        for (url, dest) in files {
            if let Ok(meta) = std::fs::metadata(&dest) {
                done += meta.len();
                continue;
            }
            let base = done;
            stream_to_file(&client, url, token, &dest, cancel, |p| {
                let total = if multi_file {
                    Some(model.size_bytes).filter(|&t| t > 0)
                } else {
                    p.total
                };
                on_progress(DownloadProgress {
                    downloaded: base + p.downloaded,
                    total: total.map(|t| t.max(base + p.downloaded)),
                });
            })
            .await?;
            done += std::fs::metadata(&dest)?.len();
        }
        self.write_meta(model)?;
        Ok(final_path)
    }

    fn write_meta(&self, model: &ModelRef) -> Result<(), LocalError> {
        let json = serde_json::to_string_pretty(model)
            .map_err(|e| LocalError::Download(format!("could not serialize metadata: {e}")))?;
        std::fs::write(self.meta_path(&model.id), json)?;
        Ok(())
    }
}

/// Total and available bytes on the filesystem holding `path`, so the UI can
/// show free space and warn before a download won't fit. `None` if it can't be
/// determined (or on platforms without `statvfs`).
#[cfg(unix)]
#[allow(unsafe_code)] // the one audited FFI call in the workspace; see SAFETY below
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let cpath = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `cpath` is a valid NUL-terminated path; `statvfs` fully initializes
    // `stat` on success (return 0) and we read it only then.
    unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(cpath.as_ptr(), &mut stat) != 0 {
            return None;
        }
        let unit = if stat.f_frsize > 0 {
            stat.f_frsize
        } else {
            stat.f_bsize
        } as u64;
        let total = (stat.f_blocks as u64).saturating_mul(unit);
        let available = (stat.f_bavail as u64).saturating_mul(unit);
        Some((total, available))
    }
}

#[cfg(not(unix))]
pub fn disk_space(_path: &Path) -> Option<(u64, u64)> {
    None
}

/// What a shard file's name ends with (see the module docs).
const SHARD_SUFFIX: &str = ".gguf_file";

/// The shards stored beside the weights at `model`, ordered by their number in
/// the split. Empty for a single-file model or when the directory can't be
/// read, in which case `llama-server` reports any missing shard itself.
pub fn shards_beside(model: &Path) -> Vec<PathBuf> {
    let (Some(dir), Some(id)) = (model.parent(), model.file_stem().and_then(|s| s.to_str())) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut shards: Vec<(usize, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let n = shard_number(id, e.file_name().to_str()?)?;
            Some((n, e.path()))
        })
        .collect();
    shards.sort();
    shards.into_iter().map(|(_, path)| path).collect()
}

/// The speculative-decoding drafter stored beside the weights at `model`, if
/// one was downloaded. `None` for a model that ships none, or when the
/// directory can't be read.
pub fn drafter_beside(model: &Path) -> Option<PathBuf> {
    let (dir, id) = (model.parent()?, model.file_stem()?.to_str()?);
    let path = dir.join(drafter_name(id));
    path.is_file().then_some(path)
}

/// The on-disk filename of `id`'s drafter. The non-`.gguf` suffix keeps it out
/// of every `.gguf` listing, the way a shard's does.
fn drafter_name(id: &str) -> String {
    format!("{id}.drafter{SHARD_SUFFIX}")
}

/// Whether `name` is a file that belongs beside model `id`'s weights — a shard
/// or its drafter.
fn is_auxiliary_of(id: &str, name: &str) -> bool {
    shard_number(id, name).is_some() || name == drafter_name(id)
}

/// `n` when `name` is shard `n` of model `id` (`{id}.shard{n}.gguf_file`).
fn shard_number(id: &str, name: &str) -> Option<usize> {
    name.strip_prefix(id)?
        .strip_prefix(".shard")?
        .strip_suffix(SHARD_SUFFIX)?
        .parse()
        .ok()
}

/// Where a download of `dest` streams to before it is renamed into place.
fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    dest.with_file_name(name)
}

/// The model a leftover `.part` file belongs to: `{id}.gguf.part` for the
/// weights, `{id}.shard{n}.gguf_file.part` for a shard, and
/// `{id}.drafter.gguf_file.part` for a drafter.
fn partial_owner(name: &str) -> Option<&str> {
    if let Some(id) = name.strip_suffix(".gguf.part") {
        return Some(id);
    }
    let stem = name.strip_suffix(".part")?.strip_suffix(SHARD_SUFFIX)?;
    if let Some(id) = stem.strip_suffix(".drafter") {
        return Some(id);
    }
    let (id, n) = stem.rsplit_once(".shard")?;
    n.parse::<usize>().ok().map(|_| id)
}

/// A minimal [`ModelRef`] for a GGUF found on disk without a sidecar.
fn orphan_ref(id: &str, size: u64) -> ModelRef {
    ModelRef {
        id: id.to_string(),
        display: id.to_string(),
        params: String::new(),
        quant: crate::source::parse_quant(id).unwrap_or_default(),
        context: 0,
        size_bytes: size,
        origin: crate::source::Origin::HuggingFace {
            repo: String::new(),
            file: format!("{id}.gguf"),
            revision: "main".to_string(),
        },
        shards: Vec::new(),
        streamed_bytes: 0,
        drafter: String::new(),
    }
}

/// Stream `url` to `dest` (via a sibling `.part` file, atomically renamed on
/// success), optionally with a bearer `token`, reporting progress.
async fn stream_to_file<F>(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
    dest: &Path,
    cancel: Option<&tokio_util::sync::CancellationToken>,
    mut on_progress: F,
) -> Result<(), LocalError>
where
    F: FnMut(DownloadProgress),
{
    let part_path = part_path(dest);
    let fetched = crate::download::fetch_to_file(
        client,
        url,
        &part_path,
        crate::download::FetchOpts {
            token,
            gated_message: Some("access denied — this model may be gated or private; add a token"),
            cancel,
        },
        |downloaded, total| on_progress(DownloadProgress { downloaded, total }),
    )
    .await;
    match fetched {
        Ok(()) => {
            tokio::fs::rename(&part_path, dest).await?;
            Ok(())
        }
        Err(e) => {
            // A deliberate stop reclaims its partial bytes right away; any other
            // failure leaves the `.part` for `partial_downloads()` to surface.
            if matches!(e, LocalError::Cancelled) {
                let _ = tokio::fs::remove_file(&part_path).await;
            }
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{ModelRef, Origin};

    fn store() -> (tempfile::TempDir, ModelStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = ModelStore::with_dir(dir.path().join("models")).unwrap();
        (dir, store)
    }

    fn sample_ref(id: &str) -> ModelRef {
        ModelRef {
            id: id.to_string(),
            display: "Sample".to_string(),
            params: "8B".to_string(),
            quant: "Q4_K_M".to_string(),
            context: 40960,
            size_bytes: 123,
            origin: Origin::HuggingFace {
                repo: "owner/name".to_string(),
                file: "model-Q4_K_M.gguf".to_string(),
                revision: "main".to_string(),
            },
            shards: Vec::new(),
            streamed_bytes: 0,
            drafter: String::new(),
        }
    }

    #[test]
    fn fresh_store_is_empty() {
        let (_d, store) = store();
        assert!(!store.is_installed("x"));
        assert_eq!(store.total_disk_used(), 0);
        assert!(store.installed().is_empty());
    }

    #[test]
    fn installed_reads_sidecar_and_reflects_disk_size() {
        let (_d, store) = store();
        let m = sample_ref("sample-q4-k-m");
        std::fs::write(store.path_for(&m.id), b"0123456789").unwrap();
        store.write_meta(&m).unwrap();

        let installed = store.installed();
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].display, "Sample");
        assert_eq!(installed[0].quant, "Q4_K_M");
        assert_eq!(installed[0].size_bytes, 10); // real on-disk size, not the 123
        assert_eq!(store.total_disk_used(), 10);
    }

    #[test]
    fn orphan_gguf_without_sidecar_still_lists() {
        let (_d, store) = store();
        std::fs::write(store.path_for("loose-Q5_K_M"), b"x").unwrap();
        let installed = store.installed();
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].id, "loose-Q5_K_M");
        assert_eq!(installed[0].quant, "Q5_K_M");
    }

    #[test]
    fn partials_are_listed_and_removed_with_their_model() {
        let (_d, store) = store();
        // An interrupted download leaves only the .part file behind.
        std::fs::write(store.dir().join("big-model-q8-0.gguf.part"), vec![1u8; 64]).unwrap();
        assert!(!store.is_installed("big-model-q8-0"));
        assert_eq!(
            store.partial_downloads(),
            vec![("big-model-q8-0".to_string(), 64)]
        );
        // `remove` reclaims the dead space even though no .gguf exists.
        assert!(store.remove("big-model-q8-0").unwrap());
        assert!(store.partial_downloads().is_empty());
    }

    #[test]
    fn remove_deletes_gguf_and_sidecar() {
        let (_d, store) = store();
        let m = sample_ref("gone");
        std::fs::write(store.path_for(&m.id), b"x").unwrap();
        store.write_meta(&m).unwrap();
        assert!(store.remove(&m.id).unwrap());
        assert!(!store.is_installed(&m.id));
        assert!(!store.meta_path(&m.id).is_file());
        assert!(!store.remove(&m.id).unwrap());
    }

    #[tokio::test]
    async fn download_streams_and_writes_sidecar() {
        let mut server = mockito::Server::new_async().await;
        let body = vec![7u8; 2048];
        let mock = server
            .mock("GET", "/m.gguf")
            .with_status(200)
            .with_header("content-length", &body.len().to_string())
            .with_body(body)
            .create_async()
            .await;

        let (_d, store) = store();
        let m = ModelRef {
            id: "dl".to_string(),
            display: "DL".to_string(),
            params: String::new(),
            quant: "Q4_K_M".to_string(),
            context: 0,
            size_bytes: 0,
            origin: Origin::HuggingFace {
                repo: "o/n".to_string(),
                // Point the download at the mock server via a full URL override
                // isn't possible through ModelRef; instead we hit stream_to_file.
                file: "m.gguf".to_string(),
                revision: "main".to_string(),
            },
            shards: Vec::new(),
            streamed_bytes: 0,
            drafter: String::new(),
        };
        // Exercise the streaming helper directly against the mock.
        let dest = store.path_for(&m.id);
        super::stream_to_file(
            &reqwest::Client::new(),
            &format!("{}/m.gguf", server.url()),
            None,
            &dest,
            None,
            |_| {},
        )
        .await
        .unwrap();
        store.write_meta(&m).unwrap();

        assert!(store.is_installed("dl"));
        assert_eq!(store.installed_size("dl"), Some(2048));
        assert_eq!(store.read_meta("dl").unwrap().quant, "Q4_K_M");
        assert!(!dest.with_extension("gguf.part").exists());
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn cancelled_download_errors_and_reclaims_the_part_file() {
        let mut server = mockito::Server::new_async().await;
        let body = vec![7u8; 1 << 20];
        let _mock = server
            .mock("GET", "/m.gguf")
            .with_status(200)
            .with_header("content-length", &body.len().to_string())
            .with_body(body)
            .create_async()
            .await;

        let (_d, store) = store();
        let dest = store.path_for("stopped");
        let cancel = tokio_util::sync::CancellationToken::new();
        // Fire the token from the progress callback: the next loop iteration
        // must observe it (biased select) even if the stream has more to give.
        let trigger = cancel.clone();
        let err = super::stream_to_file(
            &reqwest::Client::new(),
            &format!("{}/m.gguf", server.url()),
            None,
            &dest,
            Some(&cancel),
            move |p| {
                if p.downloaded > 0 {
                    trigger.cancel();
                }
            },
        )
        .await
        .unwrap_err();

        assert!(matches!(err, LocalError::Cancelled), "got {err:?}");
        assert!(!store.is_installed("stopped"));
        assert!(
            store.partial_downloads().is_empty(),
            "a stopped download must reclaim its .part bytes"
        );
    }

    #[test]
    fn shards_sit_beside_the_weights_in_split_order() {
        let (_d, store) = store();
        std::fs::write(store.path_for("split"), b"w").unwrap();
        for n in [3, 2, 10] {
            std::fs::write(store.shard_path("split", n), vec![0u8; n]).unwrap();
        }
        // Another model whose id merely starts the same way is not a shard.
        std::fs::write(store.shard_path("split-b", 2), b"x").unwrap();
        std::fs::write(store.dir().join("split.shardx.gguf_file"), b"x").unwrap();

        let shards = shards_beside(&store.path_for("split"));
        assert_eq!(
            shards,
            vec![
                store.shard_path("split", 2),
                store.shard_path("split", 3),
                store.shard_path("split", 10)
            ]
        );
        assert!(shards_beside(&store.path_for("missing")).is_empty());
        // Memory planning sees only the weights; disk accounting sees it all.
        assert_eq!(store.installed_size("split"), Some(1));
        assert_eq!(store.disk_bytes("split"), Some(1 + 2 + 3 + 10));
        // A shard is never listed as a model of its own.
        let ids: Vec<_> = store.installed().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, vec!["split".to_string()]);
        assert_eq!(store.installed_ref("split").unwrap().size_bytes, 16);
    }

    #[test]
    fn load_plans_count_resident_shards_but_not_streamed_ones() {
        let (_d, store) = store();
        std::fs::write(store.path_for("split"), vec![0u8; 100]).unwrap();
        std::fs::write(store.shard_path("split", 2), vec![0u8; 50]).unwrap();
        let budget = 1 << 40;
        let footprint = |weights| crate::fit::plan_load(budget, weights, 0, None).footprint_bytes;

        // An ordinary split model loads every file.
        let mut m = sample_ref("split");
        store.write_meta(&m).unwrap();
        assert_eq!(
            store.load_plan("split", budget).footprint_bytes,
            footprint(150)
        );

        // A streamed table stays on disk.
        m.streamed_bytes = 50;
        store.write_meta(&m).unwrap();
        assert_eq!(
            store.load_plan("split", budget).footprint_bytes,
            footprint(100)
        );
    }

    #[test]
    fn remove_takes_the_shards_and_their_partials_too() {
        let (_d, store) = store();
        std::fs::write(store.path_for("split"), b"w").unwrap();
        std::fs::write(store.shard_path("split", 2), b"t").unwrap();
        std::fs::write(store.shard_path("split-b", 2), b"keep").unwrap();
        assert!(store.remove("split").unwrap());
        assert!(!store.shard_path("split", 2).exists());
        assert!(store.shard_path("split-b", 2).exists());

        // A split download stopped mid-shard is listed and reclaimed by id.
        let shard_part = part_path(&store.shard_path("half", 2));
        std::fs::write(&shard_part, vec![1u8; 8]).unwrap();
        std::fs::write(store.dir().join("half.gguf.part"), vec![1u8; 4]).unwrap();
        assert_eq!(store.partial_downloads(), vec![("half".to_string(), 12)]);
        assert!(store.remove("half").unwrap());
        assert!(store.partial_downloads().is_empty());
        assert!(!shard_part.exists());
    }

    #[test]
    fn a_drafter_counts_toward_disk_and_memory_and_is_removed_with_the_model() {
        let (_d, store) = store();
        let m = sample_ref("glimmer");
        let mut m = ModelRef {
            drafter: "dflash-glimmer.gguf".into(),
            ..m
        };
        m.size_bytes = 300;
        let drafter = store.drafter_path("glimmer");
        std::fs::write(&drafter, vec![9u8; 100]).unwrap();
        std::fs::write(store.path_for("glimmer"), vec![1u8; 200]).unwrap();

        // The drafter counts toward disk use and toward what loads in memory.
        assert_eq!(store.disk_bytes("glimmer"), Some(300));
        assert_eq!(
            store.load_plan("glimmer", 1 << 40).footprint_bytes,
            crate::fit::plan_load(1 << 40, 300, 0, None).footprint_bytes
        );
        // It is not a standalone model in the store listing.
        assert_eq!(store.installed().len(), 1);

        // A stopped drafter download leaves a reclaimable partial.
        let part = part_path(&drafter);
        std::fs::write(&part, vec![0u8; 7]).unwrap();
        assert_eq!(store.partial_downloads(), vec![("glimmer".to_string(), 7)]);

        // Removing the model takes the drafter and its partial with it.
        assert!(store.remove("glimmer").unwrap());
        assert!(!drafter.exists());
        assert!(!part.exists());
        assert!(store.partial_downloads().is_empty());
    }

    #[tokio::test]
    async fn a_split_model_downloads_its_shards_before_its_weights() {
        let mut server = mockito::Server::new_async().await;
        let weights = server
            .mock("GET", "/q/m-00001-of-00002.gguf")
            .with_body(vec![1u8; 300])
            .create_async()
            .await;
        let table = server
            .mock("GET", "/q/m-00002-of-00002.gguf")
            .with_body(vec![2u8; 700])
            .create_async()
            .await;

        let (_d, store) = store();
        let mut m = sample_ref("split");
        m.size_bytes = 1000;
        m.shards = vec!["q/m-00002-of-00002.gguf".into()];
        let mut seen = Vec::new();
        let path = store
            .download_from(
                &m,
                &DownloadUrls {
                    weights: format!("{}/q/m-00001-of-00002.gguf", server.url()),
                    shards: &[format!("{}/q/m-00002-of-00002.gguf", server.url())],
                    drafter: None,
                },
                None,
                None,
                |p| seen.push((p.downloaded, p.total)),
            )
            .await
            .unwrap();

        assert_eq!(path, store.path_for("split"));
        assert_eq!(
            std::fs::read(store.shard_path("split", 2)).unwrap(),
            vec![2u8; 700]
        );
        assert_eq!(store.installed_size("split"), Some(300));
        assert_eq!(store.read_meta("split").unwrap().shards, m.shards);
        // Progress runs across both files against the catalog's combined size.
        assert_eq!(seen.last(), Some(&(1000, Some(1000))));
        assert!(seen.iter().all(|(_, total)| *total == Some(1000)));
        assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0));
        weights.assert_async().await;
        table.assert_async().await;

        // Done files are skipped: a second call fetches nothing.
        store
            .download_from(
                &m,
                &DownloadUrls {
                    weights: "http://127.0.0.1:9/none".into(),
                    shards: &["http://127.0.0.1:9/none".into()],
                    drafter: None,
                },
                None,
                None,
                |_| {},
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_drafter_downloads_before_the_weights_and_lands_beside_them() {
        let mut server = mockito::Server::new_async().await;
        let weights = server
            .mock("GET", "/glimmer.gguf")
            .with_body(vec![1u8; 300])
            .create_async()
            .await;
        let drafter = server
            .mock("GET", "/dflash-glimmer.gguf")
            .with_body(vec![9u8; 700])
            .create_async()
            .await;

        let (_d, store) = store();
        let mut m = sample_ref("glimmer");
        m.size_bytes = 1000;
        m.drafter = "dflash-glimmer.gguf".into();
        let mut seen = Vec::new();
        store
            .download_from(
                &m,
                &DownloadUrls {
                    weights: format!("{}/glimmer.gguf", server.url()),
                    shards: &[],
                    drafter: Some(format!("{}/dflash-glimmer.gguf", server.url())),
                },
                None,
                None,
                |p| seen.push((p.downloaded, p.total)),
            )
            .await
            .unwrap();

        // The drafter lands under its non-`.gguf` name, so it is never listed
        // as a standalone model, and `server_args` can find it by the weights.
        assert_eq!(
            std::fs::read(store.drafter_path("glimmer")).unwrap(),
            vec![9u8; 700]
        );
        assert_eq!(
            crate::store::drafter_beside(&store.path_for("glimmer")),
            Some(store.drafter_path("glimmer"))
        );
        assert_eq!(store.installed().len(), 1, "the drafter is not a model");
        // Both files count toward disk use and the memory plan.
        assert_eq!(store.disk_bytes("glimmer"), Some(1000));
        // Progress runs across both files against the catalog's combined size.
        assert_eq!(seen.last(), Some(&(1000, Some(1000))));
        assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0));
        weights.assert_async().await;
        drafter.assert_async().await;
    }

    #[tokio::test]
    async fn a_split_download_interrupted_between_files_is_not_installed_and_resumes() {
        let mut server = mockito::Server::new_async().await;
        let _table = server
            .mock("GET", "/t.gguf")
            .with_body(vec![2u8; 70])
            .create_async()
            .await;
        let failing = server
            .mock("GET", "/w.gguf")
            .with_status(404)
            .create_async()
            .await;

        let (_d, store) = store();
        let mut m = sample_ref("split");
        m.shards = vec!["t.gguf".into()];
        let urls = DownloadUrls {
            weights: format!("{}/w.gguf", server.url()),
            shards: &[format!("{}/t.gguf", server.url())],
            drafter: None,
        };
        let err = store
            .download_from(&m, &urls, None, None, |_| {})
            .await
            .unwrap_err();
        assert!(err.to_string().contains("404"), "{err}");
        assert!(
            !store.is_installed("split"),
            "weights mark a model installed"
        );
        assert!(store.shard_path("split", 2).is_file());
        failing.remove_async().await;

        // The retry fetches only what is missing.
        let weights = server
            .mock("GET", "/w.gguf")
            .with_body(vec![1u8; 30])
            .create_async()
            .await;
        let mut first = None;
        store
            .download_from(&m, &urls, None, None, |p| {
                first.get_or_insert(p.downloaded);
            })
            .await
            .unwrap();
        assert!(store.is_installed("split"));
        assert_eq!(first, Some(70), "progress starts past the finished shard");
        weights.assert_async().await;
    }
}
