use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::SystemTime;
use walkdir::WalkDir;

/// Maximum number of directories kept in the lightweight in-memory cache.
const MAX_CACHED_DIRS: usize = 512;

/// Available sort orders for directory entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SortOrder {
    #[default]
    NameAsc,
    NameDesc,
    LastModified,
    FirstModified,
    Size,
    Type,
}

impl SortOrder {
    /// Human-readable label displayed in the Options popover.
    pub fn label(&self) -> &'static str {
        match self {
            Self::NameAsc => "A-Z",
            Self::NameDesc => "Z-A",
            Self::LastModified => "Last Modified",
            Self::FirstModified => "First Modified",
            Self::Size => "Size",
            Self::Type => "Type",
        }
    }

    /// Returns all sort variants in menu order.
    pub fn all() -> &'static [SortOrder] {
        &[
            Self::NameAsc,
            Self::NameDesc,
            Self::LastModified,
            Self::FirstModified,
            Self::Size,
            Self::Type,
        ]
    }
}

/// Search scope mode toggled from the top search bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchScope {
    #[default]
    Current,
    All,
}

/// Metadata snapshot for a single file or directory.
#[derive(Debug, Clone)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
    pub extension: Option<String>,
    pub is_hidden: bool,
}

impl FileEntry {
    /// Formats the file size into human-readable units.
    pub fn formatted_size(&self) -> String {
        if self.is_dir {
            return "—".to_string();
        }
        const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
        let mut size = self.size as f64;
        let mut unit_idx = 0;
        while size >= 1024.0 && unit_idx < UNITS.len() - 1 {
            size /= 1024.0;
            unit_idx += 1;
        }
        if unit_idx == 0 {
            format!("{} B", self.size)
        } else {
            format!("{:.1} {}", size, UNITS[unit_idx])
        }
    }

    /// Formats the last-modified timestamp for the inspector panel.
    pub fn formatted_modified(&self) -> String {
        match self.modified {
            Some(time) => {
                let dt: DateTime<Local> = time.into();
                dt.format("%Y-%m-%d %H:%M").to_string()
            }
            None => "Unknown".to_string(),
        }
    }
}

/// Lightweight size-bounded directory cache that falls back to live disk reads.
#[derive(Debug, Default)]
pub struct DirCache {
    entries: HashMap<PathBuf, Vec<FileEntry>>,
    lru_order: VecDeque<PathBuf>,
}

impl DirCache {
    /// Reads a directory from cache if small and warm, otherwise scans live from disk.
    pub fn read_dir(
        &mut self,
        dir: &Path,
        sort: SortOrder,
        show_hidden: bool,
        force_refresh: bool,
    ) -> Result<Vec<FileEntry>> {
        if force_refresh {
            self.invalidate(dir);
        }

        // Serves cached entries when available.
        let raw_entries = if let Some(cached) = self.entries.get(dir) {
            cached.clone()
        } else {
            let scanned = scan_directory_live(dir)?;

            // Caches only reasonably sized directories to keep memory footprint tiny.
            if scanned.len() <= 2_000 {
                self.insert(dir.to_path_buf(), scanned.clone());
            }
            scanned
        };

        Ok(filter_and_sort(raw_entries, sort, show_hidden))
    }

    /// Removes a directory from the cache after mutations.
    pub fn invalidate(&mut self, dir: &Path) {
        self.entries.remove(dir);
        self.lru_order.retain(|p| p != dir);
    }

    /// Inserts entries while evicting the oldest directory once capacity is reached.
    fn insert(&mut self, dir: PathBuf, entries: Vec<FileEntry>) {
        if self.entries.len() >= MAX_CACHED_DIRS {
            if let Some(oldest) = self.lru_order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
        self.lru_order.push_back(dir.clone());
        self.entries.insert(dir, entries);
    }
}

/// Reads directory entries directly from the filesystem.
pub fn scan_directory_live(dir: &Path) -> Result<Vec<FileEntry>> {
    let read_dir = fs::read_dir(dir)
        .with_context(|| format!("Failed to read directory {}", dir.display()))?;

    let mut items = Vec::new();
    for entry_res in read_dir.flatten() {
        let path = entry_res.path();
        let name = entry_res.file_name().to_string_lossy().to_string();
        let is_hidden = name.starts_with('.');

        let metadata = entry_res.metadata().ok();
        let is_dir = metadata.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
        let created = metadata.as_ref().and_then(|m| m.created().ok());
        let modified = metadata.and_then(|m| m.modified().ok());
        let extension = if is_dir {
            None
        } else {
            path.extension()
                .map(|ext| ext.to_string_lossy().to_string())
        };

        items.push(FileEntry {
            name,
            path,
            extension,
            is_dir,
            is_hidden,
            size,
            created,
            modified,
        });
    }

    Ok(items)
}

/// Filters hidden items and applies the selected sort order (directories first).
pub fn filter_and_sort(
    mut entries: Vec<FileEntry>,
    sort: SortOrder,
    show_hidden: bool,
) -> Vec<FileEntry> {
    if !show_hidden {
        entries.retain(|e| !e.is_hidden);
    }

    entries.sort_by(|a, b| {
        // Keeps directories grouped ahead of files.
        match (a.is_dir, b.is_dir) {
            (true, false) => return std::cmp::Ordering::Less,
            (false, true) => return std::cmp::Ordering::Greater,
            _ => {}
        }

        match sort {
            SortOrder::NameAsc => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            SortOrder::NameDesc => b.name.to_lowercase().cmp(&a.name.to_lowercase()),
            SortOrder::LastModified => b.modified.cmp(&a.modified),
            SortOrder::FirstModified => a.modified.cmp(&b.modified),
            SortOrder::Size => b.size.cmp(&a.size),
            SortOrder::Type => a
                .extension
                .as_deref()
                .unwrap_or("")
                .to_lowercase()
                .cmp(&b.extension.as_deref().unwrap_or("").to_lowercase())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
        }
    });

    entries
}

/// Searches for files and folders matching `query` in the current folder or system-wide (`All`).
pub fn search_entries_cancellable(
    current_dir: &Path,
    query: &str,
    scope: SearchScope,
    show_hidden: bool,
    gen: u64,
    active_gen: &Arc<AtomicU64>,
) -> Vec<FileEntry> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }

    const MAX_RESULTS: usize = 150;
    const MAX_SCAN_MATCHES: usize = 1_000;

    let (walk_root, max_depth) = match scope {
        SearchScope::Current => (current_dir, 1),
        SearchScope::All => (Path::new("/"), usize::MAX),
    };

    let mut matches = Vec::new();
    let mut visited = 0usize;

    let walker = WalkDir::new(walk_root)
        .min_depth(1)
        .max_depth(max_depth)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            // Skips Linux virtual kernel/device filesystems during system-wide `All` scans.
            if e.depth() == 1
                && matches!(
                    e.file_name().to_str(),
                    Some("proc" | "sys" | "dev" | "run" | "tmp" | "lost+found")
                )
            {
                return false;
            }

            let name = e.file_name().to_string_lossy();
            if !show_hidden && name.starts_with('.') {
                return false;
            }
            if !show_hidden && matches!(name.as_ref(), "node_modules" | "target" | "__pycache__") {
                return false;
            }
            true
        });

    for entry in walker.flatten() {
        visited += 1;
        if visited & 63 == 0 && active_gen.load(Ordering::Relaxed) != gen {
            return Vec::new();
        }

        let name = entry.file_name().to_string_lossy();
        if !name.to_lowercase().contains(&needle) {
            continue;
        }

        let Ok(meta) = entry.metadata() else {
            continue;
        };

        let is_dir = meta.is_dir();
        let path = entry.path().to_path_buf();
        let extension = if is_dir {
            None
        } else {
            path.extension().map(|ext| ext.to_string_lossy().to_string())
        };

        matches.push(FileEntry {
            name: name.to_string(),
            path,
            is_dir,
            size: meta.len(),
            created: meta.created().ok(),
            modified: meta.modified().ok(),
            extension,
            is_hidden: name.starts_with('.'),
        });

        if matches.len() >= MAX_SCAN_MATCHES {
            break;
        }
    }

    // Ranks folders first, then prefix matches, then alphabetical order.
    matches.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| {
                let a_prefix = a.name.to_lowercase().starts_with(&needle);
                let b_prefix = b.name.to_lowercase().starts_with(&needle);
                b_prefix.cmp(&a_prefix)
            })
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    matches.truncate(MAX_RESULTS);
    matches
}

/// Opens a file with the desktop's default application via `xdg-open`.
pub fn open_with_default(path: &Path) -> Result<()> {
    Command::new("xdg-open")
        .arg(path)
        .spawn()
        .with_context(|| format!("Failed to launch xdg-open for {}", path.display()))?;
    Ok(())
}

/// Creates a new empty file inside the target directory.
pub fn create_file(dir: &Path, name: &str) -> Result<PathBuf> {
    let target = dir.join(name);
    fs::File::create(&target)
        .with_context(|| format!("Failed to create file {}", target.display()))?;
    Ok(target)
}

/// Creates a new subdirectory inside the target directory.
pub fn create_folder(dir: &Path, name: &str) -> Result<PathBuf> {
    let target = dir.join(name);
    fs::create_dir_all(&target)
        .with_context(|| format!("Failed to create directory {}", target.display()))?;
    Ok(target)
}

/// Renames a file or directory in place.
pub fn rename_entry(path: &Path, new_name: &str) -> Result<PathBuf> {
    let parent = path.parent().context("Entry has no parent directory")?;
    let target = parent.join(new_name);
    fs::rename(path, &target)
        .with_context(|| format!("Failed to rename {} to {}", path.display(), target.display()))?;
    Ok(target)
}

/// Deletes a file or directory recursively.
pub fn delete_entry(path: &Path) -> Result<()> {
    if path.is_dir() {
        fs::remove_dir_all(path)
            .with_context(|| format!("Failed to remove directory {}", path.display()))?;
    } else {
        fs::remove_file(path)
            .with_context(|| format!("Failed to remove file {}", path.display()))?;
    }
    Ok(())
}

/// Formats an optional `SystemTime` into a readable local date/time string.
pub fn format_timestamp(time: Option<SystemTime>) -> String {
    match time {
        Some(t) => {
            let dt: DateTime<Local> = t.into();
            dt.format("%b %d, %Y %H:%M").to_string()
        }
        None => "Unknown".to_string(),
    }
}

/// Returns a non-colliding destination path inside `dest_dir` (e.g. `file (copy).txt`).
fn unique_destination_path(dest_dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dest_dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }

    let path = Path::new(file_name);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    let ext = path.extension().and_then(|e| e.to_str());

    for idx in 1..10_000 {
        let next_name = match ext {
            Some(e) if !e.is_empty() => format!("{stem} ({idx}).{e}"),
            _ => format!("{stem} ({idx})"),
        };
        let next_path = dest_dir.join(next_name);
        if !next_path.exists() {
            return next_path;
        }
    }

    dest_dir.join(format!("{file_name}.copy"))
}

/// Recursively copies a file or directory tree.
fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Copies or moves `src` into `dest_dir`.
pub fn transfer_entry(src: &Path, dest_dir: &Path, is_move: bool) -> std::io::Result<PathBuf> {
    let Some(name) = src.file_name().and_then(|n| n.to_str()) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Invalid source path",
        ));
    };

    // Prevents moving or copying a folder into itself.
    if src.is_dir() && dest_dir.starts_with(src) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Cannot transfer a folder into itself",
        ));
    }

    let target = unique_destination_path(dest_dir, name);

    if is_move {
        if std::fs::rename(src, &target).is_err() {
            if src.is_dir() {
                copy_dir_recursive(src, &target)?;
                std::fs::remove_dir_all(src)?;
            } else {
                std::fs::copy(src, &target)?;
                std::fs::remove_file(src)?;
            }
        }
    } else if src.is_dir() {
        copy_dir_recursive(src, &target)?;
    } else {
        std::fs::copy(src, &target)?;
    }

    Ok(target)
}

/// Extracts a fast text snippet (up to 16 KB) for code, plain text, `.docx`, and `.pdf` files.
pub fn load_document_preview(path: &Path) -> Option<String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())?;

    const MAX_PREVIEW_BYTES: usize = 16_384;

    match ext.as_str() {
        "txt" | "md" | "rs" | "toml" | "json" | "yaml" | "yml" | "csv" | "log" | "py" | "cs"
        | "js" | "ts" | "tsx" | "jsx" | "c" | "cpp" | "h" | "hpp" | "sh" | "html" | "css"
        | "xml" | "ini" | "conf" => {
            let mut file = std::fs::File::open(path).ok()?;
            let mut buf = vec![0u8; MAX_PREVIEW_BYTES];
            let n = file.read(&mut buf).ok()?;
            buf.truncate(n);
            Some(String::from_utf8_lossy(&buf).to_string())
        }
        "docx" => {
            let file = std::fs::File::open(path).ok()?;
            let mut archive = zip::ZipArchive::new(file).ok()?;
            let mut doc_xml = archive.by_name("word/document.xml").ok()?;
            let mut xml = String::new();
            doc_xml.read_to_string(&mut xml).ok()?;

            // Strips XML tags and preserves paragraph breaks.
            let with_breaks = xml.replace("</w:p>", "\n");
            let mut out = String::new();
            let mut in_tag = false;
            for ch in with_breaks.chars() {
                match ch {
                    '<' => in_tag = true,
                    '>' => in_tag = false,
                    _ if !in_tag => {
                        out.push(ch);
                        if out.len() >= MAX_PREVIEW_BYTES {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            Some(out.trim().to_string())
        }
        "pdf" => {
            let output = Command::new("pdftotext")
                .arg("-l")
                .arg("3")
                .arg(path)
                .arg("-")
                .output()
                .ok()?;
            if output.status.success() {
                let text = String::from_utf8_lossy(&output.stdout);
                Some(text.chars().take(MAX_PREVIEW_BYTES).collect())
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Persists user-assigned warm color indices per directory path.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct FolderColorStore {
    pub colors: HashMap<PathBuf, usize>,
}

impl FolderColorStore {
    /// Returns the config file path at `~/.config/ezdesktop/folder_colors.json`.
    fn config_path() -> Option<PathBuf> {
        dirs::config_dir().map(|dir| dir.join("ezdesktop").join("folder_colors.json"))
    }

    /// Loads saved folder colors from disk, returning an empty store if none exist yet.
    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    /// Saves the current folder color assignments to disk.
    pub fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, json);
        }
    }

    /// Assigns or clears a warm color index for a folder and persists the change.
    pub fn set_color(&mut self, dir: &Path, color_idx: Option<usize>) {
        match color_idx {
            Some(idx) => {
                self.colors.insert(dir.to_path_buf(), idx);
            }
            None => {
                self.colors.remove(dir);
            }
        }
        self.save();
    }

    /// Retrieves the saved warm color index for a folder, if any.
    pub fn get_color(&self, dir: &Path) -> Option<usize> {
        self.colors.get(dir).copied()
    }
}

/// Returns true if the current process is running as root (UID 0).
pub fn is_running_as_admin() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .map(|s| s.lines().any(|l| l.starts_with("Uid:\t0\t")))
        .unwrap_or(false)
}

/// Relaunches the current EzDesktop binary with elevated privileges via `pkexec`.
pub fn relaunch_as_admin() -> Result<()> {
    let exe = std::env::current_exe().context("Failed to locate current executable")?;
    let display = std::env::var("DISPLAY").unwrap_or_default();
    let wayland = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();

    Command::new("pkexec")
        .arg("env")
        .arg(format!("DISPLAY={display}"))
        .arg(format!("WAYLAND_DISPLAY={wayland}"))
        .arg(format!("XDG_RUNTIME_DIR={runtime_dir}"))
        .arg(exe)
        .spawn()
        .context("Failed to spawn pkexec relaunch")?;

    Ok(())
}

/// Aggregated storage statistics and category byte totals for a directory.
#[derive(Debug, Clone, Default)]
pub struct FolderStats {
    pub total_bytes: u64,
    pub file_count: usize,
    pub folder_count: usize,
    /// Byte totals indexed by `EzTheme::cold_colors` (0=Images, 1=Code, 2=Docs, 3=Archives, 4=Media, 5=Other).
    pub category_bytes: [u64; 6],
}

impl FolderStats {
    /// Formats `total_bytes` into a human-readable string.
    pub fn formatted_total_size(&self) -> String {
        format_bytes(self.total_bytes)
    }

    /// Maps a file extension into the 6 cold palette category indices.
    pub fn category_index(extension: Option<&str>) -> usize {
        match extension.map(|e| e.to_ascii_lowercase()).as_deref() {
            Some("png" | "jpg" | "jpeg" | "webp" | "svg" | "gif" | "ico") => 0,
            Some("rs" | "cs" | "py" | "ts" | "js" | "c" | "cpp" | "h" | "sh" | "toml" | "json") => 1,
            Some("doc" | "docx" | "pdf" | "md" | "txt" | "odt" | "rtf" | "csv") => 2,
            Some("zip" | "tar" | "gz" | "xz" | "7z" | "zst" | "rpm" | "deb" | "flatpak") => 3,
            Some("mp4" | "mkv" | "webm" | "mp3" | "wav" | "ogg" | "flac") => 4,
            _ => 5,
        }
    }
}

/// Formats raw byte counts into human-readable units.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit_idx = 0;
    while size >= 1024.0 && unit_idx < UNITS.len() - 1 {
        size /= 1024.0;
        unit_idx += 1;
    }
    if unit_idx == 0 {
        format!("{bytes} B")
    } else {
        format!("{:.1} {}", size, UNITS[unit_idx])
    }
}

/// Walks a directory recursively off-thread to compute size and category breakdown with cancellation.
pub fn compute_folder_stats_cancellable(
    dir: &Path,
    gen: u64,
    active_gen: &Arc<AtomicU64>,
) -> Option<FolderStats> {
    let mut stats = FolderStats::default();
    let mut visited = 0usize;

    for entry in WalkDir::new(dir).min_depth(1).follow_links(false).into_iter().flatten() {
        visited += 1;
        if visited & 127 == 0 && active_gen.load(Ordering::Relaxed) != gen {
            return None;
        }

        let Ok(meta) = entry.metadata() else {
            continue;
        };

        if meta.is_dir() {
            stats.folder_count += 1;
        } else {
            let len = meta.len();
            stats.file_count += 1;
            stats.total_bytes += len;

            let ext = entry.path().extension().and_then(|e| e.to_str());
            let cat_idx = FolderStats::category_index(ext);
            stats.category_bytes[cat_idx] += len;
        }
    }

    Some(stats)
}
