use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use luma_lib::dispatch::handlers;
use luma_lib::fixtures::{contribute, library::Package};
use luma_lib::models::distribute::{DistributeLayout, DistributeReport};
use luma_lib::models::fixtures::{FixtureDefinition, FixtureEntry, GdtfImport, PatchedFixture};
use luma_lib::models::venue_graph::{PlacementReport, Reach, ResolvedVenue, VenueGraphRows};
use luma_lib::stage_render::VenueModels;
use luma_scene::asset::{Dimension, FileHash};
use luma_scene::environment::{VenueEnvironment, VenueHaze};
use luma_scene::venue::LocalTransform;

use super::{Library, LibraryError, offline, refused};

impl Library {
    /// One method rather than three because they are only meaningful together
    /// — a rig with its definitions missing is not a partial rig, it is fixtures
    /// with no geometry — and because the definitions cannot even be *asked*
    /// for until the fixture list has landed. A screen that orchestrated that
    /// would be a screen that knew the second call depends on the first.
    pub fn venue_rig(
        &self,
        venue_id: &str,
    ) -> impl Future<Output = Result<Rig, LibraryError>> + use<> {
        let venue_id = venue_id.to_string();
        self.task("get_patched_fixtures", |services| async move {
            let fixtures = handlers::fixtures::get_patched_fixtures(&services, venue_id.clone())
                .await
                .map_err(refused("get_patched_fixtures"))?;
            let venue_graph = handlers::stage::get_resolved_venue(&services, venue_id.clone())
                .await
                .map_err(refused("get_resolved_venue"))?;
            let rows = handlers::stage::get_venue_graph(&services, venue_id.clone())
                .await
                .map_err(refused("get_venue_graph"))?;
            // The room's own lighting and atmosphere, fetched with its
            // geometry: a rig, the environment it stands in and the haze it
            // stands in are one picture, and a viewport that adopted the
            // pieces before the light would draw a frame of the wrong room.
            let room = handlers::venues::get_venue(&services, venue_id.clone())
                .await
                .map_err(refused("get_venue"))?;
            let lasers = handlers::lasers::get_laser_rig(&services, venue_id)
                .await
                .map_err(refused("get_laser_rig"))?;
            let mut definitions = HashMap::new();
            for path in fixtures
                .iter()
                .map(|f| f.fixture_path.clone())
                .collect::<BTreeSet<_>>()
            {
                // A venue can outlive a fixture bundle: a definition that no
                // longer resolves leaves that fixture undrawn rather than
                // taking the whole rig down with it.
                if let Ok(def) =
                    handlers::fixtures::get_fixture_definition(&services, path.clone()).await
                {
                    definitions.insert(path, def);
                }
            }
            Ok(Rig {
                fixtures,
                venue: venue_graph,
                definitions,
                rows,
                environment: room.environment,
                haze: room.haze,
                lasers,
            })
        })
    }

    /// The models in these `files` of the venue, downloading what this
    /// device lacks. One that cannot be had is left out, and the flag says so.
    ///
    /// Apart from [`Self::venue_rig`], so a rig is never held up by a download.
    pub fn venue_models(
        &self,
        venue_id: &str,
        files: BTreeSet<FileHash>,
    ) -> impl Future<Output = Result<(VenueModels, bool), LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("load_models", |services| async move {
            Ok(luma_lib::stage_render::load_models(services.venue_files(), &venue_id, files).await)
        })
    }

    // The two venue-graph reads arrive together in `venue_rig`, because a pose
    // and the relation that produced it are one answer.
    //
    // Every mutating verb hands back the whole solved venue inside its
    // `PlacementReport`: a graph edit moves everything bolted to what it
    // touched, so a caller that re-fetched would be asking for a second solve
    // of a graph it was just given.

    /// A page of the fixtures that answer `query` and, once those run out, one
    /// of the packages the library offers as downloads.
    ///
    /// `search_fixtures` refuses on an
    /// un-indexed state, and nothing in this binary had ever built one — so
    /// rather than every caller remembering a warmup, the search is the thing
    /// that cannot be asked before there is something to search. Building it is
    /// a directory walk, so it happens once per process and not once per
    /// keystroke.
    pub fn search_fixtures(
        &self,
        venue_id: &str,
        query: &str,
        offset: usize,
        package_offset: usize,
        limit: usize,
    ) -> impl Future<Output = Result<(Vec<FixtureEntry>, Vec<Package>), LibraryError>> + use<> {
        let indexed = Arc::clone(&self.fixtures_indexed);
        let (venue_id, query) = (venue_id.to_owned(), query.to_owned());
        self.task("search_fixtures", move |services| async move {
            if !indexed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let built = handlers::fixtures::initialize_fixtures(&services).await;
                if built.is_err() {
                    indexed.store(false, std::sync::atomic::Ordering::SeqCst);
                }
                built.map_err(refused("initialize_fixtures"))?;
            }
            let venue = Some(venue_id);
            let fixtures =
                handlers::fixtures::search_fixtures(&services, query.clone(), offset, limit, venue)
                    .await
                    .map_err(refused("search_fixtures"))?;
            // Never before the fixtures' last page, so no page lands above a
            // row already listed.
            let packages = if fixtures.len() < limit {
                handlers::fixtures::search_fixture_packages(&services, query, package_offset, limit)
                    .await
                    .map_err(refused("search_fixture_packages"))?
            } else {
                Vec::new()
            };
            Ok((fixtures, packages))
        })
    }

    /// Keeps the GDTF file at `path` in the venue: the fixtures it adds, one
    /// per mode Luma can drive, and the modes it cannot.
    pub fn import_gdtf(
        &self,
        venue_id: &str,
        path: &Path,
    ) -> impl Future<Output = Result<GdtfImport, LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        let path = path.to_string_lossy().into_owned();
        self.call("import_gdtf", |services| async move {
            handlers::fixtures::import_gdtf(&services, venue_id, path).await
        })
    }

    /// Downloads the package into the venue and imports it, as
    /// [`Self::import_gdtf`] does a file.
    pub fn acquire_fixture_package(
        &self,
        venue_id: &str,
        package_id: &str,
    ) -> impl Future<Output = Result<GdtfImport, LibraryError>> + use<> {
        let (venue_id, package_id) = (venue_id.to_owned(), package_id.to_owned());
        self.call("acquire_fixture_package", |services| async move {
            handlers::fixtures::acquire_fixture_package(&services, venue_id, package_id).await
        })
    }

    /// Publishes the texts the person approved and answers the pull request's
    /// address.
    pub fn contribute_fixture(
        &self,
        sources: contribute::Sources,
    ) -> impl Future<Output = Result<String, LibraryError>> + use<> {
        let cloud = self.cloud;
        let owner = self.user_id();
        self.call("contribute_fixture", move |services| async move {
            if !cloud {
                return Err(offline());
            }
            contribute::submit(&services, owner.as_deref(), sources).await
        })
    }

    pub fn fixture_definition(
        &self,
        path: &str,
    ) -> impl Future<Output = Result<FixtureDefinition, LibraryError>> + use<> {
        let path = path.to_owned();
        self.call("get_fixture_definition", |services| async move {
            handlers::fixtures::get_fixture_definition(&services, path).await
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn attach(
        &self,
        venue_id: &str,
        kind: &str,
        catalog_ref: Option<&str>,
        label: Option<&str>,
        parent_id: &str,
        my_socket: &str,
        their_socket: &str,
        yaw: f64,
        params: BTreeMap<String, f64>,
    ) -> impl Future<Output = Result<PlacementReport, LibraryError>> + use<> {
        let (venue_id, kind, parent_id) =
            (venue_id.to_owned(), kind.to_owned(), parent_id.to_owned());
        let (catalog_ref, label) = (catalog_ref.map(str::to_owned), label.map(str::to_owned));
        let (my_socket, their_socket) = (my_socket.to_owned(), their_socket.to_owned());
        self.call("attach", move |services| async move {
            handlers::stage::attach(
                &services,
                venue_id,
                kind,
                catalog_ref,
                label,
                parent_id,
                Some(my_socket),
                their_socket,
                Some(yaw),
                Some(params),
            )
            .await
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn place_free(
        &self,
        venue_id: &str,
        kind: &str,
        catalog_ref: Option<&str>,
        label: Option<&str>,
        surface: Option<(&str, &str)>,
        my_socket: &str,
        seat: luma_scene::venue::SurfacePlacement,
        params: BTreeMap<String, f64>,
    ) -> impl Future<Output = Result<PlacementReport, LibraryError>> + use<> {
        let (surface_node_id, surface_socket) = match surface {
            Some((node, socket)) => (Some(node.to_owned()), Some(socket.to_owned())),
            None => (None, None),
        };
        let (venue_id, kind, my_socket) =
            (venue_id.to_owned(), kind.to_owned(), my_socket.to_owned());
        let (catalog_ref, label) = (catalog_ref.map(str::to_owned), label.map(str::to_owned));
        self.call("place_free", move |services| async move {
            handlers::stage::place_free(
                &services,
                venue_id,
                kind,
                catalog_ref,
                label,
                surface_node_id,
                surface_socket,
                Some(my_socket),
                seat.u,
                seat.v,
                Some(seat.yaw),
                Some(seat.trim),
                // The generator's own vocabulary — a scrubbed span, a hinge's
                // angle — travels with the piece whichever way it is put down.
                // Dropping it here made a free placement silently forget the
                // length the operator had just set, which is the same params
                // `attach` carries.
                Some(params),
            )
            .await
        })
    }

    pub fn constrain(
        &self,
        venue_id: &str,
        node_id: &str,
        my_socket: &str,
        target_node: &str,
        target_socket: &str,
    ) -> impl Future<Output = Result<PlacementReport, LibraryError>> + use<> {
        let (venue_id, node_id, my_socket) = (
            venue_id.to_owned(),
            node_id.to_owned(),
            my_socket.to_owned(),
        );
        let (target_node, target_socket) = (target_node.to_owned(), target_socket.to_owned());
        self.call("constrain", |services| async move {
            handlers::stage::constrain(
                &services,
                venue_id,
                node_id,
                my_socket,
                target_node,
                target_socket,
            )
            .await
        })
    }

    /// `yaw` is spelled as itself and lands on the edge.
    pub fn set_params(
        &self,
        venue_id: &str,
        node_id: &str,
        params: BTreeMap<String, f64>,
        label: Option<&str>,
    ) -> impl Future<Output = Result<PlacementReport, LibraryError>> + use<> {
        let (venue_id, node_id, label) = (
            venue_id.to_owned(),
            node_id.to_owned(),
            label.map(str::to_owned),
        );
        self.call("set_params", |services| async move {
            handlers::stage::set_params(&services, venue_id, node_id, params, label).await
        })
    }

    /// Take a parameter off nodes.
    pub fn clear_param(
        &self,
        venue_id: &str,
        node_ids: Vec<String>,
        key: &str,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let (venue_id, key) = (venue_id.to_owned(), key.to_owned());
        self.call("clear_param", |services| async move {
            handlers::stage::clear_param(&services, venue_id, node_ids, key).await
        })
    }

    /// `length_m` of `None` means "to whatever the ray found"; longer than that gap is
    /// refused, and equal to it writes the far-end check as well.
    pub fn extend(
        &self,
        venue_id: &str,
        node_id: &str,
        socket: &str,
        length_m: Option<f64>,
    ) -> impl Future<Output = Result<PlacementReport, LibraryError>> + use<> {
        let (venue_id, node_id, socket) =
            (venue_id.to_owned(), node_id.to_owned(), socket.to_owned());
        self.call("extend", move |services| async move {
            handlers::stage::extend(&services, venue_id, node_id, socket, length_m).await
        })
    }

    /// Cast once, when the socket is clicked — the answer is a property of the
    /// room, and re-casting it while a length is being typed would let the
    /// number the operator is editing move under them.
    pub fn extend_reach(
        &self,
        venue_id: &str,
        node_id: &str,
        socket: &str,
    ) -> impl Future<Output = Result<Option<Reach>, LibraryError>> + use<> {
        let (venue_id, node_id, socket) =
            (venue_id.to_owned(), node_id.to_owned(), socket.to_owned());
        self.call("extend_reach", |services| async move {
            handlers::stage::extend_reach(&services, venue_id, node_id, socket).await
        })
    }

    pub fn duplicate(
        &self,
        venue_id: &str,
        node_id: &str,
        parent_id: &str,
        their_socket: &str,
        flip: bool,
    ) -> impl Future<Output = Result<PlacementReport, LibraryError>> + use<> {
        let (venue_id, node_id) = (venue_id.to_owned(), node_id.to_owned());
        let (parent_id, their_socket) = (parent_id.to_owned(), their_socket.to_owned());
        self.call("duplicate", move |services| async move {
            handlers::stage::duplicate(
                &services,
                venue_id,
                node_id,
                parent_id,
                their_socket,
                Some(flip),
            )
            .await
        })
    }

    pub fn delete_subtrees(
        &self,
        venue_id: &str,
        node_ids: &[String],
    ) -> impl Future<Output = Result<ResolvedVenue, LibraryError>> + use<> {
        let (venue_id, node_ids) = (venue_id.to_owned(), node_ids.to_vec());
        self.call("delete_subtrees", |services| async move {
            handlers::stage::delete_subtrees(&services, venue_id, node_ids).await
        })
    }

    pub fn restore_graph(
        &self,
        venue_id: &str,
        rows: &VenueGraphRows,
        patch: &[PatchedFixture],
    ) -> impl Future<Output = Result<ResolvedVenue, LibraryError>> + use<> {
        let (venue_id, rows, patch) = (venue_id.to_owned(), rows.clone(), patch.to_vec());
        self.call("restore_graph", |services| async move {
            handlers::stage::restore_graph(&services, venue_id, rows, patch).await
        })
    }

    /// Move nodes that are held by a transform, each in its parent's frame.
    pub fn move_free(
        &self,
        venue_id: &str,
        moves: Vec<(String, LocalTransform)>,
    ) -> impl Future<Output = Result<PlacementReport, LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("move_free", |services| async move {
            handlers::stage::move_free(&services, venue_id, moves).await
        })
    }

    /// Make the model a piece draws `metres` long in one `dimension`. `was` is
    /// the `catalog_ref` its size was read from.
    pub fn resize_model(
        &self,
        venue_id: &str,
        node_id: &str,
        was: &str,
        dimension: Dimension,
        metres: f64,
    ) -> impl Future<Output = Result<PlacementReport, LibraryError>> + use<> {
        let (venue_id, node_id, was) = (venue_id.to_owned(), node_id.to_owned(), was.to_owned());
        self.call("resize_model", move |services| async move {
            handlers::stage::resize_model(&services, venue_id, node_id, was, dimension, metres)
                .await
        })
    }

    /// Give the venue's room a size, `[width, depth, height]` in metres, or
    /// take it away with `None`.
    pub fn set_room(
        &self,
        venue_id: &str,
        size: Option<[f64; 3]>,
    ) -> impl Future<Output = Result<ResolvedVenue, LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("set_room", move |services| async move {
            handlers::stage::set_room(&services, venue_id, size).await
        })
    }

    /// Draw an area the audience stands in, its corners `[u, v]` in plan
    /// metres, or redraw the one `node` names.
    pub fn set_audience(
        &self,
        venue_id: &str,
        node: Option<&str>,
        outline: Vec<[f64; 2]>,
    ) -> impl Future<Output = Result<PlacementReport, LibraryError>> + use<> {
        let (venue_id, node) = (venue_id.to_owned(), node.map(str::to_owned));
        self.call("set_audience", move |services| async move {
            handlers::stage::set_audience(&services, venue_id, node, outline).await
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn distribute(
        &self,
        venue_id: &str,
        host: Option<(&str, &str)>,
        fixture_path: &str,
        mode_name: &str,
        count: usize,
        layout: DistributeLayout,
        label_prefix: Option<&str>,
    ) -> impl Future<Output = Result<DistributeReport, LibraryError>> + use<> {
        let (host_node_id, host_socket) = match host {
            Some((node, socket)) => (Some(node.to_owned()), Some(socket.to_owned())),
            None => (None, None),
        };
        let (venue_id, fixture_path) = (venue_id.to_owned(), fixture_path.to_owned());
        let (mode_name, label_prefix) = (mode_name.to_owned(), label_prefix.map(str::to_owned));
        self.call("distribute", move |services| async move {
            handlers::distribute::distribute(
                &services,
                venue_id,
                host_node_id,
                host_socket,
                fixture_path,
                mode_name,
                count,
                layout,
                label_prefix,
            )
            .await
        })
    }

    pub fn move_light(
        &self,
        venue_id: &str,
        node_id: &str,
        host: Option<(&str, &str)>,
        layout: DistributeLayout,
    ) -> impl Future<Output = Result<PlacementReport, LibraryError>> + use<> {
        let (host_node_id, host_socket) = match host {
            Some((node, socket)) => (Some(node.to_owned()), socket.to_owned()),
            None => (None, luma_scene::venue::FLOOR_SOCKET.to_owned()),
        };
        let (venue_id, node_id) = (venue_id.to_owned(), node_id.to_owned());
        self.call("move_light", move |services| async move {
            handlers::distribute::move_light(
                &services,
                venue_id,
                node_id,
                host_node_id,
                host_socket,
                layout,
            )
            .await
        })
    }

    pub fn redistribute(
        &self,
        venue_id: &str,
        member_node_id: &str,
        count: usize,
        layout: DistributeLayout,
    ) -> impl Future<Output = Result<DistributeReport, LibraryError>> + use<> {
        let (venue_id, member_node_id) = (venue_id.to_owned(), member_node_id.to_owned());
        self.call("redistribute", move |services| async move {
            handlers::distribute::redistribute(&services, venue_id, member_node_id, count, layout)
                .await
        })
    }
}

/// Rebuilt on venue change, never per frame: geometry is what a venue *is*,
/// and only the light state on top of it moves (spec §2.2).
pub struct Rig {
    /// Every patched fixture, in patch order.
    pub fixtures: Vec<PatchedFixture>,
    /// A node's id
    /// is the thing it stands for, so a fixture node's id is its `fixtures`
    /// row id and a fixture nobody has placed simply has no node here.
    pub venue: ResolvedVenue,
    /// Keyed by `fixture_path`; a path whose bundle no longer resolves is
    /// absent rather than an error.
    pub definitions: HashMap<String, FixtureDefinition>,
    /// What kind of room this is and how far up its one dial is — the venue's
    /// own truth, and the only thing that says how the picture is lit.
    pub environment: VenueEnvironment,
    /// How hazy this room is and what its haze looks like — venue truth beside
    /// [`Self::environment`], off the same venue row, and for the same reason:
    /// the atmosphere is part of the picture, not of whoever is looking at it.
    pub haze: VenueHaze,
    /// [`Self::venue`] is the same graph *solved*, and a solve throws the
    /// relations away: it answers where a node is, never which socket met
    /// which. The builder needs both — the pose to draw and the socket to
    /// click — so the two arrive together rather than as a second fetch that
    /// could disagree with the first.
    pub rows: VenueGraphRows,
    pub lasers: luma_lib::laser::LaserRig,
}

impl Rig {
    /// The root node is the room
    /// itself, so a venue with only that is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fixtures.is_empty() && self.venue.nodes.len() <= 1
    }
}
