//! CLI glue for local models: the `models` subcommands and starting a
//! `llama-server` for a `--local` session.
//!
//! Model ids resolve offline-first via [`harness_local::resolve_runnable`]:
//! anything already in the store — a catalog model at any quant, a Hugging
//! Face model installed from the desktop app, or a GGUF dropped into the
//! models directory by hand — starts without touching the network. Only a
//! catalog model with nothing on disk triggers a download.

/// Startup narration goes to stdout on a terminal and to stderr when stdout
/// is a pipe (`-p` print mode), so a captured reply is only the reply.
macro_rules! say {
    ($($arg:tt)*) => {
        if std::io::IsTerminal::is_terminal(&std::io::stdout()) {
            println!($($arg)*);
        } else {
            eprintln!($($arg)*);
        }
    };
}

use std::io::Write;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use harness_local::{
    catalog, detect_hardware, format_bytes, install_hint, llama_server_path, resolve_runnable,
    runtime, LocalServer, ModelRef, ModelStore, Runnable,
};

use crate::theme::{self, Ui};

/// `models` subcommand actions.
#[derive(Debug, clap::Subcommand)]
pub enum ModelsAction {
    /// List local models — the catalog plus everything downloaded.
    List,
    /// Download a model's weights (shows progress + disk usage).
    Pull {
        /// A catalog id (e.g. `qwen3-8b`) — see `models list`.
        id: String,
    },
    /// Delete a downloaded model (or a stale partial download) by id.
    Remove {
        /// A catalog id or an installed model id from `models list`.
        id: String,
    },
    /// Print the directory models are stored in.
    Path,
}

/// Handle a `models` subcommand.
pub async fn run_models(action: ModelsAction, ui: &Ui) -> Result<()> {
    let store = ModelStore::open().context("opening the local model store")?;
    match action {
        ModelsAction::List => list(&store, ui),
        ModelsAction::Pull { id } => {
            // Pull the managed runtime too when none is present yet, so a user
            // who runs `models pull` is ready to run offline afterwards.
            ensure_runtime(ui).await?;
            pull(&store, &id, ui).await.map(|_| ())
        }
        ModelsAction::Remove { id } => remove(&store, &id, ui),
        ModelsAction::Path => {
            println!("{}", store.dir().display());
            Ok(())
        }
    }
}

/// Resolve an id, turning "unknown model" into a message that lists what *can*
/// be named: catalog ids and everything installed.
fn resolve(store: &ModelStore, id: &str) -> Result<Runnable> {
    resolve_runnable(store, id).map_err(|e| {
        let mut known: Vec<String> = catalog().into_iter().map(|m| m.id).collect();
        let extras: Vec<String> = store
            .installed()
            .into_iter()
            .map(|m| m.id)
            .filter(|i| !known.contains(i))
            .collect();
        known.extend(extras);
        anyhow::anyhow!("{e}. Known models: {}", known.join(", "))
    })
}

fn list(store: &ModelStore, ui: &Ui) -> Result<()> {
    let installed = store.installed();
    let mut covered: Vec<String> = Vec::new(); // installed ids shown via a catalog row

    let mut rows: Vec<theme::ModelRow> = catalog()
        .iter()
        .map(|spec| {
            // A catalog model is "on disk" when any of its quants is installed.
            let on_disk = harness_local::quant_refs(spec)
                .into_iter()
                .find(|r| store.is_installed(&r.id));
            let (size, installed) = match &on_disk {
                Some(r) => {
                    covered.push(r.id.clone());
                    (store.disk_bytes(&r.id).unwrap_or(r.size_bytes), true)
                }
                None => (spec.approx_bytes, false),
            };
            theme::ModelRow {
                id: spec.id.clone(),
                params: spec.params.clone(),
                size: format_bytes(size),
                installed,
                note: spec.note.clone(),
            }
        })
        .collect();

    // Everything else on disk (Hugging Face installs, hand-placed GGUFs) is
    // just as runnable — list it under its store id.
    for m in installed {
        if covered.contains(&m.id) || catalog::find(&m.id).is_some() {
            continue;
        }
        rows.push(theme::ModelRow {
            note: if m.display == m.id {
                "Downloaded model; runs offline.".to_string()
            } else {
                format!("{} — downloaded; runs offline.", m.display)
            },
            id: m.id,
            params: m.params,
            size: format_bytes(m.size_bytes),
            installed: true,
        });
    }

    print!(
        "{}",
        theme::models_table(
            ui,
            &rows,
            &format_bytes(store.total_disk_used()),
            &store.dir().display().to_string(),
            crossterm::terminal::size().map_or(80, |(cols, _)| cols as usize),
        )
    );

    // Interrupted downloads hold real disk space but never show as installed;
    // surface them so the bytes aren't silently lost.
    let partials = store.partial_downloads();
    if !partials.is_empty() {
        println!();
        for (id, bytes) in partials {
            println!(
                "  {} {}",
                ui.brown("◐ partial download:"),
                ui.dim(&format!(
                    "{id} ({}) — reclaim the space with `models remove {id}`",
                    format_bytes(bytes)
                )),
            );
        }
    }
    Ok(())
}

fn remove(store: &ModelStore, id: &str, ui: &Ui) -> Result<()> {
    // Candidate store ids: the id itself, plus — for a catalog id — every
    // quant it may have been downloaded at.
    let mut ids = vec![id.to_string()];
    if let Some(spec) = catalog::find(id) {
        ids.extend(harness_local::quant_refs(&spec).into_iter().map(|r| r.id));
    }

    let mut freed: u64 = 0;
    let mut any = false;
    for candidate in ids {
        let reclaimed = store.disk_bytes(&candidate).unwrap_or(0);
        if store.remove(&candidate)? {
            any = true;
            freed += reclaimed;
        }
    }
    if any {
        println!(
            "  {} {}",
            ui.green("Lightened the wagon:"),
            ui.cream(&format!("removed {id} ({} freed)", format_bytes(freed))),
        );
    } else {
        println!(
            "  {} {}",
            ui.brown("Nothing to unpack:"),
            ui.dim(&format!("{id} isn't downloaded")),
        );
    }
    Ok(())
}

/// Make sure `id`'s weights are on disk, downloading if needed (with a live
/// progress bar). Returns the ready-to-serve model + path.
async fn pull(store: &ModelStore, id: &str, ui: &Ui) -> Result<(ModelRef, std::path::PathBuf)> {
    let (spec_display, model) = match resolve(store, id)? {
        Runnable::Installed { model, path } => {
            say!(
                "  {} {}",
                ui.green("Already in the wagon:"),
                ui.cream(&format!(
                    "{} ({})",
                    model.id,
                    format_bytes(store.disk_bytes(&model.id).unwrap_or(0))
                )),
            );
            return Ok((model, path));
        }
        Runnable::Downloadable { spec, model } => (spec.display, model),
    };

    let (repo, size) = match &model.origin {
        harness_local::Origin::HuggingFace { repo, .. }
        | harness_local::Origin::Oxen { repo, .. } => (repo.clone(), model.size_bytes),
    };
    say!(
        "  {} {}",
        ui.brown("Loading the wagon:"),
        ui.cream(&format!(
            "{spec_display} · ~{} · from {repo}",
            format_bytes(size)
        )),
    );

    let animate = ui.animates();
    let mut last_draw = Instant::now() - Duration::from_secs(1);
    let mut stdout = std::io::stdout();

    let result = store
        .download(&model, None, None, |p| {
            // Live in-place bar on a TTY; skip per-chunk noise when piped.
            if !animate {
                return;
            }
            let done = p.total == Some(p.downloaded);
            if done || last_draw.elapsed() >= Duration::from_millis(120) {
                let detail = match p.total {
                    Some(t) => format!("{} / {}", format_bytes(p.downloaded), format_bytes(t)),
                    None => format_bytes(p.downloaded),
                };
                let _ = write!(
                    stdout,
                    "\r{}\x1b[K",
                    theme::progress_bar(ui, p.fraction(), &detail)
                );
                let _ = stdout.flush();
                last_draw = Instant::now();
            }
        })
        .await;

    if animate {
        say!();
    }
    let path = result.with_context(|| format!("downloading {id}"))?;
    say!(
        "  {} {}",
        ui.green("🏞  Arrived:"),
        ui.cream(&format!(
            "{id} ready at {} ({})",
            path.display(),
            format_bytes(store.disk_bytes(&model.id).unwrap_or(0)),
        )),
    );
    Ok((model, path))
}

/// Ensure a usable `llama-server` exists: keep any already-available binary
/// (`LLAMA_SERVER`, the pinned managed build, or `PATH`/Homebrew), and
/// otherwise download and verify the pinned managed runtime on platforms we
/// support (Apple Silicon).
async fn ensure_runtime(ui: &Ui) -> Result<()> {
    ensure_runtime_with(llama_server_path, runtime::can_manage, || {
        install_managed_runtime(ui)
    })
    .await
}

/// Decision core of [`ensure_runtime`], with seams so tests can drive every
/// branch without touching the network or the real filesystem.
async fn ensure_runtime_with<Find, CanManage, Install, Fut>(
    find: Find,
    can_manage: CanManage,
    install: Install,
) -> Result<()>
where
    Find: FnOnce() -> Option<std::path::PathBuf>,
    CanManage: FnOnce() -> bool,
    Install: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    if find().is_some() {
        return Ok(());
    }
    if !can_manage() {
        bail!("llama-server isn't installed. {}", install_hint());
    }
    install().await
}

/// Download, verify, and unpack the pinned managed `llama.cpp` runtime with a
/// live progress bar on a TTY.
async fn install_managed_runtime(ui: &Ui) -> Result<()> {
    say!(
        "  {} {}",
        ui.brown("Fetching the engine:"),
        ui.cream(&format!("llama.cpp {}", runtime::PINNED_VERSION)),
    );

    let animate = ui.animates();
    let mut last_draw = Instant::now() - Duration::from_secs(1);
    let mut drew_bar = false;
    let mut stdout = std::io::stdout();

    let result = runtime::install(|event| match event {
        runtime::RuntimeInstallEvent::Progress { downloaded, total } => {
            if !animate {
                return;
            }
            let done = total == Some(downloaded);
            if done || last_draw.elapsed() >= Duration::from_millis(120) {
                let fraction = total
                    .filter(|&t| t > 0)
                    .map(|t| (downloaded as f64 / t as f64).clamp(0.0, 1.0));
                let detail = match total {
                    Some(t) => format!("{} / {}", format_bytes(downloaded), format_bytes(t)),
                    None => format_bytes(downloaded),
                };
                let _ = write!(
                    stdout,
                    "\r{}\x1b[K",
                    theme::progress_bar(ui, fraction, &detail)
                );
                let _ = stdout.flush();
                drew_bar = true;
                last_draw = Instant::now();
            }
        }
        runtime::RuntimeInstallEvent::Log { .. } => {}
    })
    .await;

    if drew_bar {
        say!();
    }
    let bin = result.with_context(|| {
        format!(
            "installing the managed llama.cpp {} runtime",
            runtime::PINNED_VERSION
        )
    })?;
    say!(
        "  {} {}",
        ui.green("Engine ready:"),
        ui.cream(&format!(
            "llama.cpp {} at {}",
            runtime::PINNED_VERSION,
            bin.display()
        )),
    );
    Ok(())
}

/// Ensure a model's weights are available and launch `llama-server` for it,
/// returning the running server (kept alive for the session). Anything already
/// downloaded starts without touching the network; a catalog model with
/// nothing on disk is downloaded first, and on managed platforms the pinned
/// `llama-server` runtime is fetched automatically when absent.
pub async fn start_for(id: &str, ui: &Ui) -> Result<(LocalServer, String)> {
    // Make sure we have a working runtime before pulling multi-GB weights.
    ensure_runtime(ui).await?;

    let store = ModelStore::open().context("opening the local model store")?;
    let (model, path) = match resolve(&store, id)? {
        Runnable::Installed { model, path } => (model, path),
        Runnable::Downloadable { .. } => pull(&store, id, ui).await?,
    };

    say!(
        "  {} {}",
        ui.brown("Hitching the oxen:"),
        ui.dim(&format!("starting llama-server for {id} (loading model…)")),
    );
    // Size the served context to this machine: weights + KV cache must fit the
    // usable memory budget, capped by the model's native window.
    let profile = detect_hardware();
    let plan = store.load_plan(&model.id, profile.usable_budget);
    // Say so before loading when memory is tight, and don't load into a
    // machine that is already at its limit.
    match harness_local::memory::preflight(
        id,
        plan.footprint_bytes,
        harness_local::memory::Residency::Resident,
    ) {
        harness_local::memory::LoadAdvice::Go => {}
        harness_local::memory::LoadAdvice::Warn(why) => {
            say!("  {} {}", ui.brown("⚠ Heads up:"), ui.dim(&why));
        }
        harness_local::memory::LoadAdvice::Refuse(why) => bail!("{why}"),
    }
    let server = LocalServer::start_with_context(&path, id, plan.context, |_| {})
        .await
        .with_context(|| format!("starting llama-server for {id}"))?;
    say!(
        "  {} {}",
        ui.green("Trail is clear:"),
        ui.cream(&format!("{id} serving at {}", server.base_url())),
    );
    Ok((server, id.to_string()))
}

/// The store id of the installed local model `id` names (its store id or
/// its catalog id), or `None` when `id` isn't a model on this disk. Only an
/// *installed* model counts: a catalog id that is also a hosted model's
/// name (gpt-oss) must not be pulled out from under a cloud session.
pub(crate) fn installed_local(id: &str) -> Option<String> {
    let store = ModelStore::open().ok()?;
    match resolve_runnable(&store, id.trim()) {
        Ok(Runnable::Installed { model, .. }) => Some(model.id),
        _ => None,
    }
}

/// The session's running local model server. One at a time: a second model
/// would double the memory, so swapping drops (and stops) the old one first.
static ACTIVE: std::sync::Mutex<Option<LocalServer>> = std::sync::Mutex::new(None);

/// Keep `server` running for the session, stopping any previous one.
pub(crate) fn hold(server: LocalServer) {
    match ACTIVE.lock() {
        Ok(mut slot) => *slot = Some(server),
        // A panic mid-swap poisoned the slot: the old server's state is
        // unknown, so take the slot back and keep the new one running.
        Err(poisoned) => {
            eprintln!("note: the local model slot was poisoned; replacing it");
            *poisoned.into_inner() = Some(server);
        }
    }
}

/// The local model this session is serving right now: its id, base URL and
/// context size. `None` when no server is held, or it has exited.
pub(crate) fn serving() -> Option<(String, String, usize)> {
    let mut slot = ACTIVE.lock().ok()?;
    let server = slot.as_mut()?;
    server.is_alive().then(|| {
        (
            server.model_id().to_string(),
            server.base_url().to_string(),
            server.context_size() as usize,
        )
    })
}

/// Stop the session's local model server, if one runs (before starting
/// another, and at exit).
pub(crate) fn release() {
    let old = match ACTIVE.lock() {
        Ok(mut slot) => slot.take(),
        Err(poisoned) => poisoned.into_inner().take(),
    };
    drop(old);
}

/// [`installed_local`] as a yes/no, remembered per id: the pinned meter
/// asks on every repaint and the answer doesn't change mid-session.
pub(crate) fn is_local(id: &str) -> bool {
    static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, bool>>> =
        std::sync::OnceLock::new();
    let seen = SEEN.get_or_init(Default::default);
    if let Ok(cache) = seen.lock() {
        if let Some(&known) = cache.get(id) {
            return known;
        }
    }
    let local = installed_local(id).is_some();
    if let Ok(mut cache) = seen.lock() {
        cache.insert(id.to_string(), local);
    }
    local
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[tokio::test]
    async fn ensure_runtime_skips_install_when_binary_already_exists() {
        let called = AtomicBool::new(false);
        ensure_runtime_with(
            || Some(PathBuf::from("/existing/llama-server")),
            || true,
            || async {
                called.store(true, Ordering::SeqCst);
                Ok(())
            },
        )
        .await
        .unwrap();
        assert!(!called.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn ensure_runtime_auto_installs_when_missing_and_platform_is_managed() {
        let called = AtomicBool::new(false);
        ensure_runtime_with(
            || None,
            || true,
            || async {
                called.store(true, Ordering::SeqCst);
                Ok(())
            },
        )
        .await
        .unwrap();
        assert!(called.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn ensure_runtime_bails_with_hint_when_platform_is_unmanaged() {
        let called = AtomicBool::new(false);
        let err = ensure_runtime_with(
            || None,
            || false,
            || async {
                called.store(true, Ordering::SeqCst);
                Ok(())
            },
        )
        .await
        .unwrap_err();
        assert!(!called.load(Ordering::SeqCst));
        assert!(err.to_string().contains("llama-server isn't installed"));
    }

    #[tokio::test]
    async fn ensure_runtime_surfaces_install_failures() {
        let err = ensure_runtime_with(
            || None,
            || true,
            || async { anyhow::bail!("network unreachable") },
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("network unreachable"));
    }
}
