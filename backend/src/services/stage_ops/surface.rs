//! A point on a model, in the same frame as its imported vertices.
use super::*;
use luma_scene::mesh::Glb;
use luma_scene::venue::{place_on, LocalTransform};

struct Hit {
    point: DVec3,
    normal: DVec3,
}

fn nearest(glb: &Glb, placement: glam::Mat4, near: DVec3) -> Option<Hit> {
    let mut best = None;
    let mut distance = f64::INFINITY;
    for (node, world) in glb
        .nodes
        .iter()
        .zip(glb.world_matrices(placement, &HashMap::new()))
    {
        let world = world.as_dmat4();
        let sign = world.determinant().signum();
        for &index in &node.primitives {
            let mesh = &glb.primitives[index];
            for tri in mesh.indices.chunks_exact(3) {
                let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| {
                    let p = glam::Vec3::from(mesh.vertices[i as usize].position);
                    world.transform_point3(p.as_dvec3())
                });
                let Some(n) = (b - a).cross(c - a).try_normalize() else {
                    continue;
                };
                // Project onto the plane. Outside the face the nearest point
                // lies on one of the edges, including its two endpoints.
                let height = (near - a).dot(n);
                if height * height >= distance {
                    continue;
                }
                let edges = [(a, b), (b, c), (c, a)];
                let point = if edges
                    .iter()
                    .all(|&(p, q)| (q - p).cross(near - p).dot(n) >= 0.0)
                {
                    near - n * height
                } else {
                    edges
                        .map(|(p, q)| {
                            let d = q - p;
                            p + d * ((near - p).dot(d) / d.length_squared()).clamp(0.0, 1.0)
                        })
                        .into_iter()
                        .min_by(|p, q| {
                            p.distance_squared(near)
                                .total_cmp(&q.distance_squared(near))
                        })
                        .unwrap()
                };
                let d = point.distance_squared(near);
                if d < distance {
                    distance = d;
                    best = Some(Hit {
                        point,
                        normal: n * sign,
                    });
                }
            }
        }
    }
    best
}

impl Stage<'_> {
    pub(crate) async fn surface(
        &self,
        files: &VenueFiles,
        id: &str,
        near: [f64; 3],
        attach: Option<&str>,
    ) -> Result<([f64; 3], [f64; 3], Option<PlacementReport>)> {
        let mut access = self.read().await?;
        let owner = access.principal().to_owned();
        let graph = venue_graph::graph(&mut access).await?;
        drop(access);
        let model = |graph: &VenueGraph| {
            graph
                .node(id)
                .filter(|node| node.kind == NodeKind::Piece)
                .and_then(Node::asset)
                .and_then(|asset| match asset {
                    AssetRef::Model(r) => Some(r),
                    _ => None,
                })
        };
        let Some(reference) = model(&graph) else {
            return Err(StageError::Refused(
                "Choose an imported model in this venue".into(),
            ));
        };
        let supply = venue_graph::sockets(self.resources_root)?;
        let frame = |graph: &VenueGraph| {
            luma_scene::venue::resolve(graph, supply)
                .pose(id)
                .map(|p| p.world)
        };
        let world =
            frame(&graph).ok_or_else(|| StageError::Refused("Model has no placement".into()))?;
        let near = world
            .inverse()
            .transform_point3(build::three_from_facade(near.into()));
        let (mut models, _) = load_models(
            files,
            self.venue_id,
            BTreeSet::from([reference.file.clone()]),
        )
        .await;
        let glb = models
            .remove(&reference.file)
            .flatten()
            .ok_or_else(|| StageError::Refused("The model could not be read".into()))?;
        let placement = reference.placement.matrix();
        let hit = tokio::task::spawn_blocking(move || nearest(&glb, placement, near))
            .await
            .map_err(|e| StageError::Internal(e.to_string()))?
            .ok_or_else(|| StageError::Refused("No surface on this model".into()))?;
        let report = if let Some(light) = attach {
            let mut access = self.write().await?;
            let now = venue_graph::graph(&mut access).await?;
            if access.principal() != owner
                || model(&now).as_ref() != Some(&reference)
                || frame(&now) != Some(world)
            {
                return Err(StageError::Refused(
                    "The model changed during the snap".into(),
                ));
            }
            let node = now
                .node(light)
                .filter(|n| n.kind == NodeKind::Fixture)
                .ok_or_else(|| StageError::Refused("Choose a fixture in this venue".into()))?;
            let clamp = supply
                .sockets(node)
                .into_iter()
                .find(|s| s.name == luma_scene::catalog::FIXTURE_CLAMP_SOCKET)
                .ok_or_else(|| StageError::Refused("No fixture clamp".into()))?;
            let mount = ResolvedSocket::from_frame(
                "surface",
                SocketType::TrussFace,
                hit.point,
                hit.normal,
                if hit.normal.y.abs() < 0.99 {
                    DVec3::Y.cross(hit.normal)
                } else {
                    DVec3::X
                },
            );
            let pose = place_on(
                DMat4::IDENTITY,
                &mount,
                &clamp,
                node.kind,
                SurfacePlacement::FLUSH,
            );
            let local = LocalTransform::from_matrix(pose)
                .map_err(|e| StageError::Refused(e.to_string()))?;
            Some(self.rehang_in(access, light, Edge::free(id, local)).await?)
        } else {
            None
        };
        Ok((
            build::facade_from_three(world.transform_point3(hit.point)).to_array(),
            build::facade_from_three(world.transform_vector3(hit.normal)).to_array(),
            report,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn closest_triangle_includes_edges_and_mirrored_normals() {
        let mesh = Glb::solid(
            luma_scene::mesh::box_mesh(glam::Vec3::ONE),
            Default::default(),
        );
        let mirror = glam::Mat4::from_scale(glam::vec3(-4., 2., 1.));
        let face = nearest(&mesh, mirror, DVec3::new(3., 0.1, 0.2)).unwrap();
        assert!(face.point.abs_diff_eq(DVec3::new(2., 0.1, 0.2), 1e-8));
        assert_eq!(face.normal, DVec3::X);
        let edge = nearest(&mesh, mirror, DVec3::new(-4., 4., 0.)).unwrap();
        assert_eq!(edge.point, DVec3::new(-2., 1., 0.));
    }
}
