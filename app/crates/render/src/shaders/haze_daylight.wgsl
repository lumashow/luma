// The light outdoor haze scatters: `outdoor_ambient_mean`, and this.
//
// The diffuse probe stores E/pi. Averaging its six lobes approximates the
// sky's mean radiance, including ground bounce. That is frame-constant, so
// `environment_ambient.wgsl` takes the six samples once per frame. The sun is
// absent from the probe and enters separately through the haze's phase
// (`haze_phase.wgsl`), divided by 4pi to be a normalised density. The scene
// pass and the composite scale it by how much of the haze the sun really
// reaches (`sun_shafts.wgsl`).
fn outdoor_haze_sun(direction: vec3<f32>, sun_dir: vec3<f32>, sunlight: vec4<f32>) -> vec3<f32> {
    return sunlight.rgb * haze_phase(dot(direction, sun_dir)) / 12.566370614359;
}
