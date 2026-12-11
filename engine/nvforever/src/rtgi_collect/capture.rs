//! What a room draws, read in one pass over one frame (docs/design/rtgi-collect.md "The capture")
//! [design]: which shapes belong to it, their meshes' sources or live arrays, their materials'
//! numbers and textures, their places, the lamps, the light's other parts and the rooms. Plain
//! data out ([`Observed`]): no handle, no file, no record.
//!
//! Called on any frame (slice 7 takes it under the loading screen): it reads `InheritedVisibility`,
//! never `ViewVisibility`, as everything is drawn unculled under the screen (`pipeline_prewarm`
//! puts `NoFrustumCulling` on every mesh). `Last` is the place for it: transforms and visibility
//! are propagated then.

use super::assemble::{LampSeen, MeshSeen, Moves, Observed, PartSeen, Seen, TextureSeen};
use crate::effect_shaders::Overlay;
use crate::emittance::LightEmittance;
use crate::flashlight::PlayerFlashlight;
use crate::light_shadows::{ShadowSource, SourceKind};
use crate::lights::{LightMotion, MovingLight};
use crate::nif_mirror::OnActor;
use crate::player_body::ArmsShade;
use crate::limbs::ActorRig;
use crate::rooms::{RoomHidden, Rooms};
use crate::solid_cores::SolidCore;
use crate::world::CellEntity;
use bevy::camera::visibility::RenderLayers;
use bevy::camera::Exposure;
use bevy::ecs::system::SystemParam;
use bevy::math::Affine3A;
use bevy::mesh::skinning::SkinnedMesh;
use bevy::mesh::{Indices, PrimitiveTopology, VertexAttributeValues};
use bevy::prelude::*;
use nvf_assets::texture::levels::Drawn;
use nvf_assets::{ModelCache, NifMaterial, TextureCache};
use nvf_play::photo_lights::PhotoLightSource;
use nvf_play::{DrawOnly, RefVisual};
use nvf_rtgi::{Cull, Directional, Material, Room, V3};
use std::collections::{HashMap, HashSet};
use std::f32::consts::PI;

/// [design] The most that one pass reads, looked at before the work it bounds.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CaptureLimits {
    /// Entities with a mesh and a NIF material.
    pub candidates: usize,
    /// Arrays copied from meshes that stay in the main world.
    pub live_bytes: usize,
    /// Lamps and directionals together.
    pub lamps: usize,
    pub rooms: usize,
    /// What may move each shape is read (its rigs, physics): the RT lamp shadows' own structure
    /// alone (their aid's hard arm); else every shape's part says nothing moves it.
    pub parts: bool,
}

impl Default for CaptureLimits {
    fn default() -> CaptureLimits {
        CaptureLimits { candidates: 40_000, live_bytes: 2 << 20, lamps: 4096, rooms: 1024, parts: false }
    }
}

/// Why shapes of the frame were left out, and what was copied: for the aid's line.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Census {
    pub candidates: usize,
    pub taken: usize,
    /// Skinned, an actor's rig, an effect, a solid core, first person.
    pub actors_and_effects: usize,
    /// Not in the world's layer, not shown, or of no reference.
    pub unseen: usize,
    /// Drawn only (the full-detail ring) or under another cell.
    pub elsewhere: usize,
    /// Added, multiplied, blended without a cut, refracting.
    pub see_through: usize,
    pub live_bytes: usize,
    /// Lights that follow the player or live a moment: the Pip-Boy's, a shot's, the arms' shade.
    pub transient: usize,
}

type ShapeParts<'a> = (
    Entity,
    &'a Mesh3d,
    &'a MeshMaterial3d<NifMaterial>,
    &'a GlobalTransform,
    &'a InheritedVisibility,
    Option<&'a RenderLayers>,
    (Has<SkinnedMesh>, Has<RoomHidden>, Has<Overlay>, Has<SolidCore>, Has<crate::light_shadows::LightFixture>),
);
type UpParts<'a> = (Option<&'a ChildOf>, Option<&'a RefVisual>, Has<ActorRig>, Has<DrawOnly>, Has<CellEntity>);
/// The rigs whose nodes are posed while the game runs: a door that opens in place, then the others
/// (an activator's sequences, a swing trap, a wreck's loose parts, a group a script plays, an idle).
/// The rigs' query, read only for the RT effects' parts.
type Rigs<'w, 's> = Query<'w, 's, RigParts>;
type RigParts = (Has<crate::doors::DoorRig>, Has<crate::activators::ActivatorRig>, Has<crate::swing_traps::TrapRig>, Has<crate::wrecks::WreckRig>, Has<crate::object_anims::GroupRig>, Has<nvf_assets::anim_play::Playing>);
type LampParts<'a> = (
    Entity,
    &'a GlobalTransform,
    &'a InheritedVisibility,
    Option<&'a PointLight>,
    Option<&'a SpotLight>,
    Option<&'a MovingLight>,
    Option<&'a RenderLayers>,
    (Has<PlayerFlashlight>, Has<PhotoLightSource>, Has<OnActor>, Option<&'a ShadowSource>, Option<&'a LightEmittance>),
);
type Lamps<'w, 's> = Query<'w, 's, LampParts<'static>, Or<(With<PointLight>, With<SpotLight>)>>;
type SunParts<'a> = (&'a DirectionalLight, &'a GlobalTransform, &'a InheritedVisibility, Option<&'a RenderLayers>, Has<ArmsShade>);

/// What the one pass reads.
#[derive(SystemParam)]
pub(crate) struct Capture<'w, 's> {
    shapes: Query<'w, 's, ShapeParts<'static>>,
    light: Lighting<'w, 's>,
    rooms: Option<Res<'w, Rooms>>,
    meshes: Res<'w, Assets<Mesh>>,
    materials: Res<'w, Assets<NifMaterial>>,
    images: Res<'w, Assets<Image>>,
    models: Res<'w, ModelCache>,
    textures: Res<'w, TextureCache>,
    /// What physics moves, and the rigs above a shape: the RT effects' parts alone (read only when
    /// they are asked for, `CaptureLimits::parts`).
    phys: Option<Res<'w, nvf_play::phys::PhysState>>,
    rigs: Rigs<'w, 's>,
}

/// The light of a frame as a room has it (docs/design/rtgi-live.md "The light"): what the capture
/// reads of it, and what the live updates read again every frame, alike.
#[derive(SystemParam)]
pub(crate) struct Lighting<'w, 's> {
    up: Query<'w, 's, UpParts<'static>>,
    lamps: Lamps<'w, 's>,
    suns: Query<'w, 's, SunParts<'static>>,
    camera: Query<'w, 's, (Option<&'static Exposure>, Option<&'static RenderLayers>), crate::fly::WorldCamera>,
    ambient: Res<'w, GlobalAmbientLight>,
    emittance: Option<Res<'w, crate::emittance::EmittanceState>>,
}

/// A lamp of the room, with its entity, and the part of its colour that follows the clock where it
/// has one (an emittance source's, emittance.rs `LightEmittance`, recoloured as the game's minutes
/// pass).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LampRow {
    pub entity: Entity,
    pub lamp: LampSeen,
    pub emitted: Option<Emitted>,
}

/// A lamp driven by a region's weather (an emittance source that follows the clock), its colour in
/// two parts: its display values with its own colour alone (its power, visibility and the exposure
/// in them, and its own colour as the game's light record and scripts leave it), and the factor the
/// weather puts on each channel, the one the last `update_emittance` put on the light (emittance.rs
/// `weather_factor`). Its display is the one times the other. A lamp driven
/// by a light-backed source has none: its colour is taken as it is, every frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Emitted {
    pub plain: [f32; 3],
    pub factor: [f32; 3],
}

impl Emitted {
    pub(crate) fn display(&self, factor: [f32; 3]) -> [f32; 3] {
        std::array::from_fn(|k| self.plain[k] * factor[k])
    }
}

/// The light of the room in one frame, in display values: the ambient, the lamps that shine (by
/// entity, in the order they were met) and the directionals.
#[derive(Clone, Debug, Default)]
pub(crate) struct LightSeen {
    pub ambient: [f32; 3],
    pub lamps: Vec<LampRow>,
    pub directionals: Vec<Directional>,
    /// Lights left out as following the player or living a moment.
    pub transient: usize,
}

/// What an entity is under: the nearest reference, an actor's rig, the full-detail ring, a cell.
#[derive(Clone, Copy, Debug, Default)]
struct Up {
    reference: Option<u32>,
    /// An actor's rig, or the player's reference, is above it (or it is one).
    actor: bool,
    draw_only: bool,
    cell: Option<Entity>,
    /// A rig above it (or it) whose nodes are posed while the game runs: a door's, or another's.
    moves: Moves,
    /// How many entities are above it.
    depth: usize,
}

/// The most entities above a shape or a lamp; one with more refuses the visit, whichever of
/// them was climbed first.
const DEEPEST: usize = 64;

/// The player's placed reference [documented: fnv_sim `FormId::PLAYER_REF`].
const PLAYER: u32 = fnv_sim::FormId::PLAYER_REF.0;

/// A lamp's intensity: a flickering or pulsing one's at the middle of its motion.
pub(crate) fn held_intensity(now: f32, moving: Option<&MovingLight>) -> f32 {
    moving.map_or(now, |m| m.full * LightMotion::mean(m.motion))
}

fn rgb(c: Color, scale: f32) -> [f32; 3] {
    let l = c.to_linear();
    [l.red * scale, l.green * scale, l.blue * scale]
}

/// An affine transform as three rows of four.
fn rows(a: Affine3A) -> [[f32; 4]; 3] {
    let m = a.matrix3;
    std::array::from_fn(|r| [m.x_axis[r], m.y_axis[r], m.z_axis[r], a.translation[r]])
}

/// Whether a mesh stays in the main world (a morph rewrites it there, a private copy): what is
/// drawn of it is its arrays of this frame. Any other is gone to the GPU, or will be once it is
/// extracted, whatever can still be read of it now: it is had from its file.
fn stays(mesh: &Mesh) -> bool {
    mesh.asset_usage.contains(bevy::asset::RenderAssetUsages::MAIN_WORLD)
}

/// What [`live`] copies of a mesh, in bytes, without copying it; `None` where it has no positions.
fn live_size(mesh: &Mesh) -> Option<usize> {
    let count = |a| mesh.try_attribute(a).map_or(0, VertexAttributeValues::len);
    let Ok(VertexAttributeValues::Float32x3(positions)) = mesh.try_attribute(Mesh::ATTRIBUTE_POSITION) else { return None };
    let indices = mesh.try_indices().map_or(positions.len(), Indices::len);
    Some(12 * positions.len() + 12 * count(Mesh::ATTRIBUTE_NORMAL) + 8 * count(Mesh::ATTRIBUTE_UV_0) + 16 * count(Mesh::ATTRIBUTE_COLOR) + 4 * indices)
}

/// The arrays of a mesh the main world still has; `None` where it has no positions.
fn live(mesh: &Mesh) -> Option<Result<nvf_rtgi::Mesh, String>> {
    let Ok(VertexAttributeValues::Float32x3(positions)) = mesh.try_attribute(Mesh::ATTRIBUTE_POSITION) else { return None };
    if mesh.primitive_topology() != PrimitiveTopology::TriangleList {
        return Some(Err(format!("a mesh of {:?}", mesh.primitive_topology())));
    }
    let indices: Vec<u32> = match mesh.try_indices() {
        Ok(Indices::U32(i)) => i.clone(),
        Ok(Indices::U16(i)) => i.iter().map(|i| u32::from(*i)).collect(),
        Err(_) => (0..positions.len() as u32).collect(),
    };
    let mut out = nvf_rtgi::Mesh { positions: positions.clone(), indices, ..default() };
    if let Ok(VertexAttributeValues::Float32x3(v)) = mesh.try_attribute(Mesh::ATTRIBUTE_NORMAL) {
        out.normals = v.clone();
    }
    if let Ok(VertexAttributeValues::Float32x2(v)) = mesh.try_attribute(Mesh::ATTRIBUTE_UV_0) {
        out.uv0 = v.clone();
    }
    if let Ok(VertexAttributeValues::Float32x4(v)) = mesh.try_attribute(Mesh::ATTRIBUTE_COLOR) {
        out.colors = v.clone();
    }
    Some(Ok(out))
}

/// A NIF material's numbers as the solver takes them (the shader's two alpha tests,
/// nif_material.wesl: `alpha_cut`, then the mask's cutoff), and whether a ray stops at it at all:
/// added, multiplied, plainly blended and refracting shapes it goes through.
fn material(m: &NifMaterial) -> Option<Material> {
    let (b, x) = (&m.base, &m.extension);
    let solid = match b.alpha_mode {
        AlphaMode::Add | AlphaMode::Multiply => false,
        AlphaMode::Blend | AlphaMode::Premultiplied => x.alpha_cut > 0.0 && !x.depth_write,
        _ => true,
    };
    if !solid || x.refract {
        return None;
    }
    Some(material_numbers(m))
}

/// A blend can be recorded even before an animation turns its emission on.
fn source_over_material(m: &NifMaterial) -> bool {
    let (b, x) = (&m.base, &m.extension);
    matches!(b.alpha_mode, AlphaMode::Blend) && !x.refract && !x.decal && !x.depth_write && x.alpha_cut <= 0.0
}

fn positive_emission(m: &NifMaterial) -> bool {
    let b = &m.base;
    let alpha = b.base_color.alpha();
    let e = [b.emissive.red, b.emissive.green, b.emissive.blue];
    alpha.is_finite() && alpha > 0.0 && e.iter().all(|v| v.is_finite() && *v >= 0.0) && e.iter().any(|v| *v > 0.0)
}

/// Continuous authored emission on a surface that stays out of ordinary ray geometry.
fn translucent_material(m: &NifMaterial) -> Option<Material> {
    (source_over_material(m) && positive_emission(m)).then(|| material_numbers(m))
}

fn material_numbers(m: &NifMaterial) -> Material {
    let (b, x) = (&m.base, &m.extension);
    let cutoff = match b.alpha_mode {
        AlphaMode::Mask(c) => c.max(x.alpha_cut),
        _ => x.alpha_cut,
    };
    let cull = match b.cull_mode {
        Some(bevy::render::render_resource::Face::Back) => Cull::Back,
        Some(bevy::render::render_resource::Face::Front) => Cull::Front,
        None => Cull::None,
    };
    let (c, uv) = (b.base_color.to_linear(), b.uv_transform);
    Material {
        base: [c.red, c.green, c.blue, c.alpha],
        texture: None,
        emission: [b.emissive.red, b.emissive.green, b.emissive.blue],
        glow: None,
        cutoff,
        cull,
        double_sided: b.double_sided,
        unlit: b.unlit,
        display_colors: x.emissive_rule.z > 0.5,
        uv: [[uv.matrix2.x_axis.x, uv.matrix2.y_axis.x, uv.translation.x], [uv.matrix2.x_axis.y, uv.matrix2.y_axis.y, uv.translation.y]],
    }
}

impl Lighting<'_, '_> {
    /// What `e` is under, climbed once for all that share its ancestors, each kept with how many
    /// entities are above it. More than [`DEEPEST`] above `e` is an error, found the same way
    /// whichever entity was climbed first: a kept answer's depth adds to the climb's. `rigs`: the rigs
    /// above are read too, through their own query, only where it is given (one `known` is climbed
    /// with one value of it).
    fn up(&self, e: Entity, known: &mut HashMap<Entity, Up>, rigs: Option<&Rigs<'_, '_>>) -> Result<Up, String> {
        let too_deep = || Err(format!("a shape or lamp more than {DEEPEST} entities below its root"));
        // Asked again (a shape that is a lamp too): as it was.
        if let Some(k) = known.get(&e) {
            return if k.depth > DEEPEST { too_deep() } else { Ok(*k) };
        }
        let mut chain = Vec::new();
        let mut at = Some(e);
        let mut above = None;
        while let Some(x) = at {
            if let Some(k) = known.get(&x) {
                above = Some(*k);
                break;
            }
            // `e` has more than DEEPEST above it already: nothing is kept of a climb not whole.
            if chain.len() > DEEPEST {
                return too_deep();
            }
            chain.push(x);
            at = self.up.get(x).ok().and_then(|(parent, ..)| parent.map(ChildOf::parent));
        }
        // From the top down: what is nearer wins.
        let mut found = above.map_or_else(Up::default, |k| Up { depth: k.depth + 1, ..k });
        for (i, x) in chain.into_iter().rev().enumerate() {
            if i > 0 {
                found.depth += 1;
            }
            // The nearest rig wins, as the nearest reference does.
            if let Some(Ok((door, activator, trap, wreck, group, playing))) = rigs.map(|q| q.get(x)) {
                if door {
                    found.moves = Moves::Door;
                } else if activator || trap || wreck || group || playing {
                    found.moves = Moves::Rig;
                }
            }
            if let Ok((_, r, actor, draw_only, cell)) = self.up.get(x) {
                found.reference = r.map(|r| r.0).or(found.reference);
                found.actor |= actor || r.is_some_and(|r| r.0 == PLAYER);
                found.draw_only |= draw_only;
                found.cell = if cell { Some(x) } else { found.cell };
            }
            known.insert(x, found);
        }
        if found.depth > DEEPEST {
            return too_deep();
        }
        Ok(found)
    }

    /// The light of the interior whose cell entity is `interior`, as it shines in this frame, at
    /// most `most` lamps and directionals. Refused: no world camera, an ambient light without the
    /// display sum's mark, a lamp too deep below its root, and the limit. A lamp under another cell
    /// than the interior (one left from the cell before, for a frame) is none of it.
    pub(crate) fn seen(&self, interior: Entity, most: usize) -> Result<LightSeen, String> {
        let mut known = HashMap::new();
        let (e, cam_layers, mut out) = self.base()?;
        let world = RenderLayers::layer(0);
        // The light: lamps that shine in the camera's layers, in display values
        // (lights/display_shader.rs: Bevy's uniform holds colour x intensity / 4 pi, the shader
        // takes it x exposure / pi; a directional colour x illuminance x exposure / pi). Lights
        // that follow the player or live a moment are no part of the room [design]: the Pip-Boy's
        // (flashlight.rs), a muzzle flash's or an explosion's (shot_fx.rs), and the arms' shade
        // light (player_body.rs, a thousandth of the sun while first-person arms are drawn), photo
        // mode's (photo_lights.rs), and a script's attached to an actor or the player
        // (nif_mirror.rs).
        // Fixtures that flicker or pulse are, at their mean.
        for (lamp, at, shown, point, spot, moving, layers, (pip_boy, photo, on_actor, source, emittance)) in &self.lamps {
            if !shown.get() || !layers.unwrap_or(&world).intersects(&cam_layers) {
                continue;
            }
            let up = self.up(lamp, &mut known, None)?;
            if up.cell.is_some_and(|c| c != interior) {
                continue;
            }
            // A light a script hangs on an actor or the player goes with them (marked when it is
            // attached, nif_mirror.rs `OnActor`, or under an actor's rig); on a placed object of the
            // room it stays, and is in.
            let on_actor = on_actor || source.is_some_and(|s| s.0 == SourceKind::Attached) && up.actor;
            if pip_boy || photo || on_actor || source.is_some_and(|s| s.0.transient()) {
                out.transient += 1;
                continue;
            }
            let (color, intensity, range) = match (point, spot) {
                (Some(p), _) => (p.color, p.intensity, p.range),
                (None, Some(s)) => (s.color, s.intensity, s.range),
                (None, None) => continue,
            };
            let scale = held_intensity(intensity, moving) * e / (4.0 * PI * PI);
            let display = rgb(color, scale);
            let weather = |em: &LightEmittance| self.emittance.as_deref().and_then(|state| state.weather_factor(em.source));
            let emitted = emittance.and_then(|em| Some(Emitted { plain: rgb(Color::LinearRgba(em.color), scale), factor: weather(em)? }));
            let cone = spot.filter(|_| point.is_none()).map(|s| (Vec3::from(at.forward()).to_array(), s.inner_angle, s.outer_angle));
            out.lamps.push(LampRow { entity: lamp, lamp: LampSeen { position: at.translation().to_array(), display, range, cone }, emitted });
            if out.lamps.len() > most {
                return Err(format!("more than {most} lamps and directionals"));
            }
        }
        self.suns(&cam_layers, e, most, &mut out)?;
        Ok(out)
    }

    /// The world camera's exposure and layers, and the ambient light as a display value.
    fn base(&self) -> Result<(f32, RenderLayers, LightSeen), String> {
        let (exposure, layers) = self.camera.single().map_err(|e| format!("the world camera: {e}"))?;
        let e = exposure.copied().unwrap_or_default().exposure();
        let cam_layers = layers.cloned().unwrap_or_default();
        if self.ambient.color.to_linear().alpha >= 0.0 {
            return Err("the ambient light does not carry the display sum's mark".into());
        }
        Ok((e, cam_layers, LightSeen { ambient: rgb(self.ambient.color, self.ambient.brightness * e), ..default() }))
    }

    /// The directionals of the world's layers into `out`, as display values: a terminal's or a
    /// menu's private key and fill are not, nor the arms' shade (counted as transient).
    fn suns(&self, cam_layers: &RenderLayers, e: f32, most: usize, out: &mut LightSeen) -> Result<(), String> {
        let world = RenderLayers::layer(0);
        for (d, at, shown, layers, arms_shade) in &self.suns {
            if !shown.get() || !layers.unwrap_or(&world).intersects(cam_layers) {
                continue;
            }
            if arms_shade {
                out.transient += 1;
                continue;
            }
            out.directionals.push(Directional { display: V3(rgb(d.color, d.illuminance * e / PI)), to_source: V3(Vec3::from(at.back()).to_array()) });
            if out.lamps.len() + out.directionals.len() > most {
                return Err(format!("more than {most} lamps and directionals"));
            }
        }
        Ok(())
    }
}

impl Lighting<'_, '_> {
    /// The Pip-Boy light as it shines in this frame (8L's transient lane, live updates alone; the
    /// entry's capture and [`Lighting::seen`] leave it out): converted as `seen` converts a lamp,
    /// with how many such lights shine (more than one for a frame where one is despawned as another
    /// is spawned: the first is taken). None while it is off or out of the camera's layers.
    pub(crate) fn torch(&self) -> Result<(Option<LampSeen>, usize), String> {
        let (exposure, layers) = self.camera.single().map_err(|e| format!("the world camera: {e}"))?;
        let e = exposure.copied().unwrap_or_default().exposure();
        let cam_layers = layers.cloned().unwrap_or_default();
        let world = RenderLayers::layer(0);
        let mut found = None;
        let mut count = 0;
        for (_, at, shown, point, spot, moving, layers, (pip_boy, ..)) in &self.lamps {
            if !pip_boy || !shown.get() || !layers.unwrap_or(&world).intersects(&cam_layers) {
                continue;
            }
            let (color, intensity, range) = match (point, spot) {
                (Some(p), _) => (p.color, p.intensity, p.range),
                (None, Some(s)) => (s.color, s.intensity, s.range),
                (None, None) => continue,
            };
            count += 1;
            if found.is_some() {
                continue;
            }
            let display = rgb(color, held_intensity(intensity, moving) * e / (4.0 * PI * PI));
            let cone = spot.filter(|_| point.is_none()).map(|s| (Vec3::from(at.forward()).to_array(), s.inner_angle, s.outer_angle));
            found = Some(LampSeen { position: at.translation().to_array(), display, range, cone });
        }
        Ok((found, count))
    }
}

impl Capture<'_, '_> {
    /// The light alone, as [`Capture::take`] reads it.
    pub(crate) fn lighting(&self) -> &Lighting<'_, '_> {
        &self.light
    }

    /// The room of the interior whose cell entity is `interior` (and FormID `cell`), as drawn in
    /// this frame. Refused: no world camera, an ambient light without the display sum's mark, a
    /// transform that is no number, live arrays that cannot be had, a shape too deep below its
    /// root, and any limit.
    pub(crate) fn take(&self, interior: Entity, cell: u32, limits: &CaptureLimits) -> Result<(Observed, Census), String> {
        let light = self.light.seen(interior, limits.lamps)?;
        let mut out = Observed { ambient: light.ambient, directionals: light.directionals, lamps: light.lamps.iter().map(|l| l.lamp).collect(), ..default() };
        let mut census = Census { transient: light.transient, ..default() };
        self.shapes(interior, limits, &mut out, &mut census)?;

        if let Some(rooms) = self.rooms.as_deref().filter(|r| r.cell == Some(cell)) {
            if rooms.rooms.len() > limits.rooms {
                return Err(format!("more than {} rooms", limits.rooms));
            }
            let to_world = crate::world::game_to_bevy();
            let world_of = |v: Vec3| V3(to_world.transform_point(v).to_array());
            out.rooms = rooms.rooms.iter().map(|r| Room { center: world_of(r.center), axes: [world_of(r.rot.x_axis), world_of(r.rot.y_axis), world_of(r.rot.z_axis)], half: r.half.to_array() }).collect();
        }
        Ok((out, census))
    }

    /// The shapes of one pass, with their meshes', materials' and textures' sources, into `out`.
    fn shapes(&self, interior: Entity, limits: &CaptureLimits, out: &mut Observed, census: &mut Census) -> Result<(), String> {
        let mut known = HashMap::new();
        let (mut mesh_ids, mut material_ids, mut image_ids) = (HashMap::new(), HashMap::new(), HashMap::new());
        let (mut wanted_meshes, mut wanted_images) = (Vec::new(), Vec::new());
        // Extra live arrays for translucent emission must not exhaust the ordinary capture allowance.
        let mut blend_live_bytes = 0usize;
        let mut ordinary_live = HashSet::new();
        let world = RenderLayers::layer(0);
        for (entity, mesh, mat, at, shown, layers, (skinned, room_hidden, overlay, core, fixture)) in &self.shapes {
            census.candidates += 1;
            if census.candidates > limits.candidates {
                return Err(format!("more than {} shapes with a NIF material", limits.candidates));
            }
            let Some(m) = self.materials.get(&mat.0) else { continue };
            if skinned || overlay || core || m.extension.first_person {
                census.actors_and_effects += 1;
                continue;
            }
            // A room-culled shape is moved to another layer by the view: it is the room's all the same.
            if !(room_hidden || layers.is_none_or(|l| l.intersects(&world))) || !shown.get() {
                census.unseen += 1;
                continue;
            }
            let up = self.light.up(entity, &mut known, limits.parts.then_some(&self.rigs))?;
            if up.actor {
                census.actors_and_effects += 1;
                continue;
            }
            let Some(reference) = up.reference else {
                census.unseen += 1;
                continue;
            };
            // References under no cell are made by scripts, and in.
            if up.draw_only || up.cell.is_some_and(|c| c != interior) {
                census.elsewhere += 1;
                continue;
            }
            let (mut numbers, sample_only) = if let Some(numbers) = material(m) {
                (numbers, false)
            } else {
                census.see_through += 1;
                let Some(numbers) = translucent_material(m) else { continue };
                (numbers, true)
            };
            let place = at.affine();
            if !place.is_finite() {
                if sample_only { continue; }
                return Err(format!("reference {reference:#010x}: a transform that is no number"));
            }
            let mesh_id = mesh.0.id();
            let new_mesh = !mesh_ids.contains_key(&mesh_id);
            let held = self.meshes.get(&mesh.0).filter(|m| stays(m));
            let mut copied = None;
            if let Some(held) = held {
                if sample_only && new_mesh {
                    let Some(bytes) = live_size(held) else { continue };
                    if blend_live_bytes.saturating_add(bytes) > 2 << 20 {
                        continue;
                    }
                    let Some(Ok(arrays)) = live(held) else { continue };
                    blend_live_bytes += bytes;
                    copied = Some(arrays);
                } else if !sample_only && ordinary_live.insert(mesh_id) {
                    if let Some(bytes) = live_size(held) {
                        census.live_bytes += bytes;
                        if census.live_bytes > limits.live_bytes {
                            return Err(format!("more than {} bytes of arrays still on the CPU", limits.live_bytes));
                        }
                        // A previously sampled blend may already have copied these arrays. The
                        // first solid use still pays its own budget, irrespective of query order.
                        if new_mesh {
                            copied = Some(live(held).expect("it has positions").map_err(|e| format!("reference {reference:#010x}: {e}"))?);
                        }
                    }
                }
            }
            let next = out.meshes.len();
            let mesh_at = *mesh_ids.entry(mesh_id).or_insert_with(|| {
                out.meshes.push(MeshSeen::Lost);
                wanted_meshes.push(mesh_id);
                next
            });
            if let Some(arrays) = copied {
                out.meshes[mesh_at] = MeshSeen::Live(arrays);
            }
            let next = out.materials.len();
            let material_at = *material_ids.entry(mat.0.id()).or_insert_with(|| {
                let mut image_index = |image: &Handle<Image>| {
                    *image_ids.entry(image.id()).or_insert_with(|| {
                        let index = out.textures.len();
                        out.textures.push(TextureSeen::Lost(String::new()));
                        wanted_images.push(image.id());
                        index
                    })
                };
                numbers.texture = m.base.base_color_texture.as_ref().map(&mut image_index);
                numbers.glow = m.base.emissive_texture.as_ref().map(image_index);
                out.materials.push(numbers);
                next
            });
            if sample_only {
                out.emissive_blends.push(Seen { reference, mesh: mesh_at, material: material_at, world_from_local: rows(place), part: PartSeen::default() });
                continue;
            }
            // What may move it (the RT effects' parts; nothing of the bounce light's scene): a rig above
            // it, else physics (one dynamic body: placed clutter, a dropped item); an item by its
            // record is told on the worker.
            let part = if limits.parts {
                let physics = self.phys.as_deref().is_some_and(|p| p.placed_dynamic.contains_key(&reference) || p.created.get(&reference).is_some_and(|c| c.dynamic));
                PartSeen { entity, reference, fixture, moves: super::assemble::moves_of(up.moves, physics, reference), door: false }
            } else {
                PartSeen { entity, reference, fixture, ..PartSeen::default() }
            };
            out.instances.push(Seen { reference, mesh: mesh_at, material: material_at, world_from_local: rows(place), part });
        }
        census.taken = out.instances.len();

        // Where the meshes and textures came from: one pass over each cache.
        let wanted: HashSet<AssetId<Mesh>> = wanted_meshes.iter().copied().collect();
        let sources = self.models.sources(&wanted);
        for (i, id) in wanted_meshes.iter().enumerate() {
            if !matches!(out.meshes[i], MeshSeen::Lost) {
                continue;
            }
            if let (Some(Some(source)), Some(drawn)) = (sources.get(id), self.meshes.get(*id).filter(|m| !stays(m))) {
                out.meshes[i] = MeshSeen::Block { source: source.clone(), drawn: drawn.final_aabb };
            }
        }
        let wanted: HashSet<AssetId<Image>> = wanted_images.iter().copied().collect();
        let sources = self.textures.sources(&wanted);
        for (i, id) in wanted_images.iter().enumerate() {
            out.textures[i] = match (sources.get(id), self.images.get(*id)) {
                (Some(Some(source)), Some(image)) => match Drawn::of(image) {
                    Ok(drawn) => TextureSeen::File(source.clone(), drawn),
                    Err(why) => TextureSeen::Lost(format!("{}: {why:?}", source.path)),
                },
                (Some(None), _) => TextureSeen::Lost("a cube map, or two files".into()),
                _ => TextureSeen::Lost("not in the texture caches".into()),
            };
        }
        Ok(())
    }
}

#[cfg(test)]
mod material_tests {
    use super::*;

    #[test]
    fn only_authored_source_over_emission_is_sampled() {
        let mut drawn = NifMaterial { base: StandardMaterial::default(), extension: default() };
        drawn.base.alpha_mode = AlphaMode::Blend;
        drawn.base.unlit = true;
        assert!(translucent_material(&drawn).is_none(), "unlit by itself is not authored emission");
        drawn.base.emissive = LinearRgba::rgb(0.25, 2.0, 0.75);
        assert!(material(&drawn).is_none(), "translucent light stays out of shadow geometry");
        assert_eq!(translucent_material(&drawn).unwrap().emission, [0.25, 2.0, 0.75]);
        drawn.extension.decal = true;
        assert!(translucent_material(&drawn).is_none());
        drawn.extension.decal = false;
        for mode in [AlphaMode::Add, AlphaMode::Multiply, AlphaMode::Mask(0.5)] {
            drawn.base.alpha_mode = mode;
            assert!(translucent_material(&drawn).is_none());
        }
    }

    #[test]
    fn current_linear_emission_and_solid_shapes() {
        let mut drawn = NifMaterial { base: StandardMaterial::default(), extension: default() };
        assert!(!material(&drawn).unwrap().emits());
        drawn.base.unlit = true;
        assert!(material(&drawn).unwrap().emits());
        drawn.base.unlit = false;
        drawn.base.emissive = LinearRgba::rgb(0.25, 2.0, 0.75);
        assert_eq!(material(&drawn).unwrap().emission, [0.25, 2.0, 0.75]);
        for mode in [AlphaMode::Add, AlphaMode::Blend, AlphaMode::Multiply] {
            drawn.base.alpha_mode = mode;
            assert!(material(&drawn).is_none());
        }
        drawn.base.alpha_mode = AlphaMode::Mask(0.5);
        assert!(material(&drawn).unwrap().emits());
        drawn.extension.refract = true;
        assert!(material(&drawn).is_none());
    }
}
