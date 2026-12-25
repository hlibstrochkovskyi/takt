//! Small artificial cities for tests and for a first look at the app without a download.

use crate::geo::{BBox, LocalProj, LonLat, MetersXY};
use crate::graph::{build_csr_graph, AccessMask, EdgeFlags, NodeFlags, RawDirectedEdge, RoadClass};
use crate::ids::{BuildingId, GatewayId, NodeId, PoiId, WaterId};
use crate::world::{
    BuildingRecord, BuildingUse, CityMeta, CityWorld, DemGrid, GatewayPortal, InferenceTier,
    PoiKind, PoiRecord, WaterBody,
};
use uuid::Uuid;

/// Height of the cities without hills.
const GROUND_M: f32 = 100.0;

/// Square grid of `n` by `n` junctions around the origin.
#[derive(Clone, Copy)]
struct Grid {
    n: usize,
    block_m: f32,
}

impl Grid {
    fn half_m(self) -> f32 {
        0.5 * ((self.n - 1) as f32) * self.block_m
    }

    /// Position of a row and a column, which may lie between the junctions.
    fn at(self, row: f32, column: f32) -> MetersXY {
        MetersXY::new(
            column * self.block_m - self.half_m(),
            row * self.block_m - self.half_m(),
        )
    }

    /// Row and column of every junction, in the order of the node numbers.
    fn junctions(self) -> impl Iterator<Item = (usize, usize)> {
        (0..self.n).flat_map(move |row| (0..self.n).map(move |column| (row, column)))
    }

    fn node(self, row: usize, column: usize) -> NodeId {
        NodeId::new((row * self.n + column) as u32)
    }

    fn position(self, node: NodeId) -> MetersXY {
        self.at(
            (node.as_usize() / self.n) as f32,
            (node.as_usize() % self.n) as f32,
        )
    }

    /// Traffic lights at every other junction, and entrances at the ends of the two main streets.
    fn node_flags(self, row: usize, column: usize) -> NodeFlags {
        let on_border = [row, column].iter().any(|&i| i == 0 || i == self.n - 1);
        let on_main_street = row == self.n / 2 || column == self.n / 2;
        if on_border && on_main_street {
            NodeFlags::GATEWAY
        } else if !on_border && row.is_multiple_of(2) && column.is_multiple_of(2) {
            NodeFlags::SIGNALIZED
        } else {
            NodeFlags::empty()
        }
    }

    fn streets(self) -> Vec<RawDirectedEdge> {
        let mut edges = Vec::new();
        for (row, column) in self.junctions() {
            let from = self.node(row, column);
            if column + 1 < self.n {
                let class = if row == self.n / 2 {
                    RoadClass::Primary
                } else {
                    RoadClass::Secondary
                };
                let access =
                    AccessMask::CAR | AccessMask::BUS | AccessMask::TRAM | AccessMask::WALK;
                let to = self.node(row, column + 1);
                self.add_street(
                    &mut edges,
                    [from, to],
                    class,
                    access,
                    format!("Avenue {row}"),
                );
            }
            if row + 1 < self.n {
                let class = if column == self.n / 2 {
                    RoadClass::Primary
                } else {
                    RoadClass::Tertiary
                };
                let access = AccessMask::CAR | AccessMask::BUS | AccessMask::WALK;
                let to = self.node(row + 1, column);
                self.add_street(
                    &mut edges,
                    [from, to],
                    class,
                    access,
                    format!("Street {column}"),
                );
            }
        }
        edges
    }

    /// Adds both directions of a street between two junctions.
    fn add_street(
        self,
        edges: &mut Vec<RawDirectedEdge>,
        [a, b]: [NodeId; 2],
        road_class: RoadClass,
        access: AccessMask,
        name: String,
    ) {
        let pair = (edges.len() / 2) as u64 + 1;
        let lanes = road_class.default_lanes_per_dir();
        for (direction, (source, target)) in [(a, b), (b, a)].into_iter().enumerate() {
            edges.push(RawDirectedEdge {
                source,
                target,
                points_xy: vec![self.position(source), self.position(target)],
                points_elev_m: vec![GROUND_M, GROUND_M],
                lanes,
                max_speed_mps: road_class.default_speed_kmh() / 3.6,
                road_class,
                access,
                osm_layer: 0,
                flags: EdgeFlags::empty(),
                width_m: road_class.default_width_m(lanes),
                name: Some(name.clone()),
                pair_id: Some(pair),
                sort_key: (pair as i64, 0, direction as u8),
            });
        }
    }

    /// One building per block: offices in the centre, homes around it.
    fn buildings(self) -> Vec<BuildingRecord> {
        let blocks = self
            .junctions()
            .filter(|&(r, c)| r + 1 < self.n && c + 1 < self.n);
        let building = |(i, (row, column)): (usize, (usize, usize))| {
            let centroid = self.at(row as f32 + 0.5, column as f32 + 0.5);
            let from_center = (centroid.x * centroid.x + centroid.y * centroid.y).sqrt();
            let (use_type, levels, height_m, footprint_area_m2) =
                if from_center < self.block_m * 1.6 {
                    (BuildingUse::Office, 10.0, 36.0, 1800.0)
                } else {
                    (BuildingUse::Residential, 5.0, 15.0, 900.0)
                };
            BuildingRecord {
                id: BuildingId::new(i as u32),
                centroid,
                footprint_area_m2,
                height_m,
                levels,
                use_type,
                tier: InferenceTier::ExplicitTag,
            }
        };
        blocks.enumerate().map(building).collect()
    }

    fn gateways(self) -> Vec<GatewayPortal> {
        let entrances = self
            .junctions()
            .filter(|&(r, c)| self.node_flags(r, c).contains(NodeFlags::GATEWAY));
        let gateway = |(i, (row, column)): (usize, (usize, usize))| {
            let node = self.node(row, column);
            GatewayPortal {
                id: GatewayId::new(i as u32),
                node,
                xy: self.position(node),
                road_class: RoadClass::Primary,
                inflow_weight: 1.0,
                is_inbound: true,
                is_outbound: true,
            }
        };
        entrances.enumerate().map(gateway).collect()
    }
}

/// Flat city with a square street grid of `grid_n` by `grid_n` junctions, `block_m` apart.
pub fn build_grid_city(grid_n: usize, block_m: f32) -> CityWorld {
    assert!(grid_n >= 2);
    let grid = Grid { n: grid_n, block_m };
    let nodes = grid
        .junctions()
        .map(|(r, c)| grid.position(grid.node(r, c)))
        .collect();
    let flags = grid
        .junctions()
        .map(|(r, c)| grid.node_flags(r, c))
        .collect();
    let heights = vec![GROUND_M; grid_n * grid_n];
    let (graph, geometry) =
        build_csr_graph(nodes, heights, flags, grid.streets()).expect("the grid is a valid graph");

    let half = grid.half_m();
    let proj = LocalProj::from_origin(LonLat::new(14.42, 50.08));
    let sw = proj.to_lon_lat(MetersXY::new(-half, -half));
    let ne = proj.to_lon_lat(MetersXY::new(half, half));
    let bbox = BBox::new(sw.lon, sw.lat, ne.lon, ne.lat).expect("the grid has an area");
    let size = half * 2.0 + 100.0;
    CityWorld {
        meta: CityMeta {
            id: Uuid::nil(),
            name: format!("Synthetic Grid {grid_n}x{grid_n}"),
            bbox,
            buffered_bbox: bbox,
            proj,
            area_km2: bbox.area_km2(),
            created_unix_s: 0,
            source: "synthetic".into(),
        },
        graph,
        geometry,
        dem: DemGrid::flat(-half - 50.0, -half - 50.0, size, size, GROUND_M),
        buildings: grid.buildings(),
        pois: Vec::new(),
        water_bodies: Vec::new(),
        gateways: grid.gateways(),
    }
}

/// Gives a city the heights of a function, sampled on a square grid around the origin.
fn raise_terrain(city: &mut CityWorld, cells: u32, cell_m: f32, height: impl Fn(f32, f32) -> f32) {
    let start = -0.5 * cells as f32 * cell_m;
    let position = |i: u32| start + i as f32 * cell_m;
    let heights = (0..cells)
        .flat_map(|row| (0..cells).map(move |column| (position(column), position(row))))
        .map(|(x, y)| height(x, y))
        .collect();
    let dem = DemGrid::new(start, start, cell_m, cells, cells, heights).expect("a valid grid");

    for (elevation, xy) in city.graph.node_elev_m.iter_mut().zip(&city.graph.node_xy) {
        *elevation = dem.sample(*xy);
    }
    let geometry = &mut city.geometry;
    for (elevation, xy) in geometry.points_elev_m.iter_mut().zip(&geometry.points_xy) {
        *elevation = dem.sample(*xy);
    }
    for e in 0..city.graph.num_edges() {
        let first = geometry.point_offsets[e] as usize;
        let last = geometry.point_offsets[e + 1] as usize - 1;
        let climb = geometry.points_elev_m[last] - geometry.points_elev_m[first];
        let grade = climb / city.graph.edge_length_m[e] * 100.0;
        city.graph.edge_grade_pct[e] = grade;
        city.graph.edge_max_grade_pct[e] = grade.abs();
    }
    city.dem = dem;
}

/// Bell-shaped hill.
fn hill(x: f32, y: f32, center: (f32, f32), height_m: f32, width_m: f32) -> f32 {
    let squared = (x - center.0).powi(2) + (y - center.1).powi(2);
    height_m * (-squared / (2.0 * width_m * width_m)).exp()
}

/// City on a hill that is too steep for trams.
pub fn build_steep_hill_city() -> CityWorld {
    let mut city = build_grid_city(6, 200.0);
    city.meta.name = "Synthetic Steep Hill".into();
    raise_terrain(&mut city, 30, 50.0, |x, y| {
        GROUND_M + hill(x, y, (0.0, 0.0), 80.0, 220.0)
    });
    city
}

/// City on both sides of a river that is 150 m wide.
pub fn build_river_city() -> CityWorld {
    let mut city = build_grid_city(6, 250.0);
    city.meta.name = "Synthetic River City".into();
    let bank = [
        (-75.0, -900.0),
        (75.0, -900.0),
        (75.0, 900.0),
        (-75.0, 900.0),
    ];
    city.water_bodies.push(WaterBody {
        id: WaterId::new(0),
        outer_ring: bank.map(|(x, y)| MetersXY::new(x, y)).to_vec(),
        bbox_min: MetersXY::new(-75.0, -900.0),
        bbox_max: MetersXY::new(75.0, 900.0),
        is_river: true,
    });
    city
}

/// Invented city of 9 km² with a river, two hills and a few destinations, for trying out the app.
pub fn build_demo_sandbox_city() -> CityWorld {
    let mut city = build_grid_city(10, 320.0);
    // Always the same id, so that opening it again does not add another city to the list.
    city.meta.id = Uuid::from_u128(0xD3A0_5A1D_B0C1_4000_8000_0000_0000_0001);
    city.meta.name = "Demo River & Hills (Prague)".into();
    city.meta.source = "demo-sandbox".into();

    let river_x = |y: f32| -60.0 * (y / 900.0).sin();
    raise_terrain(&mut city, 64, 55.0, |x, y| {
        let west = hill(x, y, (-820.0, 120.0), 68.0, 440.0);
        let east = hill(x, y, (900.0, -260.0), 44.0, 520.0);
        let valley = -12.0 * (-((x - river_x(y)) / 150.0).powi(2)).exp();
        190.0 + west + east + valley
    });

    let along = || (-10..=10).map(|step| step as f32 * 160.0);
    let left = along().map(|y| MetersXY::new(river_x(y) - 85.0, y));
    let right = along().rev().map(|y| MetersXY::new(river_x(y) + 85.0, y));
    city.water_bodies.push(WaterBody {
        id: WaterId::new(0),
        outer_ring: left.chain(right).collect(),
        bbox_min: MetersXY::new(-160.0, -1600.0),
        bbox_max: MetersXY::new(160.0, 1600.0),
        is_river: true,
    });

    let destinations = [
        ("Central Station", PoiKind::TransitHub, 3.5, (320.0, 0.0)),
        (
            "West Hill University",
            PoiKind::University,
            2.8,
            (-640.0, 320.0),
        ),
        (
            "Metropolitan Hospital",
            PoiKind::Hospital,
            2.4,
            (640.0, -640.0),
        ),
        ("North Market Square", PoiKind::Mall, 2.6, (160.0, 640.0)),
        ("Riverside Arena", PoiKind::Stadium, 2.2, (-960.0, -640.0)),
    ];
    city.pois = destinations
        .into_iter()
        .enumerate()
        .map(|(i, (name, kind, weight, (x, y)))| PoiRecord {
            id: PoiId::new(i as u32),
            xy: MetersXY::new(x, y),
            kind,
            weight,
            name: Some(name.into()),
        })
        .collect();
    city
}
