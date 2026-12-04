use crate::city_bundle::BUNDLE_FORMAT_VERSION;
use crate::error::StoreError;
use core_types::{BBox, CityWorld};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedCitySummary {
    pub id: Uuid,
    pub name: String,
    pub bbox: BBox,
    pub area_km2: f64,
    pub num_nodes: u32,
    pub num_edges: u32,
    pub num_buildings: u32,
    pub num_water_bodies: u32,
    pub num_gateways: u32,
    pub min_elev_m: f32,
    pub max_elev_m: f32,
    pub file_size_bytes: u64,
    pub format_version: u32,
    pub source: String,
    pub created_unix_s: i64,
    pub bundle_path: String,
}

/// Local SQLite catalog indexing compiled `.city` bundles and future scenario trees.
pub struct CityCatalog {
    conn: Connection,
}

impl CityCatalog {
    pub fn open(db_path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS cities (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                min_lon REAL NOT NULL,
                min_lat REAL NOT NULL,
                max_lon REAL NOT NULL,
                max_lat REAL NOT NULL,
                area_km2 REAL NOT NULL,
                num_nodes INTEGER NOT NULL,
                num_edges INTEGER NOT NULL,
                num_buildings INTEGER NOT NULL,
                num_water_bodies INTEGER NOT NULL,
                num_gateways INTEGER NOT NULL,
                min_elev_m REAL NOT NULL,
                max_elev_m REAL NOT NULL,
                file_size_bytes INTEGER NOT NULL,
                format_version INTEGER NOT NULL,
                source TEXT NOT NULL,
                created_unix_s INTEGER NOT NULL,
                bundle_path TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS scenarios (
                id TEXT PRIMARY KEY,
                city_id TEXT NOT NULL REFERENCES cities(id) ON DELETE CASCADE,
                parent_id TEXT REFERENCES scenarios(id) ON DELETE SET NULL,
                name TEXT NOT NULL,
                created_unix_s INTEGER NOT NULL,
                payload_blob BLOB NOT NULL
            );
            ",
        )?;
        Ok(Self { conn })
    }

    pub fn upsert_city(
        &self,
        world: &CityWorld,
        bundle_path: &Path,
        file_size_bytes: u64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            "
            INSERT INTO cities (
                id, name, min_lon, min_lat, max_lon, max_lat, area_km2,
                num_nodes, num_edges, num_buildings, num_water_bodies, num_gateways,
                min_elev_m, max_elev_m, file_size_bytes, format_version,
                source, created_unix_s, bundle_path
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
            ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                min_lon = excluded.min_lon,
                min_lat = excluded.min_lat,
                max_lon = excluded.max_lon,
                max_lat = excluded.max_lat,
                area_km2 = excluded.area_km2,
                num_nodes = excluded.num_nodes,
                num_edges = excluded.num_edges,
                num_buildings = excluded.num_buildings,
                num_water_bodies = excluded.num_water_bodies,
                num_gateways = excluded.num_gateways,
                min_elev_m = excluded.min_elev_m,
                max_elev_m = excluded.max_elev_m,
                file_size_bytes = excluded.file_size_bytes,
                format_version = excluded.format_version,
                source = excluded.source,
                created_unix_s = excluded.created_unix_s,
                bundle_path = excluded.bundle_path
            ",
            params![
                world.meta.id.to_string(),
                world.meta.name,
                world.meta.bbox.min_lon,
                world.meta.bbox.min_lat,
                world.meta.bbox.max_lon,
                world.meta.bbox.max_lat,
                world.meta.area_km2,
                world.graph.num_nodes() as i64,
                world.graph.num_edges() as i64,
                world.buildings.len() as i64,
                world.water_bodies.len() as i64,
                world.gateways.len() as i64,
                world.dem.min_elev_m as f64,
                world.dem.max_elev_m as f64,
                file_size_bytes as i64,
                BUNDLE_FORMAT_VERSION as i64,
                world.meta.source,
                world.meta.created_unix_s,
                bundle_path.to_string_lossy().to_string(),
            ],
        )?;
        Ok(())
    }

    pub fn list_cities(&self) -> Result<Vec<CachedCitySummary>, StoreError> {
        let mut stmt = self.conn.prepare(
            "
            SELECT
                id, name, min_lon, min_lat, max_lon, max_lat, area_km2,
                num_nodes, num_edges, num_buildings, num_water_bodies, num_gateways,
                min_elev_m, max_elev_m, file_size_bytes, format_version,
                source, created_unix_s, bundle_path
            FROM cities
            ORDER BY created_unix_s DESC, name ASC
            ",
        )?;
        let rows = stmt.query_map([], |row| {
            let id_str: String = row.get(0)?;
            let id = Uuid::parse_str(&id_str).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?;
            Ok(CachedCitySummary {
                id,
                name: row.get(1)?,
                bbox: BBox {
                    min_lon: row.get(2)?,
                    min_lat: row.get(3)?,
                    max_lon: row.get(4)?,
                    max_lat: row.get(5)?,
                },
                area_km2: row.get(6)?,
                num_nodes: row.get::<_, i64>(7)? as u32,
                num_edges: row.get::<_, i64>(8)? as u32,
                num_buildings: row.get::<_, i64>(9)? as u32,
                num_water_bodies: row.get::<_, i64>(10)? as u32,
                num_gateways: row.get::<_, i64>(11)? as u32,
                min_elev_m: row.get::<_, f64>(12)? as f32,
                max_elev_m: row.get::<_, f64>(13)? as f32,
                file_size_bytes: row.get::<_, i64>(14)? as u64,
                format_version: row.get::<_, i64>(15)? as u32,
                source: row.get(16)?,
                created_unix_s: row.get(17)?,
                bundle_path: row.get(18)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_bundle_path(&self, city_id: Uuid) -> Result<PathBuf, StoreError> {
        let mut stmt = self
            .conn
            .prepare("SELECT bundle_path FROM cities WHERE id = ?1")?;
        let mut rows = stmt.query(params![city_id.to_string()])?;
        if let Some(row) = rows.next()? {
            let p: String = row.get(0)?;
            Ok(PathBuf::from(p))
        } else {
            Err(StoreError::NotFound(city_id.to_string()))
        }
    }

    pub fn delete_city(&self, city_id: Uuid) -> Result<Option<PathBuf>, StoreError> {
        let path = self.get_bundle_path(city_id).ok();
        self.conn.execute(
            "DELETE FROM cities WHERE id = ?1",
            params![city_id.to_string()],
        )?;
        Ok(path)
    }
}
