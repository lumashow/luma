//! Puts a crowd in a venue, to look at the people and to see what they cost.
//!
//! ```text
//! crowd_lab SNAPSHOT.json OUT [--people=N] [--eye=x,y,z --target=x,y,z] [--size=WxH]
//!           [--area=x0,y0,x1,y1] [--facing=DEGREES] [--clip=NAME] [--line]
//!           [--style=house] [--energy=0.8] [--from=SECONDS] [--seed=N] [--dress=club] [--phones=0.2]
//!           [--models=DIR] [--scene=N] [--quality=high] [--fov=N] [--bpm=N] [--drop=BEAT] [--seconds=N] [--light=N] [--haze=N] [--cost] [--moving]
//! ```
//!
//! SNAPSHOT is what `profile_scene` reads. OUT is a PNG, or with `--seconds` a
//! directory of 30 frames a second. `--models` is the folder of a library's
//! `venue-files` that holds the models the venue owns. `--line` stands one of each body in a row
//! instead of a crowd. `--light` adds that much flat ambient light, for
//! looking at the people rather than the show. `--cost` takes
//! longer and prints what the frames cost with and without the people, pass by
//! pass under `LUMA_PROFILE_DETAIL=1`; `--moving` pans every light meanwhile,
//! as a show does.

use std::path::Path;
use std::sync::Arc;

use glam::Vec3;
use luma_crowd::library::{Hand, Library as Crowd};
use luma_crowd::night::{Music, Night};
use luma_crowd::place::Floor;
use luma_crowd::{Motion, Person, Prop, wardrobe};
use luma_render::scene_desc::{Geometry, Quality};
use luma_render::{Catalogue, Renderer, assets::Library, build_frame};
use luma_scene::audience::DressCode;
use luma_scene::mesh::import;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| {
        args.iter()
            .find_map(|a| a.strip_prefix(&format!("--{name}=")))
    };
    let numbers = |name: &str| -> anyhow::Result<Option<Vec<f32>>> {
        flag(name)
            .map(|text| Ok(text.split(',').map(str::parse).collect::<Result<_, _>>()?))
            .transpose()
    };
    let number = |name: &str, or: f32| flag(name).map_or(Ok(or), str::parse::<f32>);
    let mut positional = args.iter().filter(|a| !a.starts_with("--"));
    let (Some(snapshot), Some(out)) = (positional.next(), positional.next()) else {
        anyhow::bail!("usage: crowd_lab SNAPSHOT.json OUT [flags]; see the top of the file");
    };
    let catalogue = Catalogue::load(Path::new(snapshot))?;
    let mut scene = catalogue
        .scenes
        .get(number("scene", 0.0)? as usize)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("no scene"))?;
    let quality = flag("quality").map_or(Ok(Quality::High), |name| {
        Quality::parse(name).ok_or_else(|| anyhow::anyhow!("unknown quality {name:?}"))
    })?;
    if let Some(models) = flag("models") {
        let mut budget = import::Budget::default();
        for piece in &mut scene.pieces {
            if let Geometry::Model(model) = &mut piece.geometry {
                let file = std::fs::File::open(Path::new(models).join(model.file.as_str()))?;
                model.load(Some(Arc::new(import::read(file, &mut budget)?.glb)));
            }
        }
    }
    let render = &mut scene.render;
    (render.haze.steps, render.haze.resolution) =
        quality.limit_haze(8, luma_render::LIVE_HAZE_RESOLUTION);
    render.haze.density = number("haze", render.haze.density)?;
    render.quality = quality;
    render.fov = number("fov", render.fov)?;
    render.show_grid = false;
    render.show_gizmos = false;
    render.geometry_shadows = true;
    let (width, height) = match flag("size").and_then(|size| size.split_once('x')) {
        Some((w, h)) => (w.parse()?, h.parse()?),
        None => (1600, 900),
    };

    let time = scene.times.first().copied().unwrap_or(0.0);
    let mut library = Library::new(luma_scene::meshes_root());
    let mut frame = build_frame(&scene, &catalogue.definitions, time, &mut library)?;
    println!(
        "camera {:?} -> {:?}, {} cones",
        frame.camera.eye,
        frame.camera.target,
        frame.fixture_cones.len()
    );
    if let Some(eye) = numbers("eye")? {
        frame.camera.eye = Vec3::from_slice(&eye);
    }
    if let Some(target) = numbers("target")? {
        frame.camera.target = Vec3::from_slice(&target);
    }
    frame.ambient += Vec3::splat(number("light", 0.0)?);

    let area = numbers("area")?.unwrap_or_else(|| vec![-14.0, 3.0, 14.0, 26.0]);
    anyhow::ensure!(area.len() == 4, "--area is x0,y0,x1,y1");
    let crowd = Crowd::shipped();
    let clip = flag("clip")
        .map(|name| {
            crowd
                .clip(name)
                .ok_or_else(|| anyhow::anyhow!("no clip {name:?}"))
        })
        .transpose()?;
    let facing = number("facing", 0.0)?.to_radians();
    let energy = number("energy", 0.8)?;
    let style = serde_json::from_value(flag("style").unwrap_or("house").into())?;
    let bpm = number("bpm", 128.0)?;
    // `--drop`: the beat of it, from the first frame.
    let drop = flag("drop").map(str::parse::<f64>).transpose()?;
    let song = |seconds: f64| Music {
        beat: seconds * f64::from(bpm) / 60.0,
        bpm,
        energy,
        style,
        drop,
    };
    let dress = DressCode::ALL
        .into_iter()
        .find(|code| {
            code.label()
                .eq_ignore_ascii_case(flag("dress").unwrap_or("warehouse"))
        })
        .ok_or_else(|| anyhow::anyhow!("no such dress code"))?;
    let corner = |x: usize, y: usize| glam::Vec2::new(area[x], area[y]);
    let mut night = Night::new(
        &[Floor {
            outline: vec![corner(0, 1), corner(2, 1), corner(2, 3), corner(0, 3)],
            blocked: frame.blocked(0.0),
            height: 0.0,
            density: 1.0,
            dress,
            phones: number("phones", luma_scene::audience::USUAL_PHONES as f32)?,
            front: frame
                .decks(&scene.pieces)
                .first()
                .map_or(glam::Vec2::ZERO, |decks| decks.at.truncate()),
            room: None,
        }],
        &frame.decks(&scene.pieces),
        number("people", 400.0)? as usize,
        number("seed", 1.0)? as u64,
    );
    let row = args
        .iter()
        .any(|a| a == "--line")
        .then(|| line(&area, facing, clip.unwrap_or(0), bpm, dress));
    let from = f64::from(number("from", 60.0)?);
    // When the music starts, seconds after the first frame: it has long played.
    let starts = f64::from(number("starts", -60.0)?);
    let mut warmed = from - 60.0;
    let mut at = |seconds: f32| -> Vec<Person> {
        let seconds = f64::from(seconds) + from;
        let music = song(seconds);
        if let Some(row) = &row {
            let mut row = row.clone();
            for person in &mut row {
                person.dance.beat = music.beat as f32;
            }
            return row;
        }
        let heard = |at: f64| (at >= from + starts).then(|| song(at));
        // A crowd that has been there a while.
        while warmed < seconds {
            warmed = (warmed + 0.25).min(seconds);
            night.advance(warmed, heard(warmed));
        }
        let mut people: Vec<Person> = night.people().collect();
        for person in &mut people {
            if let Some(clip) = clip {
                (person.dance.clip, person.next) = (clip, None);
            }
        }
        people
    };
    let mut renderer = Renderer::new_profiled()?;
    let mut pixels = Vec::new();
    if let Some(seconds) = flag("seconds") {
        std::fs::create_dir_all(out)?;
        for i in 0..(seconds.parse::<f32>()? * 30.0) as usize {
            let now = i as f32 / 30.0;
            frame.time = now;
            frame.crowd = at(now);
            renderer.profile_live_into(
                &frame,
                width,
                height,
                luma_render::LIVE_SUBFRAMES,
                &mut pixels,
            )?;
            let path = Path::new(out).join(format!("{i:04}.png"));
            luma_render::image_out::write(&path, &pixels, width, height)?;
        }
        return Ok(());
    }
    // Alternating stretches, so both see the same clocks.
    let mut cost = [Vec::new(), Vec::new()];
    let mut people = 0;
    let moving = args.iter().any(|a| a == "--moving");
    let still: Vec<Vec3> = frame.fixture_cones.iter().map(|c| c.direction).collect();
    let mut passes = std::collections::BTreeMap::new();
    let stretches = if args.iter().any(|a| a == "--cost") {
        6
    } else {
        2
    };
    for stretch in 0..stretches {
        let with = stretch % 2;
        for i in 0..80 {
            frame.time = (stretch * 80 + i) as f32 / 60.0;
            if moving {
                let pan = glam::Quat::from_rotation_z(0.2 * frame.time.sin());
                for (cone, still) in frame.fixture_cones.iter_mut().zip(&still) {
                    cone.direction = pan * *still;
                }
            }
            frame.crowd = if with == 1 {
                at(frame.time)
            } else {
                Vec::new()
            };
            let timing =
                renderer.profile_live_frame(&frame, width, height, luma_render::LIVE_SUBFRAMES)?;
            if i >= 20 {
                people = people.max(frame.crowd.len());
                for pass in &timing.passes {
                    let spent = passes.entry(pass.name).or_insert([0.0; 2]);
                    spent[with] += (pass.end_ms - pass.start_ms) / (30.0 * stretches as f64);
                }
                cost[with].push((timing.gpu_total_ms, timing.cpu_encode_submit_ms));
            }
        }
    }
    let median = |values: &[(f64, f64)], pick: fn(&(f64, f64)) -> f64| {
        let mut values: Vec<f64> = values.iter().map(pick).collect();
        values.sort_by(f64::total_cmp);
        values[values.len() / 2]
    };
    if stretches > 2 {
        println!(
            "{} people at {width}x{height}: GPU {:.2} ms with, {:.2} without; CPU {:.2} with, {:.2} without",
            people,
            median(&cost[1], |c| c.0),
            median(&cost[0], |c| c.0),
            median(&cost[1], |c| c.1),
            median(&cost[0], |c| c.1),
        );
        for (name, [without, with]) in passes {
            println!("  {name:26} {with:.3} with, {without:.3} without");
        }
    }
    frame.crowd = at(frame.time);
    renderer.profile_live_into(
        &frame,
        width,
        height,
        luma_render::LIVE_SUBFRAMES,
        &mut pixels,
    )?;
    luma_render::image_out::write(Path::new(out), &pixels, width, height)?;
    Ok(())
}

/// One of each body in a row, dancing the same thing.
fn line(area: &[f32], facing: f32, clip: usize, bpm: f32, dress: DressCode) -> Vec<Person> {
    let crowd = Crowd::shipped();
    let count = crowd.bodies.len() as f32;
    let held = crowd.clips[clip].holds.is_some();
    crowd
        .bodies
        .iter()
        .enumerate()
        .map(|(i, body)| {
            let along = (i as f32 + 0.5) / count;
            Person {
                position: Vec3::new(area[0] + (area[2] - area[0]) * along, area[1], 0.0),
                heading: facing,
                scale: 1.0,
                body: i,
                clothes: wardrobe::clothes(1, i as u32, body, dress),
                dance: Motion {
                    clip,
                    beat: 0.0,
                    // Things are held in the right hand.
                    mirrored: held && crowd.clips[clip].hand == Some(Hand::Left),
                },
                next: None,
                limbs: None,
                holds: [
                    None,
                    Some(Prop::Phone),
                    Some(Prop::Cup),
                    Some(Prop::GlowStick),
                ][i % 4],
                size: 1.0,
                bpm,
            }
        })
        .collect()
}
