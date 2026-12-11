use ez_fs::{
    compute_folder_stats_cancellable, create_file, create_folder, delete_entry, format_bytes,
    format_timestamp, is_running_as_admin, load_document_preview, open_with_default,
    relaunch_as_admin, rename_entry, search_entries_cancellable, transfer_entry, DirCache,
    FileEntry, FolderColorStore, FolderStats, SearchScope, SortOrder,
};
use ez_terminal::TerminalDockView;
use ez_theme::EzTheme;
use gpui::{
    canvas, div, img, point, prelude::*, px, uniform_list, ClickEvent, Context, CursorStyle,
    ElementId, Entity, FocusHandle, Focusable, Global, ImageSource, KeyDownEvent, MouseButton,
    MouseDownEvent, PathBuilder, Pixels, Point, Render, RenderImage, ScrollHandle,
    ScrollStrategy, UniformListScrollHandle, Window,
};
use image::Frame;
use std::collections::HashMap;
use std::f32::consts::{FRAC_PI_2, TAU};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Category labels matching `EzTheme::cold_colors`.
const CATEGORY_LABELS: [&str; 6] = ["Images", "Code", "Docs", "Archives", "Media", "Other"];

/// Cross-tab clipboard operation type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardOp {
    Copy,
    Cut,
}

/// Global clipboard shared across all open Files tabs (`Ctrl+C`, `Ctrl+X`, `Ctrl+V`).
#[derive(Debug, Clone, Default)]
pub struct EzClipboard {
    pub source_path: Option<PathBuf>,
    pub op: Option<ClipboardOp>,
    pub revision: u64,
    pub invalidated_dirs: Vec<PathBuf>,
}

impl Global for EzClipboard {}

/// Payload carried while dragging a file or folder onto another directory or tab.
#[derive(Debug, Clone)]
pub struct DraggedEntry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
}

/// Reversible filesystem action recorded for `Ctrl+Z` / `Ctrl+Y` undo and redo.
#[derive(Debug, Clone)]
enum UndoableAction {
    Move { from: PathBuf, to: PathBuf },
    Rename { from: PathBuf, to: PathBuf },
    Create { created_path: PathBuf, is_dir: bool },
}

/// Active mode in the right-hand Inspector panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InspectorTab {
    #[default]
    FolderInfo,
    Preview,
}

/// Loaded preview payload for the Inspector `Preview` tab.
#[derive(Clone)]
enum FilePreviewContent {
    Loading,
    Unsupported,
    Image(Arc<RenderImage>),
    Text(String),
}

/// Icon scale presets controlled from the Options popover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IconSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl IconSize {
    /// Pixel dimensions for entry icon squares.
    pub fn icon_px(&self) -> f32 {
        match self {
            Self::Small => 14.0,
            Self::Medium => 18.0,
            Self::Large => 24.0,
        }
    }

    /// Vertical row height for Miller column entries.
    pub fn row_height_px(&self) -> f32 {
        match self {
            Self::Small => 26.0,
            Self::Medium => 32.0,
            Self::Large => 40.0,
        }
    }
}

/// Single directory column inside the Miller-column file browser.
struct MillerColumn {
    dir_path: PathBuf,
    title: String,
    entries: Vec<FileEntry>,
    selected_path: Option<PathBuf>,
    collapsed: bool,
    width_px: f32,
    scroll_handle: UniformListScrollHandle,
    last_y: Pixels,
}

/// Active horizontal drag splitter target in the file browser.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ActiveResizeTarget {
    Column {
        col_idx: usize,
        start_x: Pixels,
        start_width: f32,
    },
    Inspector {
        start_x: Pixels,
        start_width: f32,
    },
}

/// Floating context menu state for right-clicking a file, folder, column header, or open area.
#[derive(Debug, Clone)]
struct EntryContextMenu {
    target_path: PathBuf,
    is_dir: bool,
    is_container_area: bool,
    position: Point<Pixels>,
}

/// Complete Files tab view housing the toolbar, collapsible Miller columns, and right inspector.
pub struct FilesTabView {
    focus_handle: FocusHandle,
    initial_focus_pending: bool,
    columns_scroll_handle: ScrollHandle,
    scroll_to_end_pending: bool,
    shift_held: bool,
    cache: DirCache,
    folder_colors: FolderColorStore,
    root_path: PathBuf,
    columns: Vec<MillerColumn>,
    selected_entry: Option<FileEntry>,
    last_clipboard_rev: u64,
    inspector_width_px: f32,
    active_resize: Option<ActiveResizeTarget>,

    // Undo / Redo history stacks.
    undo_stack: Vec<UndoableAction>,
    redo_stack: Vec<UndoableAction>,

    // Toolbar and search state with cursor, selection, and arrow-key navigation.
    search_query: String,
    search_cursor: usize,
    search_select_all: bool,
    search_focused: bool,
    search_scope: SearchScope,
    search_results: Vec<FileEntry>,
    search_selected_idx: usize,
    search_scroll_handle: UniformListScrollHandle,
    search_generation: Arc<AtomicU64>,
    search_in_progress: bool,

    // Popover and context menu states with cursor and selection support.
    new_menu_open: bool,
    new_item_name: String,
    new_item_cursor: usize,
    new_item_select_all: bool,
    new_item_is_folder: bool,
    new_target_dir: Option<PathBuf>,
    options_open: bool,
    context_menu: Option<EntryContextMenu>,

    // Inspector & preview state.
    inspector_tab: InspectorTab,
    inspected_folder: Option<PathBuf>,
    folder_stats: Option<FolderStats>,
    stats_generation: Arc<AtomicU64>,
    stats_loading: bool,
    preview_path: Option<PathBuf>,
    preview_content: FilePreviewContent,
    preview_generation: Arc<AtomicU64>,
    preview_cache: HashMap<PathBuf, Arc<RenderImage>>,

    // Inline rename state with cursor and selection support.
    renaming_active: bool,
    rename_buffer: String,
    rename_cursor: usize,
    rename_select_all: bool,
    confirm_delete_active: bool,

    // View preferences.
    icon_size: IconSize,
    sort_order: SortOrder,
    show_hidden: bool,
    is_admin: bool,
    status_message: Option<String>,

    // Terminal.
    terminal: Entity<TerminalDockView>,
}

impl Focusable for FilesTabView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl FilesTabView {
    /// Creates a new Files tab rooted at the user's home directory.
    pub fn new(cx: &mut Context<Self>) -> Self {
        let start_dir = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let initial_rev = cx.try_global::<EzClipboard>().map(|c| c.revision).unwrap_or(0);
        let terminal_dir = start_dir.clone();
        let terminal = cx.new(move |cx| TerminalDockView::new(terminal_dir, cx));
        let weak_files = cx.entity().downgrade();

        terminal.update(cx, |term, _| {
            term.on_shell_cwd_changed(move |new_dir, cx| {
                let weak_files = weak_files.clone();
                cx.defer(move |cx| {
                    let _ = weak_files.update(cx, |view, cx| {
                        if view.active_dir() != new_dir {
                            view.jump_to_path(&new_dir, cx);
                        }
                    });
                });
            });
        });

        let mut view = Self {
            focus_handle: cx.focus_handle(),
            initial_focus_pending: true,
            columns_scroll_handle: ScrollHandle::new(),
            scroll_to_end_pending: false,
            shift_held: false,
            cache: DirCache::default(),
            folder_colors: FolderColorStore::load(),
            root_path: start_dir.clone(),
            columns: Vec::new(),
            selected_entry: None,
            last_clipboard_rev: initial_rev,
            inspector_width_px: 300.0,
            active_resize: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            search_query: String::new(),
            search_cursor: 0,
            search_select_all: false,
            search_focused: false,
            search_scope: SearchScope::Current,
            search_results: Vec::new(),
            search_selected_idx: 0,
            search_scroll_handle: UniformListScrollHandle::new(),
            search_generation: Arc::new(AtomicU64::new(0)),
            search_in_progress: false,
            new_menu_open: false,
            new_item_name: String::new(),
            new_item_cursor: 0,
            new_item_select_all: false,
            new_item_is_folder: false,
            new_target_dir: None,
            options_open: false,
            context_menu: None,
            inspector_tab: InspectorTab::FolderInfo,
            inspected_folder: None,
            folder_stats: None,
            stats_generation: Arc::new(AtomicU64::new(0)),
            stats_loading: false,
            preview_path: None,
            preview_content: FilePreviewContent::Unsupported,
            preview_generation: Arc::new(AtomicU64::new(0)),
            preview_cache: HashMap::new(),
            renaming_active: false,
            rename_buffer: String::new(),
            rename_cursor: 0,
            rename_select_all: false,
            confirm_delete_active: false,
            icon_size: IconSize::Medium,
            sort_order: SortOrder::NameAsc,
            show_hidden: false,
            is_admin: is_running_as_admin(),
            status_message: None,
            terminal,
        };

        view.navigate_to_root(&start_dir);
        view.refresh_inspected_folder(cx);
        view
    }

    /// Returns the deepest active directory in this tab (used when dropping onto a tab).
    pub fn active_dir(&self) -> PathBuf {
        self.columns
            .last()
            .map(|c| c.dir_path.clone())
            .unwrap_or_else(|| self.root_path.clone())
    }

    /// Moves a dragged item into this tab's active directory and notifies other tabs.
    pub fn accept_external_drop(&mut self, src: &Path, cx: &mut Context<Self>) {
        let dest_dir = self.active_dir();
        self.perform_transfer(src, &dest_dir, true, true, cx);
    }

    /// Synchronizes this tab if another tab cut or moved files since our last render.
    fn sync_cross_tab_changes(&mut self, cx: &mut Context<Self>) {
        let Some((rev, dirs, src_path)) = cx
            .try_global::<EzClipboard>()
            .map(|c| (c.revision, c.invalidated_dirs.clone(), c.source_path.clone()))
        else {
            return;
        };

        if rev == self.last_clipboard_rev {
            return;
        }

        self.last_clipboard_rev = rev;
        for dir in &dirs {
            self.cache.invalidate(dir);
        }

        if let Some(selected) = &self.selected_entry {
            if !selected.path.exists() {
                self.selected_entry = None;
            }
        }
        if src_path.is_none() {
            self.columns.retain(|c| c.dir_path.exists());
        }

        self.refresh_all_columns(true);
        self.inspected_folder = None;
        self.refresh_inspected_folder(cx);
    }

    /// Broadcasts mutated directories across all open tabs so ghost items vanish immediately.
    fn broadcast_dir_changes(dirs: Vec<PathBuf>, cx: &mut Context<Self>) {
        let clipboard = cx.global_mut::<EzClipboard>();
        clipboard.revision = clipboard.revision.wrapping_add(1);
        clipboard.invalidated_dirs = dirs;
    }

    /// Returns true if the given entry has a supported raster image extension.
    fn is_previewable_image(entry: &FileEntry) -> bool {
        if entry.is_dir {
            return false;
        }
        matches!(
            entry
                .extension
                .as_deref()
                .map(|e| e.to_ascii_lowercase())
                .as_deref(),
            Some("png" | "jpg" | "jpeg" | "webp" | "gif")
        )
    }

    /// Returns true if the given entry has a supported document or code preview extension.
    fn is_previewable_doc(entry: &FileEntry) -> bool {
        if entry.is_dir {
            return false;
        }
        matches!(
            entry
                .extension
                .as_deref()
                .map(|e| e.to_ascii_lowercase())
                .as_deref(),
            Some(
                "txt"
                    | "md"
                    | "rs"
                    | "toml"
                    | "json"
                    | "yaml"
                    | "yml"
                    | "csv"
                    | "log"
                    | "py"
                    | "cs"
                    | "js"
                    | "ts"
                    | "tsx"
                    | "jsx"
                    | "c"
                    | "cpp"
                    | "h"
                    | "hpp"
                    | "sh"
                    | "html"
                    | "css"
                    | "xml"
                    | "ini"
                    | "conf"
                    | "docx"
                    | "pdf"
            )
        )
    }

    /// Loads an image thumbnail (downscaled to 360px max) or document text preview off-thread.
    fn load_preview_for_entry(&mut self, entry: &FileEntry, cx: &mut Context<Self>) {
        if entry.is_dir {
            self.preview_generation.fetch_add(1, Ordering::Relaxed);
            self.preview_path = None;
            self.preview_content = FilePreviewContent::Unsupported;
            return;
        }

        if self.preview_path.as_ref() == Some(&entry.path) {
            return;
        }

        let gen = self.preview_generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.preview_path = Some(entry.path.clone());
        let is_image = Self::is_previewable_image(entry);
        let is_doc = Self::is_previewable_doc(entry);

        if !is_image && !is_doc {
            self.preview_content = FilePreviewContent::Unsupported;
            return;
        }

        // Serves cached thumbnails immediately without touching disk.
        if is_image {
            if let Some(cached) = self.preview_cache.get(&entry.path) {
                self.preview_content = FilePreviewContent::Image(cached.clone());
                return;
            }
        }

        self.preview_content = FilePreviewContent::Loading;
        let target_path = entry.path.clone();
        let decode_path = target_path.clone();
        let bg = cx.background_executor().clone();

        cx.spawn(async move |this, cx| {
            let loaded = bg
                .spawn(async move {
                    if is_image {
                        let file = std::fs::File::open(&decode_path).ok()?;
                        let reader = std::io::BufReader::with_capacity(64 * 1024, file);
                        let dyn_img = image::ImageReader::new(reader)
                            .with_guessed_format()
                            .ok()?
                            .decode()
                            .ok()?;

                        let thumb = if dyn_img.width() > 360 || dyn_img.height() > 360 {
                            dyn_img.resize(360, 360, image::imageops::FilterType::Triangle)
                        } else {
                            dyn_img
                        };

                        let mut rgba = thumb.to_rgba8();
                        // Converts RGBA to BGRA pixel order expected by GPUI RenderImage.
                        for pixel in rgba.chunks_exact_mut(4) {
                            pixel.swap(0, 2);
                        }
                        let render_img = RenderImage::new(vec![Frame::new(rgba)]);
                        Some(FilePreviewContent::Image(Arc::new(render_img)))
                    } else {
                        load_document_preview(&decode_path).map(FilePreviewContent::Text)
                    }
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.preview_generation.load(Ordering::Relaxed) == gen {
                    if let Some(FilePreviewContent::Image(ref img)) = loaded {
                        if view.preview_cache.len() >= 64 {
                            if let Some(oldest_key) = view.preview_cache.keys().next().cloned() {
                                view.preview_cache.remove(&oldest_key);
                            }
                        }
                        view.preview_cache.insert(target_path, img.clone());
                    }
                    view.preview_content = loaded.unwrap_or(FilePreviewContent::Unsupported);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Returns the directory path targeted by folder color customization and folder stats.
    fn target_folder_for_coloring(&self) -> Option<PathBuf> {
        if let Some(entry) = &self.selected_entry {
            if entry.is_dir {
                return Some(entry.path.clone());
            }
        }
        self.columns.last().map(|c| c.dir_path.clone())
    }

    /// Computes folder storage stats off-thread for the currently active folder.
    fn refresh_inspected_folder(&mut self, cx: &mut Context<Self>) {
        let Some(target_dir) = self.target_folder_for_coloring() else {
            return;
        };

        if self.inspected_folder.as_ref() == Some(&target_dir) && self.folder_stats.is_some() {
            return;
        }

        self.inspected_folder = Some(target_dir.clone());
        self.folder_stats = None;
        self.stats_loading = true;

        let gen = self.stats_generation.fetch_add(1, Ordering::Relaxed) + 1;
        let active_gen = self.stats_generation.clone();
        let bg = cx.background_executor().clone();

        cx.spawn(async move |this, cx| {
            let stats = bg
                .spawn(async move { compute_folder_stats_cancellable(&target_dir, gen, &active_gen) })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.stats_generation.load(Ordering::Relaxed) == gen {
                    view.folder_stats = stats;
                    view.stats_loading = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Resets the Miller columns to start at the given root directory.
    pub fn navigate_to_root(&mut self, dir: &Path) {
        self.root_path = dir.to_path_buf();
        self.columns.clear();
        self.selected_entry = None;

        if let Ok(entries) = self
            .cache
            .read_dir(dir, self.sort_order, self.show_hidden, false)
        {
            let title = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "/".to_string());

            self.columns.push(MillerColumn {
                dir_path: dir.to_path_buf(),
                title,
                entries,
                selected_path: None,
                collapsed: false,
                width_px: 240.0,
                scroll_handle: UniformListScrollHandle::new(),
                last_y: px(0.0),
            });
        }
    }

    /// Jumps the Miller column chain directly to a matched file or folder.
    pub fn jump_to_path(&mut self, target: &Path, cx: &mut Context<Self>) {
        let is_target_dir = target.is_dir();
        let parent_dir = if is_target_dir {
            target.to_path_buf()
        } else {
            target
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.root_path.clone())
        };

        let base = if parent_dir.starts_with(&self.root_path) {
            self.root_path.clone()
        } else {
            parent_dir.clone()
        };

        self.navigate_to_root(&base);

        if let Ok(rel) = parent_dir.strip_prefix(&base) {
            for component in rel.components() {
                let next_dir = self
                    .columns
                    .last()
                    .map(|c| c.dir_path.join(component))
                    .unwrap_or_else(|| base.join(component));
                let col_idx = self.columns.len() - 1;
                self.open_folder_in_column(col_idx, &next_dir);
            }
        }

        if is_target_dir {
            if self.columns.len() >= 2 {
                let parent_idx = self.columns.len() - 2;
                if let Some(parent_col) = self.columns.get_mut(parent_idx) {
                    parent_col.selected_path = Some(target.to_path_buf());
                    if let Some(found) = parent_col.entries.iter().find(|e| e.path == target).cloned()
                    {
                        self.selected_entry = Some(found);
                    }
                }
            }
        } else if let Some(last_col) = self.columns.last_mut() {
            last_col.selected_path = Some(target.to_path_buf());
            if let Some(found) = last_col.entries.iter().find(|e| e.path == target).cloned() {
                if Self::is_previewable_image(&found) || Self::is_previewable_doc(&found) {
                    self.inspector_tab = InspectorTab::Preview;
                }
                self.load_preview_for_entry(&found, cx);
                self.selected_entry = Some(found);
            }
        }

        self.search_generation.fetch_add(1, Ordering::Relaxed);
        self.search_query.clear();
        self.search_cursor = 0;
        self.search_select_all = false;
        self.search_results.clear();
        self.search_selected_idx = 0;
        self.search_in_progress = false;
        self.search_focused = false;
        self.renaming_active = false;
        self.confirm_delete_active = false;
        self.scroll_to_end_pending = true;
        self.refresh_inspected_folder(cx);

        let active_dir = self.active_dir();
        self.terminal
            .update(cx, |term, cx| term.on_browser_dir_changed(&active_dir, cx));

        cx.notify();
    }

    /// Selects an entry inside `col_idx` and expands a child column if it is a directory.
    fn select_entry(&mut self, col_idx: usize, entry: FileEntry, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.renaming_active = false;
        self.confirm_delete_active = false;
        self.columns.truncate(col_idx + 1);

        if let Some(col) = self.columns.get_mut(col_idx) {
            col.selected_path = Some(entry.path.clone());
        }

        if entry.is_dir {
            self.inspector_tab = InspectorTab::FolderInfo;
            self.load_preview_for_entry(&entry, cx);
        } else {
            if Self::is_previewable_image(&entry) || Self::is_previewable_doc(&entry) {
                self.inspector_tab = InspectorTab::Preview;
            }
            self.load_preview_for_entry(&entry, cx);
        }

        self.selected_entry = Some(entry.clone());

        if entry.is_dir {
            self.open_folder_in_column(col_idx, &entry.path);
            self.scroll_to_end_pending = true;
        }

        let active_dir = self.active_dir();
        self.terminal
            .update(cx, |term, cx| term.on_browser_dir_changed(&active_dir, cx));

        self.refresh_inspected_folder(cx);
        cx.notify();
    }

    /// Moves selection up or down inside the active Miller column via arrow keys.
    fn navigate_column_vertical(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some((col_idx, next_idx)) = (|| {
            let target_col_idx = self
                .selected_entry
                .as_ref()
                .and_then(|sel| {
                    self.columns
                        .iter()
                        .position(|c| c.selected_path.as_ref() == Some(&sel.path))
                })
                .or_else(|| {
                    self.columns
                        .iter()
                        .rposition(|c| !c.collapsed && !c.entries.is_empty())
                })?;

            let col = self.columns.get(target_col_idx)?;
            if col.entries.is_empty() {
                return None;
            }

            let cur_idx = col
                .selected_path
                .as_ref()
                .and_then(|p| col.entries.iter().position(|e| &e.path == p));

            let new_idx = match cur_idx {
                Some(idx) => {
                    (idx as isize + delta).clamp(0, col.entries.len() as isize - 1) as usize
                }
                None => 0,
            };
            Some((target_col_idx, new_idx))
        })() else {
            return;
        };

        let Some(entry) = self
            .columns
            .get(col_idx)
            .and_then(|c| c.entries.get(next_idx))
            .cloned()
        else {
            return;
        };

        self.select_entry(col_idx, entry, cx);
        if let Some(col) = self.columns.get(col_idx) {
            col.scroll_handle
                .scroll_to_item(next_idx, ScrollStrategy::Center);
        }
    }

    /// Steps into the selected folder's child column (`Right`) or back to parent (`Left`).
    fn navigate_column_horizontal(&mut self, step_right: bool, cx: &mut Context<Self>) {
        if step_right {
            let Some(last_idx) = self.columns.len().checked_sub(1) else {
                return;
            };

            if let Some(entry) = self.selected_entry.clone() {
                if entry.is_dir && self.columns[last_idx].dir_path != entry.path {
                    self.open_folder_in_column(last_idx, &entry.path);
                    self.scroll_to_end_pending = true;
                    let active_dir = self.active_dir();
                    self.terminal
                        .update(cx, |term, cx| term.on_browser_dir_changed(&active_dir, cx));
                    self.refresh_inspected_folder(cx);
                    cx.notify();
                    return;
                }
            }

            if self.columns[last_idx].selected_path.is_none() {
                if let Some(first_entry) = self.columns[last_idx].entries.first().cloned() {
                    self.select_entry(last_idx, first_entry, cx);
                    if let Some(col) = self.columns.get(last_idx) {
                        col.scroll_handle.scroll_to_item(0, ScrollStrategy::Center);
                    }
                }
            }
        } else if self.columns.len() >= 2 {
            self.columns.pop();
            if let Some(parent_col) = self.columns.last() {
                if let Some(sel_path) = &parent_col.selected_path {
                    if let Some((idx, entry)) = parent_col
                        .entries
                        .iter()
                        .enumerate()
                        .find(|(_, e)| &e.path == sel_path)
                    {
                        self.selected_entry = Some(entry.clone());
                        parent_col
                            .scroll_handle
                            .scroll_to_item(idx, ScrollStrategy::Center);
                    }
                }
            }
            let active_dir = self.active_dir();
            self.terminal
                .update(cx, |term, cx| term.on_browser_dir_changed(&active_dir, cx));
            self.refresh_inspected_folder(cx);
            cx.notify();
        }
    }

    /// Appends a new Miller column for `dir_path` after `col_idx`.
    fn open_folder_in_column(&mut self, col_idx: usize, dir_path: &Path) {
        if let Some(col) = self.columns.get_mut(col_idx) {
            col.selected_path = Some(dir_path.to_path_buf());
        }

        match self
            .cache
            .read_dir(dir_path, self.sort_order, self.show_hidden, false)
        {
            Ok(entries) => {
                let title = dir_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "/".to_string());

                self.columns.push(MillerColumn {
                    dir_path: dir_path.to_path_buf(),
                    title,
                    entries,
                    selected_path: None,
                    collapsed: false,
                    width_px: 240.0,
                    scroll_handle: UniformListScrollHandle::new(),
                    last_y: px(0.0),
                });
            }
            Err(err) => {
                self.status_message = Some(format!("Access error: {err}"));
            }
        }
    }

    /// Toggles collapsed state for a single Miller column.
    fn toggle_column_collapse(&mut self, col_idx: usize, cx: &mut Context<Self>) {
        if let Some(col) = self.columns.get_mut(col_idx) {
            col.collapsed = !col.collapsed;
            cx.notify();
        }
    }

    /// Reloads all open columns after sort order, hidden filter, or file mutations change.
    fn refresh_all_columns(&mut self, force_disk: bool) {
        for col in &mut self.columns {
            if let Ok(entries) =
                self.cache
                    .read_dir(&col.dir_path, self.sort_order, self.show_hidden, force_disk)
            {
                col.entries = entries;
            }
        }
    }

    /// Copies or cuts the currently selected entry into the global cross-tab clipboard.
    fn copy_selected_to_clipboard(&mut self, op: ClipboardOp, cx: &mut Context<Self>) {
        let Some(entry) = &self.selected_entry else {
            return;
        };
        let clipboard = cx.global_mut::<EzClipboard>();
        clipboard.source_path = Some(entry.path.clone());
        clipboard.op = Some(op);
        self.status_message = Some(format!(
            "{}: {}",
            match op {
                ClipboardOp::Copy => "Copied",
                ClipboardOp::Cut => "Cut",
            },
            entry.name
        ));
        cx.notify();
    }

    /// Pastes the global clipboard item into `dest_dir`.
    fn paste_from_clipboard_into(&mut self, dest_dir: PathBuf, cx: &mut Context<Self>) {
        let Some((src, op)) = cx
            .try_global::<EzClipboard>()
            .and_then(|c| Some((c.source_path.clone()?, c.op?)))
        else {
            return;
        };

        let is_cut = op == ClipboardOp::Cut;
        self.perform_transfer(&src, &dest_dir, is_cut, true, cx);

        if is_cut {
            let clipboard = cx.global_mut::<EzClipboard>();
            clipboard.source_path = None;
            clipboard.op = None;
        }
    }

    /// Pastes the global clipboard item into the deepest active directory.
    fn paste_from_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(dest_dir) = self.columns.last().map(|c| c.dir_path.clone()) else {
            return;
        };
        self.paste_from_clipboard_into(dest_dir, cx);
    }

    /// Executes a file/folder copy or move, records undo history, and syncs all tabs.
    fn perform_transfer(
        &mut self,
        src: &Path,
        dest_dir: &Path,
        is_move: bool,
        record_undo: bool,
        cx: &mut Context<Self>,
    ) {
        if src.parent() == Some(dest_dir) && is_move {
            return;
        }

        match transfer_entry(src, dest_dir, is_move) {
            Ok(dest_path) => {
                let mut changed_dirs = vec![dest_dir.to_path_buf()];
                if let Some(parent) = src.parent() {
                    self.cache.invalidate(parent);
                    changed_dirs.push(parent.to_path_buf());
                }
                self.cache.invalidate(dest_dir);

                if is_move {
                    if record_undo {
                        self.undo_stack.push(UndoableAction::Move {
                            from: src.to_path_buf(),
                            to: dest_path,
                        });
                        self.redo_stack.clear();
                    }

                    if src.is_dir() {
                        self.columns.retain(|c| !c.dir_path.starts_with(src));
                    }
                    if self
                        .selected_entry
                        .as_ref()
                        .map(|e| e.path == src || e.path.starts_with(src))
                        .unwrap_or(false)
                    {
                        self.selected_entry = None;
                    }
                }

                Self::broadcast_dir_changes(changed_dirs, cx);
                self.last_clipboard_rev =
                    cx.try_global::<EzClipboard>().map(|c| c.revision).unwrap_or(0);
                self.refresh_all_columns(true);
                self.inspected_folder = None;
                self.refresh_inspected_folder(cx);
            }
            Err(err) => {
                self.status_message = Some(format!("Transfer failed: {err}"));
            }
        }
        cx.notify();
    }

    /// Reverts the most recent Move, Rename, or Create action (`Ctrl+Z`).
    fn undo_last_action(&mut self, cx: &mut Context<Self>) {
        let Some(action) = self.undo_stack.pop() else {
            return;
        };

        match action {
            UndoableAction::Move { from, to } => {
                if let Some(orig_parent) = from.parent() {
                    if let Ok(restored_path) = transfer_entry(&to, orig_parent, true) {
                        let mut dirs = vec![orig_parent.to_path_buf()];
                        if let Some(prev_parent) = to.parent() {
                            self.cache.invalidate(prev_parent);
                            dirs.push(prev_parent.to_path_buf());
                        }
                        self.cache.invalidate(orig_parent);
                        Self::broadcast_dir_changes(dirs, cx);
                        self.redo_stack.push(UndoableAction::Move {
                            from: restored_path,
                            to,
                        });
                        self.refresh_all_columns(true);
                    }
                }
            }
            UndoableAction::Rename { from, to } => {
                if let Some(orig_name) = from.file_name().and_then(|n| n.to_str()) {
                    if let Ok(restored_path) = rename_entry(&to, orig_name) {
                        if let Some(parent) = restored_path.parent() {
                            self.cache.invalidate(parent);
                            Self::broadcast_dir_changes(vec![parent.to_path_buf()], cx);
                        }
                        self.redo_stack.push(UndoableAction::Rename {
                            from: restored_path,
                            to,
                        });
                        self.refresh_all_columns(true);
                    }
                }
            }
            UndoableAction::Create {
                created_path,
                is_dir,
            } => {
                if delete_entry(&created_path).is_ok() {
                    if let Some(parent) = created_path.parent() {
                        self.cache.invalidate(parent);
                        Self::broadcast_dir_changes(vec![parent.to_path_buf()], cx);
                    }
                    self.redo_stack.push(UndoableAction::Create {
                        created_path,
                        is_dir,
                    });
                    self.refresh_all_columns(true);
                }
            }
        }
        self.inspected_folder = None;
        self.refresh_inspected_folder(cx);
        cx.notify();
    }

    /// Re-applies the last undone action (`Ctrl+Y` / `Ctrl+Shift+Z`).
    fn redo_last_action(&mut self, cx: &mut Context<Self>) {
        let Some(action) = self.redo_stack.pop() else {
            return;
        };

        match action {
            UndoableAction::Move { from, to } => {
                if let Some(dest_parent) = to.parent() {
                    if let Ok(moved_path) = transfer_entry(&from, dest_parent, true) {
                        let mut dirs = vec![dest_parent.to_path_buf()];
                        if let Some(src_parent) = from.parent() {
                            self.cache.invalidate(src_parent);
                            dirs.push(src_parent.to_path_buf());
                        }
                        self.cache.invalidate(dest_parent);
                        Self::broadcast_dir_changes(dirs, cx);
                        self.undo_stack.push(UndoableAction::Move {
                            from,
                            to: moved_path,
                        });
                        self.refresh_all_columns(true);
                    }
                }
            }
            UndoableAction::Rename { from, to } => {
                if let Some(new_name) = to.file_name().and_then(|n| n.to_str()) {
                    if let Ok(renamed_path) = rename_entry(&from, new_name) {
                        if let Some(parent) = renamed_path.parent() {
                            self.cache.invalidate(parent);
                            Self::broadcast_dir_changes(vec![parent.to_path_buf()], cx);
                        }
                        self.undo_stack.push(UndoableAction::Rename {
                            from,
                            to: renamed_path,
                        });
                        self.refresh_all_columns(true);
                    }
                }
            }
            UndoableAction::Create {
                created_path,
                is_dir,
            } => {
                if let (Some(parent), Some(name)) = (
                    created_path.parent(),
                    created_path.file_name().and_then(|n| n.to_str()),
                ) {
                    let res = if is_dir {
                        create_folder(parent, name)
                    } else {
                        create_file(parent, name)
                    };
                    if let Ok(recreated) = res {
                        self.cache.invalidate(parent);
                        Self::broadcast_dir_changes(vec![parent.to_path_buf()], cx);
                        self.undo_stack.push(UndoableAction::Create {
                            created_path: recreated,
                            is_dir,
                        });
                        self.refresh_all_columns(true);
                    }
                }
            }
        }
        self.inspected_folder = None;
        self.refresh_inspected_folder(cx);
        cx.notify();
    }

    /// Spawns a cancellable background search so typing never blocks the UI thread.
    fn run_search(&mut self, cx: &mut Context<Self>) {
        let gen = self.search_generation.fetch_add(1, Ordering::Relaxed) + 1;
        let query = self.search_query.clone();
        self.search_selected_idx = 0;

        if query.trim().is_empty() {
            self.search_results.clear();
            self.search_in_progress = false;
            return;
        }

        let search_root = self
            .columns
            .last()
            .map(|c| c.dir_path.clone())
            .unwrap_or_else(|| self.root_path.clone());
        let scope = self.search_scope;
        let show_hidden = self.show_hidden;
        let active_gen = self.search_generation.clone();

        self.search_in_progress = true;
        let bg = cx.background_executor().clone();

        cx.spawn(async move |this, cx| {
            let results = bg
                .spawn(async move {
                    search_entries_cancellable(
                        &search_root,
                        &query,
                        scope,
                        show_hidden,
                        gen,
                        &active_gen,
                    )
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.search_generation.load(Ordering::Relaxed) == gen {
                    view.search_results = results;
                    view.search_selected_idx = 0;
                    view.search_in_progress = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Opens the search bar and focuses the view so `Ctrl+F` works from anywhere.
    fn activate_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_focused = true;
        self.search_cursor = self.search_query.chars().count();
        self.search_select_all = !self.search_query.is_empty();
        self.options_open = false;
        self.new_menu_open = false;
        self.context_menu = None;
        self.renaming_active = false;
        window.focus(&self.focus_handle);
        cx.notify();
    }

    /// Opens the "+ New" creation popover targeted at `target_dir`.
    fn open_new_popover(
        &mut self,
        is_folder: bool,
        target_dir: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.new_menu_open = true;
        self.new_item_is_folder = is_folder;
        self.new_item_name.clear();
        self.new_item_cursor = 0;
        self.new_item_select_all = false;
        self.new_target_dir = target_dir;
        self.options_open = false;
        self.context_menu = None;
        self.search_focused = false;
        self.renaming_active = false;
        window.focus(&self.focus_handle);
        cx.notify();
    }

    /// Begins inline renaming for the selected entry with cursor placed at the stem end.
    fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = &self.selected_entry else {
            return;
        };
        self.renaming_active = true;
        self.rename_buffer = entry.name.clone();
        self.rename_cursor = self.rename_buffer.chars().count();
        self.rename_select_all = true;
        self.confirm_delete_active = false;
        window.focus(&self.focus_handle);
        cx.notify();
    }

    /// Commits the active rename input on the selected entry.
    fn confirm_rename(&mut self, cx: &mut Context<Self>) {
        let new_name = self.rename_buffer.trim().to_string();
        let Some(entry) = self.selected_entry.clone() else {
            self.renaming_active = false;
            return;
        };

        if new_name.is_empty() || new_name == entry.name {
            self.renaming_active = false;
            self.rename_select_all = false;
            cx.notify();
            return;
        }

        match rename_entry(&entry.path, &new_name) {
            Ok(new_path) => {
                if let Some(parent) = entry.path.parent() {
                    self.cache.invalidate(parent);
                    Self::broadcast_dir_changes(vec![parent.to_path_buf()], cx);
                }
                self.undo_stack.push(UndoableAction::Rename {
                    from: entry.path.clone(),
                    to: new_path.clone(),
                });
                self.redo_stack.clear();

                self.refresh_all_columns(true);
                for col in &mut self.columns {
                    if col.selected_path.as_ref() == Some(&entry.path) {
                        col.selected_path = Some(new_path.clone());
                    }
                    if col.dir_path == entry.path {
                        col.dir_path = new_path.clone();
                        col.title = new_name.clone();
                    }
                }
                let mut updated = entry;
                updated.name = new_name;
                updated.path = new_path;
                self.selected_entry = Some(updated);
                self.renaming_active = false;
                self.rename_select_all = false;
                self.inspected_folder = None;
                self.refresh_inspected_folder(cx);
            }
            Err(err) => {
                self.status_message = Some(format!("Rename failed: {err}"));
                self.renaming_active = false;
                self.rename_select_all = false;
            }
        }
        cx.notify();
    }

    /// Deletes the currently selected entry after confirmation.
    fn execute_delete_selected(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_entry.clone() else {
            return;
        };

        match delete_entry(&entry.path) {
            Ok(_) => {
                if let Some(parent) = entry.path.parent() {
                    self.cache.invalidate(parent);
                    Self::broadcast_dir_changes(vec![parent.to_path_buf()], cx);
                }
                if entry.is_dir {
                    self.columns.retain(|c| !c.dir_path.starts_with(&entry.path));
                }
                self.selected_entry = None;
                self.confirm_delete_active = false;
                self.refresh_all_columns(true);
                self.inspected_folder = None;
                self.refresh_inspected_folder(cx);
            }
            Err(err) => {
                self.status_message = Some(format!("Delete failed: {err}"));
                self.confirm_delete_active = false;
            }
        }
        cx.notify();
    }

    /// Helper converting a character index into a UTF-8 byte offset.
    fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
        s.char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(s.len())
    }

    /// Shared line-editing engine for Rename, New Item, and Search inputs.
    fn apply_text_edit(
        buffer: &mut String,
        cursor: &mut usize,
        select_all: &mut bool,
        event: &KeyDownEvent,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control;
        let char_len = buffer.chars().count();

        if ctrl && key == "a" {
            *select_all = true;
            *cursor = char_len;
            return true;
        }

        match key {
            "left" => {
                *select_all = false;
                *cursor = cursor.saturating_sub(1);
                true
            }
            "right" => {
                *select_all = false;
                *cursor = (*cursor + 1).min(char_len);
                true
            }
            "home" => {
                *select_all = false;
                *cursor = 0;
                true
            }
            "end" => {
                *select_all = false;
                *cursor = char_len;
                true
            }
            "backspace" => {
                if *select_all {
                    buffer.clear();
                    *cursor = 0;
                    *select_all = false;
                } else if *cursor > 0 {
                    let start = Self::char_to_byte_idx(buffer, *cursor - 1);
                    let end = Self::char_to_byte_idx(buffer, *cursor);
                    buffer.replace_range(start..end, "");
                    *cursor -= 1;
                }
                true
            }
            "delete" => {
                if *select_all {
                    buffer.clear();
                    *cursor = 0;
                    *select_all = false;
                } else if *cursor < char_len {
                    let start = Self::char_to_byte_idx(buffer, *cursor);
                    let end = Self::char_to_byte_idx(buffer, *cursor + 1);
                    buffer.replace_range(start..end, "");
                }
                true
            }
            _ => {
                if !ctrl {
                    if let Some(ch) = &event.keystroke.key_char {
                        if *select_all {
                            buffer.clear();
                            *cursor = 0;
                            *select_all = false;
                        }
                        let byte_idx = Self::char_to_byte_idx(buffer, *cursor);
                        buffer.insert_str(byte_idx, ch);
                        *cursor += ch.chars().count();
                        return true;
                    }
                }
                false
            }
        }
    }

    /// Renders text with a visible cursor caret and selection highlight.
    fn render_editable_text(
        &self,
        text: &str,
        cursor: usize,
        select_all: bool,
        placeholder: &str,
        show_caret: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.global::<EzTheme>();
        if text.is_empty() {
            return div()
                .flex()
                .items_center()
                .text_xs()
                .text_color(theme.text_muted)
                .when(show_caret, |el| {
                    el.child(div().w(px(1.5)).h(px(14.0)).bg(theme.accent))
                })
                .child(placeholder.to_string());
        }

        if select_all {
            return div().flex().items_center().text_xs().child(
                div()
                    .px_1()
                    .rounded_xs()
                    .bg(theme.accent)
                    .text_color(theme.bg_base)
                    .child(text.to_string()),
            );
        }

        let byte_pos = Self::char_to_byte_idx(text, cursor);
        let (before, after) = text.split_at(byte_pos);
        div()
            .flex()
            .items_center()
            .text_xs()
            .text_color(theme.text_primary)
            .child(before.to_string())
            .when(show_caret, |el| {
                el.child(div().w(px(1.5)).h(px(14.0)).bg(theme.accent))
            })
            .child(after.to_string())
    }

    /// Collapses or expands the column containing the active selection (or the deepest column).
    fn toggle_active_column_collapse(&mut self, cx: &mut Context<Self>) {
        let target_idx = self
            .selected_entry
            .as_ref()
            .and_then(|sel| {
                self.columns
                    .iter()
                    .position(|c| c.selected_path.as_ref() == Some(&sel.path))
            })
            .or_else(|| self.columns.len().checked_sub(1));

        if let Some(col_idx) = target_idx {
            self.toggle_column_collapse(col_idx, cx);
        }
    }

    /// Explicitly focuses this tab's root view so keyboard navigation works immediately on tab switch.
    pub fn focus_tab(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle);
        cx.notify();
    }

    /// Handles keyboard input for Ctrl+H, Ctrl+C/X/V, Ctrl+Z/Y, Ctrl+N, Ctrl+F, Ctrl+P, Ctrl+J, Ctrl+Shift+S, Ctrl+Comma, Ctrl+Backslash, Ctrl+Grave, F2, Delete, and arrows.
    fn handle_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control;
        let shift = event.keystroke.modifiers.shift;

        if key == "escape" && (self.context_menu.is_some() || self.options_open) {
            self.context_menu = None;
            self.options_open = false;
            cx.notify();
            return;
        }

        // Toggles focus between the Terminal Dock and the file browser (`Ctrl+J`).
        if ctrl && key == "j" {
            let term_focused = self.terminal.read(cx).is_focused(window);
            if term_focused {
                window.focus(&self.focus_handle);
            } else {
                self.terminal
                    .update(cx, |term, cx| term.focus_and_expand(window, cx));
            }
            cx.notify();
            return;
        }

        // Toggles Terminal Auto Sync (`Ctrl+Shift+S`).
        if ctrl && shift && key == "s" {
            self.terminal.update(cx, |term, cx| term.toggle_auto_sync(cx));
            return;
        }

        if ctrl && key == "h" {
            self.show_hidden = !self.show_hidden;
            self.refresh_all_columns(false);
            cx.notify();
            return;
        }

        // Ctrl+F activates search from anywhere (even while popovers are open).
        if ctrl && key == "f" {
            self.activate_search(window, cx);
            return;
        }

        // Routes typing and cursor navigation to inline Rename input when active.
        if self.renaming_active {
            if key == "escape" {
                self.renaming_active = false;
                self.rename_select_all = false;
                cx.notify();
            } else if key == "enter" {
                self.confirm_rename(cx);
            } else if Self::apply_text_edit(
                &mut self.rename_buffer,
                &mut self.rename_cursor,
                &mut self.rename_select_all,
                event,
            ) {
                cx.notify();
            }
            return;
        }

        // Routes typing and cursor navigation to the "New" item input if open.
        if self.new_menu_open {
            if key == "escape" {
                self.new_menu_open = false;
                self.new_item_name.clear();
                self.new_item_cursor = 0;
                self.new_item_select_all = false;
                self.new_target_dir = None;
                cx.notify();
            } else if key == "enter" {
                self.confirm_create_new(cx);
            } else if Self::apply_text_edit(
                &mut self.new_item_name,
                &mut self.new_item_cursor,
                &mut self.new_item_select_all,
                event,
            ) {
                cx.notify();
            }
            return;
        }

        // Routes typing, Tab scope toggle, and Up/Down list navigation to the search bar when focused.
        if self.search_focused {
            match key {
                "escape" => {
                    self.search_generation.fetch_add(1, Ordering::Relaxed);
                    self.search_query.clear();
                    self.search_cursor = 0;
                    self.search_select_all = false;
                    self.search_results.clear();
                    self.search_selected_idx = 0;
                    self.search_in_progress = false;
                    self.search_focused = false;
                    cx.notify();
                }
                "tab" => {
                    self.search_scope = match self.search_scope {
                        SearchScope::Current => SearchScope::All,
                        SearchScope::All => SearchScope::Current,
                    };
                    if !self.search_query.is_empty() {
                        self.run_search(cx);
                    }
                    cx.notify();
                }
                "down" => {
                    if !self.search_results.is_empty() {
                        self.search_selected_idx =
                            (self.search_selected_idx + 1).min(self.search_results.len() - 1);
                        self.search_scroll_handle
                            .scroll_to_item(self.search_selected_idx, ScrollStrategy::Center);
                        cx.notify();
                    }
                }
                "up" => {
                    if !self.search_results.is_empty() {
                        self.search_selected_idx = self.search_selected_idx.saturating_sub(1);
                        self.search_scroll_handle
                            .scroll_to_item(self.search_selected_idx, ScrollStrategy::Center);
                        cx.notify();
                    }
                }
                "enter" => {
                    if let Some(selected_hit) =
                        self.search_results.get(self.search_selected_idx).cloned()
                    {
                        self.jump_to_path(&selected_hit.path, cx);
                    }
                }
                _ => {
                    if Self::apply_text_edit(
                        &mut self.search_query,
                        &mut self.search_cursor,
                        &mut self.search_select_all,
                        event,
                    ) {
                        self.run_search(cx);
                        cx.notify();
                    }
                }
            }
            return;
        }

        // Global file operation hotkeys and Miller column arrow navigation when no text input is active.
        if ctrl {
            match key {
                "c" => {
                    self.copy_selected_to_clipboard(ClipboardOp::Copy, cx);
                    return;
                }
                "x" => {
                    self.copy_selected_to_clipboard(ClipboardOp::Cut, cx);
                    return;
                }
                "v" => {
                    self.paste_from_clipboard(cx);
                    return;
                }
                "z" if shift => {
                    self.redo_last_action(cx);
                    return;
                }
                "z" => {
                    self.undo_last_action(cx);
                    return;
                }
                "y" => {
                    self.redo_last_action(cx);
                    return;
                }
                "n" => {
                    self.open_new_popover(false, None, window, cx);
                    return;
                }
                "p" => {
                    self.inspector_tab = match self.inspector_tab {
                        InspectorTab::FolderInfo => {
                            if let Some(entry) = self.selected_entry.clone() {
                                self.load_preview_for_entry(&entry, cx);
                            }
                            InspectorTab::Preview
                        }
                        InspectorTab::Preview => InspectorTab::FolderInfo,
                    };
                    cx.notify();
                    return;
                }
                "," | "comma" => {
                    self.options_open = !self.options_open;
                    self.new_menu_open = false;
                    self.context_menu = None;
                    cx.notify();
                    return;
                }
                "\\" | "backslash" => {
                    self.toggle_active_column_collapse(cx);
                    return;
                }
                "`" | "grave" => {
                    self.terminal.update(cx, |term, cx| term.toggle_collapsed(cx));
                    return;
                }
                _ => {}
            }
        } else {
            match key {
                "up" => {
                    self.navigate_column_vertical(-1, cx);
                }
                "down" => {
                    self.navigate_column_vertical(1, cx);
                }
                "right" => {
                    self.navigate_column_horizontal(true, cx);
                }
                "left" => {
                    self.navigate_column_horizontal(false, cx);
                }
                "enter" => {
                    if let Some(entry) = self.selected_entry.clone() {
                        if entry.is_dir {
                            self.navigate_column_horizontal(true, cx);
                        } else {
                            let _ = open_with_default(&entry.path);
                        }
                    }
                }
                "f2" => {
                    self.start_rename(window, cx);
                }
                "delete" if self.selected_entry.is_some() => {
                    if self.confirm_delete_active {
                        self.execute_delete_selected(cx);
                    } else {
                        self.confirm_delete_active = true;
                        cx.notify();
                    }
                }
                _ => {}
            }
        }
    }

    /// Creates the requested file or folder in the target or deepest active column.
    fn confirm_create_new(&mut self, cx: &mut Context<Self>) {
        let name = self.new_item_name.trim().to_string();
        if name.is_empty() {
            return;
        }

        let Some(target_dir) = self
            .new_target_dir
            .clone()
            .or_else(|| self.columns.last().map(|c| c.dir_path.clone()))
        else {
            return;
        };

        let is_dir = self.new_item_is_folder;
        let result = if is_dir {
            create_folder(&target_dir, &name)
        } else {
            create_file(&target_dir, &name)
        };

        match result {
            Ok(created_path) => {
                self.cache.invalidate(&target_dir);
                Self::broadcast_dir_changes(vec![target_dir], cx);
                self.undo_stack.push(UndoableAction::Create {
                    created_path,
                    is_dir,
                });
                self.redo_stack.clear();

                self.refresh_all_columns(true);
                self.new_menu_open = false;
                self.new_item_name.clear();
                self.new_item_cursor = 0;
                self.new_item_select_all = false;
                self.new_target_dir = None;
                self.inspected_folder = None;
                self.refresh_inspected_folder(cx);
            }
            Err(err) => {
                self.status_message = Some(format!("Create failed: {err}"));
            }
        }
        cx.notify();
    }

    /// Renders a row of default grayscale + warm folder color swatches for `target_dir`.
    fn render_folder_color_swatches(
        &self,
        id_prefix: &str,
        target_dir: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.global::<EzTheme>().clone();
        let active_warm_idx = target_dir
            .as_ref()
            .and_then(|p| self.folder_colors.get_color(p));

        div()
            .flex()
            .items_center()
            .gap_1p5()
            .child({
                let folder_clone = target_dir.clone();
                let is_default = active_warm_idx.is_none();
                div()
                    .id(ElementId::Name(format!("{id_prefix}-default").into()))
                    .w(px(18.0))
                    .h(px(18.0))
                    .rounded_full()
                    .cursor_pointer()
                    .bg(theme.folder_default)
                    .border_2()
                    .border_color(if is_default {
                        theme.text_primary
                    } else {
                        gpui::transparent_black()
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(dir) = &folder_clone {
                            this.folder_colors.set_color(dir, None);
                            this.context_menu = None;
                            cx.notify();
                        }
                    }))
            })
            .children(theme.warm_colors.iter().enumerate().map(|(idx, color)| {
                let folder_clone = target_dir.clone();
                let is_active = active_warm_idx == Some(idx);
                div()
                    .id(ElementId::Name(format!("{id_prefix}-warm-{idx}").into()))
                    .w(px(18.0))
                    .h(px(18.0))
                    .rounded_full()
                    .cursor_pointer()
                    .bg(*color)
                    .border_2()
                    .border_color(if is_active {
                        theme.text_primary
                    } else {
                        gpui::transparent_black()
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(dir) = &folder_clone {
                            this.folder_colors.set_color(dir, Some(idx));
                            this.context_menu = None;
                            cx.notify();
                        }
                    }))
            }))
    }

    /// Renders the vector pie/donut chart showing file category distribution.
    fn render_pie_chart(&self, stats: &FolderStats, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<EzTheme>().clone();
        let slices: Vec<(usize, u64)> = stats
            .category_bytes
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, bytes)| *bytes > 0)
            .collect();
        let total_bytes = stats.total_bytes.max(1) as f32;
        let palette = theme.cold_colors;
        let hole_color = theme.bg_panel;
        let empty_ring = theme.border_subtle;

        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap_2p5()
            .child(
                div().w(px(136.0)).h(px(136.0)).child(
                    canvas(
                        move |_, _, _| {},
                        move |bounds, _, window, _| {
                            let center = bounds.center();
                            let radius = bounds.size.width.min(bounds.size.height) * 0.46;
                            let inner_radius = radius * 0.56;

                            if slices.is_empty() {
                                let mut ring = PathBuilder::fill();
                                let steps = 48;
                                for i in 0..=steps {
                                    let angle = (i as f32 / steps as f32) * TAU;
                                    let pt = point(
                                        center.x + radius * angle.cos(),
                                        center.y + radius * angle.sin(),
                                    );
                                    if i == 0 {
                                        ring.move_to(pt);
                                    } else {
                                        ring.line_to(pt);
                                    }
                                }
                                ring.close();
                                if let Ok(path) = ring.build() {
                                    window.paint_path(path, empty_ring);
                                }
                            } else {
                                let mut start_angle = -FRAC_PI_2;
                                for (cat_idx, bytes) in &slices {
                                    let sweep = (*bytes as f32 / total_bytes) * TAU;
                                    let steps = ((sweep / TAU) * 64.0).ceil().max(4.0) as usize;

                                    let mut wedge = PathBuilder::fill();
                                    wedge.move_to(center);
                                    for step in 0..=steps {
                                        let theta =
                                            start_angle + (step as f32 / steps as f32) * sweep;
                                        wedge.line_to(point(
                                            center.x + radius * theta.cos(),
                                            center.y + radius * theta.sin(),
                                        ));
                                    }
                                    wedge.close();
                                    if let Ok(path) = wedge.build() {
                                        window.paint_path(path, palette[*cat_idx]);
                                    }
                                    start_angle += sweep;
                                }
                            }

                            let mut hole = PathBuilder::fill();
                            let hole_steps = 40;
                            for i in 0..=hole_steps {
                                let angle = (i as f32 / hole_steps as f32) * TAU;
                                let pt = point(
                                    center.x + inner_radius * angle.cos(),
                                    center.y + inner_radius * angle.sin(),
                                );
                                if i == 0 {
                                    hole.move_to(pt);
                                } else {
                                    hole.line_to(pt);
                                }
                            }
                            hole.close();
                            if let Ok(path) = hole.build() {
                                window.paint_path(path, hole_color);
                            }
                        },
                    )
                    .size_full(),
                ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(CATEGORY_LABELS.iter().enumerate().filter_map(|(idx, label)| {
                        let bytes = stats.category_bytes[idx];
                        if bytes == 0 {
                            return None;
                        }
                        let pct = ((bytes as f64 / stats.total_bytes.max(1) as f64) * 100.0).round()
                            as u64;
                        Some(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_xs()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .w(px(8.0))
                                                .h(px(8.0))
                                                .rounded_sm()
                                                .bg(theme.cold_colors[idx]),
                                        )
                                        .child(
                                            div()
                                                .text_color(theme.text_secondary)
                                                .child(*label),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_color(theme.text_muted)
                                        .child(format!("{} ({}%)", format_bytes(bytes), pct)),
                                ),
                        )
                    })),
            )
    }

    /// Renders a label/value metadata row in the Inspector panel.
    fn render_stat_row(&self, label: &str, value: &str, theme: &EzTheme) -> impl IntoElement {
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .text_xs()
            .child(div().text_color(theme.text_muted).child(label.to_string()))
            .child(div().text_color(theme.text_primary).child(value.to_string()))
    }

    /// Renders the Inspector `Preview` tab for images, documents, or entry metadata.
    fn render_preview_pane(&self, theme: &EzTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(entry) = &self.selected_entry else {
            return div()
                .flex_1()
                .p_3()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(theme.text_muted)
                .child("Select a file to preview")
                .into_any_element();
        };

        let open_path = entry.path.clone();
        let modified_str = format_timestamp(entry.modified);

        div()
            .id("inspector-preview-scroll")
            .flex_1()
            .w_full()
            .p_3()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2p5()
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text_primary)
                    .child(entry.name.clone()),
            )
            .child(match &self.preview_content {
                FilePreviewContent::Loading => div()
                    .w_full()
                    .h(px(180.0))
                    .rounded_md()
                    .bg(theme.bg_elevated)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(theme.text_muted)
                    .child("Loading preview...")
                    .into_any_element(),
                FilePreviewContent::Image(render_img) => div()
                    .w_full()
                    .p_2()
                    .rounded_md()
                    .bg(theme.bg_elevated)
                    .border_1()
                    .border_color(theme.border_subtle)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        img(ImageSource::Render(render_img.clone()))
                            .max_w_full()
                            .max_h(px(240.0)),
                    )
                    .into_any_element(),
                FilePreviewContent::Text(snippet) => div()
                    .id("inspector-text-preview")
                    .w_full()
                    .max_h(px(280.0))
                    .p_2p5()
                    .rounded_md()
                    .bg(theme.bg_base)
                    .border_1()
                    .border_color(theme.border_subtle)
                    .overflow_y_scroll()
                    .font_family("monospace")
                    .text_xs()
                    .text_color(theme.text_primary)
                    .child(snippet.clone())
                    .into_any_element(),
                FilePreviewContent::Unsupported => div()
                    .w_full()
                    .h(px(120.0))
                    .rounded_md()
                    .bg(theme.bg_elevated)
                    .border_1()
                    .border_color(theme.border_subtle)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(theme.text_muted)
                    .child("No inline preview available")
                    .into_any_element(),
            })
            .child(
                div()
                    .p_2p5()
                    .rounded_md()
                    .bg(theme.bg_elevated)
                    .border_1()
                    .border_color(theme.border_subtle)
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(self.render_stat_row("Size", &format_bytes(entry.size), theme))
                    .child(self.render_stat_row("Modified", &modified_str, theme))
                    .child(self.render_stat_row(
                        "Type",
                        entry.extension.as_deref().unwrap_or("File"),
                        theme,
                    )),
            )
            .when(!entry.is_dir, |el| {
                el.child(
                    div()
                        .id("preview-open-default-btn")
                        .w_full()
                        .py_1p5()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(theme.accent)
                        .text_center()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.bg_base)
                        .child("Open File")
                        .on_click(cx.listener(move |_, _, _, _| {
                            let _ = open_with_default(&open_path);
                        })),
                )
            })
            .into_any_element()
    }

    /// Renders the right-hand inspector with Folder Info and Preview tabs plus left-edge resize handle.
    fn render_inspector_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<EzTheme>().clone();
        let active_dir = self
            .inspected_folder
            .clone()
            .unwrap_or_else(|| self.active_dir());
        let folder_name = active_dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| active_dir.display().to_string());

        div()
            .id("inspector-panel")
            .relative()
            .w(px(self.inspector_width_px))
            .h_full()
            .bg(theme.bg_panel)
            .border_l_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            // Left-edge resize splitter.
            .child(
                div()
                    .id("inspector-left-resizer")
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(px(5.0))
                    .h_full()
                    .cursor(CursorStyle::ResizeLeftRight)
                    .hover(|s| s.bg(theme.accent))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            this.active_resize = Some(ActiveResizeTarget::Inspector {
                                start_x: event.position.x,
                                start_width: this.inspector_width_px,
                            });
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ),
            )
            // Inspector Tab Bar.
            .child(
                div()
                    .w_full()
                    .h(px(30.0))
                    .px_2()
                    .border_b_1()
                    .border_color(theme.border_subtle)
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .id("insp-tab-info")
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(if self.inspector_tab == InspectorTab::FolderInfo {
                                theme.bg_active
                            } else {
                                theme.bg_panel
                            })
                            .text_xs()
                            .text_color(if self.inspector_tab == InspectorTab::FolderInfo {
                                theme.accent
                            } else {
                                theme.text_secondary
                            })
                            .child("Folder Info")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.inspector_tab = InspectorTab::FolderInfo;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("insp-tab-preview")
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(if self.inspector_tab == InspectorTab::Preview {
                                theme.bg_active
                            } else {
                                theme.bg_panel
                            })
                            .text_xs()
                            .text_color(if self.inspector_tab == InspectorTab::Preview {
                                theme.accent
                            } else {
                                theme.text_secondary
                            })
                            .child("Preview")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.inspector_tab = InspectorTab::Preview;
                                if let Some(entry) = this.selected_entry.clone() {
                                    this.load_preview_for_entry(&entry, cx);
                                }
                                cx.notify();
                            })),
                    ),
            )
            // Inspector Body.
            .child(match self.inspector_tab {
                InspectorTab::FolderInfo => div()
                    .id("inspector-info-scroll")
                    .flex_1()
                    .p_3()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.text_primary)
                            .child(folder_name),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.text_muted)
                            .child(active_dir.display().to_string()),
                    )
                    .child(
                        div()
                            .pt_1()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.text_muted)
                                    .child("Folder Color"),
                            )
                            .child(self.render_folder_color_swatches(
                                "insp-folder",
                                Some(active_dir.clone()),
                                cx,
                            )),
                    )
                    .child(if let Some(stats) = &self.folder_stats {
                        div()
                            .mt_1()
                            .flex()
                            .flex_col()
                            .gap_2p5()
                            .child(
                                div()
                                    .p_2p5()
                                    .rounded_md()
                                    .bg(theme.bg_elevated)
                                    .border_1()
                                    .border_color(theme.border_subtle)
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .child(self.render_stat_row(
                                        "Total Size",
                                        &format_bytes(stats.total_bytes),
                                        &theme,
                                    ))
                                    .child(self.render_stat_row(
                                        "Files",
                                        &stats.file_count.to_string(),
                                        &theme,
                                    )),
                            )
                            .child(self.render_pie_chart(stats, cx))
                            .into_any_element()
                    } else {
                        div()
                            .mt_2()
                            .p_2p5()
                            .rounded_md()
                            .bg(theme.bg_elevated)
                            .text_xs()
                            .text_color(theme.text_muted)
                            .child(if self.stats_loading {
                                "Calculating folder stats..."
                            } else {
                                "No stats available"
                            })
                            .into_any_element()
                    })
                    .into_any_element(),
                InspectorTab::Preview => self.render_preview_pane(&theme, cx).into_any_element(),
            })
    }

    /// Renders the top search bar, scope toggle, New button, and Options trigger.
    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<EzTheme>().clone();
        let active_path_str = self
            .columns
            .last()
            .map(|c| c.dir_path.display().to_string())
            .unwrap_or_default();
        let placeholder = match self.search_scope {
            SearchScope::Current => format!("Search in {active_path_str}..."),
            SearchScope::All => "Search all files...".to_string(),
        };

        div()
            .id("files-toolbar")
            .w_full()
            .h(px(40.0))
            .px_3()
            .bg(theme.bg_panel)
            .border_b_1()
            .border_color(theme.border)
            .flex()
            .items_center()
            .gap_2()
            // *===== Search Bar =====*
            .child(
                div()
                    .id("files-search-box")
                    .flex_1()
                    .min_w_0()
                    .h(px(28.0))
                    .px_2p5()
                    .rounded_md()
                    .bg(theme.bg_base)
                    .border_1()
                    .border_color(if self.search_focused {
                        theme.accent
                    } else {
                        theme.border
                    })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.activate_search(window, cx);
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .overflow_hidden()
                            .child(div().text_xs().text_color(theme.text_muted).child("⌕"))
                            .child(self.render_editable_text(
                                &self.search_query,
                                self.search_cursor,
                                self.search_select_all,
                                &placeholder,
                                self.search_focused,
                                cx,
                            )),
                    )
                    .when(!self.search_query.is_empty(), |el| {
                        el.child(
                            div()
                                .id("search-clear-btn")
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .text_xs()
                                .text_color(theme.text_muted)
                                .hover(|s| s.bg(theme.bg_hover).text_color(theme.text_primary))
                                .child("×")
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.search_generation.fetch_add(1, Ordering::Relaxed);
                                    this.search_query.clear();
                                    this.search_cursor = 0;
                                    this.search_select_all = false;
                                    this.search_results.clear();
                                    this.search_selected_idx = 0;
                                    this.search_in_progress = false;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("search-scope-toggle")
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(theme.bg_elevated)
                            .text_xs()
                            .text_color(theme.accent)
                            .hover(|s| s.bg(theme.bg_hover))
                            .child(match self.search_scope {
                                SearchScope::Current => "Current",
                                SearchScope::All => "All",
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.search_scope = match this.search_scope {
                                    SearchScope::Current => SearchScope::All,
                                    SearchScope::All => SearchScope::Current,
                                };
                                if !this.search_query.is_empty() {
                                    this.run_search(cx);
                                }
                                cx.notify();
                            })),
                    ),
            )
            // *===== New Button =====*
            .child(
                div()
                    .id("files-new-btn")
                    .h(px(28.0))
                    .px_3()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if self.new_menu_open {
                        theme.bg_active
                    } else {
                        theme.bg_elevated
                    })
                    .border_1()
                    .border_color(theme.border)
                    .hover(|s| s.bg(theme.bg_hover))
                    .flex()
                    .items_center()
                    .text_xs()
                    .text_color(theme.text_primary)
                    .child("+ New")
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.new_menu_open {
                            this.new_menu_open = false;
                            cx.notify();
                        } else {
                            this.open_new_popover(false, None, window, cx);
                        }
                    })),
            )
            // *===== Options Button =====*
            .child(
                div()
                    .id("files-options-btn")
                    .h(px(28.0))
                    .px_3()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if self.options_open {
                        theme.bg_active
                    } else {
                        theme.bg_elevated
                    })
                    .border_1()
                    .border_color(theme.border)
                    .hover(|s| s.bg(theme.bg_hover))
                    .flex()
                    .items_center()
                    .text_xs()
                    .text_color(theme.text_primary)
                    .child("Options ▾")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.options_open = !this.options_open;
                        this.new_menu_open = false;
                        this.context_menu = None;
                        cx.notify();
                    })),
            )
    }

    /// Renders the Options popover (Icon Size, Sort, Show Hidden, Admin).
    fn render_options_popover(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<EzTheme>().clone();
        let icon_sizes = [
            (IconSize::Small, "S"),
            (IconSize::Medium, "M"),
            (IconSize::Large, "L"),
        ];

        div()
            .id("options-popover")
            .w(px(230.0))
            .p_3()
            .rounded_lg()
            .bg(theme.bg_elevated)
            .border_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap_2p5()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.text_primary)
                            .child("Icon Size"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .children(icon_sizes.into_iter().map(|(size_variant, label)| {
                                let active = self.icon_size == size_variant;
                                div()
                                    .id(ElementId::Name(format!("icon-sz-{label}").into()))
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .bg(if active {
                                        theme.accent
                                    } else {
                                        theme.bg_panel
                                    })
                                    .text_xs()
                                    .text_color(if active {
                                        theme.bg_base
                                    } else {
                                        theme.text_secondary
                                    })
                                    .child(label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.icon_size = size_variant;
                                        cx.notify();
                                    }))
                            })),
                    ),
            )
            .child(div().w_full().h(px(1.0)).bg(theme.border_subtle))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.text_muted)
                            .child("Sort"),
                    )
                    .children(SortOrder::all().iter().copied().map(|order| {
                        let active = self.sort_order == order;
                        div()
                            .id(ElementId::Name(format!("sort-{:?}", order).into()))
                            .px_1p5()
                            .py_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.bg_hover))
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(if active {
                                theme.text_primary
                            } else {
                                theme.text_secondary
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.sort_order = order;
                                this.refresh_all_columns(false);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_color(if active {
                                        theme.accent
                                    } else {
                                        theme.text_muted
                                    })
                                    .child(if active { "◉" } else { "○" }),
                            )
                            .child(order.label())
                    })),
            )
            .child(div().w_full().h(px(1.0)).bg(theme.border_subtle))
            .child(
                div()
                    .id("toggle-hidden-row")
                    .px_1p5()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.bg_hover))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_hidden = !this.show_hidden;
                        this.refresh_all_columns(false);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_color(theme.text_primary)
                            .child(if self.show_hidden { "☑" } else { "☐" })
                            .child("Show Hidden Files"),
                    )
                    .child(div().text_color(theme.text_muted).child("Ctrl+H")),
            )
            .child(
                div()
                    .id("admin-relaunch-row")
                    .px_1p5()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.bg_hover))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .on_click(cx.listener(|this, _, window, cx| {
                        if !this.is_admin {
                            match relaunch_as_admin() {
                                Ok(_) => window.remove_window(),
                                Err(err) => {
                                    this.status_message = Some(format!("Admin relaunch failed: {err}"));
                                    cx.notify();
                                }
                            }
                        }
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_color(if self.is_admin {
                                theme.warning
                            } else {
                                theme.text_primary
                            })
                            .child(if self.is_admin { "☑" } else { "☐" })
                            .child("Admin Mode"),
                    )
                    .child(
                        div()
                            .text_color(theme.text_muted)
                            .child(if self.is_admin { "Active" } else { "Relaunch" }),
                    ),
            )
    }

    /// Renders a single clickable row inside the right-click context menu.
    fn render_context_menu_item<F>(
        &self,
        id: &'static str,
        label: &'static str,
        shortcut: &'static str,
        danger: bool,
        on_select: F,
        cx: &mut Context<Self>,
    ) -> impl IntoElement
    where
        F: Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    {
        let theme = cx.global::<EzTheme>().clone();
        div()
            .id(id)
            .group(id)
            .w_full()
            .px_2()
            .py_1()
            .rounded_sm()
            .cursor_pointer()
            .hover(|s| {
                if danger {
                    s.bg(theme.danger)
                } else {
                    s.bg(theme.bg_hover)
                }
            })
            .flex()
            .items_center()
            .justify_between()
            .text_xs()
            .on_click(cx.listener(move |this, _, window, cx| {
                this.context_menu = None;
                on_select(this, window, cx);
            }))
            .child(
                div()
                    .text_color(if danger {
                        theme.danger
                    } else {
                        theme.text_primary
                    })
                    .when(danger, |el| {
                        el.group_hover(id, |s| s.text_color(theme.bg_base))
                    })
                    .child(label),
            )
            .child(
                div()
                    .text_color(theme.text_muted)
                    .when(danger, |el| {
                        el.group_hover(id, |s| s.text_color(theme.bg_base))
                    })
                    .child(shortcut),
            )
    }

    /// Renders the right-click context menu with create actions, file operations, and folder colors.
    fn render_entry_context_menu(
        &self,
        menu: &EntryContextMenu,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.global::<EzTheme>().clone();
        let item_name = menu
            .target_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "/".to_string());
        let has_clipboard = cx
            .try_global::<EzClipboard>()
            .and_then(|c| c.source_path.as_ref())
            .is_some();
        let can_undo = !self.undo_stack.is_empty();
        let can_redo = !self.redo_stack.is_empty();

        let open_path = menu.target_path.clone();
        let target_dir = if menu.is_dir {
            menu.target_path.clone()
        } else {
            menu.target_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.active_dir())
        };
        let new_file_dir = target_dir.clone();
        let new_folder_dir = target_dir.clone();
        let paste_dir = target_dir;

        div()
            .id("entry-context-menu")
            .w(px(225.0))
            .p_2()
            .rounded_lg()
            .bg(theme.bg_elevated)
            .border_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap_1()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .px_2()
                    .py_0p5()
                    .whitespace_nowrap()
                    .truncate()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text_primary)
                    .child(item_name),
            )
            .child(div().w_full().h(px(1.0)).bg(theme.border_subtle))
            .child(self.render_context_menu_item(
                "ctx-new-file",
                "New File",
                "Ctrl+N",
                false,
                move |this, window, cx| {
                    this.open_new_popover(false, Some(new_file_dir.clone()), window, cx);
                },
                cx,
            ))
            .child(self.render_context_menu_item(
                "ctx-new-folder",
                "New Folder",
                "",
                false,
                move |this, window, cx| {
                    this.open_new_popover(true, Some(new_folder_dir.clone()), window, cx);
                },
                cx,
            ))
            .child(div().w_full().h(px(1.0)).bg(theme.border_subtle))
            .when(!menu.is_container_area, |el| {
                el.child(self.render_context_menu_item(
                    "ctx-open",
                    "Open",
                    "Enter",
                    false,
                    move |_, _, _| {
                        let _ = open_with_default(&open_path);
                    },
                    cx,
                ))
                .child(self.render_context_menu_item(
                    "ctx-copy",
                    "Copy",
                    "Ctrl+C",
                    false,
                    |this, _, cx| {
                        this.copy_selected_to_clipboard(ClipboardOp::Copy, cx);
                    },
                    cx,
                ))
                .child(self.render_context_menu_item(
                    "ctx-cut",
                    "Cut",
                    "Ctrl+X",
                    false,
                    |this, _, cx| {
                        this.copy_selected_to_clipboard(ClipboardOp::Cut, cx);
                    },
                    cx,
                ))
            })
            .when(has_clipboard, |el| {
                el.child(self.render_context_menu_item(
                    "ctx-paste",
                    "Paste",
                    "Ctrl+V",
                    false,
                    move |this, _, cx| {
                        this.paste_from_clipboard_into(paste_dir.clone(), cx);
                    },
                    cx,
                ))
            })
            .when(!menu.is_container_area, |el| {
                el.child(self.render_context_menu_item(
                    "ctx-rename",
                    "Rename",
                    "F2",
                    false,
                    |this, window, cx| {
                        this.start_rename(window, cx);
                    },
                    cx,
                ))
                .child(self.render_context_menu_item(
                    "ctx-delete",
                    "Delete",
                    "Del",
                    true,
                    |this, _, cx| {
                        this.execute_delete_selected(cx);
                    },
                    cx,
                ))
            })
            .when(can_undo || can_redo, |el| {
                el.child(div().w_full().h(px(1.0)).bg(theme.border_subtle))
                    .when(can_undo, |u_el| {
                        u_el.child(self.render_context_menu_item(
                            "ctx-undo",
                            "Undo",
                            "Ctrl+Z",
                            false,
                            |this, _, cx| {
                                this.undo_last_action(cx);
                            },
                            cx,
                        ))
                    })
                    .when(can_redo, |r_el| {
                        r_el.child(self.render_context_menu_item(
                            "ctx-redo",
                            "Redo",
                            "Ctrl+Y",
                            false,
                            |this, _, cx| {
                                this.redo_last_action(cx);
                            },
                            cx,
                        ))
                    })
            })
            .when(menu.is_dir, |el| {
                el.child(div().w_full().h(px(1.0)).bg(theme.border_subtle))
                    .child(
                        div()
                            .px_2()
                            .pt_0p5()
                            .text_xs()
                            .text_color(theme.text_muted)
                            .child("Folder Color"),
                    )
                    .child(
                        div().px_2().pb_1().child(self.render_folder_color_swatches(
                            "ctx-folder",
                            Some(menu.target_path.clone()),
                            cx,
                        )),
                    )
            })
    }

    /// Renders the "+ New" creation popover with full cursor editing for adding files or folders.
    fn render_new_popover(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<EzTheme>().clone();
        let target_label = self
            .new_target_dir
            .as_ref()
            .or_else(|| self.columns.last().map(|c| &c.dir_path))
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "/".to_string());

        div()
            .id("new-item-popover")
            .w(px(250.0))
            .p_3()
            .rounded_lg()
            .bg(theme.bg_elevated)
            .border_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap_2()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .text_xs()
                    .text_color(theme.text_muted)
                    .child(format!("Create inside {target_label}")),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(
                        div()
                            .id("new-type-file")
                            .flex_1()
                            .py_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_center()
                            .text_xs()
                            .bg(if !self.new_item_is_folder {
                                theme.accent
                            } else {
                                theme.bg_panel
                            })
                            .text_color(if !self.new_item_is_folder {
                                theme.bg_base
                            } else {
                                theme.text_secondary
                            })
                            .child("File")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.new_item_is_folder = false;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("new-type-folder")
                            .flex_1()
                            .py_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_center()
                            .text_xs()
                            .bg(if self.new_item_is_folder {
                                theme.accent
                            } else {
                                theme.bg_panel
                            })
                            .text_color(if self.new_item_is_folder {
                                theme.bg_base
                            } else {
                                theme.text_secondary
                            })
                            .child("Folder")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.new_item_is_folder = true;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .px_2()
                    .py_1p5()
                    .rounded_sm()
                    .bg(theme.bg_base)
                    .border_1()
                    .border_color(theme.accent)
                    .child(self.render_editable_text(
                        &self.new_item_name,
                        self.new_item_cursor,
                        self.new_item_select_all,
                        "Type name & press Enter...",
                        true,
                        cx,
                    )),
            )
    }

    /// Renders horizontally scrollable Miller columns with individual collapse toggles, drag-and-drop, and per-column resize handles.
    fn render_miller_columns(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<EzTheme>().clone();
        let row_h = self.icon_size.row_height_px();
        let icon_sz = self.icon_size.icon_px();

        div()
            .id("miller-columns-scroll")
            .track_scroll(&self.columns_scroll_handle)
            .flex_1()
            .h_full()
            .overflow_x_scroll()
            .flex()
            .children(self.columns.iter().enumerate().map(|(col_idx, col)| {
                let col_dir = col.dir_path.clone();
                let header_dir = col.dir_path.clone();
                let empty_area_dir = col.dir_path.clone();
                let drop_col_dir = col.dir_path.clone();
                let col_title = col.title.clone();
                let entry_count = col.entries.len();
                let col_width = col.width_px;

                if col.collapsed {
                    div()
                        .id(ElementId::Name(format!("col-collapsed-{col_idx}").into()))
                        .w(px(36.0))
                        .min_w(px(36.0))
                        .h_full()
                        .bg(theme.bg_panel)
                        .border_r_1()
                        .border_color(theme.border)
                        .flex()
                        .flex_col()
                        .items_center()
                        .py_2()
                        .gap_2()
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.bg_hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_column_collapse(col_idx, cx);
                        }))
                        .drag_over::<DraggedEntry>(move |style, _, _, _| {
                            style
                                .bg(theme.bg_active)
                                .border_1()
                                .border_color(theme.accent)
                        })
                        .on_drop(cx.listener(
                            move |this, dragged: &DraggedEntry, _, cx| {
                                this.perform_transfer(&dragged.path, &col_dir, true, true, cx);
                            },
                        ))
                        .child(div().text_xs().text_color(theme.accent).child("▶"))
                        .children(col_title.chars().take(16).map(|ch| {
                            div()
                                .text_xs()
                                .text_color(theme.text_secondary)
                                .child(ch.to_string())
                        }))
                        .into_any_element()
                } else {
                    div()
                        .id(ElementId::Name(format!("col-open-{col_idx}").into()))
                        .relative()
                        .w(px(col_width))
                        .min_w(px(col_width))
                        .h_full()
                        .bg(theme.bg_base)
                        .border_r_1()
                        .border_color(theme.border)
                        .flex()
                        .flex_col()
                        // Column Header.
                        .child(
                            div()
                                .id(ElementId::Name(format!("col-header-{col_idx}").into()))
                                .w_full()
                                .h(px(30.0))
                                .px_2p5()
                                .bg(theme.bg_panel)
                                .border_b_1()
                                .border_color(theme.border_subtle)
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_1()
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.context_menu = Some(EntryContextMenu {
                                            target_path: header_dir.clone(),
                                            is_dir: true,
                                            is_container_area: true,
                                            position: event.position,
                                        });
                                        this.options_open = false;
                                        this.new_menu_open = false;
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .whitespace_nowrap()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.text_secondary)
                                        .child(col_title),
                                )
                                .child(
                                    div()
                                        .id(ElementId::Name(
                                            format!("col-collapse-btn-{col_idx}").into(),
                                        ))
                                        .px_1()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(theme.text_muted)
                                        .hover(|s| {
                                            s.bg(theme.bg_hover).text_color(theme.text_primary)
                                        })
                                        .child("◀")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.toggle_column_collapse(col_idx, cx);
                                        })),
                                ),
                        )
                        // Column Entries Container (drop target + right-click open area).
                        .child(
                            div()
                                .id(ElementId::Name(format!("col-body-{col_idx}").into()))
                                .flex_1()
                                .w_full()
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.context_menu = Some(EntryContextMenu {
                                            target_path: empty_area_dir.clone(),
                                            is_dir: true,
                                            is_container_area: true,
                                            position: event.position,
                                        });
                                        this.options_open = false;
                                        this.new_menu_open = false;
                                        cx.notify();
                                    }),
                                )
                                .drag_over::<DraggedEntry>(move |style, _, _, _| {
                                    style.bg(theme.bg_elevated)
                                })
                                .on_drop(cx.listener(
                                    move |this, dragged: &DraggedEntry, _, cx| {
                                        this.perform_transfer(
                                            &dragged.path,
                                            &drop_col_dir,
                                            true,
                                            true,
                                            cx,
                                        );
                                    },
                                ))
                                .when(entry_count == 0, |el| {
                                    el.child(
                                        div()
                                            .px_3()
                                            .py_3()
                                            .text_xs()
                                            .text_color(theme.text_muted)
                                            .child("Empty folder"),
                                    )
                                })
                                .when(entry_count > 0, |el| {
                                    el.child(
                                        uniform_list(
                                            ElementId::Name(format!("col-ulist-{col_idx}").into()),
                                            entry_count,
                                            cx.processor(
                                                move |this, range: Range<usize>, _window, cx| {
                                                    let theme = cx.global::<EzTheme>().clone();
                                                    let Some(col_ref) = this.columns.get(col_idx)
                                                    else {
                                                        return Vec::new();
                                                    };
                                                    range
                                                        .filter_map(|row_idx| {
                                                            col_ref
                                                                .entries
                                                                .get(row_idx)
                                                                .map(|e| (row_idx, e))
                                                        })
                                                        .map(|(row_idx, entry)| {
                                                            let is_selected =
                                                                col_ref.selected_path.as_ref()
                                                                    == Some(&entry.path);
                                                            let entry_click = entry.clone();
                                                            let entry_open = entry.clone();
                                                            let entry_ctx = entry.clone();
                                                            let drag_payload = DraggedEntry {
                                                                path: entry.path.clone(),
                                                                name: entry.name.clone(),
                                                                is_dir: entry.is_dir,
                                                            };
                                                            let ghost_label = entry.name.clone();
                                                            let drop_subdir = entry.path.clone();
                                                            let is_dir_target = entry.is_dir;
                                                            let is_renaming_this =
                                                                this.renaming_active
                                                                    && this
                                                                        .selected_entry
                                                                        .as_ref()
                                                                        .map(|s| {
                                                                            s.path == entry.path
                                                                        })
                                                                        .unwrap_or(false);

                                                            let badge_color = if entry.is_dir {
                                                                theme.folder_color(
                                                                    this.folder_colors
                                                                        .get_color(&entry.path),
                                                                )
                                                            } else {
                                                                theme.file_color(
                                                                    entry.extension.as_deref(),
                                                                )
                                                            };

                                                            div()
                                                                .id(ElementId::Name(
                                                                    format!(
                                                                        "entry-{col_idx}-{row_idx}"
                                                                    )
                                                                    .into(),
                                                                ))
                                                                .w_full()
                                                                .h(px(row_h))
                                                                .px_2p5()
                                                                .cursor_pointer()
                                                                .flex()
                                                                .items_center()
                                                                .justify_between()
                                                                .gap_2()
                                                                .bg(if is_selected {
                                                                    theme.bg_active
                                                                } else {
                                                                    gpui::transparent_black()
                                                                })
                                                                .hover(|s| {
                                                                    if is_selected {
                                                                        s
                                                                    } else {
                                                                        s.bg(theme.bg_hover)
                                                                    }
                                                                })
                                                                .on_click(cx.listener(
                                                                    move |this,
                                                                          event: &ClickEvent,
                                                                          _,
                                                                          cx| {
                                                                        if event.click_count() >= 2
                                                                            && !entry_open.is_dir
                                                                        {
                                                                            let _ =
                                                                                open_with_default(
                                                                                    &entry_open
                                                                                        .path,
                                                                                );
                                                                        } else {
                                                                            this.select_entry(
                                                                                col_idx,
                                                                                entry_click.clone(),
                                                                                cx,
                                                                            );
                                                                        }
                                                                    },
                                                                ))
                                                                .on_mouse_down(
                                                                    MouseButton::Right,
                                                                    cx.listener(
                                                                        move |this,
                                                                              event: &MouseDownEvent,
                                                                              _,
                                                                              cx| {
                                                                            cx.stop_propagation();
                                                                            let target_path =
                                                                                entry_ctx
                                                                                    .path
                                                                                    .clone();
                                                                            let is_dir =
                                                                                entry_ctx.is_dir;
                                                                            this.select_entry(
                                                                                col_idx,
                                                                                entry_ctx.clone(),
                                                                                cx,
                                                                            );
                                                                            this.context_menu =
                                                                                Some(
                                                                                    EntryContextMenu {
                                                                                        target_path,
                                                                                        is_dir,
                                                                                        is_container_area: false,
                                                                                        position: event
                                                                                            .position,
                                                                                    },
                                                                                );
                                                                            this.options_open =
                                                                                false;
                                                                            this.new_menu_open =
                                                                                false;
                                                                            cx.notify();
                                                                        },
                                                                    ),
                                                                )
                                                                .on_drag(
                                                                    drag_payload,
                                                                    move |_, _, _, cx| {
                                                                        cx.new(|_| DragGhostView {
                                                                            label: ghost_label
                                                                                .clone(),
                                                                        })
                                                                    },
                                                                )
                                                                .when(is_dir_target, |el| {
                                                                    el.drag_over::<DraggedEntry>(
                                                                        move |style, _, _, _| {
                                                                            style
                                                                                .bg(theme.bg_active)
                                                                                .border_1()
                                                                                .border_color(
                                                                                    theme.accent,
                                                                                )
                                                                        },
                                                                    )
                                                                    .on_drop(cx.listener(
                                                                        move |this,
                                                                              dragged: &DraggedEntry,
                                                                              _,
                                                                              cx| {
                                                                            this.perform_transfer(
                                                                                &dragged.path,
                                                                                &drop_subdir,
                                                                                true,
                                                                                true,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    ))
                                                                })
                                                                .child(
                                                                    div()
                                                                        .flex_1()
                                                                        .min_w_0()
                                                                        .flex()
                                                                        .items_center()
                                                                        .gap_2()
                                                                        .child(
                                                                            div()
                                                                                .w(px(icon_sz))
                                                                                .h(px(icon_sz))
                                                                                .flex_shrink_0()
                                                                                .rounded_sm()
                                                                                .bg(badge_color),
                                                                        )
                                                                        .child(if is_renaming_this {
                                                                            div()
                                                                                .flex_1()
                                                                                .min_w_0()
                                                                                .px_1()
                                                                                .bg(theme.bg_elevated)
                                                                                .border_1()
                                                                                .border_color(theme.accent)
                                                                                .rounded_sm()
                                                                                .child(this.render_editable_text(
                                                                                    &this.rename_buffer,
                                                                                    this.rename_cursor,
                                                                                    this.rename_select_all,
                                                                                    "",
                                                                                    true,
                                                                                    cx,
                                                                                ))
                                                                                .into_any_element()
                                                                        } else {
                                                                            div()
                                                                                .flex_1()
                                                                                .min_w_0()
                                                                                .whitespace_nowrap()
                                                                                .truncate()
                                                                                .text_xs()
                                                                                .text_color(if entry.is_hidden {
                                                                                    theme.text_muted
                                                                                } else {
                                                                                    theme.text_primary
                                                                                })
                                                                                .child(entry.name.clone())
                                                                                .into_any_element()
                                                                        }),
                                                                )
                                                                .when(entry.is_dir, |el| {
                                                                    el.child(
                                                                        div()
                                                                            .text_xs()
                                                                            .text_color(
                                                                                theme.text_muted,
                                                                            )
                                                                            .child("›"),
                                                                    )
                                                                })
                                                        })
                                                        .collect()
                                                },
                                            ),
                                        )
                                        .track_scroll(col.scroll_handle.clone())
                                        .flex_1()
                                        .w_full(),
                                    )
                                }),
                        )
                        // Per-column right-edge resize splitter.
                        .child(
                            div()
                                .id(ElementId::Name(format!("col-resizer-{col_idx}").into()))
                                .absolute()
                                .top_0()
                                .right_0()
                                .w(px(5.0))
                                .h_full()
                                .cursor(CursorStyle::ResizeLeftRight)
                                .hover(|s| s.bg(theme.accent))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                        let start_width = this
                                            .columns
                                            .get(col_idx)
                                            .map(|c| c.width_px)
                                            .unwrap_or(240.0);
                                        this.active_resize = Some(ActiveResizeTarget::Column {
                                            col_idx,
                                            start_x: event.position.x,
                                            start_width,
                                        });
                                        cx.stop_propagation();
                                        cx.notify();
                                    }),
                                ),
                        )
                        .into_any_element()
                }
            }))
    }

    /// Renders the search results dropdown using a virtualized uniform_list with arrow-key selection.
    fn render_search_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<EzTheme>().clone();
        let hit_count = self.search_results.len();

        div()
            .id("search-results-overlay")
            .w(px(480.0))
            .p_2()
            .rounded_lg()
            .bg(theme.bg_elevated)
            .border_1()
            .border_color(theme.accent)
            .flex()
            .flex_col()
            .gap_1()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .px_2()
                    .py_0p5()
                    .text_xs()
                    .text_color(theme.text_muted)
                    .child(if self.search_in_progress {
                        "Searching...".to_string()
                    } else {
                        format!(
                            "{}{} matches ({}) — ↑↓ navigate • Tab scope • Enter open",
                            hit_count,
                            if hit_count >= 150 { "+" } else { "" },
                            match self.search_scope {
                                SearchScope::Current => "Current Folder",
                                SearchScope::All => "All Files",
                            }
                        )
                    }),
            )
            .when(hit_count > 0, |el| {
                el.child(
                    uniform_list(
                        "search-results-ulist",
                        hit_count,
                        cx.processor(|this, range: Range<usize>, _window, cx| {
                            let theme = cx.global::<EzTheme>().clone();
                            range
                                .filter_map(|idx| this.search_results.get(idx).map(|e| (idx, e)))
                                .map(|(idx, entry)| {
                                    let target_path = entry.path.clone();
                                    let is_highlighted = idx == this.search_selected_idx;
                                    let badge_color = if entry.is_dir {
                                        theme.folder_color(
                                            this.folder_colors.get_color(&entry.path),
                                        )
                                    } else {
                                        theme.file_color(entry.extension.as_deref())
                                    };

                                    div()
                                        .id(ElementId::Name(format!("search-hit-{idx}").into()))
                                        .w_full()
                                        .h(px(28.0))
                                        .px_2()
                                        .rounded_md()
                                        .cursor_pointer()
                                        .bg(if is_highlighted {
                                            theme.bg_active
                                        } else {
                                            gpui::transparent_black()
                                        })
                                        .hover(|s| s.bg(theme.bg_hover))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.jump_to_path(&target_path, cx);
                                        }))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .w(px(12.0))
                                                        .h(px(12.0))
                                                        .flex_shrink_0()
                                                        .rounded_sm()
                                                        .bg(badge_color),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .whitespace_nowrap()
                                                        .truncate()
                                                        .text_xs()
                                                        .text_color(theme.text_primary)
                                                        .child(entry.name.clone()),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .max_w(px(200.0))
                                                .whitespace_nowrap()
                                                .truncate()
                                                .text_xs()
                                                .text_color(theme.text_muted)
                                                .child(entry.path.display().to_string()),
                                        )
                                })
                                .collect()
                        }),
                    )
                    .track_scroll(self.search_scroll_handle.clone())
                    .w_full()
                    .h(px((hit_count.min(11) as f32) * 28.0)),
                )
            })
    }
}

/// Compact ghost badge rendered under the cursor while dragging a file or folder.
struct DragGhostView {
    label: String,
}

impl Render for DragGhostView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<EzTheme>().clone();
        div()
            .px_2p5()
            .py_1()
            .rounded_md()
            .bg(theme.bg_elevated)
            .border_1()
            .border_color(theme.accent)
            .text_xs()
            .text_color(theme.text_primary)
            .child(self.label.clone())
    }
}

impl Render for FilesTabView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_cross_tab_changes(cx);

        if self.initial_focus_pending {
            self.initial_focus_pending = false;
            window.focus(&self.focus_handle);
        }

        if self.scroll_to_end_pending {
            self.scroll_to_end_pending = false;
            let last_idx = self.columns.len().saturating_sub(1);
            self.columns_scroll_handle.scroll_to_item(last_idx);
        }

        let theme = cx.global::<EzTheme>().clone();
        let viewport = window.viewport_size();
        let _ = (self.shift_held, self.columns.first().map(|c| c.last_y));

        div()
            .id("files-tab-root")
            .relative()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, window, cx| {
                if let Some(target) = this.active_resize {
                    match target {
                        ActiveResizeTarget::Column {
                            col_idx,
                            start_x,
                            start_width,
                        } => {
                            let delta = f32::from(event.position.x - start_x);
                            if let Some(col) = this.columns.get_mut(col_idx) {
                                col.width_px = (start_width + delta).clamp(140.0, 560.0);
                            }
                        }
                        ActiveResizeTarget::Inspector {
                            start_x,
                            start_width,
                        } => {
                            let delta = f32::from(start_x - event.position.x);
                            this.inspector_width_px = (start_width + delta).clamp(220.0, 540.0);
                        }
                    }
                    cx.notify();
                } else if this.terminal.read(cx).is_resizing() {
                    let vh = window.viewport_size().height;
                    this.terminal
                        .update(cx, |term, cx| term.resize_from_mouse_y(event.position.y, vh, cx));
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.active_resize.is_some() {
                        this.active_resize = None;
                        cx.notify();
                    }
                    if this.terminal.read(cx).is_resizing() {
                        this.terminal.update(cx, |term, cx| term.stop_resizing(cx));
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus_handle);
                    if this.context_menu.is_some()
                        || this.options_open
                        || this.new_menu_open
                        || this.search_focused
                    {
                        this.context_menu = None;
                        this.options_open = false;
                        this.new_menu_open = false;
                        this.search_focused = false;
                        cx.notify();
                    }
                }),
            )
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            // *===== Top Action Toolbar =====*
            .child(self.render_toolbar(cx))
            // *===== Main Browser + Inspector Split =====*
            .child(
                div()
                    .relative()
                    .flex_1()
                    .w_full()
                    .flex()
                    .overflow_hidden()
                    .child(self.render_miller_columns(cx))
                    .child(self.render_inspector_panel(cx)),
            )
            // *===== Bottom Docked Terminal =====*
            .child(self.terminal.clone())
            // *===== Floating Search Overlay =====*
            .when(self.search_focused && !self.search_query.is_empty(), |el| {
                el.child(
                    div()
                        .absolute()
                        .top(px(44.0))
                        .left(px(12.0))
                        .child(self.render_search_overlay(cx)),
                )
            })
            // *===== Floating "+ New" Popover =====*
            .when(self.new_menu_open, |el| {
                el.child(
                    div()
                        .absolute()
                        .top(px(44.0))
                        .right(px(108.0))
                        .child(self.render_new_popover(cx)),
                )
            })
            // *===== Floating "Options" Popover =====*
            .when(self.options_open, |el| {
                el.child(
                    div()
                        .absolute()
                        .top(px(44.0))
                        .right(px(12.0))
                        .child(self.render_options_popover(cx)),
                )
            })
            // *===== Floating Right-Click Context Menu =====*
            .when_some(self.context_menu.clone(), |el, menu| {
                let menu_x = menu
                    .position
                    .x
                    .min((viewport.width - px(240.0)).max(px(8.0)));
                let menu_y = (menu.position.y - px(38.0))
                    .max(px(8.0))
                    .min((viewport.height - px(340.0)).max(px(8.0)));
                el.child(
                    div()
                        .absolute()
                        .left(menu_x)
                        .top(menu_y)
                        .child(self.render_entry_context_menu(&menu, cx)),
                )
            })
    }
}
