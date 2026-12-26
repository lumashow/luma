//! The renderer works in scene-linear values, and the tone curve takes
//! scene-linear 0.18 to middle grey. This module fixes what one of those
//! values *is*: a luminance in candela per square metre, seen by a camera
//! exposed for a room lit to [`METER_LUX`]. Every light is then stated in
//! real units and converted here:
//!
//! - **Exposure.** An incident meter reading `E` lux exposes so that a surface
//!   of luminance `K/C · E` lands on middle grey (ISO 2720: reflected-meter
//!   constant `K` = 12.5, flat-disc incident constant `C` = 250). 0 EV is the
//!   reading for [`METER_LUX`], so at 0 EV one candela per square metre is
//!   [`SCENE_PER_NIT`] scene-linear units. A camera that meters (an eye, too)
//!   adapts away from it, but only over [`ADAPT_EV`], a range stated in lux,
//!   and indoors only [`ADAPTATION`] of the way: a dim room stays dim, a
//!   blinding one stays blinding, and of two rooms the brighter looks it.
//!   Daylight, past [`DAYLIGHT_EV`], it adapts to all the way. A camera stops
//!   where its aperture, shutter and sensitivity do ([`darkest_ev100`]).
//! - **Fixtures.** A cone's `intensity` is a dimmer times its optic's gain
//!   (`luma_scene::luminaire::cone_from_opening`), on a scale where one unit
//!   of relative lumens is [`luma_scene::luminaire::LUMENS_PER_UNIT`] real
//!   lumens. [`BEAM_GAIN`] is the factor that makes a stock moving head's cone
//!   carry exactly that flux at this exposure.
//! - **Anything stated in lumens** (the house lamps) takes its cone intensity
//!   from [`cone_intensity`], so its flux is right on the same scale.
//!
//! A surface lit to `E` lux with albedo `ρ` has luminance `ρE/π`; the
//! renderer shades `ρ/π` times its irradiance, so irradiance in the renderer is
//! also [`SCENE_PER_NIT`] per lux.

/// The illuminance the fixed exposure is metered for, lux: a room with the
/// house lights up.
///
/// EN 12464-1:2011, theatres, concert halls and cinemas, seating areas for
/// maintenance and cleaning: 200 lx maintained. That is the "house
/// lights up" level — enough to find a seat and see the room. A performance
/// house dims well below it.
pub const METER_LUX: f32 = 200.0;

/// Reflected-light meter calibration constant, cd·s/m² (ISO 2720).
const METER_K: f32 = 12.5;
/// Incident-light meter calibration constant for a flat receptor, lx·s
/// (ISO 2720).
const METER_C: f32 = 250.0;
/// Scene-linear middle grey, which the tone curves take to their mid-tone.
pub(crate) const MIDDLE_GREY: f32 = 0.18;

/// Scene-linear units per candela per square metre at the fixed exposure.
///
/// The surface a meter puts on middle grey under [`METER_LUX`] has luminance
/// `K/C · METER_LUX` (10 cd/m² here); that luminance is scene-linear
/// [`MIDDLE_GREY`].
pub const SCENE_PER_NIT: f32 = MIDDLE_GREY * METER_C / (METER_K * METER_LUX);

/// The exposure, in stops from 0 EV, that an incident meter reading `lux`
/// gives: positive opens up for a darker room.
#[must_use]
pub fn ev_for_lux(lux: f32) -> f32 {
    (METER_LUX / lux).log2()
}

/// The exposure value at ISO 100 an incident meter gives for
/// [`METER_LUX`], 0 stops here: `N²/t = E·S/C` at `S` = 100.
pub const EV100_AT_METER_LUX: f32 = 6.321_928;

/// The exposure, in stops from 0 EV, that a camera set to `ev100` gives:
/// one more exposure value is one stop less light.
#[must_use]
pub fn stops_for_ev100(ev100: f32) -> f32 {
    EV100_AT_METER_LUX - ev100
}

/// The exposure value at ISO 100 of an exposure `stops` from 0 EV.
#[must_use]
pub fn ev100_for_stops(stops: f32) -> f32 {
    EV100_AT_METER_LUX - stops
}

/// The stops metering may move the exposure through, in incident-meter
/// readings ([`ev_for_lux`]):
///
/// - **−9 EV, 102,400 lx**, the brightest light it adapts to: the noon sun
///   with the sky's light on top of it, about 100,000 lx on the ground.
/// - **+7 EV, about 1.6 lx**, the darkest: a blacked-out house seen by an
///   eye that has had its minute in the dark, looking the way the light is
///   going. Haze sends some thirty times less light back toward its source
///   than on ahead (`haze_phase.rs`), five stops, so a show metered from the
///   house at 12 lx, where a concert video camera wide open is correctly
///   exposed, is a 1.5 lx scene from behind its rig. Below this a dim cue
///   is meant to look dim, not be lifted to grey, and [`ADAPTATION`] keeps
///   a share of every stop in the picture on the way down.
///
/// The 2^n lux values keep the ends whole stops.
pub const ADAPT_EV: std::ops::RangeInclusive<f32> = -9.0..=7.0;

/// The share of a change in the light that metering makes up for, from the
/// room at [`METER_LUX`] to [`DAYLIGHT_EV`]: the rest shows in the picture.
/// All of it, and a house at half looks like a house at full; none, and
/// there is no meter.
pub const ADAPTATION: f32 = 0.75;

/// The exposure past which the eye makes up for all of a change in the
/// light: **−6 EV, 12,800 lx**, a stage lit for broadcast (1,000 to 2,000 lx
/// of key) with the beams of a full show on top of it. Brighter than that is
/// daylight, which the eye is made for: an overcast noon and a sunny one
/// both look like day, the brighter one by no more than a stage at its
/// brightest does.
pub const DAYLIGHT_EV: f32 = -6.0;

/// The slowest shutter a video camera meters with, seconds: half of a frame
/// at 25 a second, open for as long as motion still looks like motion.
const SLOWEST_SHUTTER_S: f32 = 1.0 / 50.0;
/// The sensitivities a camera meters through. Past the higher one its picture
/// is noise, and it leaves the dark dark.
const ISO: std::ops::RangeInclusive<f32> = 100.0..=12_800.0;

/// The exposure value at ISO 100 of the darkest scene a camera at `f_stop`
/// exposes for: its slowest shutter and its highest sensitivity.
#[must_use]
pub fn darkest_ev100(f_stop: f32) -> f32 {
    (f_stop * f_stop / SLOWEST_SHUTTER_S / (ISO.end() / 100.0)).log2()
}

/// How far over its base sensitivity a camera at `f_stop` is for each unit of
/// exposure (`exp2` of the stops from 0 EV). A camera takes the light it can
/// get first, with its slowest shutter, and turns the sensitivity up only for
/// what is missing: under one, a faster shutter does it and the sensor stays
/// at its base.
#[must_use]
pub(crate) fn sensitivity_per_exposure(f_stop: f32) -> f32 {
    f_stop * f_stop / SLOWEST_SHUTTER_S / EV100_AT_METER_LUX.exp2()
}

/// The absolute scale of every cone, surface and haze alike: scene-linear
/// irradiance at one metre on axis per unit of cone `intensity`.
///
/// A cone's `intensity` is a dimmer times its optic's gain, the peak
/// intensity in relative lumens per steradian
/// (`luma_scene::luminaire::cone_from_opening`), so one unit is
/// [`luma_scene::luminaire::LUMENS_PER_UNIT`] candela, and this is that many
/// candela at [`SCENE_PER_NIT`].
pub const BEAM_GAIN: f32 = SCENE_PER_NIT * luma_scene::luminaire::LUMENS_PER_UNIT;

/// The `intensity` a cone with this profile needs to emit `lumens` real
/// lumens of white, with [`BEAM_GAIN`] applied after.
#[must_use]
pub fn cone_intensity(lumens: f32, cos_beam: f32, cos_field: f32) -> f32 {
    lumens
        / luma_scene::luminaire::LUMENS_PER_UNIT
        / luma_scene::luminaire::profile_solid_angle(cos_beam, cos_field)
}

/// Scene-linear radiance per lumen of a laser beam, per metre of beam and
/// unit scattering, as `laser.wgsl` reads it (`laser.rs`'s `GAIN`).
///
/// A haze cone scatters `σ` times its phase (relative to isotropic) per
/// lumen-per-square-metre crossing it, at [`SCENE_PER_NIT`]; a laser beam is
/// the same light in a line. A projector says how many lumens its diodes
/// give (`LaserScan::light`).
pub const LASER_GAIN: f32 = SCENE_PER_NIT;

#[cfg(test)]
mod tests {
    use super::*;
    use luma_scene::luminaire::{angular_profile, cone_from_opening, Luminaire, LUMENS_PER_UNIT};

    fn dense_solid_angle(cos_beam: f32, cos_field: f32) -> f32 {
        const STEPS: usize = 20_000;
        let step = (1.0 - cos_field) / STEPS as f32;
        let sum: f32 = (0..STEPS)
            .map(|i| angular_profile(cos_field + (i as f32 + 0.5) * step, cos_beam, cos_field))
            .sum();
        std::f32::consts::TAU * sum * step
    }

    #[test]
    fn ev100_is_the_meter_reading_for_the_reference_room() {
        let reading = (METER_LUX * 100.0 / METER_C).log2();
        assert!((EV100_AT_METER_LUX - reading).abs() < 1e-5);
        assert!((stops_for_ev100(ev100_for_stops(2.5)) - 2.5).abs() < 1e-5);
        assert!(stops_for_ev100(EV100_AT_METER_LUX + 1.0) < 0.0);
    }

    #[test]
    fn every_opening_emits_its_lumens() {
        for field_angle_deg in [4.0, 8.0, 36.0, 60.0, 120.0, 160.0] {
            let cone = cone_from_opening(Luminaire {
                field_angle_deg,
                lumens: 1.0,
            });
            let flux = BEAM_GAIN * cone.gain * dense_solid_angle(cone.cos_beam, cone.cos_field);
            let expected = SCENE_PER_NIT * LUMENS_PER_UNIT;
            assert!(
                (flux / expected - 1.0).abs() < 0.005,
                "{field_angle_deg}°: {flux} vs {expected}"
            );
        }
    }

    #[test]
    fn a_grey_card_under_the_metered_light_is_middle_grey() {
        // An incident meter is calibrated so a card of reflectance π·K/C
        // (about 16%) under the light it reads comes out middle grey.
        let card = std::f32::consts::PI * METER_K / METER_C;
        let luminance = card * METER_LUX / std::f32::consts::PI;
        assert!((luminance * SCENE_PER_NIT - MIDDLE_GREY).abs() < 1e-6);
    }

    #[test]
    fn adaptation_spans_a_dark_house_to_the_noon_sun() {
        const NOON_LUX: f32 = 102_400.0;
        const BROADCAST_LUX: f32 = 12_800.0;
        const DARKEST_LUX: f32 = 1.5625;
        assert_eq!(*ADAPT_EV.start(), ev_for_lux(NOON_LUX));
        assert_eq!(DAYLIGHT_EV, ev_for_lux(BROADCAST_LUX));
        assert_eq!(*ADAPT_EV.end(), ev_for_lux(DARKEST_LUX));
        assert!(ADAPT_EV.contains(&ev_for_lux(METER_LUX)));
        assert!(ADAPT_EV.contains(&DAYLIGHT_EV));
    }

    #[test]
    fn a_wider_aperture_sees_further_into_the_dark_with_less_gain() {
        // A stop of aperture is a stop of light.
        let stop = std::f32::consts::SQRT_2;
        assert!((darkest_ev100(2.0 * stop) - darkest_ev100(2.0) - 1.0).abs() < 1e-4);
        let gain = |f_stop| sensitivity_per_exposure(f_stop) * stops_for_ev100(3.0).exp2();
        assert!((gain(2.0 * stop) / gain(2.0) - 2.0).abs() < 1e-4);
        // At the darkest it exposes for, it is at its highest sensitivity.
        let most = sensitivity_per_exposure(1.8) * stops_for_ev100(darkest_ev100(1.8)).exp2();
        assert!((most * ISO.start() - ISO.end()).abs() < 1.0, "{most}");
    }

    #[test]
    fn the_same_lumens_through_a_wider_cone_is_less_intense() {
        let narrow = cone_intensity(1000.0, 10f32.to_radians().cos(), 20f32.to_radians().cos());
        let wide = cone_intensity(1000.0, 30f32.to_radians().cos(), 45f32.to_radians().cos());
        assert!(wide < narrow);
    }
}
