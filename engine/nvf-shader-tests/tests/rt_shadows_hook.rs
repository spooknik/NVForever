//! The RT lamp shadows (nvforever rt_shadows, slice S1b): `pbr_functions` with the display-value
//! patch, the ambient occlusion's hook, the RT shadows' hook and the gate, composed through Bevy's
//! shader cache and validated by Naga; and the visibility pass's shader, as the game makes it on the
//! device. No render device is created.
//!
//! With `NVF_RT_SHADOWS` the NIF main pass reads the view's slots, visibility and distances (group
//! 0, bindings 59-61); without it, its composed items are those of a `pbr_functions` without the hook
//! (the hook is made only in a run with the aid's hard arm; even then, without the def, nothing).

mod support;
use support::{Compiled, Compiler};

const NIF: &str = "nvf_assets/nif_material.wesl";

fn fragment_reads(compiled: &Compiled, (group, binding): (u32, u32)) -> bool {
    let Some((handle, _)) = compiled
        .module
        .global_variables
        .iter()
        .find(|(_, g)| g.binding.as_ref().is_some_and(|b| b.group == group && b.binding == binding))
    else {
        return false;
    };
    compiled
        .module
        .entry_points
        .iter()
        .enumerate()
        .filter(|(_, e)| e.stage == naga::ShaderStage::Fragment)
        .any(|(i, _)| !compiled.info.get_entry_point(i)[handle].is_empty())
}

/// The composed WGSL's top-level items, sorted (two caches compose the same source in different
/// orders: rt_spike.rs `items`).
fn items(wgsl: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut item, mut depth) = (String::new(), 0i32);
    for line in wgsl.lines() {
        if line.trim().is_empty() && depth == 0 {
            continue;
        }
        item.push_str(line);
        item.push('\n');
        depth += line.matches('{').count() as i32 - line.matches('}').count() as i32;
        let t = line.trim_end();
        if depth == 0 && (t.ends_with(';') || t.ends_with('}')) {
            out.push(std::mem::take(&mut item));
        }
    }
    out.sort();
    out
}

#[test]
fn the_nif_main_pass_with_the_def_reads_the_slots_visibility_and_distances() {
    let mut compiler = Compiler::with_rt_shadows_hook();
    for extra in [
        &["NVF_RT_SHADOWS"][..],
        &["NVF_RT_SHADOWS", "MAY_DISCARD"][..],
        &["NVF_RT_SHADOWS", "NVF_AMBIENT_OCCLUSION"][..],
        &["NVF_RT_SHADOWS", "NVF_AMBIENT_OCCLUSION", "ENVIRONMENT_MAP", "NVF_PBR_REFLECT"][..],
    ] {
        let compiled = compiler.compile(NIF, extra);
        for binding in [59, 60, 61] {
            assert!(fragment_reads(&compiled, (0, binding)), "{extra:?}: binding {binding}");
        }
        assert!(!compiled.wgsl.contains("ray_query"), "{extra:?}: the main pass traces nothing itself");
    }
}

#[test]
fn contact_reads_the_room_only_in_the_opt_in_bounce_variant() {
    let mut compiler = Compiler::with_rt_shadows_hook();
    let faithful = compiler.compile(NIF, &["NVF_RT_SHADOWS", "NVF_RTGI_VOLUME"]);
    assert!(!fragment_reads(&faithful, (0, 58)));
    let contact = compiler.compile(NIF, &["NVF_RT_SHADOWS", "NVF_RTGI_VOLUME", "NVF_RT_BOUNCE_CONTACT"]);
    assert!(fragment_reads(&contact, (0, 58)));
    assert!(contact.wgsl.contains("rayQueryInitialize"));
    let half = compiler.compile(NIF, &["NVF_RT_SHADOWS", "NVF_RTGI_VOLUME", "NVF_RT_BOUNCE_CONTACT", "NVF_RT_HALF_CONTACT"]);
    assert!(!fragment_reads(&half, (0, 58)), "the half-resolution contact path has no forward rays");
    assert!(fragment_reads(&half, (0, 61)), "depth/contact share binding 61");
    assert!(!half.wgsl.contains("rayQueryInitialize"));
}

#[test]
fn half_contact_requires_support_in_the_actual_bilinear_footprint() {
    // Evaluate the shader's tap expressions as constants to exercise this edge without a GPU.
    let shader = include_str!("../../nvforever/src/rt_shadows.wesl");
    let expression = |name: &str| {
        let prefix = format!("@if(NVF_RT_HALF_CONTACT) let {name} = ");
        shader.lines().find_map(|l| l.trim().strip_prefix(prefix.as_str())?.strip_suffix(';')).unwrap()
    };
    let bilinear = expression("bilinear");
    let supports = expression("supports_contact");
    for (fraction, tap, depth, blocked, expected) in [
        // At a texel centre the current tap has no valid normal. Its valid, fully
        // blocked neighbour carries no weight. Both must leave the fragment lit.
        (0.0, 0, 10.0, -1.0, false),
        (0.0, 1, 10.0, 1.0, false),
        (0.0000001, 1, 10.0, 1.0, false),
        // Inside the footprint a matching surface contributes, a depth edge cannot.
        (0.5, 1, 10.0, 1.0, true),
        (0.5, 1, 20.0, 1.0, false),
    ] {
        let wgsl = format!("const i = {tap}; const j = 0; const part = vec2<f32>({fraction:?}, 0.0);
            const dist = 10.0f; const d = {depth:?}f; const depth_contact = vec2<f32>(d, {blocked:?});
            const bilinear = {bilinear}; const_assert (({supports}) == {expected});");
        naga::front::wgsl::parse_str(&wgsl).unwrap_or_else(|e| panic!("{}", e.emit_to_string(&wgsl)));
    }
}

#[test]
fn without_the_def_the_hooked_text_composes_to_the_text_without_the_hook() {
    for (shader, extra) in [
        (NIF, &[][..]),
        (NIF, &["MAY_DISCARD"][..]),
        (NIF, &["NVF_AMBIENT_OCCLUSION"][..]),
        (NIF, &["FIRST_PERSON_DEPTH", "SHADE_LIGHT"][..]),
        ("bevy_pbr/render/pbr.wesl", &[][..]),
        ("bevy_pbr/render/pbr.wesl", &["NVF_AMBIENT_OCCLUSION"][..]),
    ] {
        let hooked = Compiler::with_rt_shadows_hook().compile(shader, extra).wgsl.clone();
        let plain = Compiler::with_reflection_gate().compile(shader, extra).wgsl.clone();
        assert_eq!(hooked.len(), plain.len(), "{shader} {extra:?}: the length");
        assert!(items(&hooked) == items(&plain), "{shader} {extra:?}: the composed items differ without the def");
    }
}

#[test]
fn the_visibility_pass_validates_with_ray_queries_for_either_depth() {
    // The file as it stands: its lamp block for slot 0 alone. The game writes the block once per slot
    // (nvforever rt_shadows/pass.rs `shader_text`); that text is validated in rt_shadows/tests.rs.
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("nvforever/src/rt_shadows/pass.wgsl");
    let source = std::fs::read_to_string(path).expect("the pass");
    for depth in ["texture_depth_2d", "texture_depth_multisampled_2d"] {
        let wgsl = source.replace("DEPTH_TEXTURE", depth);
        let module = naga::front::wgsl::parse_str(&wgsl).unwrap_or_else(|e| panic!("{depth}: {}", e.emit_to_string(&wgsl)));
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::default() | naga::valid::Capabilities::RAY_QUERY)
            .validate(&module)
            .unwrap_or_else(|e| panic!("{depth}: {}", e.emit_to_string(&wgsl)));
        assert!(module.entry_points.iter().any(|e| e.name == "visibility_pass" && e.stage == naga::ShaderStage::Compute));
    }
}

#[test]
fn the_effects_door_check_validates_with_ray_queries() {
    // nvforever rt_shadows/effects.rs makes it on the device itself (slice S2, a test aid's).
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("nvforever/src/rt_shadows/check.wgsl");
    let wgsl = std::fs::read_to_string(path).expect("the door check");
    let module = naga::front::wgsl::parse_str(&wgsl).unwrap_or_else(|e| panic!("{}", e.emit_to_string(&wgsl)));
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::default() | naga::valid::Capabilities::RAY_QUERY)
        .validate(&module)
        .unwrap_or_else(|e| panic!("{}", e.emit_to_string(&wgsl)));
    assert!(module.entry_points.iter().any(|e| e.name == "check" && e.stage == naga::ShaderStage::Compute));
}
