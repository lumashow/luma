//! Native file operations. A prepared transfer belongs to the caller. Dropping it
//! cancels the operation without a venue, a destination file or a server job.
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use crate::database::local::venue_access::{Read, VenueAccess, VenueResource};
use crate::dispatch::AppServices;
use crate::error::CommandError;
use crate::models::venues::Venue;
use crate::mvr_import::Warning;
use crate::services::mvr_export::{self, Why};
use crate::services::mvr_venue::{self, Scene};

/// Keep both channels read-only through the format 10 reader rollout.
pub const ENABLED: bool = false;

pub enum Request {
    Import(PathBuf),
    Export { venue: String, path: PathBuf },
}

pub struct Prepared {
    owner: String,
    action: Action,
    pub notices: String,
}

impl Prepared {
    pub fn importing(&self) -> bool {
        matches!(self.action, Action::Import { .. })
    }

    pub fn replacing(&self) -> bool {
        matches!(self.action, Action::Export { replace: true, .. })
    }
}

enum Action {
    Import {
        name: String,
        scene: Scene,
    },
    Export {
        venue: String,
        path: PathBuf,
        file: luma_mvr::Mvr,
        replace: bool,
    },
}

pub enum Finished {
    Imported(Venue),
    Exported(PathBuf),
}

pub async fn prepare(services: &AppServices, request: Request) -> Result<Prepared, CommandError> {
    if !ENABLED {
        return Err(CommandError::Invalid(
            "MVR exchange is not available yet".into(),
        ));
    }
    prepare_file(services, request).await
}

fn outputs_off(services: &AppServices) -> Result<(), CommandError> {
    if services.output.as_ref().is_some_and(|hub| hub.listening()) {
        return Err(CommandError::Invalid(
            "Turn off physical output before importing a venue".into(),
        ));
    }
    Ok(())
}

async fn prepare_file(services: &AppServices, request: Request) -> Result<Prepared, CommandError> {
    let owner = services.require_session().await?;
    let (action, notices) = match request {
        Request::Import(path) => {
            outputs_off(services)?;
            tokio::task::spawn_blocking(move || read(&path))
                .await
                .map_err(|error| CommandError::Internal(error.to_string()))??
        }
        Request::Export { venue, mut path } => {
            if path.extension().is_none() {
                path.set_extension("mvr");
            }
            if !is_mvr(&path) {
                return Err(CommandError::Invalid(
                    "Choose a file name ending in .mvr".into(),
                ));
            }
            let export = mvr_export::export(
                &services.db.0,
                services.venue_files(),
                &services.resources_root,
                &venue,
                true,
            )
            .await
            .map_err(|error| CommandError::Invalid(error.to_string()))?;
            let mut notices = Vec::new();
            for item in export.omitted {
                let why = match item.why {
                    Why::NoGdtf => "fixture omitted because it has no GDTF",
                    Why::MissingMultipatch => {
                        "the linked fixture has no independent console number"
                    }
                    Why::OnGeometry => "only the position at rest can be saved",
                    Why::NoModel => "object omitted because its model cannot be exported",
                    Why::NotInRoom => "object omitted because it has no position in the venue",
                    Why::Unreadable(ref reason) => reason,
                };
                notices.push(format!("{} — {why}", item.name));
            }
            let replace = tokio::fs::try_exists(&path).await.map_err(io_error)?;
            if replace {
                notices.insert(
                    0,
                    format!("Replace the existing file at {}?", path.display()),
                );
            }
            (
                Action::Export {
                    venue,
                    path,
                    file: export.mvr,
                    replace,
                },
                notices,
            )
        }
    };
    Ok(Prepared {
        owner,
        action,
        notices: notices.join("\n\n"),
    })
}

pub fn is_mvr(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mvr"))
}

fn read(path: &Path) -> Result<(Action, Vec<String>), CommandError> {
    if !is_mvr(path) || !path.is_file() {
        return Err(CommandError::Invalid("Choose an MVR file".into()));
    }
    let name = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .trim()
        .to_owned();
    if name.is_empty() {
        return Err(CommandError::Invalid(
            "Give the MVR file a name before importing it".into(),
        ));
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(io_error)?
        .take(luma_mvr::MAX_ARCHIVE as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    let scene = Scene::read(bytes).map_err(|why| {
        CommandError::Invalid(format!(
            "Could not read {name}.mvr. Check that it is a complete MVR file.\n\n{why}"
        ))
    })?;
    let left = &scene.left_out;
    let mut notices = Vec::new();
    for (object, warning) in &left.objects {
        let detail = match warning {
            Warning::Unresolved(why) => format!("cannot drive this light · {why}"),
            Warning::Unpatched => "no DMX address".into(),
            Warning::BadAddress(n) => format!("DMX address {n} is out of range"),
            Warning::Overlap(n) => format!("DMX address {n} is already taken"),
            Warning::ExtraAddresses => "unused DMX addresses".into(),
            Warning::ConflictingBreaks => "conflicting breaks left this fixture unpatched".into(),
            Warning::PartialPatch => "some DMX breaks have no address".into(),
            Warning::RenumberedBreaks => "DMX breaks renumbered from zero".into(),
            Warning::Multipatch => continue,
            Warning::BrokenMultipatch => "missing or invalid multipatch parent".into(),
            Warning::ChildPosition(part, why) => format!("mounted at the base · {part} {why}"),
            Warning::Rides(part) => format!("shown at the rest position of {part}"),
            Warning::NotRigid => "scale or shear removed from fixture".into(),
            Warning::NoFocus(_) => "focus point missing".into(),
            Warning::Scenery(kind) => format!("{kind} imported as scenery"),
            Warning::NewId => "new object ID assigned".into(),
            Warning::Ignored(field) if field == "Geometries" => {
                "using the model from the GDTF".into()
            }
            Warning::Ignored(field) => format!("{field} omitted"),
        };
        notices.push(format!("{object} — {detail}"));
    }
    for (why, model) in &left.models {
        notices.push(format!("{model} — {why}"));
    }
    for (mode, notes) in &left.notes {
        let unique: std::collections::BTreeSet<_> = notes.iter().map(ToString::to_string).collect();
        if !unique.is_empty() {
            notices.push(format!(
                "{mode}\n{}",
                unique.into_iter().collect::<Vec<_>>().join("\n")
            ));
        }
    }
    for entry in &left.ignored {
        notices.push(format!("{entry} — omitted"));
    }
    Ok((Action::Import { name, scene }, notices))
}

pub async fn finish(services: &AppServices, prepared: Prepared) -> Result<Finished, CommandError> {
    let Prepared { owner, action, .. } = prepared;
    if services.require_session().await? != owner {
        return Err(CommandError::Unauthorized(
            "Account changed during MVR transfer".into(),
        ));
    }
    match action {
        Action::Import { name, scene } => {
            outputs_off(services)?;
            let made =
                mvr_venue::commit(&services.db.0, services.venue_files(), &owner, &name, scene)
                    .await?;
            Ok(Finished::Imported(made.venue))
        }
        Action::Export {
            venue,
            path,
            file,
            replace,
        } => {
            let access =
                VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(&venue)).await?;
            if access.principal() != owner {
                return Err(CommandError::Unauthorized(
                    "Account changed during MVR export".into(),
                ));
            }
            drop(access);
            tokio::task::spawn_blocking(move || {
                save(&path, file.bytes(), replace).map_err(io_error)?;
                Ok(Finished::Exported(path))
            })
            .await
            .map_err(|error| CommandError::Internal(error.to_string()))?
        }
    }
}

fn save(path: &Path, bytes: &[u8], replace: bool) -> std::io::Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    if replace {
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)?;
    }
    Ok(())
}

fn io_error(error: std::io::Error) -> CommandError {
    CommandError::Invalid(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::mvr_venue::tests::rig;
    use std::fs;

    #[tokio::test]
    async fn nothing_changes_until_the_reviewed_scene_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let services = crate::test_support::signed_in(
            dir.path(),
            crate::resources::source_resources_root().unwrap(),
        )
        .await;
        let source = dir.path().join("First show.MVR");
        fs::write(&source, rig()).unwrap();
        let import = || prepare_file(&services, Request::Import(source.clone()));
        let cancelled = import().await.unwrap();
        assert!(cancelled.notices.contains("notes.vendor"));
        drop(cancelled);
        let venues = || super::super::venues::list_venues(&services);
        assert!(venues().await.unwrap().is_empty());

        let mut stale = import().await.unwrap();
        stale.owner = "another account".into();
        assert!(matches!(
            finish(&services, stale).await,
            Err(CommandError::Unauthorized(_))
        ));
        let ready = import().await.unwrap();
        fs::write(&source, b"not an archive").unwrap();
        assert!(import().await.is_err());
        assert!(venues().await.unwrap().is_empty());

        let Finished::Imported(venue) = finish(&services, ready).await.unwrap() else {
            panic!()
        };
        assert_eq!(venue.name, "First show");
        assert_eq!(venues().await.unwrap().len(), 1);

        let target = dir.path().join("copy.mvr");
        let export = || {
            prepare_file(
                &services,
                Request::Export {
                    venue: venue.id.clone(),
                    path: target.with_extension(""),
                },
            )
        };
        let pending = export().await.unwrap();
        assert!(!target.exists());
        fs::write(&target, b"another show").unwrap();
        assert!(finish(&services, pending).await.is_err());
        let replace = export().await.unwrap();
        assert!(replace.notices.contains("copy.mvr"));
        drop(replace);
        assert_eq!(fs::read(&target).unwrap(), b"another show");

        let done = finish(&services, export().await.unwrap()).await.unwrap();
        assert!(matches!(done, Finished::Exported(path) if path == target));
        let file = luma_mvr::Mvr::read(fs::read(target).unwrap()).unwrap();
        assert!(!file.objects().is_empty());
        assert!(file
            .objects()
            .iter()
            .any(|o| o.fixture_id.as_deref() == Some("A001")));
    }
}
