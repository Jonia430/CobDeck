//! In-memory index for one watched root. Paths are populated without opening
//! files. Content searches lazily add a bounded trigram signature and (when
//! space permits) decoded text. Neither queries nor file contents go to disk.
//!
//! A signature can only rule a file OUT. The ordinary matcher still verifies
//! every candidate, including regexes, Unicode folds and hash collisions.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use cob_fs::Cancellation;
use regex_syntax::hir::literal::Extractor;

use crate::{
    FindResponse, MAX_FILE_BYTES, SearchError, SearchOptions, SearchResponse, affects_search,
    build_walker, is_binary,
};

const MAX_PATHS: usize = 200_000;
const MAX_PATH_BYTES: usize = 16 * 1024 * 1024;
const MAX_SIGNATURE_BYTES: usize = 24 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 24 * 1024 * 1024;
const MAX_DIRTY: usize = 2048;
// Bound staleness even on file systems which occasionally lose events.
const MAX_AGE: Duration = Duration::from_secs(300);

/// Keep one instance per workspace, shared by the host's search workers.
/// The owner forwards watcher events to invalidate() for the index's lifetime.
pub struct SearchIndex {
    root: PathBuf,
    state: Mutex<State>,
    memory: Arc<Memory>,
}

#[derive(Default)]
struct Memory {
    signatures: AtomicUsize,
    text: AtomicUsize,
    #[cfg(test)]
    reads: AtomicUsize,
    #[cfg(test)]
    walks: AtomicUsize,
}

#[derive(Default)]
struct State {
    generation: u64,
    snapshot: Option<Arc<Catalog>>,
    dirty: HashSet<String>,
    structural: bool,
}

struct Catalog {
    built: Instant,
    hidden: bool,
    use_gitignore: bool,
    include: Vec<String>,
    exclude: Vec<String>,
    // Remember a too-large scope so future queries stream immediately
    // instead of repeatedly building and discarding a partial catalog.
    oversized: bool,
    files: Vec<Arc<File>>,
}

impl Catalog {
    fn matches(&self, options: &SearchOptions) -> bool {
        self.hidden == options.hidden
            && self.use_gitignore == options.use_gitignore
            && self.include == options.include
            && self.exclude == options.exclude
            && self.built.elapsed() < MAX_AGE
    }

    fn lookup(&self, path: &str) -> Option<usize> {
        self.files
            .binary_search_by(|file| file.path.as_ref().cmp(path))
            .ok()
    }
}

pub(super) struct File {
    pub path: Box<str>,
    cached: OnceLock<Cached>,
}

impl File {
    fn new(path: &str) -> Arc<Self> {
        Arc::new(Self {
            path: path.into(),
            cached: OnceLock::new(),
        })
    }
}

enum Cached {
    Skip,
    Indexed(Document),
}

struct Document {
    memory: Arc<Memory>,
    signature: Box<[u64]>,
    text: Option<Arc<str>>,
}

impl Drop for Document {
    fn drop(&mut self) {
        self.memory
            .signatures
            .fetch_sub(self.signature.len() * 8, Relaxed);
        if let Some(text) = &self.text {
            self.memory.text.fetch_sub(text.len(), Relaxed);
        }
    }
}

fn reserve(counter: &AtomicUsize, bytes: usize, cap: usize) -> bool {
    counter
        .try_update(Relaxed, Relaxed, |used| {
            (used + bytes <= cap).then_some(used + bytes)
        })
        .is_ok()
}

impl SearchIndex {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            state: Mutex::default(),
            memory: Arc::default(),
        }
    }

    pub fn search(
        &self,
        query: &str,
        options: &SearchOptions,
        cancel: Option<&Cancellation>,
    ) -> Result<SearchResponse, SearchError> {
        crate::search_impl(&self.root, query, options, cancel, Some(self))
    }

    pub fn find(
        &self,
        query: &str,
        options: &SearchOptions,
        cancel: Option<&Cancellation>,
    ) -> Result<FindResponse, SearchError> {
        crate::find_impl(&self.root, query, options, cancel, Some(self))
    }

    /// Queue changes without doing I/O or waiting for a running scan. For
    /// writes to existing files only their cached content needs replacement.
    pub fn invalidate(&self, paths: &[String], structural: bool, overflow: bool) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut reset = overflow;
        for path in paths {
            if !affects_search(path) {
                continue;
            }
            if path.is_empty() || state.dirty.len() >= MAX_DIRTY || crate::is_ignore_rule(path) {
                reset = true;
                break;
            }
            state.dirty.insert(path.replace('\\', "/"));
            state.structural |= structural;
        }
        if reset {
            state.snapshot = None;
            state.dirty.clear();
            state.structural = false;
        }
        if reset || !state.dirty.is_empty() {
            state.generation = state.generation.wrapping_add(1);
        }
    }

    fn catalog(
        &self,
        root: &Path,
        options: &SearchOptions,
        stop: &impl Fn() -> bool,
    ) -> Option<Arc<Catalog>> {
        if options.refresh_index {
            self.invalidate(&[], false, true);
        }
        let (generation, previous, dirty, structural) = {
            let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let previous = state
                .snapshot
                .as_ref()
                .filter(|catalog| catalog.matches(options))
                .cloned();
            if previous.as_ref().is_some_and(|catalog| catalog.oversized) {
                return None;
            }
            if previous.is_some() && state.dirty.is_empty() {
                return previous;
            }
            (
                state.generation,
                previous,
                state.dirty.clone(),
                state.structural,
            )
        };

        // Readers retain immutable snapshots. A watcher event during this
        // build prevents publication and will be processed by the next query.
        let mut oversized = false;
        let (files, built) = if let Some(old) = previous.as_ref().filter(|_| !structural) {
            let mut files = old.files.clone();
            for path in &dirty {
                if let Some(i) = old.lookup(path) {
                    files[i] = File::new(path);
                }
            }
            (files, old.built)
        } else {
            #[cfg(test)]
            self.memory.walks.fetch_add(1, Relaxed);
            let mut files = Vec::new();
            let mut bytes = 0;
            for entry in build_walker(root, options).build() {
                if stop() {
                    return None;
                }
                let Ok(entry) = entry else { continue };
                if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                    continue;
                }
                let Some(path) = relative_path(root, entry.path()) else {
                    continue;
                };
                bytes += path.len();
                // Very large trees use the bounded streaming search instead.
                if files.len() == MAX_PATHS || bytes > MAX_PATH_BYTES {
                    oversized = true;
                    files = Vec::new();
                    break;
                }
                let reused = previous.as_ref().and_then(|old| {
                    let i = old.lookup(&path)?;
                    if dirty.contains(&path)
                        || path
                            .match_indices('/')
                            .any(|(n, _)| dirty.contains(&path[..n]))
                    {
                        return None;
                    }
                    Some(old.files[i].clone())
                });
                files.push(reused.unwrap_or_else(|| File::new(&path)));
            }
            files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
            (
                files,
                previous.as_ref().map_or_else(Instant::now, |old| old.built),
            )
        };
        let catalog = Arc::new(Catalog {
            built,
            files,
            oversized,
            hidden: options.hidden,
            use_gitignore: options.use_gitignore,
            include: options.include.clone(),
            exclude: options.exclude.clone(),
        });
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if generation == state.generation && !stop() {
            state.snapshot = Some(catalog.clone());
            state.dirty.clear();
            state.structural = false;
        }
        (!oversized).then_some(catalog)
    }
}

fn relative_path(root: &Path, path: &Path) -> Option<String> {
    // Re-opening a cached path must address the exact entry we visited.
    // The workspace API uses UTF-8 slash paths; a Unix backslash is a
    // literal filename character, not a separator.
    let path = path.strip_prefix(root).ok()?.to_str()?;
    if !cfg!(windows) && path.contains('\\') {
        return None;
    }
    Some(path.replace('\\', "/"))
}

/// The stateless API and oversized workspaces stream through the same matcher.
pub(super) fn visit(
    root: &Path,
    options: &SearchOptions,
    index: Option<&SearchIndex>,
    stop: impl Fn() -> bool,
    mut visit_file: impl FnMut(&str) -> bool,
) {
    if let Some(catalog) = index.and_then(|index| index.catalog(root, options, &stop)) {
        for file in &catalog.files {
            if stop() || !visit_file(&file.path) {
                break;
            }
        }
    } else if !stop() {
        for entry in build_walker(root, options).build().flatten() {
            if stop() {
                break;
            }
            if entry.file_type().is_some_and(|kind| kind.is_file())
                && let Some(path) = relative_path(root, entry.path())
                && !visit_file(&path)
            {
                break;
            }
        }
    }
}

pub(super) enum Source {
    Skip,
    Rejected,
    Text(Arc<str>),
}

/// Read ahead only while building a cold content index. Bounded channels
/// preserve deterministic path order and backpressure. Dropping receivers on
/// cancellation or the hit cap stops the workers after at most one more read.
pub(super) fn visit_content(
    root: &Path,
    options: &SearchOptions,
    index: Option<&SearchIndex>,
    filter: &Filter,
    stop: impl Fn() -> bool + Sync,
    mut process: impl FnMut(&str, Source) -> bool,
) {
    let Some(catalog) = index.and_then(|index| index.catalog(root, options, &stop)) else {
        visit(root, options, None, &stop, |path| {
            process(path, content(root, path, None, None, filter))
        });
        return;
    };
    let files = &catalog.files;
    let load = |file: &File| content(root, &file.path, index, Some(file), filter);
    let cold = files.len() >= 256
        && options.max_files >= 256
        && files
            .iter()
            .rev()
            .take(64)
            .filter(|f| f.cached.get().is_none())
            .count()
            >= 32;
    let lanes = if cold {
        std::thread::available_parallelism().map_or(1, |n| n.get().min(4))
    } else {
        1
    };
    std::thread::scope(|scope| {
        let readers = (1..lanes)
            .map(|lane| {
                let (sender, receiver) = std::sync::mpsc::sync_channel(1);
                let stop = &stop;
                let load = &load;
                std::thread::Builder::new()
                    .name("cob-search-read".into())
                    .spawn_scoped(scope, move || {
                        for file in files.iter().skip(lane).step_by(lanes) {
                            if stop() || sender.send(load(file)).is_err() {
                                break;
                            }
                        }
                    })
                    .ok()
                    .map(|_| receiver)
            })
            .collect::<Vec<_>>();
        for (i, file) in files.iter().enumerate() {
            if stop() {
                break;
            }
            let source = match i % lanes {
                0 => load(file),
                lane => readers[lane - 1]
                    .as_ref()
                    .and_then(|rx| rx.recv().ok())
                    .unwrap_or_else(|| load(file)),
            };
            if stop() || !process(&file.path, source) {
                break;
            }
        }
    });
}

fn content(
    root: &Path,
    relative: &str,
    index: Option<&SearchIndex>,
    file: Option<&File>,
    filter: &Filter,
) -> Source {
    if let Some(cached) = file.and_then(|file| file.cached.get()) {
        let Cached::Indexed(doc) = cached else {
            return Source::Skip;
        };
        if !filter.accepts(&doc.signature) {
            return Source::Rejected;
        }
        if let Some(text) = &doc.text {
            return Source::Text(text.clone());
        }
    }
    let path = root.join(relative);
    let Ok(metadata) = path.symlink_metadata() else {
        return Source::Skip;
    };
    if !metadata.is_file() {
        return Source::Skip;
    }
    let skip = || {
        if let Some(file) = file {
            let _ = file.cached.set(Cached::Skip);
        }
        Source::Skip
    };
    if metadata.len() > MAX_FILE_BYTES {
        return skip();
    }
    // A directory in a cached path could have been replaced with a link
    // between a watcher event and its delivery.
    if file.is_some() && !path.canonicalize().is_ok_and(|p| p.starts_with(root)) {
        return Source::Skip;
    }
    #[cfg(test)]
    if let Some(index) = index {
        index.memory.reads.fetch_add(1, Relaxed);
    }
    // A file may grow after the metadata check. Keep the read itself bounded.
    let Ok(input) = fs::File::open(path) else {
        return Source::Skip;
    };
    let mut bytes = Vec::with_capacity(metadata.len() as usize + 1);
    if input
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return Source::Skip;
    }
    if bytes.len() as u64 > MAX_FILE_BYTES || is_binary(&bytes) {
        return skip();
    }
    let text: Arc<str> = cob_fs::decode_text(&bytes, cob_fs::detect_encoding(&bytes)).into();
    if let (Some(index), Some(file)) = (index, file) {
        file.cached.get_or_init(|| {
            let memory = index.memory.clone();
            let size = (text.len() / 4).next_power_of_two().clamp(64, 8192);
            let mut signature = if reserve(&memory.signatures, size, MAX_SIGNATURE_BYTES) {
                vec![0u64; size / 8].into_boxed_slice()
            } else {
                Box::default()
            };
            if !signature.is_empty() {
                let mask = signature.len() * 64 - 1;
                for gram in text.as_bytes().windows(3) {
                    let bit = hash(gram) & mask;
                    signature[bit / 64] |= 1 << (bit % 64);
                }
            }
            let text = reserve(&memory.text, text.len(), MAX_TEXT_BYTES).then(|| text.clone());
            Cached::Indexed(Document {
                memory,
                signature,
                text,
            })
        });
    }
    Source::Text(text)
}

fn hash(bytes: &[u8]) -> usize {
    let n = u32::from_le_bytes([
        bytes[0].to_ascii_lowercase(),
        bytes[1].to_ascii_lowercase(),
        bytes[2].to_ascii_lowercase(),
        0,
    ]);
    (n.wrapping_mul(0x9e37_79b1) >> 16) as usize
}

/// A disjunction of required prefixes from the same regex grammar as the
/// verifier. Unicode case folding can produce multiple alternatives (K/K).
/// If any branch lacks a guaranteed trigram we simply verify all candidates.
#[derive(Default)]
pub(super) struct Filter(Vec<Vec<usize>>);

impl Filter {
    pub fn new(pattern: &str, insensitive: bool, multiline: bool) -> Self {
        let Ok(hir) = regex_syntax::ParserBuilder::new()
            .case_insensitive(insensitive)
            .dot_matches_new_line(multiline)
            .build()
            .parse(pattern)
        else {
            return Self::default();
        };
        let prefixes = Extractor::new()
            .limit_total(64)
            .limit_literal_len(48)
            .extract(&hir);
        let Some(literals) = prefixes.literals() else {
            return Self::default();
        };
        let mut filters = Vec::new();
        for literal in literals {
            if literal.as_bytes().len() < 3 {
                return Self::default();
            }
            let grams = literal.as_bytes().windows(3).map(hash).collect::<Vec<_>>();
            if !filters.contains(&grams) {
                filters.push(grams);
            }
        }
        Self(filters)
    }

    fn accepts(&self, signature: &[u64]) -> bool {
        if signature.is_empty() || self.0.is_empty() {
            return true;
        }
        let mask = signature.len() * 64 - 1;
        self.0.iter().any(|grams| {
            grams.iter().all(|&gram| {
                let bit = gram & mask;
                signature[bit / 64] & (1 << (bit % 64)) != 0
            })
        })
    }
}

#[cfg(test)]
mod tests;
