//! FolderFox Semantic Search plugin (`folderfox-plugin-semantic`).
//!
//! Speaks `folderfox_plugin` JSON-lines over stdin/stdout, downloads
//! EmbeddingGemma 2 + `llama.cpp` on demand with SHA-256 verification,
//! indexes user folders incrementally into a pure-Rust vector store, and
//! serves low-latency `ToPlugin::Search` queries.

mod config;
mod extract;
mod models;
mod runtime;
mod store;

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock, Weak};
use std::time::{Duration, Instant, UNIX_EPOCH};

use folderfox_plugin::{FromPlugin, Job, Phase, ToPlugin, receive, send};
use walkdir::WalkDir;

use crate::config::Config;
use crate::extract::ExtractedItem;
use crate::models::JobControl;
use crate::runtime::EmbedRuntime;
use crate::store::{IndexedFile, VectorStore};

static JOB_SEQ: AtomicU64 = AtomicU64::new(1);

struct SearchRequest {
    id: u64,
    query: String,
    root: Option<PathBuf>,
    limit: usize,
}

struct State {
    cfg: RwLock<Config>,
    store: RwLock<VectorStore>,
    runtime: Mutex<EmbedRuntime>,
    jobs: Mutex<HashMap<String, Arc<JobControl>>>,
    /// Only one indexing job works on the store at a time.
    index_lock: Mutex<()>,
    /// Last time the plugin received work or finished a unit of it.
    last_activity: Mutex<Instant>,
    search_pending: Mutex<Option<SearchRequest>>,
    search_wake: Condvar,
    search_busy: AtomicBool,
    /// Number of `ToPlugin` messages read so far, reported with `Idle`.
    seen: Arc<AtomicU64>,
}

const INDEX_JOB_PREFIX: &str = "sem-idx-";

impl State {
    fn new(cfg: Config, seen: Arc<AtomicU64>) -> Self {
        let store = VectorStore::load(&cfg.index_path());
        Self {
            cfg: RwLock::new(cfg),
            store: RwLock::new(store),
            runtime: Mutex::new(EmbedRuntime::new()),
            jobs: Mutex::new(HashMap::new()),
            index_lock: Mutex::new(()),
            last_activity: Mutex::new(Instant::now()),
            search_pending: Mutex::new(None),
            search_wake: Condvar::new(),
            search_busy: AtomicBool::new(false),
            seen,
        }
    }

    fn clear_index(&self) -> String {
        let cfg = read_or_recover(&self.cfg).clone();
        let busy = cfg.t(
            "Finish or cancel indexing before clearing the index.",
            "Завершите или отмените индексацию перед очисткой индекса.",
        );
        // Never block the IPC thread behind a paused job: it must handle
        // Resume/Cancel. Jobs are registered before their workers start.
        let _guard = match self.index_lock.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return busy.into(),
        };
        if lock_or_recover(&self.jobs).keys().any(|id| id.starts_with(INDEX_JOB_PREFIX)) {
            return busy.into();
        }
        match write_or_recover(&self.store).clear_disk(&cfg.index_path()) {
            Ok(()) => cfg.t("Semantic index cleared.", "Индекс умного поиска очищен.").into(),
            Err(e) => format!("{}: {e}", cfg.t("Could not clear semantic index", "Не удалось очистить индекс умного поиска")),
        }
    }
}

fn lock_or_recover<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn read_or_recover<T>(l: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    l.read().unwrap_or_else(|e| e.into_inner())
}

fn write_or_recover<T>(l: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    l.write().unwrap_or_else(|e| e.into_inner())
}

fn touch(st: &State) {
    *lock_or_recover(&st.last_activity) = Instant::now();
}

fn main() {
    let mut state: Option<Arc<State>> = None;
    let seen = Arc::new(AtomicU64::new(0));

    receive(|msg| {
        seen.fetch_add(1, Ordering::SeqCst);
        if let Some(st) = &state {
            touch(st);
        }
        match msg {
            ToPlugin::Hello { lang, data, ffmpeg, settings, .. } => {
                let cfg = Config::from_hello(lang, data, ffmpeg, &settings);
                let st = Arc::new(State::new(cfg, seen.clone()));
                let idle_st = Arc::downgrade(&st);
                std::thread::spawn(move || {
                    while let Some(st) = idle_st.upgrade() {
                        std::thread::sleep(Duration::from_secs(30));
                        if let Ok(mut rt) = st.runtime.try_lock() {
                            rt.stop_if_idle();
                        }
                    }
                });
                let search_st = Arc::downgrade(&st);
                std::thread::spawn(move || search_worker(search_st));
                let notify_st = Arc::downgrade(&st);
                std::thread::spawn(move || idle_notify(notify_st));
                state = Some(st);
            }
            ToPlugin::Settings { settings } => {
                if let Some(st) = &state {
                    write_or_recover(&st.cfg).apply(&settings);
                }
            }
            ToPlugin::Pause { job, on } => {
                if let Some(st) = &state {
                    if let Some(ctl) = lock_or_recover(&st.jobs).get(&job) {
                        ctl.paused.store(on, Ordering::Relaxed);
                    }
                }
            }
            ToPlugin::Cancel { job } => {
                if let Some(st) = &state {
                    if let Some(ctl) = lock_or_recover(&st.jobs).get(&job) {
                        ctl.cancelled.store(true, Ordering::Relaxed);
                    }
                }
            }
            ToPlugin::Run { action, dir, paths, .. } => {
                let Some(st) = state.clone() else { return };
                match action.as_str() {
                    "download-model" => spawn_download(st),
                    "index-folder" => {
                        let targets = collect_targets(dir, paths);
                        if !targets.is_empty() {
                            save_extra_folders(&read_or_recover(&st.cfg), &targets);
                            spawn_index(st, targets);
                        }
                    }
                    "reindex-all" => {
                        let targets = all_configured_folders(&read_or_recover(&st.cfg));
                        if targets.is_empty() {
                            let cfg = read_or_recover(&st.cfg);
                            send(&FromPlugin::Say {
                                text: cfg
                                    .t(
                                        "No folders configured yet. Right-click a folder and choose \"Index this folder\" or add paths in plugin settings.",
                                        "Папки для индексации не выбраны. Нажмите ПКМ на папке → «Индексировать папку» или укажите пути в настройках плагина.",
                                    )
                                    .into(),
                            });
                        } else {
                            spawn_index(st, targets);
                        }
                    }
                    "clear-index" => {
                        send(&FromPlugin::Say { text: st.clear_index() });
                    }
                    _ => {}
                }
            }
            ToPlugin::Search { id, query, root, limit } => {
                let Some(st) = state.clone() else {
                    send(&FromPlugin::SearchResults { id, items: Vec::new(), error: "plugin not initialized".into() });
                    return;
                };
                touch(&st);
                {
                    let mut pending = lock_or_recover(&st.search_pending);
                    *pending = Some(SearchRequest { id, query, root, limit });
                }
                st.search_wake.notify_one();
            }
            ToPlugin::Again { .. } | ToPlugin::Forget { .. } | ToPlugin::Wake => {}
            _ => {}
        }
    });

    if let Some(st) = state {
        for ctl in lock_or_recover(&st.jobs).values() {
            ctl.cancelled.store(true, Ordering::Relaxed);
        }
        lock_or_recover(&st.runtime).stop();
        let index_path = read_or_recover(&st.cfg).index_path();
        let mut store = write_or_recover(&st.store);
        if store.has_wal() {
            let _ = store.compact(&index_path);
        }
    }
}

/// Runs searches one at a time; newer queries replace a pending older one.
fn search_worker(st: Weak<State>) {
    loop {
        let Some(st) = st.upgrade() else { return };
        let req = {
            let mut pending = lock_or_recover(&st.search_pending);
            loop {
                if let Some(req) = pending.take() {
                    break req;
                }
                pending = st.search_wake.wait(pending).unwrap_or_else(|e| e.into_inner());
            }
        };
        st.search_busy.store(true, Ordering::SeqCst);
        touch(&st);
        handle_search(st.clone(), req.id, req.query, req.root, req.limit);
        touch(&st);
        st.search_busy.store(false, Ordering::SeqCst);
    }
}

/// Tells the host when the plugin has had nothing to do for a while, so it
/// can stop the process (and update the plugin while it is not running).
fn idle_notify(st: Weak<State>) {
    loop {
        std::thread::sleep(Duration::from_secs(15));
        let Some(st) = st.upgrade() else { return };
        let quiet = lock_or_recover(&st.last_activity).elapsed();
        if quiet < runtime::IDLE_TIMEOUT {
            continue;
        }
        let busy = !lock_or_recover(&st.jobs).is_empty()
            || st.search_busy.load(Ordering::SeqCst)
            || lock_or_recover(&st.search_pending).is_some();
        if busy {
            continue;
        }
        let seen = st.seen.load(Ordering::SeqCst);
        if !send(&FromPlugin::Idle { seen }) {
            return;
        }
        // If the host kept us because a message raced in, try again later.
        std::thread::sleep(Duration::from_secs(5));
    }
}

fn handle_search(st: Arc<State>, id: u64, query: String, root: Option<PathBuf>, limit: usize) {
    let cfg = read_or_recover(&st.cfg).clone();
    let trimmed = query.trim();
    if trimmed.is_empty() {
        send(&FromPlugin::SearchResults { id, items: Vec::new(), error: String::new() });
        return;
    }
    if read_or_recover(&st.store).chunk_count() == 0 {
        send(&FromPlugin::SearchResults {
            id,
            items: Vec::new(),
            error: cfg
                .t(
                    "Index is empty. Right-click a folder -> \"Index this folder for semantic search\".",
                    "Индекс пуст. Нажмите ПКМ на папке → «Индексировать папку для умного поиска».",
                )
                .into(),
        });
        return;
    }
    let query_vec = {
        let mut rt = lock_or_recover(&st.runtime);
        rt.embed_query(&cfg, trimmed)
    };
    match query_vec {
        Ok(vec) => {
            let items = read_or_recover(&st.store).search(&vec, root.as_deref(), limit.clamp(1, 200));
            send(&FromPlugin::SearchResults { id, items, error: String::new() });
        }
        Err(error) => {
            send(&FromPlugin::SearchResults { id, items: Vec::new(), error });
        }
    }
}

fn spawn_download(st: Arc<State>) {
    let job_id = format!("sem-dl-{}", JOB_SEQ.fetch_add(1, Ordering::Relaxed));
    let ctl = Arc::new(JobControl::default());
    lock_or_recover(&st.jobs).insert(job_id.clone(), ctl.clone());
    touch(&st);
    std::thread::spawn(move || {
        let cfg = read_or_recover(&st.cfg).clone();
        let title = cfg.t("Downloading EmbeddingGemma 2 + llama.cpp", "Загрузка EmbeddingGemma 2 + llama.cpp").to_string();
        let dest = cfg.models_dir();
        report_job(&job_id, &title, &dest, Phase::Running, 0, 0, cfg.t("Preparing…", "Подготовка…"), "");

        let res = models::ensure_assets(&cfg, &ctl, |done, total, note| {
            let phase = if ctl.paused.load(Ordering::Relaxed) { Phase::Paused } else { Phase::Running };
            report_job(&job_id, &title, &dest, phase, done, total, note, "");
        });
        finish_job(&st, &job_id, &title, &dest, &ctl, res);
    });
}

fn spawn_index(st: Arc<State>, targets: Vec<PathBuf>) {
    let job_id = format!("{INDEX_JOB_PREFIX}{}", JOB_SEQ.fetch_add(1, Ordering::Relaxed));
    let ctl = Arc::new(JobControl::default());
    lock_or_recover(&st.jobs).insert(job_id.clone(), ctl.clone());
    touch(&st);
    std::thread::spawn(move || {
        let cfg = read_or_recover(&st.cfg).clone();
        let dest = targets.first().cloned().unwrap_or_else(|| cfg.data.clone());
        let title = cfg.t("Semantic indexing", "Индексация умного поиска").to_string();
        // Only one indexing job at a time; others wait here.
        let _index_one = lock_or_recover(&st.index_lock);
        report_job(&job_id, &title, &dest, Phase::Running, 0, 0, cfg.t("Checking model…", "Проверка модели…"), "");

        // 1. Ensure model & runtime exist (downloads automatically if missing).
        if let Err(e) = models::ensure_assets(&cfg, &ctl, |done, total, note| {
            report_job(&job_id, &title, &dest, Phase::Running, done, total, note, "");
        }) {
            finish_job(&st, &job_id, &title, &dest, &ctl, Err(e));
            return;
        }

        // 2. Discover candidate files.
        let mut files: Vec<(PathBuf, u64, u64)> = Vec::new();
        for root in &targets {
            if !root.is_dir() {
                continue;
            }
            for entry in WalkDir::new(root)
                .follow_links(false)
                .into_iter()
                .filter_entry(|e| {
                    if e.depth() == 0 {
                        return true;
                    }
                    if e.file_type().is_dir() {
                        let name = e.file_name().to_string_lossy().to_lowercase();
                        return !cfg.exclude.contains(&name);
                    }
                    true
                })
                .flatten()
            {
                if ctl.cancelled.load(Ordering::Relaxed) {
                    finish_job(&st, &job_id, &title, &dest, &ctl, Err("cancelled".into()));
                    return;
                }
                if !entry.file_type().is_file() {
                    continue;
                }
                let p = entry.path();
                let Some(ext) = p.extension().and_then(|e| e.to_str()) else { continue };
                if extract::classify_extension(&ext.to_ascii_lowercase()).is_none() {
                    continue;
                }
                let Ok(meta) = entry.metadata() else { continue };
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                files.push((p.to_path_buf(), meta.len(), mtime));
            }
        }

        // Prune deleted files under these roots and compact if anything was removed.
        let index_path = cfg.index_path();
        let mut save_res: Result<(), String> = Ok(());
        {
            let mut store = write_or_recover(&st.store);
            let mut pruned = false;
            for root in &targets {
                if root.is_dir() && store.prune_missing_under(root) {
                    pruned = true;
                }
            }
            if pruned {
                if let Err(e) = store.compact(&index_path) {
                    save_res = Err(e);
                }
            }
        }

        let total = files.len() as u64;
        let mut indexed = 0u64;
        let mut failed = 0u64;

        for (i, (path, size, mtime)) in files.iter().enumerate() {
            if save_res.is_err() {
                break;
            }
            if let Err(e) = ctl.wait_if_paused() {
                finish_job(&st, &job_id, &title, &dest, &ctl, Err(e));
                return;
            }
            // Skip Windows online-only cloud placeholders BEFORE `needs_index` / upsert
            // so we neither trigger cloud recall nor record empty chunks that would
            // permanently prevent indexing after the user downloads the file locally.
            if extract::is_cloud_placeholder_path(path) {
                continue;
            }
            let done = (i + 1) as u64;
            if !read_or_recover(&st.store).needs_index(path, *size, *mtime) {
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            report_job(&job_id, &title, &dest, Phase::Running, done, total, name, "");

            let extracted = extract::extract_file(path, *size, cfg.include_media, cfg.ffmpeg.as_deref())
                .filter(|e| !e.items.is_empty());
            let Some(extracted) = extracted else {
                // The changed file now yields nothing: drop stale chunks but
                // remember its new (size, mtime) so it is not scanned forever.
                let kind = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .and_then(|e| extract::classify_extension(&e.to_ascii_lowercase()))
                    .unwrap_or("text");
                if let Err(e) = write_or_recover(&st.store).upsert_file_wal(
                    &index_path,
                    IndexedFile {
                        path: path.clone(),
                        size: *size,
                        mtime_secs: *mtime,
                        kind: kind.to_string(),
                    },
                    Vec::new(),
                ) {
                    save_res = Err(e);
                    break;
                }
                continue;
            };
            let file = IndexedFile {
                path: path.clone(),
                size: *size,
                mtime_secs: *mtime,
                kind: extracted.kind.to_string(),
            };
            match index_file(&st.store, &index_path, file, extracted.items, |item| {
                ctl.wait_if_paused()?;
                let mut rt = lock_or_recover(&st.runtime);
                match item {
                    ExtractedItem::Text { title, text, .. } => rt.embed_document(&cfg, title, text),
                    ExtractedItem::Image { jpeg, fallback_text, .. } => rt
                        .embed_image(&cfg, jpeg)
                        .or_else(|_| rt.embed_document(&cfg, name, fallback_text)),
                }
            }) {
                Ok(()) => indexed += 1,
                Err(_) if ctl.cancelled.load(Ordering::Relaxed) => {
                    finish_job(&st, &job_id, &title, &dest, &ctl, Err("cancelled".into()));
                    return;
                }
                Err(IndexError::Store(e)) => {
                    save_res = Err(e);
                    break;
                }
                Err(IndexError::Embed(e)) => {
                    eprintln!("semantic: skip {}: {e}", path.display());
                    failed += 1;
                }
            }
        }

        if let Ok(()) = &save_res {
            let total_files = read_or_recover(&st.store).file_count();
            send(&FromPlugin::Say {
                text: if cfg.is_ru() {
                    if failed == 0 {
                        format!("Индексация завершена: обновлено {indexed}, всего в индексе {total_files}.")
                    } else {
                        format!(
                            "Индексация завершена: обновлено {indexed}, пропущено с ошибками {failed}, всего в индексе {total_files}."
                        )
                    }
                } else if failed == 0 {
                    format!("Indexing finished: updated {indexed}, total indexed {total_files}.")
                } else {
                    format!(
                        "Indexing finished: updated {indexed}, skipped due to errors {failed}, total indexed {total_files}."
                    )
                },
            });
        }
        finish_job(&st, &job_id, &title, &dest, &ctl, save_res);
    });
}

/// Publish a file's new fingerprint only with a complete set of embeddings.
/// An error leaves any previous version searchable and the new one retryable.
#[derive(Debug)]
enum IndexError {
    Embed(String),
    Store(String),
}

fn index_file(
    store: &RwLock<VectorStore>,
    index_path: &Path,
    file: IndexedFile,
    items: Vec<ExtractedItem>,
    mut embed: impl FnMut(&ExtractedItem) -> Result<Vec<f32>, String>,
) -> Result<(), IndexError> {
    let mut chunks = Vec::with_capacity(items.len());
    for item in items {
        let vector = embed(&item).map_err(|e| IndexError::Embed(format!("{}: {e}", file.path.display())))?;
        let (snippet, location) = match item {
            ExtractedItem::Text { snippet, location, .. } | ExtractedItem::Image { snippet, location, .. } => (snippet, location),
        };
        chunks.push((snippet, location, vector));
    }
    write_or_recover(store)
        .upsert_file_wal(index_path, file, chunks)
        .map_err(IndexError::Store)?;
    Ok(())
}

fn report_job(id: &str, title: &str, dest: &Path, phase: Phase, done: u64, total: u64, note: &str, error: &str) {
    send(&FromPlugin::Job {
        job: Job {
            id: id.to_string(),
            title: title.to_string(),
            dest: dest.to_path_buf(),
            phase,
            done,
            total,
            note: note.to_string(),
            error: error.to_string(),
            ..Default::default()
        },
    });
}

fn finish_job(st: &State, id: &str, title: &str, dest: &Path, ctl: &JobControl, res: Result<(), String>) {
    lock_or_recover(&st.jobs).remove(id);
    touch(st);
    match res {
        Ok(()) => report_job(id, title, dest, Phase::Done, 1, 1, "", ""),
        Err(_) if ctl.cancelled.load(Ordering::Relaxed) => report_job(id, title, dest, Phase::Cancelled, 0, 0, "", ""),
        Err(e) => report_job(id, title, dest, Phase::Failed, 0, 0, "", &e),
    }
}

fn collect_targets(dir: Option<PathBuf>, paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = paths.into_iter().filter(|p| p.is_dir()).collect();
    if out.is_empty() {
        if let Some(d) = dir.filter(|p| p.is_dir()) {
            out.push(d);
        }
    }
    out
}

fn save_extra_folders(cfg: &Config, added: &[PathBuf]) {
    let path = cfg.extra_folders_path();
    let mut set: BTreeSet<PathBuf> = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    for p in added {
        set.insert(p.clone());
    }
    if let Ok(json) = serde_json::to_string_pretty(&set) {
        let _ = fs::write(&path, json);
    }
}

fn all_configured_folders(cfg: &Config) -> Vec<PathBuf> {
    let mut set: BTreeSet<PathBuf> = cfg.folders.iter().cloned().collect();
    if let Ok(s) = fs::read_to_string(cfg.extra_folders_path()) {
        if let Ok(extra) = serde_json::from_str::<BTreeSet<PathBuf>>(&s) {
            set.extend(extra);
        }
    }
    set.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_refuses_running_and_queued_indexing_and_reports_disk_errors() {
        let data = std::env::temp_dir().join(format!("ff-sem-clear-{}", std::process::id()));
        fs::create_dir_all(&data).unwrap();
        let cfg = Config::from_hello("en".into(), data.clone(), None, &Default::default());
        let index = cfg.index_path();
        let st = State::new(cfg, Arc::default());
        fs::write(&index, b"saved").unwrap();
        {
            let _running = lock_or_recover(&st.index_lock);
            assert!(st.clear_index().contains("cancel indexing"));
        }
        lock_or_recover(&st.jobs).insert(format!("{INDEX_JOB_PREFIX}1"), Arc::default());
        assert!(st.clear_index().contains("cancel indexing"));
        assert_eq!(fs::read(&index).unwrap(), b"saved");
        lock_or_recover(&st.jobs).clear();
        assert_eq!(st.clear_index(), "Semantic index cleared.");
        assert!(!index.exists());
        fs::create_dir(&index).unwrap();
        assert!(st.clear_index().starts_with("Could not clear"));
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn failed_embeddings_never_publish_a_partial_file() {
        let dir = std::env::temp_dir().join(format!("ff-sem-embed-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let index = dir.join("index.bin");
        let store = RwLock::new(VectorStore::new(1));
        let mut file = IndexedFile { path: dir.join("file.txt"), size: 10, mtime_secs: 1, kind: "text".into() };
        let items = extract::chunk_text("file", &"word\n".repeat(500));
        assert!(items.len() > 1);
        index_file(&store, &index, file.clone(), items.clone(), |_| Ok(vec![1.0])).unwrap();
        file.size += 1;
        for fail_at in [0, 1] {
            let mut calls = 0;
            let error = index_file(&store, &index, file.clone(), items.clone(), |_| {
                calls += 1;
                if calls > fail_at { Err("embedding failed".into()) } else { Ok(vec![1.0]) }
            }).unwrap_err();
            assert!(matches!(error, IndexError::Embed(ref msg) if msg.contains("embedding failed")));
            let current = read_or_recover(&store);
            assert_eq!(current.chunk_count(), items.len());
            assert!(current.needs_index(&file.path, file.size, file.mtime_secs));
            assert_eq!(current.wal_record_count(), 1);
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
