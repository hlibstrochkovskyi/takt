pub mod catalog;
pub mod city_bundle;
pub mod error;
pub mod tile_cache;

pub use catalog::{CachedCitySummary, CityCatalog};
pub use city_bundle::{
    load_city_bundle, load_city_meta, save_city_bundle, BUNDLE_FORMAT_VERSION, BUNDLE_MAGIC,
};
pub use error::StoreError;
pub use tile_cache::{fnv1a64, TileCache};

use core_types::CityWorld;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Unified local storage manager: `.city` compiled bundles, SQLite catalog, and raw tile cache.
#[derive(Debug, Clone)]
pub struct CityStore {
    root: PathBuf,
    tile_cache: TileCache,
}

impl CityStore {
    pub fn open_default() -> Result<Self, StoreError> {
        let base = dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("urban-sim");
        Self::open(base)
    }

    pub fn open(root: impl AsRef<Path>) -> Result<Self, StoreError> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(root.join("cities"))?;
        let tile_cache = TileCache::new(root.join("raw_cache"))?;
        // Ensure catalog schema is initialized eagerly
        let _ = CityCatalog::open(&root.join("catalog.sqlite"))?;
        Ok(Self { root, tile_cache })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn tile_cache(&self) -> &TileCache {
        &self.tile_cache
    }

    fn catalog(&self) -> Result<CityCatalog, StoreError> {
        CityCatalog::open(&self.root.join("catalog.sqlite"))
    }

    pub fn bundle_path_for(&self, city_id: Uuid) -> PathBuf {
        self.root.join("cities").join(format!("{city_id}.city"))
    }

    fn new_generation_bundle_path(&self, city_id: Uuid) -> PathBuf {
        let gen = Uuid::new_v4().simple();
        self.root
            .join("cities")
            .join(format!("{city_id}.{gen}.city"))
    }

    pub fn save_city(&self, world: &CityWorld) -> Result<CachedCitySummary, StoreError> {
        let catalog = self.catalog()?;
        let previous_path = catalog.get_bundle_path(world.meta.id).ok();
        let new_path = self.new_generation_bundle_path(world.meta.id);
        let size = save_city_bundle(&new_path, world)?;
        if let Err(err) = catalog.upsert_city(world, &new_path, size) {
            let _ = fs::remove_file(&new_path);
            return Err(err);
        }
        if let Some(old_path) = previous_path {
            if old_path != new_path {
                let _ = fs::remove_file(old_path);
            }
        }
        Ok(CachedCitySummary {
            id: world.meta.id,
            name: world.meta.name.clone(),
            bbox: world.meta.bbox,
            area_km2: world.meta.area_km2,
            num_nodes: world.graph.num_nodes() as u32,
            num_edges: world.graph.num_edges() as u32,
            num_buildings: world.buildings.len() as u32,
            num_water_bodies: world.water_bodies.len() as u32,
            num_gateways: world.gateways.len() as u32,
            min_elev_m: world.dem.min_elev_m,
            max_elev_m: world.dem.max_elev_m,
            file_size_bytes: size,
            format_version: BUNDLE_FORMAT_VERSION,
            source: world.meta.source.clone(),
            created_unix_s: world.meta.created_unix_s,
            bundle_path: new_path.to_string_lossy().to_string(),
        })
    }

    pub fn list_cities(&self) -> Result<Vec<CachedCitySummary>, StoreError> {
        self.catalog()?.list_cities()
    }

    pub fn load_city(&self, city_id: Uuid) -> Result<CityWorld, StoreError> {
        let path = self.catalog()?.get_bundle_path(city_id)?;
        load_city_bundle(&path)
    }

    pub fn delete_city(&self, city_id: Uuid) -> Result<(), StoreError> {
        if let Some(path) = self.catalog()?.delete_city(city_id)? {
            let _ = fs::remove_file(path);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::synthetic::build_steep_hill_city;

    #[test]
    fn roundtrip_bundle_catalog_and_corruption_detection() {
        let tmp = std::env::temp_dir().join(format!("urban_sim_store_test_{}", Uuid::new_v4()));
        let store = CityStore::open(&tmp).unwrap();

        let mut city = build_steep_hill_city();
        city.meta.id = Uuid::new_v4();
        let summary = store.save_city(&city).unwrap();
        assert_eq!(summary.num_nodes as usize, city.graph.num_nodes());
        assert_eq!(summary.num_edges as usize, city.graph.num_edges());
        assert!(summary.file_size_bytes > 0);

        let listed = store.list_cities().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, city.meta.id);

        let bundle_path = PathBuf::from(&summary.bundle_path);
        let meta_only = load_city_meta(&bundle_path).unwrap();
        assert_eq!(meta_only.name, city.meta.name);

        let loaded = store.load_city(city.meta.id).unwrap();
        assert_eq!(loaded.graph.num_nodes(), city.graph.num_nodes());
        assert_eq!(loaded.graph.edge_grade_pct, city.graph.edge_grade_pct);
        assert_eq!(loaded.dem.elevations_m, city.dem.elevations_m);

        // Corrupt a byte in the payload and verify checksum catches it
        let mut bytes = fs::read(&bundle_path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        fs::write(&bundle_path, &bytes).unwrap();
        assert!(load_city_bundle(&bundle_path).is_err());

        store.delete_city(city.meta.id).unwrap();
        assert!(store.list_cities().unwrap().is_empty());
        let _ = fs::remove_dir_all(&tmp);
    }
}
