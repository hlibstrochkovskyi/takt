use crate::error::StoreError;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use uuid::Uuid;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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
        fs::read(self.dem_tile_path(z, x, y)).ok()
    }

    pub fn remove_dem_tile(&self, z: u8, x: u32, y: u32) {
        let _ = fs::remove_file(self.dem_tile_path(z, x, y));
    }

    /// Atomically writes a DEM PNG tile to disk so parallel threads/processes never observe partial files.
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

    pub fn remove_overpass(&self, key: &str) {
        let _ = fs::remove_file(self.overpass_cache_path(key));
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

/// Process-safe, crash-durable atomic file write:
/// 1) Creates an exclusive unique temp file (`pid + seq + uuid`) in the same directory.
/// 2) Writes all bytes and `sync_all()`s the file.
/// 3) Renames atomically into `path`, cleaning up on any failure.
/// 4) Syncs parent directory on Unix so the directory entry survives crashes.
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let nonce = Uuid::new_v4().as_u128() as u64;
    let base = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let tmp_path = parent.join(format!(".{base}.{pid}.{seq}.{nonce:016x}.tmp"));

    let write_res = (|| -> Result<(), StoreError> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(StoreError::Io(err));
    }

    #[cfg(unix)]
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }

    Ok(())
}
