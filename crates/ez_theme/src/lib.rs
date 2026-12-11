use gpui::{rgb, rgba, App, Global, Hsla};
use serde::{Deserialize, Serialize};

/// Supported color themes for the desktop workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

/// Global palette holding surface, typography, accent, and semantic entry colors.
#[derive(Debug, Clone)]
pub struct EzTheme {
    pub mode: ThemeMode,

    // Surfaces.
    pub bg_base: Hsla,
    pub bg_panel: Hsla,
    pub bg_elevated: Hsla,
    pub bg_hover: Hsla,
    pub bg_active: Hsla,
    pub border: Hsla,
    pub border_subtle: Hsla,

    // Typography.
    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,

    // Accents and status.
    pub accent: Hsla,
    pub danger: Hsla,
    pub warning: Hsla,
    pub success: Hsla,

    // Default neutral grayscale for uncolored folders.
    pub folder_default: Hsla,

    // User-selectable warm palette for custom folder coloring.
    pub warm_colors: [Hsla; 5],

    // High-contrast cold palette for file categories.
    pub cold_colors: [Hsla; 6],
}

impl Global for EzTheme {}

impl EzTheme {
    /// Builds the default Atom One Dark inspired palette.
    pub fn atom_one_dark() -> Self {
        Self {
            mode: ThemeMode::Dark,

            // Surfaces.
            bg_base: rgb(0x282c34).into(),
            bg_panel: rgb(0x21252b).into(),
            bg_elevated: rgb(0x2c313c).into(),
            bg_hover: rgb(0x323842).into(),
            bg_active: rgb(0x3a404c).into(),
            border: rgb(0x181a1f).into(),
            border_subtle: rgba(0xffffff12).into(),

            // Typography.
            text_primary: rgb(0xabb2bf).into(),
            text_secondary: rgb(0x828997).into(),
            text_muted: rgb(0x5c6370).into(),

            // Accents and status.
            accent: rgb(0x61afef).into(),
            danger: rgb(0xe06c75).into(),
            warning: rgb(0xe5c07b).into(),
            success: rgb(0x98c379).into(),

            // Neutral grayscale for folders by default.
            folder_default: rgb(0x7f848e).into(),

            // Warm colors.
            warm_colors: [
                rgb(0xe06c75).into(),
                rgb(0xe5c07b).into(),
                rgb(0xd19a66).into(),
                rgb(0xe879a0).into(),
                rgb(0xef8354).into(),
            ],

            // Cold tones.
            cold_colors: [
                rgb(0x38bdf8).into(),
                rgb(0x3b82f6).into(),
                rgb(0xa855f7).into(),
                rgb(0x10b981).into(),
                rgb(0x6366f1).into(),
                rgb(0x64748b).into(),
            ],
        }
    }

    /// Builds the Atom One Light inspired palette.
    pub fn atom_one_light() -> Self {
        Self {
            mode: ThemeMode::Light,

            // Surfaces.
            bg_base: rgb(0xfafafa).into(),
            bg_panel: rgb(0xf0f0f1).into(),
            bg_elevated: rgb(0xffffff).into(),
            bg_hover: rgb(0xe5e5e6).into(),
            bg_active: rgb(0xd8d8da).into(),
            border: rgb(0xd3d4d5).into(),
            border_subtle: rgba(0x00000010).into(),

            // Typography.
            text_primary: rgb(0x383a42).into(),
            text_secondary: rgb(0x696c77).into(),
            text_muted: rgb(0xa0a1a7).into(),

            // Accents and status.
            accent: rgb(0x4078f2).into(),
            danger: rgb(0xe45649).into(),
            warning: rgb(0xc18401).into(),
            success: rgb(0x50a14f).into(),

            // Neutral grayscale for folders by default.
            folder_default: rgb(0x848891).into(),

            // Warm colors.
            warm_colors: [
                rgb(0xe45649).into(),
                rgb(0xc18401).into(),
                rgb(0xd96b27).into(),
                rgb(0xd64072).into(),
                rgb(0xb85d3b).into(),
            ],

            // Cold tones.
            cold_colors: [
                rgb(0x0284c7).into(),
                rgb(0x2563eb).into(),
                rgb(0x9333ea).into(),
                rgb(0x059669).into(),
                rgb(0x4f46e5).into(),
                rgb(0x475569).into(),
            ],
        }
    }

    /// Returns the theme matching the given mode.
    pub fn from_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::atom_one_dark(),
            ThemeMode::Light => Self::atom_one_light(),
        }
    }

    /// Returns the custom warm color for a folder if assigned, otherwise neutral grayscale.
    pub fn folder_color(&self, custom_warm_idx: Option<usize>) -> Hsla {
        match custom_warm_idx {
            Some(idx) => self.warm_colors[idx % self.warm_colors.len()],
            None => self.folder_default,
        }
    }

    /// Maps a file extension to a high-contrast cold color.
    pub fn file_color(&self, extension: Option<&str>) -> Hsla {
        let idx = match extension.map(|e| e.to_ascii_lowercase()).as_deref() {
            Some("png" | "jpg" | "jpeg" | "webp" | "svg" | "gif" | "ico") => 0,
            Some("rs" | "cs" | "py" | "ts" | "js" | "c" | "cpp" | "h" | "sh" | "toml" | "json") => 1,
            Some("doc" | "docx" | "pdf" | "md" | "txt" | "odt" | "rtf" | "csv") => 2,
            Some("zip" | "tar" | "gz" | "xz" | "7z" | "zst" | "rpm" | "deb" | "flatpak") => 3,
            Some("mp4" | "mkv" | "webm" | "mp3" | "wav" | "ogg" | "flac") => 4,
            _ => 5,
        };
        self.cold_colors[idx]
    }
}

/// Registers the default theme global on startup.
pub fn init(cx: &mut App) {
    cx.set_global(EzTheme::atom_one_dark());
}
