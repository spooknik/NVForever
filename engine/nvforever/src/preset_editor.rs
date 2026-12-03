//! Live in-game Visual Preset Editor overlay (`docs/design/tonemapping-presets.md` stage 3)
//! [design]: a Photo-Mode-style Pip-Boy-amber glass panel docked to the right edge of the
//! screen so players can tune tonemapping, grading, bloom, post effects, `.cube` 3D LUTs,
//! time-of-day/interior lighting, eye adaptation, and atmosphere live over the game world,
//! with A/B toggle, save, duplicate, revert/cancel, and single-file `.toml` import/export.
//!
//! **Opening and closing:**
//! - From **Settings › Graphics › Edit Preset** (closes the pause menu and opens live over the world).
//! - From the world via the unbound rebindable **Visual Preset Editor** binding
//!   (`Control::VisualPresetEditor`, Controls › Additional Features).
//! - `Esc` (or `Visual Preset Editor` / controller `B`) cancels unsaved edits (restoring the
//!   snapshot taken on open or last save) and closes back to play.
//!
//! **Test aid** `NVF_PLAY_TEST_PRESET_EDITOR="<seconds>:<action>,..."`:
//! `open`, `close`, `tab=<0..4>`, `select=<n>`, `left`, `right`, `act`, `save`, `duplicate`,
//! `revert`, `ab`, `hide`, `show`, `import=<path>`, `export=<path>`, `screen=<path>`.

use bevy::image::CompressedImageFormatSupport;
use bevy::prelude::*;
use bevy::render::view::screenshot::{save_to_disk, Screenshot};
#[cfg(windows)]
use bevy::window::{PrimaryWindow, RawHandleWrapper};
use nvf_assets::GameData;
use nvf_play::bindings::{Bindings, Control, InputDevice};
use nvf_play::casino_hud::glass;
use nvf_play::interface::{amber, at, bc_supported, u};
use nvf_play::lockpick::screen::{Ctx, FontKind, Kit};
use nvf_play::pad::{ActionPads, PadGlyphs};
use nvf_play::pause::{AidTime, Paused, PresetEditorBridge};
use nvf_play::PlayState;
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;

use crate::lut::list_cube_files;
use crate::tone_presets::{
    presets_dir, LightingSlot, PresetCurve, TonePreset, TonePresets, ADAPT_EV_BIAS_RANGE, ADAPT_SPEED_RANGE,
    AO_SCALE_RANGE, BLOOM_HALATION_RANGE, BLOOM_INTENSITY_RANGE, BLOOM_THRESHOLD_RANGE, CONTRAST_RANGE,
    EXPOSURE_RANGE, FILM_GRAIN_RANGE, FOG_DENSITY_RANGE, HAZE_SCALE_RANGE, HIGHLIGHTS_RANGE, LIGHTING_SCALE_RANGE,
    POST_SATURATION_RANGE, SECTION_GAIN_RANGE, SECTION_GAMMA_RANGE, SECTION_LIFT_RANGE, SECTION_SATURATION_RANGE,
    SHAFTS_SCALE_RANGE, SHARPENING_RANGE, SKY_SATURATION_RANGE, TEMPERATURE_RANGE, TINT_RANGE, VIGNETTE_RANGE,
    WARMTH_RANGE,
};

const PANEL_W: f32 = 576.0;
const PANEL_RIGHT: f32 = 44.0;
const PANEL_TOP: f32 = 30.0;
const PAD: f32 = 24.0;
const ROW_STEP: f32 = 56.0;
const TRACK_DROP: f32 = 34.0;
const VISIBLE_ROWS: usize = 9;
const DIM: f32 = 195.0;
const NOTICE_SECS: f32 = 3.0;
const REPEAT_DELAY: f32 = 0.35;
const REPEAT_INTERVAL: f32 = 0.06;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorTab {
    Preset = 0,
    Tone = 1,
    Post = 2,
    Light = 3,
    Atmo = 4,
}

impl EditorTab {
    const ALL: [Self; 5] = [Self::Preset, Self::Tone, Self::Post, Self::Light, Self::Atmo];

    fn from_index(i: usize) -> Self {
        Self::ALL[i % Self::ALL.len()]
    }

    fn label(self) -> &'static str {
        match self {
            Self::Preset => "PRESET",
            Self::Tone => "TONE",
            Self::Post => "POST",
            Self::Light => "LIGHT",
            Self::Atmo => "ATMO",
        }
    }

    fn rows(self) -> &'static [EditorRow] {
        use EditorRow::*;
        match self {
            Self::Preset => &[ActivePreset, AbPreview, Save, Duplicate, Revert, ResetValues, ImportToml, ExportToml],
            Self::Tone => &[
                Curve,
                Exposure,
                Contrast,
                Highlights,
                Temperature,
                Tint,
                PostSaturation,
                ShadowSat,
                ShadowGamma,
                ShadowGain,
                ShadowLift,
                MidtoneSat,
                MidtoneGamma,
                MidtoneGain,
                MidtoneLift,
                HighlightSat,
                HighlightGamma,
                HighlightGain,
                HighlightLift,
            ],
            Self::Post => &[
                BloomIntensity,
                BloomThreshold,
                BloomHalation,
                Sharpening,
                Warmth,
                Vignette,
                FilmGrain,
                LutFile,
                LutStrength,
            ],
            Self::Light => &[LightPeriod, LightSun, LightSky, LightAmbient, LightAo],
            Self::Atmo => &[AdaptEvBias, AdaptSpeed, FogDensity, Haze, SkySaturation, Shafts],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorRow {
    // Preset management
    ActivePreset,
    AbPreview,
    Save,
    Duplicate,
    Revert,
    ResetValues,
    ImportToml,
    ExportToml,
    // Tonemapping & grading
    Curve,
    Exposure,
    Contrast,
    Highlights,
    Temperature,
    Tint,
    PostSaturation,
    ShadowSat,
    ShadowGamma,
    ShadowGain,
    ShadowLift,
    MidtoneSat,
    MidtoneGamma,
    MidtoneGain,
    MidtoneLift,
    HighlightSat,
    HighlightGamma,
    HighlightGain,
    HighlightLift,
    // Bloom, post, 3D LUT
    BloomIntensity,
    BloomThreshold,
    BloomHalation,
    Sharpening,
    Warmth,
    Vignette,
    FilmGrain,
    LutFile,
    LutStrength,
    // Lighting
    LightPeriod,
    LightSun,
    LightSky,
    LightAmbient,
    LightAo,
    // Adaptation & atmosphere
    AdaptEvBias,
    AdaptSpeed,
    FogDensity,
    Haze,
    SkySaturation,
    Shafts,
}

#[derive(Clone, Copy, Debug)]
struct SliderSpec {
    min: f32,
    max: f32,
    step: f32,
    default: f32,
    suffix: &'static str,
    signed: bool,
}

impl EditorRow {
    fn label(self) -> &'static str {
        use EditorRow::*;
        match self {
            ActivePreset => "Active preset",
            AbPreview => "A/B preview",
            Save => "Save preset",
            Duplicate => "Duplicate to new file",
            Revert => "Revert / Cancel",
            ResetValues => "Reset values to Default",
            ImportToml => "Import .toml...",
            ExportToml => "Export .toml...",
            Curve => "Tonemap curve",
            Exposure => "Exposure",
            Contrast => "Contrast",
            Highlights => "Highlight roll-off",
            Temperature => "Temperature",
            Tint => "Tint",
            PostSaturation => "Post saturation",
            ShadowSat => "Shadows saturation",
            ShadowGamma => "Shadows gamma",
            ShadowGain => "Shadows gain",
            ShadowLift => "Shadows lift",
            MidtoneSat => "Midtones saturation",
            MidtoneGamma => "Midtones gamma",
            MidtoneGain => "Midtones gain",
            MidtoneLift => "Midtones lift",
            HighlightSat => "Highlights saturation",
            HighlightGamma => "Highlights gamma",
            HighlightGain => "Highlights gain",
            HighlightLift => "Highlights lift",
            BloomIntensity => "Bloom intensity",
            BloomThreshold => "Bloom threshold",
            BloomHalation => "Bloom halation",
            Sharpening => "Sharpening",
            Warmth => "Warmth",
            Vignette => "Vignette",
            FilmGrain => "Film grain",
            LutFile => "3D LUT (.cube)",
            LutStrength => "3D LUT strength",
            LightPeriod => "Lighting period",
            LightSun => "Sun / direct",
            LightSky => "Sky brightness",
            LightAmbient => "Ambient",
            LightAo => "AO strength",
            AdaptEvBias => "Eye adapt EV bias",
            AdaptSpeed => "Eye adapt speed",
            FogDensity => "Fog density",
            Haze => "Desert haze",
            SkySaturation => "Sky saturation",
            Shafts => "Light shafts",
        }
    }

    fn slider(self) -> Option<SliderSpec> {
        use EditorRow::*;
        let s = |range: (f32, f32), step: f32, default: f32, suffix: &'static str, signed: bool| SliderSpec {
            min: range.0,
            max: range.1,
            step,
            default,
            suffix,
            signed,
        };
        Some(match self {
            Exposure => s(EXPOSURE_RANGE, 0.05, 0.0, " EV", true),
            Contrast => s(CONTRAST_RANGE, 0.02, 1.0, "", false),
            Highlights => s(HIGHLIGHTS_RANGE, 0.02, 0.0, "", false),
            Temperature => s(TEMPERATURE_RANGE, 0.01, 0.0, "", true),
            Tint => s(TINT_RANGE, 0.01, 0.0, "", true),
            PostSaturation => s(POST_SATURATION_RANGE, 0.02, 1.0, "", false),
            ShadowSat | MidtoneSat | HighlightSat => s(SECTION_SATURATION_RANGE, 0.02, 1.0, "", false),
            ShadowGamma | MidtoneGamma | HighlightGamma => s(SECTION_GAMMA_RANGE, 0.02, 1.0, "", false),
            ShadowGain | MidtoneGain | HighlightGain => s(SECTION_GAIN_RANGE, 0.02, 1.0, "", false),
            ShadowLift | MidtoneLift | HighlightLift => s(SECTION_LIFT_RANGE, 0.005, 0.0, "", true),
            BloomIntensity => s(BLOOM_INTENSITY_RANGE, 0.05, 1.0, "x", false),
            BloomThreshold => s(BLOOM_THRESHOLD_RANGE, 0.05, 0.0, "", true),
            BloomHalation => s(BLOOM_HALATION_RANGE, 0.02, 0.0, "", false),
            Sharpening => s(SHARPENING_RANGE, 0.05, 1.0, "x", false),
            Warmth => s(WARMTH_RANGE, 0.02, 0.0, "", true),
            Vignette => s(VIGNETTE_RANGE, 0.02, 0.0, "", false),
            FilmGrain => s(FILM_GRAIN_RANGE, 0.01, 0.0, "", false),
            LutStrength => s((0.0, 1.0), 0.05, 1.0, "", false),
            LightSun | LightSky | LightAmbient => s(LIGHTING_SCALE_RANGE, 0.05, 1.0, "x", false),
            LightAo => s(AO_SCALE_RANGE, 0.05, 1.0, "x", false),
            AdaptEvBias => s(ADAPT_EV_BIAS_RANGE, 0.05, 0.0, " EV", true),
            AdaptSpeed => s(ADAPT_SPEED_RANGE, 0.05, 1.0, "x", false),
            FogDensity => s(FOG_DENSITY_RANGE, 0.05, 1.0, "x", false),
            Haze => s(HAZE_SCALE_RANGE, 0.05, 1.0, "x", false),
            SkySaturation => s(SKY_SATURATION_RANGE, 0.05, 1.0, "x", false),
            Shafts => s(SHAFTS_SCALE_RANGE, 0.05, 1.0, "x", false),
            _ => return None,
        })
    }

    fn is_action(self) -> bool {
        matches!(self, Self::Save | Self::Duplicate | Self::Revert | Self::ResetValues | Self::ImportToml | Self::ExportToml)
    }
}

const PERIOD_LABELS: [&str; 4] = ["Exterior Day", "Exterior Sunset", "Exterior Night", "Interior"];

fn slot_for_period(p: &TonePreset, period: usize) -> &LightingSlot {
    match period % 4 {
        0 => &p.lighting.day,
        1 => &p.lighting.sunset,
        2 => &p.lighting.night,
        _ => &p.lighting.interior,
    }
}

fn slot_for_period_mut(p: &mut TonePreset, period: usize) -> &mut LightingSlot {
    match period % 4 {
        0 => &mut p.lighting.day,
        1 => &mut p.lighting.sunset,
        2 => &mut p.lighting.night,
        _ => &mut p.lighting.interior,
    }
}

fn read_slider(p: &TonePreset, period: usize, row: EditorRow) -> f32 {
    use EditorRow::*;
    match row {
        Exposure => p.exposure,
        Contrast => p.contrast,
        Highlights => p.highlights,
        Temperature => p.temperature,
        Tint => p.tint,
        PostSaturation => p.post_saturation,
        ShadowSat => p.shadows.saturation,
        ShadowGamma => p.shadows.gamma,
        ShadowGain => p.shadows.gain,
        ShadowLift => p.shadows.lift,
        MidtoneSat => p.midtones.saturation,
        MidtoneGamma => p.midtones.gamma,
        MidtoneGain => p.midtones.gain,
        MidtoneLift => p.midtones.lift,
        HighlightSat => p.highlights_grade.saturation,
        HighlightGamma => p.highlights_grade.gamma,
        HighlightGain => p.highlights_grade.gain,
        HighlightLift => p.highlights_grade.lift,
        BloomIntensity => p.bloom.intensity,
        BloomThreshold => p.bloom.threshold,
        BloomHalation => p.bloom.halation,
        Sharpening => p.post.sharpening,
        Warmth => p.post.warmth,
        Vignette => p.post.vignette,
        FilmGrain => p.post.film_grain,
        LutStrength => p.lut.strength,
        LightSun => slot_for_period(p, period).sun,
        LightSky => slot_for_period(p, period).sky,
        LightAmbient => slot_for_period(p, period).ambient,
        LightAo => slot_for_period(p, period).ao,
        AdaptEvBias => p.adaptation.ev_bias,
        AdaptSpeed => p.adaptation.speed,
        FogDensity => p.atmosphere.fog_density,
        Haze => p.atmosphere.haze,
        SkySaturation => p.atmosphere.sky_saturation,
        Shafts => p.atmosphere.shafts,
        _ => 0.0,
    }
}

fn write_slider(p: &mut TonePreset, period: usize, row: EditorRow, val: f32) {
    use EditorRow::*;
    let Some(spec) = row.slider() else { return };
    // Round cleanly to 4 decimals so repeated steps never accumulate f32 drift.
    let v = ((val.clamp(spec.min, spec.max)) * 10_000.0).round() / 10_000.0;
    match row {
        Exposure => p.exposure = v,
        Contrast => p.contrast = v,
        Highlights => p.highlights = v,
        Temperature => p.temperature = v,
        Tint => p.tint = v,
        PostSaturation => p.post_saturation = v,
        ShadowSat => p.shadows.saturation = v,
        ShadowGamma => p.shadows.gamma = v,
        ShadowGain => p.shadows.gain = v,
        ShadowLift => p.shadows.lift = v,
        MidtoneSat => p.midtones.saturation = v,
        MidtoneGamma => p.midtones.gamma = v,
        MidtoneGain => p.midtones.gain = v,
        MidtoneLift => p.midtones.lift = v,
        HighlightSat => p.highlights_grade.saturation = v,
        HighlightGamma => p.highlights_grade.gamma = v,
        HighlightGain => p.highlights_grade.gain = v,
        HighlightLift => p.highlights_grade.lift = v,
        BloomIntensity => p.bloom.intensity = v,
        BloomThreshold => p.bloom.threshold = v,
        BloomHalation => p.bloom.halation = v,
        Sharpening => p.post.sharpening = v,
        Warmth => p.post.warmth = v,
        Vignette => p.post.vignette = v,
        FilmGrain => p.post.film_grain = v,
        LutStrength => p.lut.strength = v,
        LightSun => slot_for_period_mut(p, period).sun = v,
        LightSky => slot_for_period_mut(p, period).sky = v,
        LightAmbient => slot_for_period_mut(p, period).ambient = v,
        LightAo => slot_for_period_mut(p, period).ao = v,
        AdaptEvBias => p.adaptation.ev_bias = v,
        AdaptSpeed => p.adaptation.speed = v,
        FogDensity => p.atmosphere.fog_density = v,
        Haze => p.atmosphere.haze = v,
        SkySaturation => p.atmosphere.sky_saturation = v,
        Shafts => p.atmosphere.shafts = v,
        _ => {}
    }
}

fn format_slider_value(val: f32, spec: SliderSpec) -> String {
    if spec.step < 0.01 {
        if spec.signed { format!("{val:+.3}{}", spec.suffix) } else { format!("{val:.3}{}", spec.suffix) }
    } else if spec.signed {
        format!("{val:+.2}{}", spec.suffix)
    } else {
        format!("{val:.2}{}", spec.suffix)
    }
}

enum IoOutcome {
    ImportPicked(Option<PathBuf>),
    ExportPicked(Option<PathBuf>),
}

#[derive(Resource, Default)]
pub struct PresetEditor {
    pub open: bool,
    pub panel_hidden: bool,
    pub tab: usize,
    pub selected: usize,
    pub light_period: usize,
    pub lut_files: Vec<String>,
    /// Pre-edit or last-saved `(active_name, bypassed)` restored on Revert / Cancel.
    pub snapshot: Option<(String, bool)>,
    pub dirty: bool,
    pub notice: Option<(String, f32)>,
    hold_dir: i32,
    hold_time: f32,
    io_job: Option<JoinHandle<IoOutcome>>,
}

impl PresetEditor {
    fn set_notice(&mut self, text: impl Into<String>) {
        self.notice = Some((text.into(), NOTICE_SECS));
    }

    fn current_tab(&self) -> EditorTab {
        EditorTab::from_index(self.tab)
    }

    fn current_row(&self) -> EditorRow {
        let rows = self.current_tab().rows();
        rows[self.selected.min(rows.len().saturating_sub(1))]
    }

    fn refresh_luts(&mut self) {
        self.lut_files = fnv_install::EngineHome::default_root()
            .map(|h| list_cube_files(&presets_dir(&h)))
            .unwrap_or_default();
    }
}

#[derive(Resource, Default)]
struct EditorAid(Vec<(f32, String)>);

fn parse_editor_aid(s: &str) -> Result<Vec<(f32, String)>, String> {
    let mut out = Vec::new();
    for raw in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (t, act) = raw.split_once(':').ok_or_else(|| format!("expected <seconds>:<action>, got '{raw}'"))?;
        let secs: f32 = t.trim().parse().map_err(|_| format!("invalid seconds '{t}'"))?;
        out.push((secs, act.trim().to_string()));
    }
    Ok(out)
}

#[derive(Component)]
struct EditorRoot;

#[derive(Component)]
struct EditorNoticeRoot;

pub struct PresetEditorPlugin;

impl Plugin for PresetEditorPlugin {
    fn build(&self, app: &mut App) {
        let aid = match std::env::var("NVF_PLAY_TEST_PRESET_EDITOR") {
            Ok(v) => parse_editor_aid(&v).unwrap_or_else(|e| {
                warn!("NVF_PLAY_TEST_PRESET_EDITOR: {e}");
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        app.init_resource::<PresetEditor>()
            .insert_resource(EditorAid(aid))
            .add_systems(
                Update,
                hold_editor.in_set(nvf_play::PlaySet::Sync),
            )
            .add_systems(
                Update,
                (toggle_editor, handle_editor_input, poll_io_dialog, tick_notice, draw_editor)
                    .chain()
                    .before(crate::imagespace::update_grade)
                    .before(crate::sky::update_sky),
            );
    }
}

/// Keep the world in `PlayState::Menu` for every frame the editor is open (mirroring
/// `nvf_play::photo_mode::hold_world`), so gameplay controls, look, and AI remain suspended.
fn hold_editor(
    editor: Res<PresetEditor>,
    console: Option<Res<nvf_play::console::Console>>,
    paused: Option<Res<Paused>>,
    menu: Option<Res<nvf_play::menu::ActiveMenu>>,
    state: Option<Res<State<PlayState>>>,
    mut next: Option<ResMut<NextState<PlayState>>>,
) {
    let (Some(state), Some(next)) = (state, next.as_deref_mut()) else { return };
    if editor.open
        && !console.as_deref().is_some_and(|c| c.open)
        && !paused.as_deref().is_some_and(|p| p.0)
        && !menu.as_deref().is_some_and(|m| m.0.is_some())
        && matches!(*state.get(), PlayState::Playing | PlayState::Menu)
    {
        NextState::set_if_different(next, PlayState::Menu);
    }
}

fn home_presets_dir() -> Result<PathBuf, String> {
    fnv_install::EngineHome::default_root()
        .map(|h| presets_dir(&h))
        .ok_or_else(|| "NVForever home folder is not available".to_string())
}

fn persist_preset_choice(commands: &mut Commands) {
    commands.queue(|world: &mut World| {
        nvf_play::settings::store_row(world, "tonemap-preset");
    });
}

fn open_editor(
    editor: &mut PresetEditor,
    presets: &mut TonePresets,
    bridge: &mut Option<ResMut<PresetEditorBridge>>,
    next: &mut Option<ResMut<NextState<PlayState>>>,
) {
    editor.open = true;
    editor.panel_hidden = false;
    editor.dirty = false;
    editor.hold_dir = 0;
    editor.hold_time = 0.0;
    editor.snapshot = Some((presets.active.clone(), presets.bypassed));
    editor.refresh_luts();
    if let Some(b) = bridge.as_deref_mut() {
        b.open = true;
        b.requested = false;
    }
    if let Some(n) = next.as_deref_mut() {
        NextState::set_if_different(n, PlayState::Menu);
    }
    info!("visual preset editor: open (active {})", presets.active);
}

fn close_editor(
    editor: &mut PresetEditor,
    presets: &mut TonePresets,
    bridge: &mut Option<ResMut<PresetEditorBridge>>,
    state_before: Option<PlayState>,
    next: &mut Option<ResMut<NextState<PlayState>>>,
    revert_unsaved: bool,
) {
    if revert_unsaved {
        if editor.dirty {
            presets.draft = None;
            if let Some((snap_name, snap_bypassed)) = &editor.snapshot {
                presets.pick(snap_name);
                presets.bypassed = *snap_bypassed && presets.can_toggle_bypass();
            } else {
                presets.bypassed = false;
            }
            info!("visual preset editor: reverted unsaved edits");
        } else if let Some((_, snap_bypassed)) = &editor.snapshot {
            presets.bypassed = *snap_bypassed && presets.can_toggle_bypass();
        }
    }
    editor.open = false;
    editor.panel_hidden = false;
    editor.dirty = false;
    editor.hold_dir = 0;
    editor.hold_time = 0.0;
    if let Some(b) = bridge.as_deref_mut() {
        b.open = false;
        b.requested = false;
    }
    if let Some(n) = next.as_deref_mut() {
        NextState::set_if_different(n, PlayState::Playing);
    }
    let state_tag = match state_before {
        Some(s) => format!("state {s:?} -> Playing, "),
        None => String::new(),
    };
    info!("visual preset editor: closed ({state_tag}active {})", presets.active);
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn toggle_editor(
    mut keys: ResMut<ButtonInput<KeyCode>>,
    pads: ActionPads,
    bindings: Option<Res<Bindings>>,
    mut bridge: Option<ResMut<PresetEditorBridge>>,
    mut editor: ResMut<PresetEditor>,
    mut presets: ResMut<TonePresets>,
    mut next: Option<ResMut<NextState<PlayState>>>,
    (play_state, paused, console, menu, loading, photo, creator): (
        Option<Res<State<PlayState>>>,
        Option<Res<Paused>>,
        Option<Res<nvf_play::console::Console>>,
        Option<Res<nvf_play::menu::ActiveMenu>>,
        Option<Res<nvf_play::loading::Loading>>,
        Option<Res<nvf_play::photo_mode::PhotoMode>>,
        Option<Res<nvf_play::creator::CreatorMenu>>,
    ),
) {
    let hotkey = bindings.as_deref().is_some_and(|b| {
        let bind = b.get(Control::VisualPresetEditor);
        let key_hit = bind.key.is_some_and(|k| keys.just_pressed(k));
        let pad_hit = b.device == InputDevice::Controller
            && b.pad(Control::VisualPresetEditor).is_some_and(|p| match p {
                nvf_play::pad::PadInput::Button(btn) => pads.iter().any(|g| g.just_pressed(btn)),
                nvf_play::pad::PadInput::Stick(_) => false,
            });
        key_hit || pad_hit
    });
    let from_pause = bridge.as_deref().is_some_and(|b| b.requested);

    if editor.open {
        let cancel_key = keys.just_pressed(KeyCode::Escape)
            || pads.iter().any(|g| g.just_pressed(GamepadButton::East));
        if hotkey || cancel_key {
            keys.clear_just_pressed(KeyCode::Escape);
            close_editor(&mut editor, &mut presets, &mut bridge, play_state.as_deref().map(|s| *s.get()), &mut next, true);
        }
        return;
    }

    let is_paused = paused.as_deref().is_some_and(|p| p.0);
    let blocked = is_paused
        || console.as_deref().is_some_and(|c| c.open)
        || menu.as_deref().is_some_and(|m| m.0.is_some())
        || loading.as_deref().is_some_and(|l| l.active())
        || photo.as_deref().is_some_and(|p| p.on)
        || creator.as_deref().is_some_and(nvf_play::creator::CreatorMenu::in_studio);
    let playing = play_state.as_deref().is_none_or(|s| *s.get() == PlayState::Playing);
    if !blocked && playing && (hotkey || from_pause) {
        open_editor(&mut editor, &mut presets, &mut bridge, &mut next);
    } else if from_pause && !is_paused {
        // Pause finished closing, but the world landed in a non-editable state (e.g. Dialogue);
        // discard the request so the editor does not pop open unexpectedly later.
        if let Some(b) = bridge.as_deref_mut() {
            b.requested = false;
        }
    }
}

fn ensure_draft(presets: &mut TonePresets) -> &mut TonePreset {
    if presets.draft.is_none() {
        presets.draft = Some(presets.active_preset());
    }
    presets.bypassed = false;
    presets.draft.as_mut().expect("draft initialized above")
}

fn adjust_row(
    editor: &mut PresetEditor,
    presets: &mut TonePresets,
    row: EditorRow,
    dir: i32,
    fine: bool,
) {
    match row {
        EditorRow::ActivePreset => {
            let names = presets.names();
            if names.is_empty() {
                return;
            }
            let cur_name = presets.working_preset().name;
            let cur = names.iter().position(|n| n.eq_ignore_ascii_case(&cur_name)).unwrap_or(0);
            let next_idx = (cur as isize + dir as isize).rem_euclid(names.len() as isize) as usize;
            let picked = names[next_idx].clone();
            if let Some(preset) = presets.find(&picked) {
                // Stage preset switch in draft so Cancel/Esc restores the open-time snapshot;
                // Save commits it to disk/INI cleanly.
                let matches_snapshot = editor
                    .snapshot
                    .as_ref()
                    .is_some_and(|(s, _)| s.eq_ignore_ascii_case(&picked))
                    && presets.active_preset() == preset;
                presets.bypassed = false;
                if matches_snapshot {
                    presets.draft = None;
                    editor.dirty = false;
                } else {
                    presets.draft = Some(preset);
                    editor.dirty = true;
                }
                editor.set_notice(format!("Previewing: {picked}"));
            }
        }
        EditorRow::AbPreview => {
            if let Some((name, bypassed)) = presets.toggle_bypass() {
                let msg = if bypassed { format!("A/B: showing Default (was {name})") } else { format!("A/B: showing {name}") };
                editor.set_notice(msg);
            } else {
                editor.set_notice("A/B: already on Default");
            }
        }
        EditorRow::Curve => {
            const CURVES: [PresetCurve; 4] = [PresetCurve::Default, PresetCurve::TonyMcMapface, PresetCurve::AgX, PresetCurve::BlenderFilmic];
            let draft = ensure_draft(presets);
            let cur = CURVES.iter().position(|&c| c == draft.curve).unwrap_or(0);
            let next_idx = (cur as isize + dir as isize).rem_euclid(CURVES.len() as isize) as usize;
            draft.curve = CURVES[next_idx];
            editor.dirty = true;
        }
        EditorRow::LutFile => {
            let mut choices: Vec<Option<String>> = vec![None];
            choices.extend(editor.lut_files.iter().cloned().map(Some));
            let draft = ensure_draft(presets);
            if let Some(cur_lut) = &draft.lut.file {
                if !choices.iter().any(|c| c.as_deref() == Some(cur_lut.as_str())) {
                    choices.push(Some(cur_lut.clone()));
                }
            }
            let cur = choices.iter().position(|c| *c == draft.lut.file).unwrap_or(0);
            let next_idx = (cur as isize + dir as isize).rem_euclid(choices.len() as isize) as usize;
            draft.lut.file = choices[next_idx].clone();
            editor.dirty = true;
        }
        EditorRow::LightPeriod => {
            editor.light_period = (editor.light_period as isize + dir as isize).rem_euclid(PERIOD_LABELS.len() as isize) as usize;
        }
        r if r.slider().is_some() => {
            let spec = r.slider().unwrap();
            let step = if fine { spec.step * 0.25 } else { spec.step } * dir as f32;
            let period = editor.light_period;
            let draft = ensure_draft(presets);
            let cur = read_slider(draft, period, r);
            write_slider(draft, period, r, cur + step);
            editor.dirty = true;
        }
        _ => {}
    }
}

fn reset_row(editor: &mut PresetEditor, presets: &mut TonePresets, row: EditorRow) {
    match row {
        EditorRow::Curve => {
            ensure_draft(presets).curve = PresetCurve::Default;
            editor.dirty = true;
        }
        EditorRow::LutFile => {
            ensure_draft(presets).lut.file = None;
            editor.dirty = true;
        }
        r if r.slider().is_some() => {
            let spec = r.slider().unwrap();
            let period = editor.light_period;
            let draft = ensure_draft(presets);
            write_slider(draft, period, r, spec.default);
            editor.dirty = true;
        }
        _ => {}
    }
}

fn run_action(
    editor: &mut PresetEditor,
    presets: &mut TonePresets,
    commands: &mut Commands,
    row: EditorRow,
    #[cfg(windows)] window: Option<&RawHandleWrapper>,
) {
    match row {
        EditorRow::AbPreview => adjust_row(editor, presets, row, 1, false),
        EditorRow::Save => {
            let to_save = presets.working_preset();
            // If the user switched ActivePreset to an unmodified built-in or existing preset,
            // commit the active selection to INI without rewriting or forking the file on disk.
            if presets.find(&to_save.name).as_ref() == Some(&to_save) {
                let picked = to_save.name.clone();
                presets.pick(&picked);
                editor.snapshot = Some((picked.clone(), false));
                editor.dirty = false;
                persist_preset_choice(commands);
                info!("visual preset editor: selected {picked}");
                editor.set_notice(format!("Active preset: {picked}"));
                return;
            }
            match home_presets_dir().and_then(|dir| presets.save_preset_to_dir(&dir, to_save)) {
                Ok((name, path)) => {
                    editor.snapshot = Some((name.clone(), false));
                    editor.dirty = false;
                    editor.refresh_luts();
                    persist_preset_choice(commands);
                    info!("visual preset editor: saved {name} to {}", path.display());
                    editor.set_notice(format!("Saved: {name}"));
                }
                Err(e) => {
                    warn!("visual preset editor: save failed: {e}");
                    editor.set_notice(format!("Save failed: {e}"));
                }
            }
        }
        EditorRow::Duplicate => match home_presets_dir().and_then(|dir| presets.duplicate_active_to_dir(&dir)) {
            Ok((name, path)) => {
                editor.snapshot = Some((name.clone(), false));
                editor.dirty = false;
                editor.refresh_luts();
                persist_preset_choice(commands);
                info!("visual preset editor: duplicated as {name} ({})", path.display());
                editor.set_notice(format!("Duplicated: {name}"));
            }
            Err(e) => {
                warn!("visual preset editor: duplicate failed: {e}");
                editor.set_notice(format!("Duplicate failed: {e}"));
            }
        },
        EditorRow::Revert => {
            presets.draft = None;
            if let Some((snap_name, snap_bypassed)) = &editor.snapshot {
                presets.pick(snap_name);
                presets.bypassed = *snap_bypassed && presets.can_toggle_bypass();
            } else {
                presets.bypassed = false;
            }
            editor.dirty = false;
            info!("visual preset editor: reverted to {}", presets.active);
            editor.set_notice(format!("Reverted: {}", presets.active));
        }
        EditorRow::ResetValues => {
            let name = presets.working_preset().name;
            let mut reset = TonePreset::default_preset();
            reset.name = name;
            presets.draft = Some(reset);
            presets.bypassed = false;
            editor.dirty = true;
            editor.set_notice("Reset values to Default (unsaved)");
        }
        EditorRow::ImportToml => {
            if editor.io_job.is_some() {
                return;
            }
            #[cfg(windows)]
            {
                let start_dir = home_presets_dir().ok();
                let owner = window.cloned();
                editor.io_job = Some(std::thread::spawn(move || {
                    let mut dialog = rfd::FileDialog::new()
                        .set_title("Import NVForever Visual Preset")
                        .add_filter("NVForever Visual Preset", &["toml"]);
                    if let Some(w) = owner {
                        let handle = unsafe { w.get_handle() };
                        dialog = dialog.set_parent(&handle);
                    }
                    if let Some(dir) = start_dir.filter(|d| d.is_dir()) {
                        dialog = dialog.set_directory(dir);
                    }
                    IoOutcome::ImportPicked(dialog.pick_file())
                }));
                editor.set_notice("Choose a .toml preset to import...");
            }
            #[cfg(not(windows))]
            {
                editor.set_notice("Copy .toml files into the Tonemapping folder to import");
            }
        }
        EditorRow::ExportToml => {
            if editor.io_job.is_some() {
                return;
            }
            #[cfg(windows)]
            {
                let default_name = format!("{}.toml", crate::tone_presets::slugify_preset_filename(&presets.working_preset().name));
                let owner = window.cloned();
                editor.io_job = Some(std::thread::spawn(move || {
                    let mut dialog = rfd::FileDialog::new()
                        .set_title("Export NVForever Visual Preset")
                        .set_file_name(&default_name)
                        .add_filter("NVForever Visual Preset", &["toml"]);
                    if let Some(w) = owner {
                        let handle = unsafe { w.get_handle() };
                        dialog = dialog.set_parent(&handle);
                    }
                    IoOutcome::ExportPicked(dialog.save_file())
                }));
                editor.set_notice("Choose where to export preset...");
            }
            #[cfg(not(windows))]
            {
                editor.set_notice("Presets live in the Tonemapping folder");
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_editor_input(
    real: Res<Time<Real>>,
    keys: Res<ButtonInput<KeyCode>>,
    pads: ActionPads,
    mut editor: ResMut<PresetEditor>,
    mut presets: ResMut<TonePresets>,
    mut bridge: Option<ResMut<PresetEditorBridge>>,
    play_state: Option<Res<State<PlayState>>>,
    mut next: Option<ResMut<NextState<PlayState>>>,
    mut aid: ResMut<EditorAid>,
    time: AidTime,
    mut commands: Commands,
    #[cfg(windows)] windows: Query<&RawHandleWrapper, With<PrimaryWindow>>,
) {
    // Process scheduled test-aid commands (`NVF_PLAY_TEST_PRESET_EDITOR`).
    let now = time.elapsed_secs();
    let mut due = Vec::new();
    aid.0.retain(|(at, act)| {
        if *at <= now {
            due.push(act.clone());
            false
        } else {
            true
        }
    });
    #[cfg(windows)]
    let win_handle = windows.iter().next();
    for act in due {
        info!("test aid NVF_PLAY_TEST_PRESET_EDITOR: {act}");
        if act == "open" && !editor.open {
            open_editor(&mut editor, &mut presets, &mut bridge, &mut next);
        } else if act == "close" && editor.open {
            close_editor(&mut editor, &mut presets, &mut bridge, play_state.as_deref().map(|s| *s.get()), &mut next, true);
        } else if let Some(t) = act.strip_prefix("tab=").and_then(|s| s.parse::<usize>().ok()) {
            editor.tab = t % EditorTab::ALL.len();
            editor.selected = 0;
        } else if let Some(r) = act.strip_prefix("select=").and_then(|s| s.parse::<usize>().ok()) {
            let max = editor.current_tab().rows().len().saturating_sub(1);
            editor.selected = r.min(max);
        } else if act == "left" && editor.open {
            let row = editor.current_row();
            adjust_row(&mut editor, &mut presets, row, -1, false);
        } else if act == "right" && editor.open {
            let row = editor.current_row();
            adjust_row(&mut editor, &mut presets, row, 1, false);
        } else if act == "act" && editor.open {
            let row = editor.current_row();
            #[cfg(windows)]
            run_action(&mut editor, &mut presets, &mut commands, row, win_handle);
            #[cfg(not(windows))]
            run_action(&mut editor, &mut presets, &mut commands, row);
        } else if act == "save" && editor.open {
            #[cfg(windows)]
            run_action(&mut editor, &mut presets, &mut commands, EditorRow::Save, win_handle);
            #[cfg(not(windows))]
            run_action(&mut editor, &mut presets, &mut commands, EditorRow::Save);
        } else if act == "duplicate" && editor.open {
            #[cfg(windows)]
            run_action(&mut editor, &mut presets, &mut commands, EditorRow::Duplicate, win_handle);
            #[cfg(not(windows))]
            run_action(&mut editor, &mut presets, &mut commands, EditorRow::Duplicate);
        } else if act == "revert" && editor.open {
            #[cfg(windows)]
            run_action(&mut editor, &mut presets, &mut commands, EditorRow::Revert, win_handle);
            #[cfg(not(windows))]
            run_action(&mut editor, &mut presets, &mut commands, EditorRow::Revert);
        } else if act == "ab" && editor.open {
            adjust_row(&mut editor, &mut presets, EditorRow::AbPreview, 1, false);
        } else if act == "hide" && editor.open {
            editor.panel_hidden = true;
        } else if act == "show" && editor.open {
            editor.panel_hidden = false;
        } else if let Some(path) = act.strip_prefix("export=") {
            let lut_base = home_presets_dir().ok();
            match presets.export_active_to_file(Path::new(path), lut_base.as_deref()) {
                Ok(out) => {
                    if let Some(missing) = out.lut_missing {
                        warn!("visual preset editor: exported to {path} (missing LUT {missing})");
                        editor.set_notice(format!("Exported (missing LUT: {missing})"));
                    } else {
                        info!("visual preset editor: exported to {path}{}", out.lut_copied.as_deref().map_or(String::new(), |l| format!(" (with LUT {l})")));
                        editor.set_notice("Exported preset");
                    }
                }
                Err(e) => warn!("visual preset editor: export failed: {e}"),
            }
        } else if let Some(path) = act.strip_prefix("import=") {
            match home_presets_dir().and_then(|dir| presets.import_preset_from_file(&dir, Path::new(path))) {
                Ok((name, dst)) => {
                    editor.snapshot = Some((name.clone(), false));
                    editor.dirty = false;
                    editor.refresh_luts();
                    persist_preset_choice(&mut commands);
                    info!("visual preset editor: imported {name} ({})", dst.display());
                    editor.set_notice(format!("Imported: {name}"));
                }
                Err(e) => warn!("visual preset editor: import failed: {e}"),
            }
        } else if let Some(path) = act.strip_prefix("screen=") {
            commands.spawn(Screenshot::primary_window()).observe(save_to_disk(PathBuf::from(path)));
        }
    }

    if !editor.open || editor.io_job.is_some() {
        return;
    }

    // H / Controller Y toggles panel visibility for unobstructed live inspection.
    if keys.just_pressed(KeyCode::KeyH) || pads.iter().any(|g| g.just_pressed(GamepadButton::North)) {
        editor.panel_hidden = !editor.panel_hidden;
        return;
    }
    // Space / Controller X toggles A/B comparison against Default.
    if keys.just_pressed(KeyCode::Space) || pads.iter().any(|g| g.just_pressed(GamepadButton::West)) {
        adjust_row(&mut editor, &mut presets, EditorRow::AbPreview, 1, false);
        return;
    }
    if editor.panel_hidden {
        return;
    }

    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    let tab_next = (keys.just_pressed(KeyCode::Tab) && !shift) || pads.iter().any(|g| g.just_pressed(GamepadButton::RightTrigger));
    let tab_prev = (keys.just_pressed(KeyCode::Tab) && shift) || pads.iter().any(|g| g.just_pressed(GamepadButton::LeftTrigger));
    if tab_next {
        editor.tab = (editor.tab + 1) % EditorTab::ALL.len();
        editor.selected = 0;
        return;
    }
    if tab_prev {
        editor.tab = (editor.tab + EditorTab::ALL.len() - 1) % EditorTab::ALL.len();
        editor.selected = 0;
        return;
    }

    let rows = editor.current_tab().rows();
    if keys.just_pressed(KeyCode::ArrowUp) || keys.just_pressed(KeyCode::KeyW) || pads.iter().any(|g| g.just_pressed(GamepadButton::DPadUp)) {
        editor.selected = (editor.selected + rows.len() - 1) % rows.len();
        return;
    }
    if keys.just_pressed(KeyCode::ArrowDown) || keys.just_pressed(KeyCode::KeyS) || pads.iter().any(|g| g.just_pressed(GamepadButton::DPadDown)) {
        editor.selected = (editor.selected + 1) % rows.len();
        return;
    }

    let row = editor.current_row();
    if keys.just_pressed(KeyCode::KeyR) {
        reset_row(&mut editor, &mut presets, row);
        return;
    }
    if keys.just_pressed(KeyCode::Enter) || keys.just_pressed(KeyCode::NumpadEnter) || pads.iter().any(|g| g.just_pressed(GamepadButton::South)) {
        #[cfg(windows)]
        run_action(&mut editor, &mut presets, &mut commands, row, win_handle);
        #[cfg(not(windows))]
        run_action(&mut editor, &mut presets, &mut commands, row);
        return;
    }

    let left_just = keys.just_pressed(KeyCode::ArrowLeft) || keys.just_pressed(KeyCode::KeyA) || pads.iter().any(|g| g.just_pressed(GamepadButton::DPadLeft));
    let right_just = keys.just_pressed(KeyCode::ArrowRight) || keys.just_pressed(KeyCode::KeyD) || pads.iter().any(|g| g.just_pressed(GamepadButton::DPadRight));
    let left_held = keys.pressed(KeyCode::ArrowLeft) || keys.pressed(KeyCode::KeyA) || pads.iter().any(|g| g.pressed(GamepadButton::DPadLeft));
    let right_held = keys.pressed(KeyCode::ArrowRight) || keys.pressed(KeyCode::KeyD) || pads.iter().any(|g| g.pressed(GamepadButton::DPadRight));

    let dir_just = if right_just { 1 } else if left_just { -1 } else { 0 };
    if dir_just != 0 {
        editor.hold_dir = dir_just;
        editor.hold_time = 0.0;
        adjust_row(&mut editor, &mut presets, row, dir_just, shift);
    } else if row.slider().is_some() {
        let dir_held = if right_held && !left_held { 1 } else if left_held && !right_held { -1 } else { 0 };
        if dir_held != 0 && dir_held == editor.hold_dir {
            editor.hold_time += real.delta_secs();
            if editor.hold_time >= REPEAT_DELAY {
                editor.hold_time -= REPEAT_INTERVAL;
                adjust_row(&mut editor, &mut presets, row, dir_held, shift);
            }
        } else {
            editor.hold_dir = 0;
            editor.hold_time = 0.0;
        }
    }
}

fn poll_io_dialog(mut editor: ResMut<PresetEditor>, mut presets: ResMut<TonePresets>, mut commands: Commands) {
    if !editor.io_job.as_ref().is_some_and(JoinHandle::is_finished) {
        return;
    }
    let Some(handle) = editor.io_job.take() else { return };
    let Ok(outcome) = handle.join() else {
        editor.set_notice("File dialog failed");
        return;
    };
    match outcome {
        IoOutcome::ImportPicked(Some(src)) => match home_presets_dir().and_then(|dir| presets.import_preset_from_file(&dir, &src)) {
            Ok((name, dst)) => {
                editor.snapshot = Some((name.clone(), false));
                editor.dirty = false;
                editor.refresh_luts();
                persist_preset_choice(&mut commands);
                info!("visual preset editor: imported {name} from {} to {}", src.display(), dst.display());
                editor.set_notice(format!("Imported: {name}"));
            }
            Err(e) => {
                warn!("visual preset editor: import of {} failed: {e}", src.display());
                editor.set_notice(format!("Import failed: {e}"));
            }
        },
        IoOutcome::ImportPicked(None) => editor.set_notice("Import cancelled"),
        IoOutcome::ExportPicked(Some(dst)) => {
            let lut_base = home_presets_dir().ok();
            match presets.export_active_to_file(&dst, lut_base.as_deref()) {
                Ok(out) => {
                    if let Some(missing) = out.lut_missing {
                        warn!("visual preset editor: exported to {} (missing LUT {missing})", dst.display());
                        editor.set_notice(format!("Exported (missing LUT: {missing})"));
                    } else if let Some(lut) = out.lut_copied {
                        info!("visual preset editor: exported to {} (with LUT {lut})", dst.display());
                        editor.set_notice(format!("Exported (+ {lut})"));
                    } else {
                        info!("visual preset editor: exported to {}", dst.display());
                        editor.set_notice("Preset exported");
                    }
                }
                Err(e) => {
                    warn!("visual preset editor: export failed: {e}");
                    editor.set_notice(format!("Export failed: {e}"));
                }
            }
        }
        IoOutcome::ExportPicked(None) => editor.set_notice("Export cancelled"),
    }
}

fn tick_notice(real: Res<Time<Real>>, mut editor: ResMut<PresetEditor>) {
    if let Some((_, left)) = &mut editor.notice {
        *left -= real.delta_secs();
        if *left <= 0.0 {
            editor.notice = None;
        }
    }
}

fn view_key(editor: &PresetEditor, presets: &TonePresets, controller: bool) -> Option<String> {
    if !editor.open {
        return None;
    }
    let working = presets.working_preset();
    let notice = editor.notice.as_ref().map(|(s, _)| s.as_str()).unwrap_or("");
    let rows = editor.current_tab().rows();
    let mut vals = String::new();
    for &r in rows {
        if r.slider().is_some() {
            vals.push_str(&format!("{:.4},", read_slider(&working, editor.light_period, r)));
        }
    }
    Some(format!(
        "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
        editor.panel_hidden,
        editor.tab,
        editor.selected,
        editor.light_period,
        editor.dirty,
        working.name,
        presets.bypassed,
        working.curve.as_str(),
        working.lut.file.as_deref().unwrap_or(""),
        notice,
        controller,
        vals
    ))
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn draw_editor(
    mut commands: Commands,
    editor: Res<PresetEditor>,
    presets: Res<TonePresets>,
    bindings: Option<Res<Bindings>>,
    data: Option<Res<GameData>>,
    mut images: ResMut<Assets<Image>>,
    formats: Option<Res<CompressedImageFormatSupport>>,
    roots: Query<Entity, Or<(With<EditorRoot>, With<EditorNoticeRoot>)>>,
    (mut kit, mut shown, glyphs): (Local<Option<Kit>>, Local<Option<String>>, Option<Res<PadGlyphs>>),
) {
    let controller = bindings.as_deref().is_some_and(|b| b.device == InputDevice::Controller);
    let key = view_key(&editor, &presets, controller);
    if key == *shown {
        return;
    }
    for e in &roots {
        commands.entity(e).despawn();
    }
    *shown = key;
    if !editor.open {
        return;
    }
    let Some(glyphs) = glyphs else { return };
    let bc = bc_supported(formats.as_deref());
    let kit = kit.get_or_insert_with(|| Kit::load(data.as_deref(), &mut images, bc));
    let mut c = Ctx { kit, data: data.as_deref(), images: &mut images, bc, glyphs: &glyphs };
    if !editor.panel_hidden {
        spawn_panel(&mut commands, &mut c, &editor, &presets, controller);
    }
    if let Some((line, _)) = &editor.notice {
        spawn_notice(&mut commands, &mut c, line);
    }
}

fn spawn_notice(commands: &mut Commands, c: &mut Ctx, line: &str) {
    let w = (c.text_width(FontKind::Menu, line) + 72.0).clamp(360.0, 760.0);
    const H: f32 = 60.0;
    let full = Node { position_type: PositionType::Absolute, width: Val::Percent(100.0), height: Val::Percent(100.0), justify_content: JustifyContent::Center, ..default() };
    let bar = Node { position_type: PositionType::Absolute, bottom: u(108.0), width: u(w), height: u(H), ..default() };
    commands.spawn((EditorNoticeRoot, full, GlobalZIndex(62))).with_children(|r| {
        r.spawn(bar).with_children(|b| {
            glass(b, -60.0, -40.0, w + 120.0, H + 80.0);
            let x = ((w - c.text_width(FontKind::Menu, line)) / 2.0).max(0.0);
            c.text_in(b, FontKind::Menu, line, x, 12.0, false, amber(255.0));
        });
    });
}

fn row_value_text(editor: &PresetEditor, presets: &TonePresets, working: &TonePreset, row: EditorRow) -> String {
    match row {
        EditorRow::ActivePreset => format!("< {} >", working.name),
        EditorRow::AbPreview => {
            if presets.bypassed { "< Bypassed (Default) >".into() } else { "< Active >".into() }
        }
        EditorRow::Save => {
            if TonePreset::is_builtin_name(&working.name) && presets.find(&working.name).as_ref() != Some(working) {
                "[ Save as Custom ]".into()
            } else {
                "[ Save ]".into()
            }
        }
        EditorRow::Duplicate => "[ Duplicate ]".into(),
        EditorRow::Revert => "[ Revert ]".into(),
        EditorRow::ResetValues => "[ Reset ]".into(),
        EditorRow::ImportToml => "[ Browse... ]".into(),
        EditorRow::ExportToml => "[ Save As... ]".into(),
        EditorRow::Curve => format!("< {} >", working.curve.label()),
        EditorRow::LutFile => format!("< {} >", working.lut.file.as_deref().unwrap_or("None")),
        EditorRow::LightPeriod => format!("< {} >", PERIOD_LABELS[editor.light_period % PERIOD_LABELS.len()]),
        r if r.slider().is_some() => format_slider_value(read_slider(working, editor.light_period, r), r.slider().unwrap()),
        _ => String::new(),
    }
}

fn spawn_panel(commands: &mut Commands, c: &mut Ctx, editor: &PresetEditor, presets: &TonePresets, controller: bool) {
    let bright = amber(255.0);
    let dim = amber(DIM);
    let tab = editor.current_tab();
    let rows = tab.rows();
    let working = presets.working_preset();
    let help: [&str; 3] = if controller {
        ["LB/RB: Section   D-Pad: Move/Adjust", "A: Act   X: A/B   Y: Hide", "B: Cancel / Close"]
    } else {
        ["Tab: Section   Arrows: Move/Adjust", "Shift: Fine   Enter: Act   Space: A/B", "R: Reset Row   H: Hide   Esc: Cancel"]
    };
    let help_step = c.font_size(FontKind::Body) + 4.0;
    let title_h = 56.0;
    let tabs_h = 44.0;
    let height = PAD + title_h + tabs_h + 28.0 + VISIBLE_ROWS as f32 * ROW_STEP + 14.0 + help.len() as f32 * help_step + PAD;
    let panel = Node { position_type: PositionType::Absolute, right: u(PANEL_RIGHT), top: u(PANEL_TOP), width: u(PANEL_W), height: u(height), ..default() };
    let full = Node { position_type: PositionType::Absolute, width: Val::Percent(100.0), height: Val::Percent(100.0), ..default() };
    let subtitle = match (presets.bypassed, editor.dirty) {
        (true, _) => format!("{}  [A/B: Default]", working.name),
        (false, true) => format!("{}  * Unsaved", working.name),
        (false, false) => working.name.clone(),
    };
    commands.spawn((EditorRoot, full, GlobalZIndex(60))).with_children(|r| {
        r.spawn(panel).with_children(|p| {
            glass(p, -110.0, -80.0, PANEL_W + 220.0, height + 160.0);
            p.spawn((at(0.0, 0.0, PANEL_W, height), BackgroundColor(Color::srgba(0.03, 0.025, 0.015, 0.68))));
            let mut y = PAD;
            c.text_in(p, FontKind::Title, "VISUAL PRESET EDITOR", PAD, y - 4.0, false, bright);
            c.text_in(p, FontKind::Body, &subtitle, PAD, y + title_h - 14.0, false, dim);
            y += title_h + 28.0;

            let widths: Vec<f32> = EditorTab::ALL.iter().map(|t| c.text_width(FontKind::Menu, t.label())).collect();
            let gap = ((PANEL_W - 2.0 * PAD - widths.iter().sum::<f32>()) / (EditorTab::ALL.len() - 1) as f32).max(8.0);
            let mut x = PAD;
            for (t, w) in EditorTab::ALL.into_iter().zip(widths) {
                let on = t == tab;
                c.text_in(p, FontKind::Menu, t.label(), x, y - 6.0, false, if on { bright } else { dim });
                if on {
                    c.image(p, "interface\\shared\\line\\solid.dds", at(x, y + 28.0, w, 3.0), bright);
                }
                x += w + gap;
            }
            y += tabs_h;
            c.image(p, "interface\\shared\\line\\solid.dds", at(PAD, y - 12.0, PANEL_W - 2.0 * PAD, 2.0), dim);

            let track_w = PANEL_W - 2.0 * PAD - 24.0;
            let chosen = editor.selected.min(rows.len().saturating_sub(1));
            let first = if rows.len() <= VISIBLE_ROWS {
                0
            } else {
                chosen.saturating_sub(VISIBLE_ROWS / 2).min(rows.len() - VISIBLE_ROWS)
            };
            let rows_top = y;
            for (i, &row) in rows.iter().enumerate().skip(first).take(VISIBLE_ROWS) {
                let on = i == chosen;
                let col = if on { bright } else { dim };
                let rx = PAD + 24.0;
                if on {
                    c.text_in(p, FontKind::Menu, ">", PAD - 2.0, y, false, bright);
                }
                c.text_in(p, FontKind::Menu, row.label(), rx, y, false, col);
                let val_text = row_value_text(editor, presets, &working, row);
                c.text_in(p, FontKind::Menu, &val_text, PANEL_W - PAD, y, true, col);
                if let Some(spec) = row.slider() {
                    let ty = y + TRACK_DROP;
                    let val = read_slider(&working, editor.light_period, row);
                    let share = ((val - spec.min) / (spec.max - spec.min).max(1e-6)).clamp(0.0, 1.0);
                    c.image(p, "interface\\shared\\line\\solid.dds", at(rx, ty, track_w, 2.0), dim);
                    c.image(p, "interface\\shared\\line\\solid.dds", at(rx, ty - 1.0, track_w * share, 4.0), col);
                    c.image(p, "interface\\shared\\line\\solid.dds", at(rx + track_w * share - 3.0, ty - 8.0, 6.0, 18.0), col);
                } else if row.is_action() && on {
                    let ty = y + TRACK_DROP;
                    c.image(p, "interface\\shared\\line\\solid.dds", at(rx, ty, track_w, 1.0), dim);
                }
                y += ROW_STEP;
            }
            if first > 0 {
                c.text_in(p, FontKind::Menu, "^", PAD - 2.0, rows_top, false, dim);
            }
            if first + VISIBLE_ROWS < rows.len() {
                c.text_in(p, FontKind::Menu, "v", PAD - 2.0, rows_top + (VISIBLE_ROWS - 1) as f32 * ROW_STEP, false, dim);
            }

            let mut hy = rows_top + VISIBLE_ROWS as f32 * ROW_STEP + 10.0;
            c.image(p, "interface\\shared\\line\\solid.dds", at(PAD, hy - 8.0, PANEL_W - 2.0 * PAD, 2.0), dim);
            for line in help {
                c.text_in(p, FontKind::Body, line, PAD, hy, false, dim);
                hy += help_step;
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_read_write_clamps_and_resets_cleanly() {
        let mut p = TonePreset::default_preset();
        for tab in EditorTab::ALL {
            for &row in tab.rows() {
                if let Some(spec) = row.slider() {
                    write_slider(&mut p, 0, row, spec.max + 10.0);
                    assert!((read_slider(&p, 0, row) - spec.max).abs() < 1e-4, "{row:?} max");
                    write_slider(&mut p, 0, row, spec.min - 10.0);
                    assert!((read_slider(&p, 0, row) - spec.min).abs() < 1e-4, "{row:?} min");
                    write_slider(&mut p, 0, row, spec.default);
                    assert!((read_slider(&p, 0, row) - spec.default).abs() < 1e-4, "{row:?} default");
                }
            }
        }
    }

    #[test]
    fn save_duplicate_import_export_round_trip_with_lut() {
        let dir = std::env::temp_dir().join(format!("nvf-preset-editor-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let presets_folder = dir.join("Tonemapping");
        std::fs::create_dir_all(&presets_folder).unwrap();
        let cube = "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        std::fs::write(presets_folder.join("warm.cube"), cube).unwrap();

        let mut state = TonePresets::default();
        assert!(state.pick("Mojave Filmic"));
        let draft = ensure_draft(&mut state);
        draft.exposure = 0.35;
        draft.lut.file = Some("warm.cube".into());
        draft.lut.strength = 0.6;

        // Saving a modified built-in forks into a unique user file.
        let (saved_name, saved_path) = state.save_preset_to_dir(&presets_folder, state.working_preset()).unwrap();
        assert_eq!(saved_name, "Mojave Filmic Custom");
        assert!(saved_path.is_file());
        assert_eq!(state.draft, None);
        assert_eq!(state.active, "Mojave Filmic Custom");

        // Duplicate creates another distinct file.
        let (dup_name, dup_path) = state.duplicate_active_to_dir(&presets_folder).unwrap();
        assert_eq!(dup_name, "Mojave Filmic Custom Copy");
        assert!(dup_path.is_file());

        // Export writes standalone .toml + copies sibling .cube LUT.
        let export_dir = dir.join("export");
        let export_file = export_dir.join("shared.toml");
        let export_out = state.export_active_to_file(&export_file, Some(&presets_folder)).unwrap();
        assert_eq!(export_out.lut_copied.as_deref(), Some("warm.cube"));
        assert_eq!(export_out.lut_missing, None);
        assert!(export_file.is_file());
        assert!(export_dir.join("warm.cube").is_file());

        // Import into a folder that already holds a *different* warm.cube disambiguates the LUT file.
        let import_home = dir.join("import_home");
        std::fs::create_dir_all(&import_home).unwrap();
        let other_cube = "LUT_3D_SIZE 2\n0.1 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        std::fs::write(import_home.join("warm.cube"), other_cube).unwrap();
        let mut other = TonePresets::default();
        let (imp_name, imp_path) = other.import_preset_from_file(&import_home, &export_file).unwrap();
        assert_eq!(imp_name, "Mojave Filmic Custom Copy");
        assert!(imp_path.is_file());
        assert!(import_home.join("warm-2.cube").is_file());
        assert_eq!(other.active_preset().lut.file.as_deref(), Some("warm-2.cube"));
        assert!((other.active_preset().lut.strength - 0.6).abs() < 1e-5);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
