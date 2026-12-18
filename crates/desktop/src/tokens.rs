use gpui_kit::{Hsla, rgb, rgba};
use myplot_contract::ThemeMode;

/// Stitch-locked design tokens (`myplot_1` & `myplot_2`, dark native desktop + clean light theme).
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub mode: ThemeMode,
    pub canvas: Hsla,
    pub surface: Hsla,
    pub surface_elevated: Hsla,
    pub surface_subtle: Hsla,
    pub on_surface: Hsla,
    pub on_surface_muted: Hsla,
    pub on_surface_subtle: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    pub grid_minor: Hsla,
    pub grid_major: Hsla,
    pub zero_line: Hsla,

    pub primary: Hsla,
    pub on_primary: Hsla,
    pub primary_soft: Hsla,
    pub on_primary_soft: Hsla,

    pub amber: Hsla,
    pub on_amber: Hsla,
    pub amber_soft: Hsla,
    pub on_amber_soft: Hsla,

    pub emerald: Hsla,
    pub on_emerald: Hsla,
    pub emerald_soft: Hsla,
    pub on_emerald_soft: Hsla,

    pub rose: Hsla,
    pub on_rose: Hsla,
    pub rose_soft: Hsla,
    pub on_rose_soft: Hsla,
}

impl Palette {
    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::dark(),
            ThemeMode::Light => Self::light(),
        }
    }

    /// Exact Stitch Dark Native Desktop tokens from `myplot_1/code.html` & `MYPLOT_SPEC.md` Section 8.
    pub fn dark() -> Self {
        Self {
            mode: ThemeMode::Dark,
            canvas: rgb(0x0A0C10).into(),
            surface: rgb(0x11141B).into(),
            surface_elevated: rgb(0x181C26).into(),
            surface_subtle: rgb(0x0D1016).into(),
            on_surface: rgb(0xE6EAF2).into(),
            on_surface_muted: rgb(0x8B95AA).into(),
            on_surface_subtle: rgb(0x747C8D).into(),
            border: rgb(0x242938).into(),
            border_strong: rgb(0x32394D).into(),
            grid_minor: rgb(0x141822).into(),
            grid_major: rgb(0x242938).into(),
            zero_line: rgb(0x32394D).into(),

            primary: rgb(0x4C8DFF).into(),
            on_primary: rgb(0x0A0C10).into(),
            primary_soft: rgb(0x15233D).into(),
            on_primary_soft: rgb(0x7AB0FF).into(),

            amber: rgb(0xF59E0B).into(),
            on_amber: rgb(0x0A0C10).into(),
            amber_soft: rgb(0x291E0B).into(),
            on_amber_soft: rgb(0xFBBF24).into(),

            emerald: rgb(0x10B981).into(),
            on_emerald: rgb(0x0A0C10).into(),
            emerald_soft: rgb(0x0B241D).into(),
            on_emerald_soft: rgb(0x34D399).into(),

            rose: rgb(0xF43F5E).into(),
            on_rose: rgb(0x1E1E1E).into(),
            rose_soft: rgb(0x2A1118).into(),
            on_rose_soft: rgb(0xFB7185).into(),
        }
    }

    pub fn light() -> Self {
        Self {
            mode: ThemeMode::Light,
            canvas: rgb(0xF8FAFC).into(),
            surface: rgb(0xFFFFFF).into(),
            surface_elevated: rgb(0xF1F5F9).into(),
            surface_subtle: rgb(0xF4F6FA).into(),
            on_surface: rgb(0x0F172A).into(),
            on_surface_muted: rgb(0x475569).into(),
            on_surface_subtle: rgb(0x64748B).into(),
            border: rgb(0xE2E8F0).into(),
            border_strong: rgb(0xCBD5E1).into(),
            grid_minor: rgb(0xF1F5F9).into(),
            grid_major: rgb(0xE2E8F0).into(),
            zero_line: rgb(0x94A3B8).into(),

            primary: rgb(0x2563EB).into(),
            on_primary: rgb(0xFFFFFF).into(),
            primary_soft: rgb(0xDBEAFE).into(),
            on_primary_soft: rgb(0x1D4ED8).into(),

            amber: rgb(0xD97706).into(),
            on_amber: rgb(0xFFFFFF).into(),
            amber_soft: rgb(0xFEF3C7).into(),
            on_amber_soft: rgb(0xB45309).into(),

            emerald: rgb(0x059669).into(),
            on_emerald: rgb(0xFFFFFF).into(),
            emerald_soft: rgb(0xD1FAE5).into(),
            on_emerald_soft: rgb(0x047857).into(),

            rose: rgb(0xE11D48).into(),
            on_rose: rgb(0xFFFFFF).into(),
            rose_soft: rgb(0xFFE4E6).into(),
            on_rose_soft: rgb(0xBE123C).into(),
        }
    }
}

/// Parse `#RRGGBB` into GPUI `Hsla`.
pub fn hex_to_hsla(hex: &str) -> Hsla {
    let clean = hex.trim().trim_start_matches('#');
    if let Ok(val) = u32::from_str_radix(clean, 16) {
        if clean.len() == 6 {
            return rgb(val).into();
        } else if clean.len() == 8 {
            return rgba(val).into();
        }
    }
    rgb(0x4C8DFF).into()
}

pub fn with_alpha(color: Hsla, alpha: f32) -> Hsla {
    let mut c = color;
    c.a = alpha.clamp(0.0, 1.0);
    c
}

/// Curated high-contrast scientific curve palette.
pub const SERIES_COLORS: &[&str] = &[
    "#4C8DFF", // Primary Blue
    "#10B981", // Emerald
    "#F59E0B", // Amber
    "#FBBF24", // Warm Yellow
    "#A855F7", // Purple
    "#06B6D4", // Cyan
    "#F43F5E", // Rose
    "#84CC16", // Lime
];
