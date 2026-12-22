//! What people wear: which outfits a dress code brings, in what colours and
//! prints.

use glam::Vec3;
use luma_scene::audience::DressCode;

use crate::chance::{chance, pick};
use crate::library::Body;
use crate::{Cloth, Pattern, Prop, COLORS};

// The slots a body's parts are painted from, as `folk.py` numbers them.
const SKIN: usize = 0;
const HAIR: usize = 1;
const TOP: usize = 2;
const BOTTOM: usize = 3;
const SHOES: usize = 4;
const ACCENT: usize = 5;
const HAT: usize = 6;
const HELD: usize = 7;

/// Linear.
const SKINS: [[f32; 3]; 8] = [
    [0.64, 0.42, 0.33],
    [0.58, 0.36, 0.26],
    [0.50, 0.31, 0.21],
    [0.40, 0.23, 0.15],
    [0.29, 0.155, 0.095],
    [0.20, 0.105, 0.065],
    [0.125, 0.065, 0.042],
    [0.080, 0.042, 0.029],
];
const HAIRS: [[f32; 3]; 7] = [
    [0.012, 0.010, 0.009],
    [0.022, 0.014, 0.010],
    [0.050, 0.027, 0.014],
    [0.110, 0.055, 0.024],
    [0.300, 0.170, 0.070],
    [0.480, 0.330, 0.170],
    [0.170, 0.045, 0.016],
];
const SCREENS: [[f32; 3]; 3] = [[0.55, 0.70, 1.00], [0.80, 0.85, 1.00], [0.90, 0.75, 0.60]];
const CUPS: [[f32; 3]; 4] = [
    [0.60, 0.03, 0.03],
    [0.70, 0.70, 0.68],
    [0.70, 0.70, 0.68],
    [0.04, 0.10, 0.45],
];
const NEONS: [[f32; 3]; 5] = [
    [0.02, 1.00, 0.06],
    [1.00, 0.01, 0.35],
    [0.01, 0.35, 1.00],
    [1.00, 0.25, 0.01],
    [0.45, 0.02, 1.00],
];

/// Things to choose from, and how often each is chosen against the others.
type Rack<T> = &'static [(T, f32)];

/// A dress code. Colours are sRGB, as a designer's swatch has them.
struct Wardrobe {
    outfits: Rack<&'static str>,
    tops: Rack<u32>,
    prints: Rack<Pattern>,
    /// What a print is printed in.
    inks: Rack<u32>,
    bottoms: Rack<u32>,
    weaves: Rack<Pattern>,
    shoes: Rack<u32>,
    accents: Rack<u32>,
    hats: Rack<u32>,
    /// How many have hair of a colour nobody is born with.
    dyed: f32,
    dyes: Rack<u32>,
}

use Pattern::{
    Camo, Check, Denim, Floral, Graphic, Jersey, Logo, Plain, Print, Stripes, TieDye, Washed,
};

/// Black, and what is nearly black: techno in a dark room.
const WAREHOUSE: Wardrobe = Wardrobe {
    outfits: &[
        ("warehouse_f", 1.3),
        ("street_f", 0.7),
        ("tank_f", 0.8),
        ("rave_f", 0.5),
        ("slip", 0.35),
        ("warehouse_m", 1.4),
        ("tank_m", 1.1),
        ("jacket", 0.5),
        ("hoodie", 0.45),
        ("big", 0.5),
    ],
    tops: &[
        (0x17171a, 5.0),
        (0x1f1f23, 3.0),
        (0x2b2b30, 1.6),
        (0x47474c, 0.7),
        (0x75757a, 0.35),
        (0xc9c4ba, 0.45),
        (0x3a1a1d, 0.3),
        (0x34362b, 0.35),
    ],
    prints: &[
        (Plain, 5.0),
        (Washed, 1.2),
        (Logo, 1.4),
        (Print, 1.1),
        (Graphic, 0.7),
    ],
    inks: &[(0xb9b6ae, 4.0), (0x7d7d80, 2.0), (0x8e2222, 0.7)],
    bottoms: &[
        (0x18181b, 5.0),
        (0x232327, 2.0),
        (0x33332f, 0.8),
        (0x3b3d40, 0.7),
    ],
    weaves: &[(Plain, 5.0), (Washed, 1.0)],
    shoes: &[(0x141416, 6.0), (0x2a2a2c, 1.0), (0xb8b5ae, 0.6)],
    accents: &[(0x151517, 5.0), (0x8b8b90, 1.0)],
    hats: &[(0x141416, 4.0), (0x2c2c30, 1.0)],
    dyed: 0.10,
    dyes: &[(0xc9c6c0, 2.0), (0x6e1423, 1.0), (0x27324a, 0.6)],
};

/// Jerseys, tie dye and loud prints on black: bass music.
const RAVE: Wardrobe = Wardrobe {
    outfits: &[
        ("rave_f", 1.5),
        ("festival", 0.8),
        ("baggy", 0.9),
        ("street_f", 0.8),
        ("warehouse_f", 0.4),
        ("frat", 1.6),
        ("hoodie", 1.1),
        ("tank_m", 0.9),
        ("big", 0.7),
        ("warehouse_m", 0.6),
        ("jacket", 0.3),
    ],
    tops: &[
        (0x18181b, 7.0),
        (0x26262b, 2.0),
        (0x2c2250, 0.8),
        (0x153f42, 0.7),
        (0x571a28, 0.7),
        (0x1f2f57, 0.7),
        (0xd2cfc8, 0.9),
        (0x2f4a2e, 0.4),
    ],
    prints: &[
        (Jersey, 2.0),
        (Graphic, 2.4),
        (Print, 1.4),
        (TieDye, 0.9),
        (Plain, 1.8),
        (Logo, 0.8),
        (Camo, 0.25),
    ],
    inks: &[
        (0xcfccc6, 3.0),
        (0x6bbf3f, 0.9),
        (0xb0467f, 0.8),
        (0x3d8fb5, 0.9),
        (0xc7552b, 0.8),
        (0x7a54b8, 0.9),
        (0xa82a2a, 0.7),
    ],
    bottoms: &[
        (0x1a1a1d, 4.0),
        (0x35353a, 1.0),
        (0x4a4d38, 0.9),
        (0x2b3a52, 0.8),
        (0x6d6a60, 0.5),
    ],
    weaves: &[(Plain, 4.0), (Camo, 1.0), (Washed, 0.8)],
    shoes: &[(0x1a1a1c, 3.0), (0xcfccc4, 3.0), (0x7d2a2a, 0.3)],
    accents: &[
        (0x17171a, 3.0),
        (0xd8d5cf, 2.0),
        (0x8fc24a, 0.5),
        (0xb95589, 0.6),
        (0x5a3f94, 0.6),
    ],
    hats: &[
        (0x18181b, 3.0),
        (0x2b2f45, 0.8),
        (0x4a4d38, 0.7),
        (0x6a2230, 0.5),
        (0xc7c2b6, 0.5),
    ],
    dyed: 0.20,
    dyes: &[
        (0xa8426f, 1.0),
        (0x2f6f8f, 1.0),
        (0x5b3a86, 1.0),
        (0x4d7a34, 0.5),
        (0xcfcac0, 0.8),
    ],
};

/// Sun-faded, cotton and denim: a field in the afternoon.
const FESTIVAL: Wardrobe = Wardrobe {
    outfits: &[
        ("festival", 1.6),
        ("disco", 0.5),
        ("tank_f", 1.2),
        ("baggy", 0.6),
        ("slip", 0.4),
        ("rave_f", 0.4),
        ("camp", 1.7),
        ("tank_m", 1.1),
        ("frat", 1.1),
        ("hoodie", 0.35),
        ("big", 0.5),
        ("jacket", 0.3),
    ],
    tops: &[
        (0xe2d9c5, 2.2),
        (0xcfc6b3, 1.4),
        (0xb06a4b, 0.9),
        (0x8b9578, 1.0),
        (0xb98a80, 0.8),
        (0xb08f4e, 0.7),
        (0x7f98a6, 0.9),
        (0x6d5140, 0.8),
        (0x3d4a55, 0.7),
        (0x1d1d20, 1.6),
    ],
    prints: &[
        (Plain, 4.0),
        (Washed, 1.4),
        (Stripes, 0.8),
        (TieDye, 0.6),
        (Floral, 1.0),
        (Logo, 0.6),
        (Print, 0.8),
        (Graphic, 0.3),
    ],
    inks: &[
        (0xe9e2d2, 2.0),
        (0x8a5a3c, 1.0),
        (0x4f6350, 1.0),
        (0x3f5669, 1.0),
        (0xa8674f, 0.8),
        (0xb79a57, 0.6),
    ],
    bottoms: &[
        (0x7d97ad, 1.6),
        (0xa9bccb, 1.0),
        (0x3f556e, 1.3),
        (0xb7a78a, 1.4),
        (0xd9d1c0, 1.0),
        (0x5d5b45, 0.8),
        (0x232326, 0.8),
    ],
    weaves: &[(Denim, 3.0), (Plain, 1.0)],
    shoes: &[(0xd4cec1, 3.0), (0x7a5a42, 1.6), (0x202022, 1.0)],
    accents: &[(0xdcd3c0, 3.0), (0xa8674f, 1.0), (0x4d8a86, 0.7)],
    hats: &[
        (0xcfc4ab, 2.0),
        (0x6f6a50, 1.0),
        (0x3e4a5a, 1.0),
        (0xa5654a, 0.5),
        (0x1f1f22, 1.0),
    ],
    dyed: 0.07,
    dyes: &[(0xb9788a, 1.0), (0x5f8ba0, 0.6), (0xd6d1c6, 0.8)],
};

/// Satin, shirts and clean denim: a night out.
const CLUB: Wardrobe = Wardrobe {
    outfits: &[
        ("slip", 1.8),
        ("disco", 0.7),
        ("tank_f", 1.1),
        ("warehouse_f", 1.0),
        ("shirt_m", 2.0),
        ("jacket", 1.0),
        ("warehouse_m", 1.0),
        ("camp", 0.6),
        ("big", 0.4),
    ],
    tops: &[
        (0x18181b, 4.0),
        (0xe4e0d8, 1.6),
        (0xb9a483, 0.9),
        (0x1c3f34, 0.6),
        (0x4d1826, 0.8),
        (0x1f2741, 0.8),
        (0x9d9ea6, 0.6),
        (0x43302a, 0.8),
        (0xa88784, 0.4),
    ],
    prints: &[(Plain, 9.0), (Stripes, 0.5), (Floral, 0.4)],
    inks: &[(0xcfc7b6, 2.0), (0x6d6257, 1.0), (0x2a2a2f, 1.0)],
    bottoms: &[
        (0x17171a, 4.0),
        (0x25262b, 1.5),
        (0x2a3750, 1.2),
        (0x43372f, 0.6),
        (0xcac2b2, 0.4),
    ],
    weaves: &[(Plain, 4.0), (Denim, 0.8)],
    shoes: &[(0x141416, 4.0), (0x4a3225, 1.3), (0xd9d5cd, 1.2)],
    accents: &[(0xd8d3c9, 2.0), (0x1a1a1d, 2.0), (0xa58b56, 0.6)],
    hats: &[(0x17171a, 1.0), (0x3a3431, 0.6)],
    dyed: 0.03,
    dyes: &[(0xcfcac0, 1.0), (0x5e1c2a, 0.6)],
};

/// Boxy tees with something on the back, hoodies and cargos.
const STREET: Wardrobe = Wardrobe {
    outfits: &[
        ("street_f", 1.6),
        ("baggy", 1.3),
        ("tank_f", 0.8),
        ("festival", 0.3),
        ("hoodie", 1.4),
        ("jacket", 1.3),
        ("warehouse_m", 1.3),
        ("frat", 0.7),
        ("big", 0.8),
        ("camp", 0.4),
    ],
    tops: &[
        (0x1c1c1f, 3.2),
        (0x3a3a3e, 1.3),
        (0xddd6c7, 1.8),
        (0x9b9a97, 1.2),
        (0x5c4a3c, 0.8),
        (0x33443a, 0.7),
        (0x27334a, 0.8),
        (0x8d5a38, 0.4),
        (0x6a2b31, 0.4),
    ],
    prints: &[
        (Plain, 3.0),
        (Logo, 1.6),
        (Print, 1.8),
        (Graphic, 1.4),
        (Washed, 1.2),
        (Stripes, 0.4),
        (Check, 0.6),
    ],
    inks: &[
        (0xd9d4c8, 3.0),
        (0x1f1f22, 1.6),
        (0x9a3b2c, 0.7),
        (0x3f5f86, 0.6),
        (0x7c8a5a, 0.5),
    ],
    bottoms: &[
        (0x1d1d20, 2.4),
        (0x4b4d3c, 1.2),
        (0x8b7f69, 1.0),
        (0x33455e, 1.4),
        (0x6e8398, 1.0),
        (0x55565a, 0.9),
    ],
    weaves: &[(Plain, 2.0), (Denim, 1.2), (Washed, 0.8), (Camo, 0.25)],
    shoes: &[(0xd6d2ca, 3.0), (0x1b1b1d, 2.0), (0x8a8378, 0.7)],
    accents: &[(0xd9d3c7, 3.0), (0x1c1c1f, 1.5), (0x8f8e8b, 1.0)],
    hats: &[
        (0x1b1b1e, 2.0),
        (0x4a4636, 1.0),
        (0x2c3850, 0.7),
        (0xb8ab92, 0.8),
        (0x6b2e2a, 0.4),
    ],
    dyed: 0.08,
    dyes: &[(0xcdc8be, 1.0), (0x9a4a62, 0.6), (0x35586e, 0.6)],
};

fn wardrobe(code: DressCode) -> &'static Wardrobe {
    match code {
        DressCode::Warehouse => &WAREHOUSE,
        DressCode::Rave => &RAVE,
        DressCode::Festival => &FESTIVAL,
        DressCode::Club => &CLUB,
        DressCode::Street => &STREET,
    }
}

/// An outfit someone comes in: an index into `bodies`.
pub(crate) fn outfit(code: DressCode, bodies: &[Body], at: f32) -> usize {
    let often = |body: &Body| {
        let worn = wardrobe(code).outfits.iter();
        worn.filter(|(name, _)| *name == body.name)
            .map(|(_, often)| often)
            .sum()
    };
    pick(bodies.iter().map(often), at).unwrap_or(0)
}

fn linear(srgb: u32) -> Vec3 {
    Vec3::from([16, 8, 0].map(|shift| {
        let c = ((srgb >> shift) & 0xff) as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }))
}

fn from<T: Copy>(rack: Rack<T>, at: f32) -> T {
    let i = pick(rack.iter().map(|(_, often)| *often), at).unwrap_or(0);
    rack[i].0
}

/// Who plays, and in what: black, and their own hair.
#[must_use]
pub fn player(seed: u64, who: u32, bodies: &[Body]) -> (usize, [Cloth; COLORS]) {
    const OUTFITS: [&str; 3] = ["warehouse_m", "jacket", "warehouse_f"];
    let roll = |what: u32| chance(seed ^ 0xd1, who, what);
    let name = OUTFITS[(roll(0) * OUTFITS.len() as f32) as usize];
    let body = bodies.iter().position(|body| body.name == name);
    let body = body.unwrap_or(0);
    let mut worn = clothes(seed, who, &bodies[body], DressCode::Warehouse);
    let black = |shade: f32| Cloth::plain(Vec3::splat(shade));
    worn[HAIR] = Cloth::plain(Vec3::from(HAIRS[(roll(1) * 2.0) as usize]));
    (worn[TOP], worn[BOTTOM], worn[HAT]) = (black(0.012), black(0.02), black(0.015));
    (worn[SHOES], worn[ACCENT]) = (black(0.5), black(0.03));
    (body, worn)
}

/// What one person wears, the same all night.
#[must_use]
pub fn clothes(seed: u64, who: u32, body: &Body, code: DressCode) -> [Cloth; COLORS] {
    let roll = |what: u32| chance(seed ^ 0xc01, who, what);
    let wardrobe = wardrobe(code);
    // No two washes come out the same, and none as pure as the swatch.
    let cloth = |rack: Rack<u32>, what: u32| {
        let swatch = linear(from(rack, roll(what)));
        let grey = Vec3::splat(swatch.dot(Vec3::new(0.2126, 0.7152, 0.0722)));
        Cloth::plain(swatch.lerp(grey, 0.25) * (0.85 + 0.3 * roll(what + 1)))
    };
    let tone = roll(0);
    let mut worn = [Cloth::default(); COLORS];
    worn[SKIN] = Cloth::plain(Vec3::from(SKINS[(tone * SKINS.len() as f32) as usize]));
    // The darker the skin, the darker the hair it is born with.
    worn[HAIR] = Cloth::plain(if roll(1) < wardrobe.dyed {
        linear(from(wardrobe.dyes, roll(2)))
    } else {
        let weights = HAIRS
            .iter()
            .map(|hair| (-hair[0] * 9.0 * tone * tone * 4.0).exp());
        Vec3::from(HAIRS[pick(weights, roll(2)).unwrap_or(0)])
    });
    worn[TOP] = cloth(wardrobe.tops, 10);
    worn[BOTTOM] = cloth(wardrobe.bottoms, 20);
    worn[SHOES] = cloth(wardrobe.shoes, 30);
    worn[ACCENT] = cloth(wardrobe.accents, 40);
    worn[HAT] = cloth(wardrobe.hats, 50);
    worn[BOTTOM].pattern = from(wardrobe.weaves, roll(60));
    // Some outfits are one cloth, top to bottom.
    if matches!(body.name.as_str(), "disco" | "street_f" | "rave_f") && roll(61) < 0.4 {
        worn[BOTTOM] = worn[TOP];
    }
    // What is cut small or shines has nothing printed on it.
    let print = from(wardrobe.prints, roll(62));
    let bare = matches!(
        body.name.as_str(),
        "slip" | "disco" | "festival" | "rave_f" | "warehouse_f" | "tank_f" | "shirt_m"
    );
    let open = matches!(body.name.as_str(), "camp" | "jacket");
    worn[TOP].pattern = match print {
        Logo | Print | Graphic | Jersey | Camo | Check if bare => Plain,
        // A shirt worn open has no front to print on.
        Logo | Print | Graphic | Jersey | TieDye if open && body.name == "camp" => Floral,
        Logo | Print | Graphic | Jersey | TieDye if open => Check,
        print => print,
    };
    for (slot, what) in [(TOP, 70), (BOTTOM, 80)] {
        let far = |ink: &Vec3| (worn[slot].color - *ink).length();
        // The better of two inks: one that shows.
        let inks = [0, 1].map(|k| linear(from(wardrobe.inks, roll(what + k))));
        worn[slot].ink = if far(&inks[0]) >= far(&inks[1]) {
            inks[0]
        } else {
            inks[1]
        };
        worn[slot].cut = roll(what + 2);
    }
    worn
}

/// The colour of what somebody holds.
pub(crate) fn held(seed: u64, who: u32, prop: Prop) -> Cloth {
    let list: &[[f32; 3]] = match prop {
        Prop::Phone => &SCREENS,
        Prop::Cup => &CUPS,
        Prop::GlowStick => &NEONS,
    };
    let at = chance(seed ^ 0xc01, who, 90);
    Cloth::plain(Vec3::from(list[(at * list.len() as f32) as usize]))
}

/// Where [`held`]'s colour goes.
pub(crate) const HELD_SLOT: usize = HELD;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Library;

    #[test]
    fn every_dress_code_dresses_everyone_in_outfits_there_are() {
        let bodies = &Library::shipped().bodies;
        for code in DressCode::ALL {
            for (name, _) in wardrobe(code).outfits {
                assert!(bodies.iter().any(|body| body.name == *name), "{name}");
            }
        }
    }

    #[test]
    fn a_warehouse_is_darker_than_a_festival() {
        let mean = |code| {
            let bodies = &Library::shipped().bodies;
            (0..400)
                .map(|who| {
                    let body = outfit(code, bodies, chance(3, who, 0));
                    clothes(3, who, &bodies[body], code)[TOP]
                        .color
                        .element_sum()
                })
                .sum::<f32>()
        };
        assert!(mean(DressCode::Warehouse) < 0.5 * mean(DressCode::Festival));
    }
}
