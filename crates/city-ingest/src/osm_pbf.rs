use crate::error::IngestError;
use crate::osm_raw::{Member, MemberKind, OsmRawData, Tags};
use crate::progress::CancelFlag;
use core_types::{BBox, LonLat};
use osmpbf::{BlobDecode, BlobReader, Element, PrimitiveBlock, RelMemberType};
use std::path::Path;

/// Reads the part of a local `.osm.pbf` file inside `buffered_bbox`. Two passes keep memory
/// bounded: the first one finds the nodes, the second one the ways and relations that use them.
pub fn parse_osm_pbf(
    pbf_path: &Path,
    buffered_bbox: &BBox,
    cancel: &CancelFlag,
) -> Result<OsmRawData, IngestError> {
    let mut raw = OsmRawData::default();
    for_each_block(pbf_path, cancel, |block| {
        for element in block.elements() {
            match element {
                Element::DenseNode(n) => {
                    let coord = LonLat::new(n.lon(), n.lat());
                    if buffered_bbox.contains(coord) {
                        raw.add_node(n.id(), coord, &n.tags().collect());
                    }
                }
                Element::Node(n) => {
                    let coord = LonLat::new(n.lon(), n.lat());
                    if buffered_bbox.contains(coord) {
                        raw.add_node(n.id(), coord, &n.tags().collect());
                    }
                }
                _ => {}
            }
        }
    })?;
    for_each_block(pbf_path, cancel, |block| {
        for element in block.elements() {
            match element {
                Element::Way(way) => {
                    let nodes: Vec<i64> = way.refs().collect();
                    if nodes.iter().any(|id| raw.nodes.contains_key(id)) {
                        raw.add_way(way.id(), nodes, None, &way.tags().collect());
                    }
                }
                Element::Relation(relation) => {
                    let tags: Tags = relation.tags().collect();
                    let members: Vec<Member> = relation
                        .members()
                        .map(|m| Member {
                            kind: match m.member_type {
                                RelMemberType::Node => MemberKind::Node,
                                RelMemberType::Way => MemberKind::Way,
                                RelMemberType::Relation => MemberKind::Relation,
                            },
                            id: m.member_id,
                            role: m.role().unwrap_or(""),
                        })
                        .collect();
                    raw.add_relation(relation.id(), &members, &tags);
                }
                _ => {}
            }
        }
    })?;
    raw.assemble_water_relations();
    Ok(raw)
}

fn for_each_block(
    path: &Path,
    cancel: &CancelFlag,
    mut read: impl FnMut(PrimitiveBlock),
) -> Result<(), IngestError> {
    let error = |e: osmpbf::Error| IngestError::Pbf(e.to_string());
    for blob in BlobReader::from_path(path).map_err(error)? {
        if cancel.is_cancelled() {
            return Err(IngestError::Cancelled);
        }
        if let BlobDecode::OsmData(block) = blob.map_err(error)?.decode().map_err(error)? {
            read(block);
        }
    }
    Ok(())
}
