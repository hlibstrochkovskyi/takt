use crate::error::StoreError;
use crate::tile_cache::{atomic_write, fnv1a64};
use core_types::{
    BuildingRecord, CityMeta, CityWorld, DemGrid, EdgeGeometry, GatewayPortal, PoiRecord,
    RoadGraph, WaterBody,
};
use serde::{de::DeserializeOwned, Serialize};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub const BUNDLE_MAGIC: [u8; 4] = *b"UCIT";
pub const BUNDLE_FORMAT_VERSION: u32 = 1;

const HEADER_BYTES: usize = 16;
const ENTRY_BYTES: usize = 32;

const TAG_META: [u8; 4] = *b"META";
const TAG_GRPH: [u8; 4] = *b"GRPH";
const TAG_GEOM: [u8; 4] = *b"GEOM";
const TAG_DEMG: [u8; 4] = *b"DEMG";
const TAG_BLDG: [u8; 4] = *b"BLDG";
const TAG_POIS: [u8; 4] = *b"POIS";
const TAG_WATR: [u8; 4] = *b"WATR";
const TAG_GATE: [u8; 4] = *b"GATE";

const COMPRESSION_ZSTD: u8 = 1;

#[derive(Debug, Clone, Copy)]
struct ChunkEntry {
    tag: [u8; 4],
    compression: u8,
    offset: u64,
    compressed_len: u64,
    checksum: u64,
}

fn encode_chunk<T: Serialize>(tag: [u8; 4], value: &T) -> Result<([u8; 4], Vec<u8>, u64), StoreError> {
    let raw = postcard::to_allocvec(value).map_err(|e| StoreError::Codec(e.to_string()))?;
    let checksum = fnv1a64(&raw);
    let compressed = zstd::encode_all(raw.as_slice(), 3)?;
    Ok((tag, compressed, checksum))
}

fn decode_chunk<T: DeserializeOwned>(
    file: &mut File,
    entry: &ChunkEntry,
) -> Result<T, StoreError> {
    file.seek(SeekFrom::Start(entry.offset))?;
    let mut buf = vec![0u8; entry.compressed_len as usize];
    file.read_exact(&mut buf)?;
    let raw = match entry.compression {
        COMPRESSION_ZSTD => zstd::decode_all(buf.as_slice())?,
        0 => buf,
        other => {
            return Err(StoreError::CorruptBundle(format!(
                "unknown compression mode {other} in chunk {:?}",
                entry.tag
            )));
        }
    };
    let actual_checksum = fnv1a64(&raw);
    if actual_checksum != entry.checksum {
        return Err(StoreError::CorruptBundle(format!(
            "checksum mismatch in chunk {:?}: expected {:016x}, got {:016x}",
            entry.tag, entry.checksum, actual_checksum
        )));
    }
    postcard::from_bytes(&raw).map_err(|e| StoreError::Codec(e.to_string()))
}

fn read_header_and_table(file: &mut File) -> Result<Vec<ChunkEntry>, StoreError> {
    let mut header = [0u8; HEADER_BYTES];
    file.read_exact(&mut header)?;
    if header[0..4] != BUNDLE_MAGIC {
        return Err(StoreError::CorruptBundle("invalid magic header".into()));
    }
    let version = u32::from_le_bytes(header[4..8].try_into().unwrap());
    if version != BUNDLE_FORMAT_VERSION {
        return Err(StoreError::UnsupportedVersion {
            found: version,
            expected: BUNDLE_FORMAT_VERSION,
        });
    }
    let chunk_count = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
    if chunk_count == 0 || chunk_count > 64 {
        return Err(StoreError::CorruptBundle(format!(
            "implausible chunk count: {chunk_count}"
        )));
    }

    let mut table_bytes = vec![0u8; chunk_count * ENTRY_BYTES];
    file.read_exact(&mut table_bytes)?;

    let mut entries = Vec::with_capacity(chunk_count);
    for i in 0..chunk_count {
        let base = i * ENTRY_BYTES;
        let tag: [u8; 4] = table_bytes[base..base + 4].try_into().unwrap();
        let compression = table_bytes[base + 4];
        let offset = u64::from_le_bytes(table_bytes[base + 8..base + 16].try_into().unwrap());
        let compressed_len =
            u64::from_le_bytes(table_bytes[base + 16..base + 24].try_into().unwrap());
        let checksum = u64::from_le_bytes(table_bytes[base + 24..base + 32].try_into().unwrap());
        entries.push(ChunkEntry {
            tag,
            compression,
            offset,
            compressed_len,
            checksum,
        });
    }
    Ok(entries)
}

fn find_chunk<'a>(entries: &'a [ChunkEntry], tag: [u8; 4]) -> Result<&'a ChunkEntry, StoreError> {
    entries
        .iter()
        .find(|e| e.tag == tag)
        .ok_or_else(|| StoreError::CorruptBundle(format!("missing required chunk {tag:?}")))
}

/// Saves a `CityWorld` atomically into a versioned, checksummed, zstd-compressed `.city` bundle.
pub fn save_city_bundle(path: &Path, world: &CityWorld) -> Result<u64, StoreError> {
    world.validate()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let chunks = vec![
        encode_chunk(TAG_META, &world.meta)?,
        encode_chunk(TAG_GRPH, &world.graph)?,
        encode_chunk(TAG_GEOM, &world.geometry)?,
        encode_chunk(TAG_DEMG, &world.dem)?,
        encode_chunk(TAG_BLDG, &world.buildings)?,
        encode_chunk(TAG_POIS, &world.pois)?,
        encode_chunk(TAG_WATR, &world.water_bodies)?,
        encode_chunk(TAG_GATE, &world.gateways)?,
    ];

    let chunk_count = chunks.len();
    let data_start = (HEADER_BYTES + chunk_count * ENTRY_BYTES) as u64;
    let total_payload: usize = chunks.iter().map(|(_, data, _)| data.len()).sum();
    let mut out = Vec::with_capacity(data_start as usize + total_payload);

    // Header (16 bytes)
    out.extend_from_slice(&BUNDLE_MAGIC);
    out.extend_from_slice(&BUNDLE_FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&(chunk_count as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // reserved flags

    // Chunk table (32 bytes per entry)
    let mut cursor = data_start;
    for (tag, data, checksum) in &chunks {
        out.extend_from_slice(tag);
        out.push(COMPRESSION_ZSTD);
        out.extend_from_slice(&[0u8; 3]);
        out.extend_from_slice(&cursor.to_le_bytes());
        out.extend_from_slice(&(data.len() as u64).to_le_bytes());
        out.extend_from_slice(&checksum.to_le_bytes());
        cursor += data.len() as u64;
    }

    for (_, data, _) in chunks {
        out.extend_from_slice(&data);
    }

    let file_size = out.len() as u64;
    atomic_write(path, &out)?;
    Ok(file_size)
}

/// Fast metadata-only read (<1ms): decompresses only the `META` chunk.
pub fn load_city_meta(path: &Path) -> Result<CityMeta, StoreError> {
    let mut file = File::open(path)?;
    let entries = read_header_and_table(&mut file)?;
    let meta_entry = find_chunk(&entries, TAG_META)?;
    decode_chunk(&mut file, meta_entry)
}

/// Loads and validates a complete `CityWorld` from a `.city` bundle.
pub fn load_city_bundle(path: &Path) -> Result<CityWorld, StoreError> {
    let mut file = File::open(path)?;
    let entries = read_header_and_table(&mut file)?;

    let meta: CityMeta = decode_chunk(&mut file, find_chunk(&entries, TAG_META)?)?;
    let graph: RoadGraph = decode_chunk(&mut file, find_chunk(&entries, TAG_GRPH)?)?;
    let geometry: EdgeGeometry = decode_chunk(&mut file, find_chunk(&entries, TAG_GEOM)?)?;
    let dem: DemGrid = decode_chunk(&mut file, find_chunk(&entries, TAG_DEMG)?)?;
    let buildings: Vec<BuildingRecord> = decode_chunk(&mut file, find_chunk(&entries, TAG_BLDG)?)?;
    let pois: Vec<PoiRecord> = decode_chunk(&mut file, find_chunk(&entries, TAG_POIS)?)?;
    let water_bodies: Vec<WaterBody> = decode_chunk(&mut file, find_chunk(&entries, TAG_WATR)?)?;
    let gateways: Vec<GatewayPortal> = decode_chunk(&mut file, find_chunk(&entries, TAG_GATE)?)?;

    let world = CityWorld {
        meta,
        graph,
        geometry,
        dem,
        buildings,
        pois,
        water_bodies,
        gateways,
    };
    world.validate()?;
    Ok(world)
}
