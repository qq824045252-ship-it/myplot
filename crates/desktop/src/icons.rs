//! Embedded Gemini-generated UI icon assets and GPUI rendering helpers.
//!
//! All PNGs live under `crates/desktop/assets/icons/` and are embedded into the
//! binary at compile time via `include_bytes!`. `MyPlotAssets` serves paths
//! prefixed with `"myplot-icons/"` and delegates everything else to
//! `gpui_kit::assets::Assets` so built-in `gpui-kit` components keep working.

use gpui_kit::{
    AssetSource, IntoElement, ObjectFit, Result, SharedString, Styled, StyledImage as _, img, px,
};
use myplot_contract::ThemeMode;
use std::borrow::Cow;

/// Combined asset source: custom MyPlot PNG icons + GPUI Kit built-in assets.
pub struct MyPlotAssets;

impl AssetSource for MyPlotAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(rel) = path.strip_prefix("myplot-icons/") {
            if let Some(bytes) = lookup_icon_bytes(rel) {
                return Ok(Some(Cow::Borrowed(bytes)));
            }
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}

/// All custom UI icons in the MyPlot workbench.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UiIcon {
    Sidebar,
    Plus,
    PlotChart,
    DataTable,
    PanMove,
    BoxSelect,
    ZoomXy,
    ZoomX,
    ZoomY,
    ResetView,
    CleanSparkle,
    CalcFx,
    ExportDownload,
    Lock,
    Unlock,
    AlignStart,
    StitchEnd,
    ScrubDrag,
    ThemeMoon,
    ThemeSun,
    Close,
    ZoomIn,
    Pin,
    Copy,
    Play,
    Layers,
    Warning,
}

impl UiIcon {
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Sidebar => "sidebar",
            Self::Plus => "plus",
            Self::PlotChart => "plot_chart",
            Self::DataTable => "data_table",
            Self::PanMove => "pan_move",
            Self::BoxSelect => "box_select",
            Self::ZoomXy => "zoom_xy",
            Self::ZoomX => "zoom_x",
            Self::ZoomY => "zoom_y",
            Self::ResetView => "reset_view",
            Self::CleanSparkle => "clean_sparkle",
            Self::CalcFx => "calc_fx",
            Self::ExportDownload => "export_download",
            Self::Lock => "lock",
            Self::Unlock => "unlock",
            Self::AlignStart => "align_start",
            Self::StitchEnd => "stitch_end",
            Self::ScrubDrag => "scrub_drag",
            Self::ThemeMoon => "theme_moon",
            Self::ThemeSun => "theme_sun",
            Self::Close => "close",
            Self::ZoomIn => "zoom_in",
            Self::Pin => "pin",
            Self::Copy => "copy",
            Self::Play => "play",
            Self::Layers => "layers",
            Self::Warning => "warning",
        }
    }
}

/// Semantic tint matching `tokens::Palette`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconTone {
    /// Standard foreground ink (`on_surface`).
    Default,
    /// Secondary/inactive ink (`on_surface_muted`).
    Muted,
    /// Primary accent ink (`on_primary_soft`).
    Primary,
    /// Emerald status ink (`on_emerald_soft`).
    Emerald,
    /// Amber status/warning ink (`on_amber_soft`).
    Amber,
    /// Foreground ink on solid `p.primary` CTA buttons (`on_primary`).
    OnPrimary,
}

impl IconTone {
    fn folder(self, mode: ThemeMode) -> &'static str {
        match (self, mode) {
            (Self::Default, ThemeMode::Dark) => "dark",
            (Self::Default, ThemeMode::Light) => "light",
            (Self::Muted, ThemeMode::Dark) => "dark_muted",
            (Self::Muted, ThemeMode::Light) => "light_muted",
            (Self::Primary, ThemeMode::Dark) => "primary_dark",
            (Self::Primary, ThemeMode::Light) => "primary_light",
            (Self::Emerald, ThemeMode::Dark) => "emerald_dark",
            (Self::Emerald, ThemeMode::Light) => "emerald_light",
            (Self::Amber, ThemeMode::Dark) => "amber_dark",
            (Self::Amber, ThemeMode::Light) => "amber_light",
            (Self::OnPrimary, ThemeMode::Dark) => "on_primary_dark",
            (Self::OnPrimary, ThemeMode::Light) => "on_primary_light",
        }
    }
}

/// Render a crisp, theme-matched Gemini PNG icon at `size_px × size_px`.
pub fn ui_icon(icon: UiIcon, tone: IconTone, mode: ThemeMode, size_px: f32) -> impl IntoElement {
    let folder = tone.folder(mode);
    let rel = format!("{folder}/{}.png", icon.slug());
    // Fall back to default theme ink if a specific accent variant wasn't baked for this icon.
    let resolved = if lookup_icon_bytes(&rel).is_some() {
        format!("myplot-icons/{rel}")
    } else {
        let fb = IconTone::Default.folder(mode);
        format!("myplot-icons/{fb}/{}.png", icon.slug())
    };
    img(SharedString::from(resolved))
        .w(px(size_px))
        .h(px(size_px))
        .object_fit(ObjectFit::Contain)
        .flex_shrink_0()
}

/// Render the full-color MyPlot squircle brand emblem.
pub fn app_logo(size_px: f32) -> impl IntoElement {
    img("myplot-icons/logo.png")
        .w(px(size_px))
        .h(px(size_px))
        .rounded(px(4.0))
        .object_fit(ObjectFit::Contain)
        .flex_shrink_0()
}

macro_rules! base_icon_arms {
    ($rel:expr, $( $slug:literal ),* $(,)?) => {
        match $rel {
            $(
                concat!("dark/", $slug, ".png") => Some(include_bytes!(concat!("../assets/icons/dark/", $slug, ".png")).as_slice()),
                concat!("dark_muted/", $slug, ".png") => Some(include_bytes!(concat!("../assets/icons/dark_muted/", $slug, ".png")).as_slice()),
                concat!("light/", $slug, ".png") => Some(include_bytes!(concat!("../assets/icons/light/", $slug, ".png")).as_slice()),
                concat!("light_muted/", $slug, ".png") => Some(include_bytes!(concat!("../assets/icons/light_muted/", $slug, ".png")).as_slice()),
            )*
            _ => None,
        }
    };
}

fn lookup_icon_bytes(rel: &str) -> Option<&'static [u8]> {
    if rel == "logo.png" {
        return Some(include_bytes!("../assets/icons/logo.png"));
    }
    if let Some(bytes) = base_icon_arms!(
        rel,
        "sidebar",
        "plus",
        "plot_chart",
        "data_table",
        "pan_move",
        "box_select",
        "zoom_xy",
        "zoom_x",
        "zoom_y",
        "reset_view",
        "clean_sparkle",
        "calc_fx",
        "export_download",
        "lock",
        "unlock",
        "align_start",
        "stitch_end",
        "scrub_drag",
        "theme_moon",
        "theme_sun",
        "close",
        "zoom_in",
        "pin",
        "copy",
        "play",
        "layers",
        "warning",
    ) {
        return Some(bytes);
    }

    match rel {
        // Primary accent variants
        "primary_dark/plus.png" => Some(include_bytes!("../assets/icons/primary_dark/plus.png").as_slice()),
        "primary_light/plus.png" => Some(include_bytes!("../assets/icons/primary_light/plus.png").as_slice()),
        "primary_dark/pan_move.png" => Some(include_bytes!("../assets/icons/primary_dark/pan_move.png").as_slice()),
        "primary_light/pan_move.png" => Some(include_bytes!("../assets/icons/primary_light/pan_move.png").as_slice()),
        "primary_dark/box_select.png" => Some(include_bytes!("../assets/icons/primary_dark/box_select.png").as_slice()),
        "primary_light/box_select.png" => Some(include_bytes!("../assets/icons/primary_light/box_select.png").as_slice()),
        "primary_dark/clean_sparkle.png" => Some(include_bytes!("../assets/icons/primary_dark/clean_sparkle.png").as_slice()),
        "primary_light/clean_sparkle.png" => Some(include_bytes!("../assets/icons/primary_light/clean_sparkle.png").as_slice()),
        "primary_dark/calc_fx.png" => Some(include_bytes!("../assets/icons/primary_dark/calc_fx.png").as_slice()),
        "primary_light/calc_fx.png" => Some(include_bytes!("../assets/icons/primary_light/calc_fx.png").as_slice()),
        "primary_dark/pin.png" => Some(include_bytes!("../assets/icons/primary_dark/pin.png").as_slice()),
        "primary_light/pin.png" => Some(include_bytes!("../assets/icons/primary_light/pin.png").as_slice()),

        // Emerald status variants
        "emerald_dark/lock.png" => Some(include_bytes!("../assets/icons/emerald_dark/lock.png").as_slice()),
        "emerald_light/lock.png" => Some(include_bytes!("../assets/icons/emerald_light/lock.png").as_slice()),
        "emerald_dark/scrub_drag.png" => Some(include_bytes!("../assets/icons/emerald_dark/scrub_drag.png").as_slice()),
        "emerald_light/scrub_drag.png" => Some(include_bytes!("../assets/icons/emerald_light/scrub_drag.png").as_slice()),
        "emerald_dark/pin.png" => Some(include_bytes!("../assets/icons/emerald_dark/pin.png").as_slice()),
        "emerald_light/pin.png" => Some(include_bytes!("../assets/icons/emerald_light/pin.png").as_slice()),

        // Amber status / warning variants
        "amber_dark/unlock.png" => Some(include_bytes!("../assets/icons/amber_dark/unlock.png").as_slice()),
        "amber_light/unlock.png" => Some(include_bytes!("../assets/icons/amber_light/unlock.png").as_slice()),
        "amber_dark/scrub_drag.png" => Some(include_bytes!("../assets/icons/amber_dark/scrub_drag.png").as_slice()),
        "amber_light/scrub_drag.png" => Some(include_bytes!("../assets/icons/amber_light/scrub_drag.png").as_slice()),
        "amber_dark/warning.png" => Some(include_bytes!("../assets/icons/amber_dark/warning.png").as_slice()),
        "amber_light/warning.png" => Some(include_bytes!("../assets/icons/amber_light/warning.png").as_slice()),

        // Solid CTA foreground variants
        "on_primary_dark/play.png" => Some(include_bytes!("../assets/icons/on_primary_dark/play.png").as_slice()),
        "on_primary_light/play.png" => Some(include_bytes!("../assets/icons/on_primary_light/play.png").as_slice()),

        _ => None,
    }
}
