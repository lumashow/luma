//! These are **venue truth** — records on the venue row, synced with it — not
//! render dials. The renderer turns them into light (`luma_render::house`,
//! `luma_render::atmosphere`), and the backend stores, syncs and edits them,
//! which is why they live below the renderer.

use serde::{Deserialize, Deserializer, Serialize};

/// The model is Hillaire (EGSR 2020) and lives in `luma_render::atmosphere`. Two
/// angles are the whole authored surface, because everything else about a sky
/// follows from them: the colour of the horizon, the colour of the sun, the
/// brightness of the day and the direction of every cast shadow are one
/// calculation, not four dials that can be set to disagree.
///
/// # Angles
///
/// Both are in the renderer's Z-up world. Elevation is degrees above the
/// horizon. Azimuth is degrees counter-clockwise from world +X, the same
/// convention the view fits in `crate::camera` use — so `+90` is toward
/// the crowd (+Y) and `270` is straight upstage (-Y).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkyParams {
    /// Degrees above the horizon. Negative is civil twilight, which the model
    /// renders rather than clamping away.
    pub sun_elevation_deg: f32,
    /// Degrees counter-clockwise from world +X.
    pub sun_azimuth_deg: f32,
    /// Albedo of the ground the sky bounces sunlight off, linear RGB, 0 to
    /// 1: the floor's mean colour. It is what fills the sky below the
    /// horizon, where a venue's floor dissolves into the background, and
    /// what the ambient light bounces up off the ground. A single number,
    /// as older descriptors hold, is read as grey.
    #[serde(deserialize_with = "albedo_rgb")]
    pub ground_albedo: [f32; 3],
    /// The cloud layer over the venue. Omitted when clear, so a descriptor
    /// written before clouds existed serializes unchanged.
    #[serde(default, skip_serializing_if = "CloudCover::is_clear")]
    pub clouds: CloudCover,
}

pub fn albedo_rgb<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[f32; 3], D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Albedo {
        Grey(f32),
        Rgb([f32; 3]),
    }
    Ok(match Albedo::deserialize(deserializer)? {
        Albedo::Grey(value) => [value; 3],
        Albedo::Rgb(rgb) => rgb,
    })
}

impl SkyParams {
    /// Degrees off dead upstage the default sun stands.
    ///
    /// A sun on the centre line puts the disc behind the middle of the rig and
    /// the picture reads as a diagram. Twenty degrees is enough that the rake
    /// of the light is visible without losing the backlight.
    const DEFAULT_OFFSET_DEG: f32 = 20.0;

    /// Four degrees is the elevation where the ozone term is doing its most
    /// visible work — warm along the horizon, blue overhead — and where a rig
    /// backlit by the sun silhouettes. Upstage is world -Y, i.e. azimuth 270,
    /// offset so the disc is not dead centre.
    pub const DUSK: Self = Self {
        sun_elevation_deg: 4.0,
        sun_azimuth_deg: 270.0 - Self::DEFAULT_OFFSET_DEG,
        ground_albedo: [0.1; 3],
        clouds: CloudCover::Clear,
    };

    /// **This is the environment seam.** A [`VenueEnvironment`]'s sky carries
    /// the sun's two angles, and this is the function that turns them into
    /// what is drawn: `luma_render::house::fill` returns it, and the atmosphere
    /// supplies the background, the ambient and the sun. The renderer prefers
    /// the sky's sun over an authored one whenever `luma_render::scene_desc::RenderSettings::sky` is
    /// set.
    #[must_use]
    pub fn outdoor(elevation_deg: f32, azimuth_deg: f32) -> Self {
        Self {
            sun_elevation_deg: if elevation_deg.is_finite() {
                elevation_deg.clamp(-90.0, 90.0)
            } else {
                Self::DUSK.sun_elevation_deg
            },
            sun_azimuth_deg: wrap_azimuth(azimuth_deg),
            ..Self::DUSK
        }
    }
}

/// A value already in range is kept as it is, so 360 stays 360 and a slider
/// held at its top does not jump to its bottom. Any other finite value wraps
/// round the circle; a non-finite one reads as [`SkyParams::DUSK`]'s.
#[must_use]
pub fn wrap_azimuth(deg: f32) -> f32 {
    if !deg.is_finite() {
        SkyParams::DUSK.sun_azimuth_deg
    } else if (0.0..=360.0).contains(&deg) {
        deg
    } else {
        deg.rem_euclid(360.0)
    }
}

/// A preset rather than dials, for the same reason [`SkyParams`] is two
/// angles: coverage, thickness, altitude and darkness are one weather, and
/// dials for each could be set to a sky nobody has seen. `luma_render::atmosphere`
/// turns each into a layer, and the same layer dims the sun, greys the
/// ambient and fills the background, so the three cannot disagree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CloudCover {
    /// No clouds: the sky this app has always drawn.
    #[default]
    Clear,
    /// Small separate cumulus with blue sky between them.
    FairWeather,
    /// High, thin cirrus streaks: the sun shines through them.
    Wispy,
    /// Large cumulus over about half the sky; they can cover the sun.
    Scattered,
    /// One unbroken grey layer. The light is soft and has almost no shadow.
    Overcast,
    /// A thick, dark, low layer under a dim sky.
    Storm,
}

impl CloudCover {
    /// Every preset, clearest first: the order the editor offers them in.
    pub const ALL: [Self; 6] = [
        Self::Clear,
        Self::FairWeather,
        Self::Wispy,
        Self::Scattered,
        Self::Overcast,
        Self::Storm,
    ];

    #[must_use]
    pub fn is_clear(&self) -> bool {
        *self == Self::Clear
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Clear => "Clear",
            Self::FairWeather => "Fair weather",
            Self::Wispy => "Wispy",
            Self::Scattered => "Scattered",
            Self::Overcast => "Overcast",
            Self::Storm => "Storm",
        }
    }
}

/// Venue truth, like [`CloudCover`]: it sits on the venue's environment
/// record. Each is a scanned or procedural CC0 material set
/// (`resources/meshes/floors`), drawn by `luma_render::floor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Floor {
    /// A lawn.
    Grass,
    /// Trodden earth with straw, patched with mud.
    Dirt,
    /// Fine, even sand.
    FineSand,
    /// A beach: pale dry sand with fine wind ripples.
    Beach,
    /// Coarse orange sand with grit.
    GravellySand,
    /// A car park or road.
    Asphalt,
    /// Worn concrete, indoors or out.
    Concrete,
    /// Fine grey gravel.
    Gravel,
    /// Dark, worn stage planks.
    StageDeck,
    /// Varnished hall floorboards.
    HallFloor,
    /// Matte black dance floor.
    BlackStage,
    /// Plain dark loop-pile carpet.
    Carpet,
}

impl Floor {
    /// Ground.
    pub const OUTDOOR: [Self; 8] = [
        Self::Grass,
        Self::Dirt,
        Self::FineSand,
        Self::Beach,
        Self::GravellySand,
        Self::Asphalt,
        Self::Concrete,
        Self::Gravel,
    ];

    /// What a building is floored with; concrete is both.
    pub const INDOOR: [Self; 5] = [
        Self::Concrete,
        Self::StageDeck,
        Self::HallFloor,
        Self::BlackStage,
        Self::Carpet,
    ];

    /// Every floor, those that suit a venue under a sky first or last.
    pub fn all(sky: bool) -> impl Iterator<Item = Self> {
        let (first, last) = if sky {
            (&Self::OUTDOOR[..], &Self::INDOOR[..])
        } else {
            (&Self::INDOOR[..], &Self::OUTDOOR[..])
        };
        let rest = last.iter().filter(move |floor| !first.contains(floor));
        first.iter().chain(rest).copied()
    }

    /// What a venue stands on until someone chooses, under a sky or none: the
    /// nearest to the floor it had before floors existed. Under none that was
    /// black paint, and under a sky a plain grey ground.
    #[must_use]
    pub fn default_under(sky: bool) -> Self {
        if sky {
            Self::Concrete
        } else {
            Self::BlackStage
        }
    }

    fn is_indoor_default(&self) -> bool {
        *self == Self::default_under(false)
    }

    fn is_outdoor_default(&self) -> bool {
        *self == Self::default_under(true)
    }

    fn indoor_default() -> Self {
        Self::default_under(false)
    }

    fn outdoor_default() -> Self {
        Self::default_under(true)
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Grass => "Grass",
            Self::Dirt => "Dirt",
            Self::FineSand => "Fine sand",
            Self::Beach => "Beach",
            Self::GravellySand => "Gravelly sand",
            Self::Asphalt => "Asphalt",
            Self::Concrete => "Concrete",
            Self::Gravel => "Gravel",
            Self::StageDeck => "Stage deck",
            Self::HallFloor => "Hall floor",
            Self::BlackStage => "Black stage floor",
            Self::Carpet => "Carpet",
        }
    }

    /// The material set's directory under `resources/meshes/floors`, and its
    /// key in that directory's `floors.json`.
    #[must_use]
    pub fn set(self) -> &'static str {
        match self {
            Self::Grass => "grass",
            Self::Dirt => "dirt",
            Self::FineSand => "fine_sand",
            Self::Beach => "beach",
            Self::GravellySand => "gravelly_sand",
            Self::Asphalt => "asphalt",
            Self::Concrete => "concrete",
            Self::Gravel => "gravel",
            Self::StageDeck => "stage_deck",
            Self::HallFloor => "hall_floor",
            Self::BlackStage => "black_stage",
            Self::Carpet => "carpet",
        }
    }
}

/// This is **venue truth**, not a render dial: it sits on the venue record
/// beside its name, and every picture of that room — the editor viewport, an
/// agent's offscreen frame — is taken under it. `luma_render::house` is the one
/// place it turns into light.
///
/// A venue is a sky and what stands under it. Neither says whether a place is
/// indoors: that is for its roof and walls to say, which keep the sky out. A
/// venue may have no sky at all, a black nothing with a floor in it, which is
/// what every venue without a building was called "indoor" for.
///
/// The dials are read through [`Self::house_level`],
/// [`Self::sun_elevation_deg`] and [`Self::sun_azimuth_deg`], which clamp or
/// wrap: a value that arrived from a database column or an agent cannot put
/// the renderer in a state it has no answer for.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(from = "Record", into = "Record")]
pub struct VenueEnvironment {
    sky: Option<Sky>,
    house: Option<f32>,
    floor: Floor,
}

/// The sun and the weather over a venue.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sky {
    /// The time of day: -90 (midnight) to 90 (overhead).
    pub sun_elevation_deg: f32,
    /// Degrees counter-clockwise from world +X, as
    /// [`SkyParams::sun_azimuth_deg`].
    pub sun_azimuth_deg: f32,
    pub clouds: CloudCover,
}

/// How the record is written: as the two kinds of venue there used to be. A
/// copy of the app from before a venue could have a sky and house lights both
/// still reads every record, and shows one with both as open air.
#[derive(Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
enum Record {
    /// A venue with no sky.
    Indoor {
        #[serde(rename = "houseLevel")]
        house_level: f32,
        /// A record written before floors existed, or one on the default,
        /// has no key.
        #[serde(
            default = "Floor::indoor_default",
            skip_serializing_if = "Floor::is_indoor_default"
        )]
        floor: Floor,
    },
    /// A venue under a sky.
    Outdoor {
        #[serde(rename = "sunElevationDeg")]
        sun_elevation_deg: f32,
        /// A record written before this dial existed reads as
        /// [`SkyParams::DUSK`]'s.
        #[serde(rename = "sunAzimuthDeg", default = "dusk_azimuth")]
        sun_azimuth_deg: f32,
        /// No key when clear: the sky every record had before clouds.
        #[serde(default, skip_serializing_if = "CloudCover::is_clear")]
        clouds: CloudCover,
        /// No key without house lights.
        #[serde(
            rename = "houseLevel",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        house_level: Option<f32>,
        #[serde(
            default = "Floor::outdoor_default",
            skip_serializing_if = "Floor::is_outdoor_default"
        )]
        floor: Floor,
    },
}

impl From<Record> for VenueEnvironment {
    fn from(record: Record) -> Self {
        match record {
            Record::Indoor { house_level, floor } => Self {
                sky: None,
                house: Some(house_level),
                floor,
            },
            Record::Outdoor {
                sun_elevation_deg,
                sun_azimuth_deg,
                clouds,
                house_level,
                floor,
            } => Self {
                sky: Some(Sky {
                    sun_elevation_deg,
                    sun_azimuth_deg,
                    clouds,
                }),
                house: house_level,
                floor,
            },
        }
    }
}

impl From<VenueEnvironment> for Record {
    fn from(environment: VenueEnvironment) -> Self {
        let floor = environment.floor;
        match environment.sky {
            None => Self::Indoor {
                house_level: environment.house_level(),
                floor,
            },
            Some(sky) => Self::Outdoor {
                sun_elevation_deg: sky.sun_elevation_deg,
                sun_azimuth_deg: sky.sun_azimuth_deg,
                clouds: sky.clouds,
                house_level: environment.house,
                floor,
            },
        }
    }
}

/// Where a room's light dial starts while the room is being rigged, as a
/// fraction of its travel.
pub const WORK_LIGHT: f32 = 0.75;

impl Default for VenueEnvironment {
    /// No sky, house at full: the picture this app has always drawn.
    fn default() -> Self {
        Self::indoor(1.0)
    }
}

impl VenueEnvironment {
    /// No sky, and the house lights at `level`, clamped to 0..=1.
    #[must_use]
    pub fn indoor(level: f32) -> Self {
        Self {
            sky: None,
            house: Some(level.clamp(0.0, 1.0)),
            floor: Floor::default_under(false),
        }
    }

    /// Open air with the sun `deg` above the horizon, clamped to -90..=90,
    /// at [`SkyParams::DUSK`]'s azimuth.
    #[must_use]
    pub fn outdoor(deg: f32) -> Self {
        Self {
            sky: Some(Sky {
                sun_elevation_deg: deg.clamp(-90.0, 90.0),
                sun_azimuth_deg: SkyParams::DUSK.sun_azimuth_deg,
                clouds: CloudCover::Clear,
            }),
            house: None,
            floor: Floor::default_under(true),
        }
    }

    /// The same venue with its light dial at `fraction` of its travel: its
    /// house lights that bright, or without any the sun that far up its climb
    /// from midnight to noon.
    #[must_use]
    pub fn lit_at(self, fraction: f32) -> Self {
        let fraction = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            WORK_LIGHT
        };
        if self.has_house() {
            self.with_house(Some(fraction))
        } else {
            self.with_sun(fraction * 180.0 - 90.0)
        }
    }

    /// The same venue with its house lights at `level`, or with none. One
    /// under no sky keeps some: nothing else would light it.
    #[must_use]
    pub fn with_house(self, level: Option<f32>) -> Self {
        let house = level.map(|level| level.clamp(0.0, 1.0));
        Self {
            house: house.or(self.sky.is_none().then_some(0.0)),
            ..self
        }
    }

    /// The same venue under a sky with the sun at `elevation_deg`, whatever
    /// else its sky was, or clear if it had none.
    #[must_use]
    pub fn with_sun(self, elevation_deg: f32) -> Self {
        let Self { sky, .. } = Self::outdoor(elevation_deg);
        Self {
            sky: sky.map(|new| Sky {
                sun_elevation_deg: new.sun_elevation_deg,
                ..self.sky.unwrap_or(new)
            }),
            ..self
        }
    }

    /// The same venue with nothing over it.
    #[must_use]
    pub fn without_sky(self) -> Self {
        Self { sky: None, ..self }.with_house(self.house)
    }

    /// The same venue with the sun at azimuth `deg`, wrapped into 0..=360.
    #[must_use]
    pub fn with_sun_azimuth(self, deg: f32) -> Self {
        Self {
            sky: self.sky.map(|sky| Sky {
                sun_azimuth_deg: wrap_azimuth(deg),
                ..sky
            }),
            ..self
        }
    }

    #[must_use]
    pub fn with_clouds(self, clouds: CloudCover) -> Self {
        Self {
            sky: self.sky.map(|sky| Sky { clouds, ..sky }),
            ..self
        }
    }

    #[must_use]
    pub fn with_floor(self, floor: Floor) -> Self {
        Self { floor, ..self }
    }

    #[must_use]
    pub fn floor(self) -> Floor {
        self.floor
    }

    #[must_use]
    pub fn has_sky(self) -> bool {
        self.sky.is_some()
    }

    /// Whether it is a house, with lights and walls of its own, however dim
    /// they are now. Under no sky every venue is.
    #[must_use]
    pub fn has_house(self) -> bool {
        self.house.is_some() || self.sky.is_none()
    }

    #[must_use]
    pub fn clouds(self) -> CloudCover {
        self.sky.map_or(CloudCover::Clear, |sky| sky.clouds)
    }

    /// How far up the house lights are, or zero without any. Always in 0..=1.
    #[must_use]
    pub fn house_level(self) -> f32 {
        self.house
            .filter(|level| level.is_finite())
            .map_or(0.0, |level| level.clamp(0.0, 1.0))
    }

    /// The sun's elevation, or zero without a sky. Always in -90..=90.
    #[must_use]
    pub fn sun_elevation_deg(self) -> f32 {
        self.sky
            .map(|sky| sky.sun_elevation_deg)
            .filter(|deg| deg.is_finite())
            .map_or(0.0, |deg| deg.clamp(-90.0, 90.0))
    }

    /// The sun's azimuth, always in 0..=360, and without a sky
    /// [`SkyParams::DUSK`]'s.
    #[must_use]
    pub fn sun_azimuth_deg(self) -> f32 {
        self.sky.map_or(SkyParams::DUSK.sun_azimuth_deg, |sky| {
            wrap_azimuth(sky.sun_azimuth_deg)
        })
    }

    /// The record spelling and the wire spelling are the same string on
    /// purpose: the editor and the database column are looking at one value, and a
    /// second encoding would be a second place for them to disagree.
    #[must_use]
    pub fn to_record(self) -> String {
        serde_json::to_string(&self).unwrap_or_else(|_| String::from("{}"))
    }
}

fn dusk_azimuth() -> f32 {
    SkyParams::DUSK.sun_azimuth_deg
}

/// **Total.** A column that is empty, truncated, written by an older build or
/// simply wrong reads as the default — indoor, house at full — because there
/// is no useful thing for a venue to do with "this room has no lighting model"
/// and a failed read here would take the whole venue down with it.
impl From<String> for VenueEnvironment {
    fn from(record: String) -> Self {
        serde_json::from_str(&record).unwrap_or_default()
    }
}

impl From<VenueEnvironment> for String {
    fn from(environment: VenueEnvironment) -> Self {
        environment.to_record()
    }
}

/// **Venue truth**, the same tier as [`VenueEnvironment`]: it sits on the venue
/// record, it syncs with the venue, and every picture of that room — the editor
/// viewport, an agent's offscreen frame — is taken through it. A room either
/// has atmosphere in it or it does not, and that is a property of the room, not
/// of whoever is looking at it.
///
/// Deliberately **without `steps` and `resolution`**. Those two live on
/// `luma_render::scene_desc::HazeSettings` and they are the march's cost, not the room's look: how
/// many samples a beam is integrated at, and at what fraction of the output
/// resolution. They belong to the machine drawing the frame — a laptop on
/// battery and a workstation should not have to disagree about what the venue
/// *is* in order to disagree about how expensive it may be — so they stay
/// local and unsynced. Resist adding them here.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VenueHaze {
    pub enabled: bool,
    /// Mean density, independent of hazer fixtures. 0..=0.5.
    pub density: f32,
    pub appearance: HazeAppearance,
}

impl Default for VenueHaze {
    /// The haze this app has always drawn: on, at 0.24, with the default
    /// appearance. A venue nobody has touched looks exactly as it did before
    /// haze became a venue property.
    fn default() -> Self {
        Self {
            enabled: true,
            density: 0.24,
            appearance: HazeAppearance::DEFAULT,
        }
    }
}

impl VenueHaze {
    /// Largest mean density a room may hold. Past this the march is fog rather
    /// than haze and a beam stops reading as a beam.
    pub const MAX_DENSITY: f32 = 0.5;

    /// Applied on the way out of [`From<String>`], so a row written by an older
    /// build, an agent or a hand-edited database cannot put the renderer in a
    /// state it has no answer for.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let default = Self::default();
        Self {
            enabled: self.enabled,
            density: if self.density.is_finite() {
                self.density.clamp(0.0, Self::MAX_DENSITY)
            } else {
                default.density
            },
            appearance: self.appearance.sanitized(),
        }
    }

    /// The record spelling and the wire spelling are the same string, for the
    /// same reason as [`VenueEnvironment::to_record`]: the column, the agent
    /// verb and the editor's controls are all looking at one value, and a
    /// second encoding would be a second place for them to disagree.
    #[must_use]
    pub fn to_record(self) -> String {
        serde_json::to_string(&self).unwrap_or_else(|_| String::from("{}"))
    }
}

/// **Total**, and sanitized. A column that is empty, truncated, written by an
/// older build or simply wrong reads as the default, because there is no useful
/// thing for a venue to do with "this room has no atmosphere model" and a
/// failed read here would take the whole venue down with it.
impl From<String> for VenueHaze {
    fn from(record: String) -> Self {
        serde_json::from_str::<Self>(&record)
            .unwrap_or_default()
            .sanitized()
    }
}

impl From<VenueHaze> for String {
    fn from(haze: VenueHaze) -> Self {
        haze.to_record()
    }
}

/// Indoors the haze is a simulated fluid (`luma-render`'s `haze_sim`): the
/// rig's heat and the hazers make its shapes, and of these only turbulence
/// applies (the clouds' size only shapes the haze a seek starts from).
/// Outdoors it is a procedural field, and every one applies.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HazeAppearance {
    /// Outdoors, density contrast: zero is uniform, one has pronounced
    /// clouds.
    pub cloudiness: f32,
    /// The largest eddy, metres: the clouds' size.
    pub cloud_size: f32,
    /// How hard the air is stirred: zero is still, one a fan on the haze.
    /// Eddies of every size move and turn over in proportion. Indoors it
    /// scales the simulated drafts and swirl.
    pub turbulence: f32,
    /// Outdoors, horizontal drift in metres per second.
    pub wind_speed: f32,
    /// World XY direction, degrees from +X toward +Y.
    pub wind_direction: f32,
    /// Indoors, how hard the placed hazers pump, as a share of a touring
    /// hazer's output: zero is off, one is 18 m³ a second at full burst.
    #[serde(skip_serializing_if = "is_one")]
    pub hazer_output: f32,
    /// Indoors, how strongly the rig's heat lifts the air, as a share of
    /// what its lamps' wattage gives: zero is cold lights.
    #[serde(skip_serializing_if = "is_one")]
    pub heat_lift: f32,
    /// Indoors, seconds a cloud of haze takes to settle out into the
    /// room's even level.
    #[serde(skip_serializing_if = "is_default_life")]
    pub haze_life: f32,
}

// A record written before a dial existed, or with it untouched, serializes
// as it was.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_one(v: &f32) -> bool {
    *v == 1.0
}
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_life(v: &f32) -> bool {
    *v == HazeAppearance::DEFAULT.haze_life
}

impl Default for HazeAppearance {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl HazeAppearance {
    pub const DEFAULT: Self = Self {
        cloudiness: 0.35,
        cloud_size: 4.0,
        turbulence: 0.3,
        wind_speed: 0.15,
        wind_direction: 30.0,
        hazer_output: 1.0,
        heat_lift: 1.0,
        haze_life: 150.0,
    };
    pub fn sanitized(self) -> Self {
        let default = Self::default();
        let bounded = |v: f32, fallback: f32, min: f32, max: f32| {
            if v.is_finite() {
                v.clamp(min, max)
            } else {
                fallback
            }
        };
        Self {
            cloudiness: bounded(self.cloudiness, default.cloudiness, 0.0, 1.0),
            cloud_size: bounded(self.cloud_size, default.cloud_size, 0.5, 20.0),
            turbulence: bounded(self.turbulence, default.turbulence, 0.0, 1.0),
            wind_speed: bounded(self.wind_speed, default.wind_speed, 0.0, 10.0),
            wind_direction: if self.wind_direction.is_finite() {
                self.wind_direction.rem_euclid(360.0)
            } else {
                default.wind_direction
            },
            hazer_output: bounded(self.hazer_output, default.hazer_output, 0.0, 3.0),
            heat_lift: bounded(self.heat_lift, default.heat_lift, 0.0, 3.0),
            haze_life: bounded(self.haze_life, default.haze_life, 20.0, 600.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sun_azimuth_round_trips_through_the_environment_record() {
        let environment = VenueEnvironment::outdoor(12.0).with_sun_azimuth(95.0);
        assert_eq!(VenueEnvironment::from(environment.to_record()), environment);
        assert_eq!(environment.sun_azimuth_deg(), 95.0);
        assert_eq!(environment.sun_elevation_deg(), 12.0);
    }

    #[test]
    fn clouds_round_trip_and_a_clear_sky_writes_no_key() {
        let clear = VenueEnvironment::outdoor(12.0).with_sun_azimuth(95.0);
        assert!(
            !clear.to_record().contains("clouds"),
            "{}",
            clear.to_record()
        );
        for clouds in CloudCover::ALL {
            let environment = clear.with_clouds(clouds);
            assert_eq!(VenueEnvironment::from(environment.to_record()), environment);
            assert_eq!(environment.clouds(), clouds);
        }
        // Changing the sun keeps the weather.
        let storm = clear.with_clouds(CloudCover::Storm);
        assert_eq!(storm.with_sun_azimuth(10.0).clouds(), CloudCover::Storm);
        // Indoors there is no sky to cloud.
        let indoor = VenueEnvironment::indoor(0.5);
        assert_eq!(indoor.with_clouds(CloudCover::Storm), indoor);
        assert_eq!(indoor.clouds(), CloudCover::Clear);
    }

    #[test]
    fn floors_round_trip_and_the_default_writes_no_key() {
        for sky in [true, false] {
            let venue = if sky {
                VenueEnvironment::outdoor(12.0).with_clouds(CloudCover::Storm)
            } else {
                VenueEnvironment::indoor(0.5)
            };
            assert_eq!(venue.floor(), Floor::default_under(sky));
            assert!(
                !venue.to_record().contains("floor"),
                "{}",
                venue.to_record()
            );
            let floors: Vec<Floor> = Floor::all(sky).collect();
            for &floor in &floors {
                let chosen = venue.with_floor(floor);
                assert_eq!(VenueEnvironment::from(chosen.to_record()), chosen);
                assert_eq!(chosen.floor(), floor);
                assert_eq!(floors.iter().filter(|&&other| other == floor).count(), 1);
            }
            assert!(Floor::all(!sky).all(|floor| floors.contains(&floor)));
        }
        // Moving the sun and changing the weather keep the ground.
        let moved = VenueEnvironment::outdoor(12.0)
            .with_floor(Floor::Gravel)
            .with_sun_azimuth(10.0)
            .with_clouds(CloudCover::Storm);
        assert_eq!(moved.floor(), Floor::Gravel);
        // Records from before floors existed read as the default.
        let old = VenueEnvironment::from(String::from(r#"{"mode":"indoor","houseLevel":0.3}"#));
        assert_eq!(old.floor(), Floor::BlackStage);
    }

    /// A venue with a sky and house lights both is a record older copies of
    /// the app read as open air, and one they wrote comes back as it was.
    #[test]
    fn a_house_under_a_sky_is_written_as_open_air_with_one_key_more() {
        let field = VenueEnvironment::outdoor(20.0).with_clouds(CloudCover::Wispy);
        let hall = field.with_house(Some(0.4));
        assert!(!field.has_house() && !field.to_record().contains("houseLevel"));
        assert!(hall.has_house() && hall.has_sky());
        assert_eq!(VenueEnvironment::from(hall.to_record()), hall);
        assert!(hall.to_record().contains(r#""mode":"outdoor""#));
        assert_eq!(hall.with_house(None), field);
        assert_eq!(hall.house_level(), 0.4);
        // Its light dial is its house lights', and its sky stays.
        assert_eq!(hall.lit_at(1.0), field.with_house(Some(1.0)));

        let room = VenueEnvironment::indoor(0.4).with_floor(Floor::Carpet);
        assert_eq!(VenueEnvironment::from(room.to_record()), room);
        assert!(room.with_house(None).has_house(), "nothing else lights it");
        assert_eq!(room.with_sun(20.0).without_sky(), room);
        assert_eq!(hall.without_sky().house_level(), 0.4);
    }

    #[test]
    fn a_record_without_an_azimuth_reads_the_dusk_default() {
        let old = String::from(r#"{"mode":"outdoor","sunElevationDeg":20.0}"#);
        let environment = VenueEnvironment::from(old);
        assert_eq!(environment.sun_elevation_deg(), 20.0);
        assert_eq!(
            environment.sun_azimuth_deg(),
            SkyParams::DUSK.sun_azimuth_deg
        );
    }

    #[test]
    fn sun_azimuth_wraps_into_a_full_turn() {
        let at = |deg| {
            VenueEnvironment::outdoor(10.0)
                .with_sun_azimuth(deg)
                .sun_azimuth_deg()
        };
        assert_eq!(at(0.0), 0.0);
        assert_eq!(at(360.0), 360.0, "the top of the slider stays at the top");
        assert_eq!(at(370.0), 10.0);
        assert_eq!(at(-30.0), 330.0);
        assert_eq!(at(f32::NAN), SkyParams::DUSK.sun_azimuth_deg);
        // Stored past the range by another writer, read back in range.
        let stored = VenueEnvironment::from(String::from(
            r#"{"mode":"outdoor","sunElevationDeg":10.0,"sunAzimuthDeg":725.0}"#,
        ));
        assert_eq!(stored.sun_azimuth_deg(), 5.0);
        // Indoors there is no sun to turn.
        let indoor = VenueEnvironment::indoor(0.5);
        assert_eq!(indoor.with_sun_azimuth(10.0), indoor);
    }

    #[test]
    fn venue_haze_round_trips_through_its_record() {
        let haze = VenueHaze {
            enabled: false,
            density: 0.42,
            appearance: HazeAppearance {
                cloudiness: 0.6,
                cloud_size: 7.5,
                turbulence: 0.2,
                wind_speed: 1.25,
                wind_direction: 210.0,
                hazer_output: 2.0,
                heat_lift: 0.5,
                haze_life: 300.0,
            },
        };
        assert_eq!(VenueHaze::from(haze.to_record()), haze);
    }

    #[test]
    fn a_malformed_haze_record_reads_as_the_default() {
        for record in ["", "{", "null", "[]", "not json at all"] {
            assert_eq!(
                VenueHaze::from(record.to_string()),
                VenueHaze::default(),
                "{record:?} should have decoded to the default"
            );
        }
    }

    #[test]
    fn an_out_of_range_haze_record_is_clamped_on_the_way_in() {
        let record = r#"{"enabled":true,"density":9.0,"appearance":{"cloudiness":-1.0,"cloudSize":900.0,"turbulence":5.0,"windSpeed":-3.0,"windDirection":400.0}}"#;
        let haze = VenueHaze::from(record.to_string());
        assert_eq!(haze.density, VenueHaze::MAX_DENSITY);
        assert_eq!(haze.appearance, haze.appearance.sanitized());
    }
}
