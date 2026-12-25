//! Import of a city from OpenStreetMap and elevation tiles.

pub mod buildings;
pub mod dem_terrarium;
pub mod error;
pub mod graph_builder;
pub mod osm_overpass;
pub mod osm_pbf;
pub mod osm_raw;
pub mod osm_transit;
pub mod progress;
pub mod water;

pub use error::IngestError;
pub use osm_transit::{fetch_osm_transit_routes, OsmTransitRouteDraft};
pub use progress::{CancelFlag, IngestProgress, IngestStage, ProgressSink};

use crate::buildings::extract_buildings_and_pois;
use crate::dem_terrarium::{build_dem_grid, flat_dem_grid};
use crate::graph_builder::build_road_graph;
use crate::osm_overpass::fetch_overpass;
use crate::osm_pbf::parse_osm_pbf;
use crate::osm_raw::OsmRawData;
use crate::water::extract_water_bodies;
use city_store::{CachedCitySummary, CityStore};
use core_types::{BBox, CityMeta, CityWorld, DemGrid, LocalProj, StageTiming};
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// Marks the source of cities whose terrain is flat because there was no elevation data.
pub const NO_ELEVATION: &str = " without elevation";

/// Streets this far outside of the selected area are imported as well.
pub const DEFAULT_BUFFER_METERS: f64 = 500.0;

#[derive(Debug, Clone)]
pub struct IngestOptions {
    pub name: String,
    pub bbox: BBox,
    pub buffer_meters: f64,
    pub fetch_dem: bool,
    pub include_buildings: bool,
}

impl IngestOptions {
    pub fn new(name: impl Into<String>, bbox: BBox) -> Self {
        Self {
            name: name.into(),
            bbox,
            buffer_meters: DEFAULT_BUFFER_METERS,
            fetch_dem: true,
            include_buildings: true,
        }
    }
}

#[derive(Debug)]
pub struct IngestOutput {
    pub world: CityWorld,
    pub summary: CachedCitySummary,
    pub timings: Vec<StageTiming>,
}

/// Source of the OSM data.
enum OsmSource<'a> {
    Overpass,
    Pbf(&'a Path),
}

/// Downloads a city from the Overpass API and stores it as a `.city` bundle.
pub fn ingest_from_overpass(
    store: &CityStore,
    opts: &IngestOptions,
    cancel: &CancelFlag,
    progress: Option<ProgressSink>,
) -> Result<IngestOutput, IngestError> {
    ingest(store, OsmSource::Overpass, opts, cancel, progress)
}

/// Reads a city from a local `.osm.pbf` file and stores it as a `.city` bundle.
pub fn ingest_from_pbf(
    store: &CityStore,
    pbf_path: &Path,
    opts: &IngestOptions,
    cancel: &CancelFlag,
    progress: Option<ProgressSink>,
) -> Result<IngestOutput, IngestError> {
    ingest(store, OsmSource::Pbf(pbf_path), opts, cancel, progress)
}

fn ingest(
    store: &CityStore,
    source: OsmSource,
    opts: &IngestOptions,
    cancel: &CancelFlag,
    progress: Option<ProgressSink>,
) -> Result<IngestOutput, IngestError> {
    let mut stages = Stages {
        progress,
        cancel,
        timings: Vec::new(),
    };
    let buffered_bbox = opts.bbox.expand_meters(opts.buffer_meters);
    let proj = LocalProj::from_origin(opts.bbox.center());
    let cache = store.tile_cache();

    let dem = stages.run(IngestStage::FetchingDem, "dem_fetch", || {
        build_dem_grid(&buffered_bbox, &proj, cache, cancel, opts.fetch_dem)
    })?;
    let has_dem = dem.is_some();
    let dem = dem.unwrap_or_else(|| flat_dem_grid(&buffered_bbox, &proj));
    let (raw, mut source) = match source {
        OsmSource::Overpass => {
            let raw = stages.run(IngestStage::FetchingOsm, "osm_overpass", || {
                fetch_overpass(&buffered_bbox, cache, cancel, opts.include_buildings)
            })?;
            (raw, "overpass".to_string())
        }
        OsmSource::Pbf(path) => {
            let raw = stages.run(IngestStage::ParsingPbf, "osm_pbf", || {
                parse_osm_pbf(path, &buffered_bbox, cancel)
            })?;
            let file = path.file_name().and_then(|s| s.to_str());
            (raw, format!("pbf:{}", file.unwrap_or("local")))
        }
    };
    if !has_dem {
        source.push_str(NO_ELEVATION);
    }
    let world = compile(&mut stages, opts, buffered_bbox, proj, dem, raw, source)?;
    let summary = stages.run(IngestStage::SavingBundle, "save_bundle", || {
        Ok(store.save_city(&world)?)
    })?;
    stages.report(IngestStage::Completed);
    Ok(IngestOutput {
        world,
        summary,
        timings: stages.timings,
    })
}

fn compile(
    stages: &mut Stages,
    opts: &IngestOptions,
    buffered_bbox: BBox,
    proj: LocalProj,
    dem: DemGrid,
    raw: OsmRawData,
    source: String,
) -> Result<CityWorld, IngestError> {
    let (graph, geometry, gateways) =
        stages.run(IngestStage::BuildingGraph, "build_graph", || {
            build_road_graph(&raw, &proj, &dem, &opts.bbox, &buffered_bbox)
        })?;
    let (buildings, pois) = stages.run(
        IngestStage::ClassifyingBuildings,
        "classify_buildings",
        || Ok(extract_buildings_and_pois(&raw, &proj)),
    )?;
    let water_bodies = stages.run(IngestStage::ExtractingWater, "extract_water", || {
        Ok(extract_water_bodies(&raw, &proj))
    })?;
    let created_unix_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    Ok(CityWorld {
        meta: CityMeta {
            id: Uuid::new_v4(),
            name: opts.name.clone(),
            bbox: opts.bbox,
            buffered_bbox,
            proj,
            area_km2: opts.bbox.area_km2(),
            created_unix_s,
            source,
        },
        graph,
        geometry,
        dem,
        buildings,
        pois,
        water_bodies,
        gateways,
    })
}

/// Reports, times and cancels the stages of an import.
struct Stages<'a> {
    progress: Option<ProgressSink>,
    cancel: &'a CancelFlag,
    timings: Vec<StageTiming>,
}

impl Stages<'_> {
    fn run<T>(
        &mut self,
        stage: IngestStage,
        name: &str,
        work: impl FnOnce() -> Result<T, IngestError>,
    ) -> Result<T, IngestError> {
        if self.cancel.is_cancelled() {
            return Err(IngestError::Cancelled);
        }
        self.report(stage);
        let start = Instant::now();
        let result = work()?;
        self.timings.push(StageTiming {
            stage: name.into(),
            duration_ms: start.elapsed().as_secs_f64() * 1000.0,
        });
        Ok(result)
    }

    fn report(&self, stage: IngestStage) {
        if let Some(sink) = &self.progress {
            let (fraction, message) = stage.describe();
            sink(IngestProgress {
                stage,
                fraction,
                message: message.into(),
            });
        }
    }
}
