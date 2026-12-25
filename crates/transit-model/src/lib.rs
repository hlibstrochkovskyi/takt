//! Public transport of a city: lines, stops and depots, where they can run, and whether they can
//! be built.

mod auto_line;
pub mod error;
pub mod gtfs;
mod line;
pub mod metro_profile;
pub mod modes;
pub mod network;
mod street_routing;
pub mod validator;

pub use auto_line::{precompute_auto_spaced_line, PrecomputedLineTemplate};
pub use error::TransitError;
pub use gtfs::{import_gtfs_zip, GtfsImport};
pub use line::{LockState, ServiceProfile, Station, TransitLine};
pub use metro_profile::{
    segment_intersection_2d, solve_metro_vertical_profile, MetroVerticalProfile, ProfileSample,
    StationProfilePoint, TunnelRegime,
};
pub use modes::{
    kinematic_segment_time_s, station_vertical_access_s, station_vertical_egress_s, ModeSpec,
    TransitMode, ESCALATOR_VERTICAL_SPEED_MPS,
};
pub use network::{estimate_depot_land_multiplier, Depot, TransferLink, TransitNetwork};
pub use street_routing::{compute_surface_scc_mask, route_surface_edges, snap_to_road_node};
pub use validator::{validate_transit_network, EngineeringIssue, IssueSeverity, ValidationReport};

#[cfg(test)]
mod tests;
