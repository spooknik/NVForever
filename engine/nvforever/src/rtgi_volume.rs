//! The bounce light of a probe volume on an interior's NIF surfaces (#3009,
//! docs/design/rtgi-volume.md) [design], an engineering choice, not the original game's, and a
//! home-grown one. What is here is the shader that reads a volume and what puts one on the GPU
//! for it. **Nothing in the game asks for one**: there is no setting, only the developer aid
//! `NVF_PLAY_DEBUG_RTGI_MADE=1` ([`made`]). Without a request no view has the bindings, no
//! pipeline reads them, and nothing is made, written, bound or dispatched.
//!
//! The parts, built the way the ambient occlusion's are (ssao_lighting.rs): bevy_pbr's view
//! component `NvfRtgiVolumeBindings` (vendored, engine/vendor/README.md), the NIF surfaces that
//! read it (nvf_assets nif_material.rs `reads_rtgi_volume`), rtgi_volume.wesl, and the text hook
//! that lights.rs patches into `pbr_functions` ([`hook`]).
//!
//! The way of a volume: the main world's [`RtgiRequest`], for one [`Place`]; what each extraction
//! makes of it ([`plan`], a pure function), asked of the device first ([`admit`]) and carried out
//! in [`gpu`], the only code that makes one of its GPU objects or changes the component. A request
//! of a volume solved on the GPU as a room is entered comes from [`entry`], behind its own aid.

use bevy::asset::{load_internal_asset, uuid_handle};
use bevy::pbr::{NVF_RTGI_VIEW_BIND_GROUPS, NVF_RT_EFFECTS_VIEW_BIND_GROUPS, NVF_VIEW_BIND_GROUPS};
use bevy::prelude::*;
use bevy::render::render_resource::ShaderType;
use bevy::render::RenderApp;
use bevy::shader::Shader;
use nvf_rtgi::SolvedVolume;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;

mod admit;
pub(crate) mod budget;
pub(crate) mod entry;
mod gpu;
pub mod hook;
mod made;
mod plan;
pub(crate) use hook::{hook_patched, physical_hook_patched};

/// rtgi_volume.wesl, imported by the patched `apply_pbr_lighting` and by nvf_assets
/// nif_material.wesl as `nvforever::rtgi_volume`.
const SHADER: Handle<Shader> = uuid_handle!("3c0a7e14-91d2-4d86-b2f5-07c6ea51d9b4");

/// The fullest view key with a volume, the light volume's arrays bound (admit.rs `view_key`):
/// the RT effects' admission adds its bindings to it (rt_shadows/admit.rs).
pub(crate) fn admit_view_key() -> bevy::pbr::MeshPipelineViewLayoutKey {
    admit::view_key(true)
}

/// Whether lights.rs has put the hook into `pbr_functions`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HookState {
    /// Bevy's `pbr_functions` has not loaded yet.
    Pending,
    Installed,
    /// The source was not as expected: no view may get a volume.
    Failed,
}

static HOOK_STATE: AtomicU8 = AtomicU8::new(HookState::Pending as u8);

/// Record what became of the hook (lights.rs `patch_display_sum`).
pub(crate) fn set_hook_state(state: HookState) {
    HOOK_STATE.store(state as u8, Ordering::Relaxed);
}

/// What became of the hook; a volume may be bound only once it is in place.
pub(crate) fn hook_state() -> HookState {
    match HOOK_STATE.load(Ordering::Relaxed) {
        0 => HookState::Pending,
        1 => HookState::Installed,
        _ => HookState::Failed,
    }
}

/// A visit of an interior: what a volume is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) cell: u32,
    /// `Streamer::travels`: a travel into the same cell is another visit.
    pub(crate) travels: u64,
    /// The running game's instance, another after a load; none before the scripts run.
    pub(crate) game: Option<u64>,
}

/// The running game's instance (`Place::game`).
fn game_of(script: Option<&nvf_play::script::ScriptState>) -> Option<u64> {
    script.and_then(|s| s.rt.as_ref()).map(|rt| rt.game.image_space_sync_token().0)
}

/// Where the player is; none outdoors.
pub(crate) fn place(streamer: Option<&crate::world::Streamer>, script: Option<&nvf_play::script::ScriptState>) -> Option<Place> {
    let streamer = streamer?;
    Some(Place { cell: streamer.interior?, travels: streamer.travels, game: game_of(script) })
}

/// How a room's bounce light is solved ([design], docs/design/rtgi-solver.md "The physical source"): under the
/// Physical lighting row (`nvf_assets::authored::physical_pbr`, what lights.rs patches the light loop by) the lamps
/// and the directional are lit as the physical light loop draws them, the light the physical hook
/// (`nvf_rtgi_physical`) adds at gain 1; else the display-value sum's, which the display hook's fit scales. The
/// entry's light and the live updates' take it alike (rtgi_collect/assemble.rs `light_of`).
pub(crate) fn light_source() -> nvf_rtgi::Source {
    if nvf_assets::authored::physical_pbr() {
        nvf_rtgi::Source::Physical
    } else {
        nvf_rtgi::Source::Display
    }
}

/// The light's constants, which no volume has in it (rtgi-volume.md "The light").
#[derive(Clone, Copy, Debug, PartialEq)]
struct Fit {
    b: f32,
    g: f32,
    pay: f32,
    least: f32,
    pull: f32,
    /// An optional display-only adjustment after the room gain was fitted.
    direction: f32,
}

impl From<&nvf_rtgi::Fitted> for Fit {
    fn from(f: &nvf_rtgi::Fitted) -> Fit {
        Fit { b: f.b, g: f.g, pay: f.pay, least: f.least, pull: f.pull, direction: 0.0 }
    }
}

/// A solved volume, as it is to be shown.
#[derive(Clone)]
struct Solved {
    volume: Arc<SolvedVolume>,
    fit: Fit,
    /// 0 the stock light, 1 all of the new one.
    share: f32,
    /// F8's view (a developer's, entry.rs `Mode::number`): 0 the light, 1 the bounce alone, 2 k.
    view: f32,
    /// What its bytes are charged to (the entry's budget, [`entry`]): held by whoever holds the
    /// texture made of it, until the GPU is done with that (gpu.rs).
    charge: Option<Charge>,
    /// Live updates write its texture (the entry kept its room, [`entry::live`]): made with the
    /// usages they need.
    live: bool,
    /// Its texture, made and filled off the main and render threads (the entry's worker,
    /// [`RtgiRequest::premade`]), which the extraction binds as it is in place of making one: so a
    /// volume published in play (late admission, rtgi-entry.md) costs the render thread no upload.
    premade: Option<gpu::Premade>,
}

/// An allowance let go when the last holder is.
pub(crate) type Charge = Arc<dyn std::any::Any + Send + Sync>;

/// Main world: the volume the player's view is to have. Not there by default.
#[derive(Resource, Clone)]
pub(crate) struct RtgiRequest {
    place: Place,
    /// Counts the results of a place: an older one than the one shown is not shown.
    revision: u64,
    /// None: the empty texture, with the stock light's uniform.
    solved: Option<Solved>,
}

/// Whether an interior RTGI probe volume is currently solved and contributing bounce light.
pub(crate) fn is_active(req: Option<&RtgiRequest>) -> bool {
    req.is_some_and(|r| r.solved.as_ref().is_some_and(|s| s.share > 0.01))
}

/// The sides of the empty texture: one point and its shell.
const EMPTY: [u32; 3] = [3, 3, 12];

impl RtgiRequest {
    /// Whether this visit's diffuse bounce is visible in the current F8 mode.
    pub(crate) fn shows_bounce(&self, current: Option<Place>) -> bool {
        current == Some(self.place) && self.solved.as_ref().is_some_and(|s| s.share > 0.0 && s.view < 1.5 && s.fit.g > 0.0)
    }

    /// The stock light through the bindings.
    fn empty(place: Place, revision: u64) -> Self {
        RtgiRequest { place, revision, solved: None }
    }

    /// Of a volume that is what it says (`nvf_rtgi::Reader`).
    fn solved(place: Place, revision: u64, volume: Arc<SolvedVolume>, fit: Fit, share: f32) -> Result<Self, String> {
        nvf_rtgi::Reader::new(&volume)?;
        Ok(RtgiRequest { place, revision, solved: Some(Solved { volume, fit, share, view: 0.0, charge: None, live: false, premade: None }) })
    }

    /// Of a volume whose fit came to constants: the fit read it whole with the same reader
    /// (`nvf_rtgi::fit`, `Reader::scanned`), and refuses one that is not what it says, so it is
    /// not scanned again. `charge` goes with it to the texture's holder.
    fn fitted(place: Place, revision: u64, volume: Arc<SolvedVolume>, fit: Fit, share: f32, charge: Charge) -> Self {
        RtgiRequest { place, revision, solved: Some(Solved { volume, fit, share, view: 0.0, charge: Some(charge), live: false, premade: None }) }
    }

    pub(crate) fn place(&self) -> Place {
        self.place
    }

    /// One whose texture live updates write: made with their usages ([`admit::LIVE_USAGE`]).
    pub(crate) fn written_live(mut self) -> Self {
        if let Some(s) = self.solved.as_mut() {
            s.live = true;
        }
        self
    }

    /// With its texture made and filled now, on the calling thread (the entry's worker, each driver
    /// call under the device's gate as its others are), with the usages [`RtgiRequest::live`] asks
    /// for; the extraction binds it as it is. Done last: after [`RtgiRequest::written_live`].
    /// Refused, with nothing made, where the device cannot have its texture (gpu.rs `premake`).
    pub(crate) fn premade(mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> Result<Self, String> {
        let made = self.solved.as_ref().map(|_| gpu::premake(device, queue, self.atlas(), self.live())).transpose()?;
        if let (Some(s), Some(made)) = (self.solved.as_mut(), made) {
            s.premade = Some(made);
        }
        Ok(self)
    }

    /// Whether its texture is made for live updates.
    fn live(&self) -> bool {
        self.solved.as_ref().is_some_and(|s| s.live)
    }

    fn key(&self) -> plan::Key {
        plan::Key { place: self.place, revision: self.revision, solved: self.solved.is_some() }
    }

    /// The texture's sides and bytes.
    fn atlas(&self) -> ([u32; 3], &[u8]) {
        match &self.solved {
            Some(s) => (s.volume.atlas, &s.volume.rgba16f_le),
            None => (EMPTY, &[0; 8 * (EMPTY[0] * EMPTY[1] * EMPTY[2]) as usize]),
        }
    }

    fn uniform(&self) -> RtgiVolumeUniform {
        self.solved.as_ref().map_or_else(RtgiVolumeUniform::empty, |s| RtgiVolumeUniform::new(&s.volume, s.fit, s.share).viewed(s.view))
    }
}

/// `NvfRtgiVolume` of rtgi_volume.wesl, field for field.
#[derive(Clone, Copy, Debug, Default, PartialEq, ShaderType)]
struct RtgiVolumeUniform {
    origin: Vec4,
    dimensions: Vec4,
    atlas: Vec4,
    fit: Vec4,
    light: Vec4,
    direction: f32,
    /// Under Physical lighting, the last field (rtgi_volume.wesl `nvf_rtgi_physical`): floor, gain, 0, 0
    /// ([`physical_look`]).
    physical: Vec4,
}

/// The physical hook's constants [design], fixed once for the run: the floor, the part of the
/// environment cube's diffuse light kept where the volume has support, and the gain on the
/// volume's bounce, the Bounce light look's physical column (rt_settings.rs `LOOKS`: 0.1, and the
/// gain 1, 2 or 4) or each one's developer aid where set (`NVF_PLAY_DEBUG_RTGI_PHYSICAL_FLOOR`
/// 0..1, `NVF_PLAY_DEBUG_RTGI_PHYSICAL_GAIN` 0..8; rt_settings.rs `physical`). Only the physical
/// light loop reads them (lights.rs, rtgi_volume/hook.rs `PHYSICAL_HOOK_EDITS`); under Physical
/// lighting the run says them once (the entry's start asks first).
fn physical_look() -> Vec4 {
    static LOOK: std::sync::OnceLock<Vec4> = std::sync::OnceLock::new();
    *LOOK.get_or_init(|| {
        let p = crate::rt_settings::physical();
        if light_source() == nvf_rtgi::Source::Physical {
            info!("{}", crate::rt_settings::physical_line(p));
        }
        Vec4::new(p.floor, p.gain, 0.0, 0.0)
    })
}

impl RtgiVolumeUniform {
    fn new(v: &SolvedVolume, fit: Fit, share: f32) -> Self {
        RtgiVolumeUniform {
            origin: Vec3::from(v.origin).extend(1.0 / v.spacing),
            dimensions: UVec3::from(v.dimensions).as_vec3().extend(v.offset),
            atlas: UVec3::from(v.atlas).as_vec3().recip().extend((v.dimensions[2] + 2) as f32),
            fit: Vec4::new(fit.pay, fit.least, nvf_rtgi::THIN, fit.pull),
            light: Vec4::new(fit.b, fit.g, share, 0.0),
            direction: fit.direction,
            physical: physical_look(),
        }
    }

    /// With F8's view (`light.w`, a developer's): 0 the light as it is.
    fn viewed(mut self, view: f32) -> Self {
        self.light.w = view;
        self
    }

    /// The stock light's, whatever is read: b 1, g 0, pull 0, share 0 (and so, under Physical
    /// lighting, the cube's light whatever the floor and gain).
    fn empty() -> Self {
        RtgiVolumeUniform {
            origin: Vec3::ZERO.extend(1.0),
            dimensions: Vec3::ONE.extend(0.0),
            atlas: UVec3::from(EMPTY).as_vec3().recip().extend(3.0),
            fit: Vec4::new(0.0, 0.0, nvf_rtgi::THIN, 0.0),
            light: Vec4::new(1.0, 0.0, 0.0, 0.0),
            direction: 0.0,
            physical: Vec4::ZERO,
        }
    }
}

/// What was done on the GPU in this run; a clone lives in each world.
#[derive(Resource, Clone, Default)]
struct RtgiCounts(Arc<[AtomicU64; 4]>);

/// 8L's whole-frame GPU aid (entry/live/frame_gpu.rs): GPU work other code puts on the queue where
/// the aid's markers do not hold it (the terrain atlas's submit in the render schedule's cleanup,
/// the sun visibility's uploads at extraction), counted, so that the frames it touches count as
/// frames without a timestamp. A count alone: nothing waits on it or reads it otherwise.
pub(crate) static FRAME_GPU_OUTSIDE: AtomicU64 = AtomicU64::new(0);

/// One more of [`FRAME_GPU_OUTSIDE`].
pub(crate) fn outside_frame_gpu() {
    FRAME_GPU_OUTSIDE.fetch_add(1, Ordering::Relaxed);
}

/// What [`RtgiCounts`] counts.
#[derive(Clone, Copy)]
enum Did {
    /// A texture, buffer or sampler made.
    Allocation,
    /// The texture's or the uniform's bytes sent.
    Upload,
    /// A view given the component, or another texture in it.
    Bind,
    /// The readback's compute pass ([`made`]).
    Dispatch,
}

impl RtgiCounts {
    fn add(&self, what: Did, n: u64) {
        self.0[what as usize].fetch_add(n, Ordering::Relaxed);
    }

    fn all(&self) -> [u64; 4] {
        std::array::from_fn(|i| self.0[i].load(Ordering::Relaxed))
    }
}

pub struct RtgiVolumePlugin;

impl Plugin for RtgiVolumePlugin {
    fn build(&self, app: &mut App) {
        load_internal_asset!(app, SHADER, "rtgi_volume.wesl", |s, _| Shader::from_wesl(s, "embedded://nvforever/rtgi_volume.wesl"));
        let counts = RtgiCounts::default();
        if crate::dev_aids::ON {
            app.insert_resource(counts.clone()).add_systems(Last, report);
        }
        let Some(render_app) = app.get_sub_app_mut(RenderApp) else { return };
        render_app.insert_resource(counts);
        gpu::add(render_app);
        if made::wanted() {
            app.add_plugins(made::MadePlugin);
        }
    }
}

/// The run's last line of it (with the developer aids): the bind groups as bevy_pbr made them.
fn report(mut exit: MessageReader<AppExit>, counts: Res<RtgiCounts>) {
    if exit.read().last().is_none() {
        return;
    }
    let [allocations, uploads, binds, dispatches] = counts.all();
    info!(
        "rtgi: {allocations} allocations, {uploads} uploads, {binds} binds, {dispatches} dispatches; view bind groups {}, with RTGI entries {}",
        NVF_VIEW_BIND_GROUPS.load(Ordering::Relaxed),
        NVF_RTGI_VIEW_BIND_GROUPS.load(Ordering::Relaxed)
    );
    // The RT effects' bindings (rt_shadows.rs), on a line of their own: none without their aid.
    info!("rt effects: view bind groups with RT entries {}", NVF_RT_EFFECTS_VIEW_BIND_GROUPS.load(Ordering::Relaxed));
}

#[cfg(test)]
mod made_tests;
#[cfg(test)]
mod owner_tests;
#[cfg(test)]
mod tests;
