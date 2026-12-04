use crate::error::StoreError;
use std::fs;
use std::path::{Path, PathBuf};

/// Raw external-data disk cache (DEM PNG tiles, Overpass chunks) decoupled from
/// the compiled `.city` schema version so cities can be rebuilt offline.
#[derive(Debug, Clone)]
pub struct TileCache {
    root: PathBuf,
}

impl TileCache {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, StoreError> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(root.join("dem"))?;
        fs::create_dir_all(root.join("overpass"))?;
        Ok(Self { root })
    }

    pub fn dem_tile_path(&self, z: u8, x: u32, y: u32) -> PathBuf {
        self.root
            .join("dem")
            .join(z.to_string())
            .join(x.to_string())
            .join(format!("{y}.png"))
    }

    pub fn read_dem_tile(&self, z: u8, x: u32, y: u32) -> Option<Vec<u8>> {
        let path = self.dem_tile_path(z, x, y);
        fs::read(path).ok()
    }

    /// Atomically writes a DEM PNG tile to disk so parallel threads never observe partial files.
    pub fn write_dem_tile(&self, z: u8, x: u32, y: u32, bytes: &[u8]) -> Result<(), StoreError> {
        let path = self.dem_tile_path(z, x, y);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        atomic_write(&path, bytes)
    }

    pub fn overpass_cache_path(&self, key: &str) -> PathBuf {
        self.root.join("overpass").join(format!("{key}.json.zst"))
    }

    pub fn read_overpass(&self, key: &str) -> Option<Vec<u8>> {
        let compressed = fs::read(self.overpass_cache_path(key)).ok()?;
        zstd::decode_all(compressed.as_slice()).ok()
    }

    pub fn write_overpass(&self, key: &str, json_bytes: &[u8]) -> Result<(), StoreError> {
        let compressed = zstd::encode_all(json_bytes, 3)?;
        atomic_write(&self.overpass_cache_path(key), &compressed)
    }
}

/// Deterministic FNV-1a 64-bit hash used for cache keys and chunk checksums.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let tid = std::thread::current().id();
    let tmp_name = format!(
        ".{}.{:?}.tmp",
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file"),
        tid
    );
    let tmp_path = path.with_file_name(tmp_name);
    fs::write(&tmp_path, bytes)?;
    fs::rename(&tmp_path, path)?;
    Ok(())
}
