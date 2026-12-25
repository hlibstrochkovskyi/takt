//! The modes of public transport and what vehicles, tracks and stations of each can do.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum TransitMode {
    Bus = 0,
    Brt = 1,
    Tram = 2,
    Metro = 3,
}

/// Properties of vehicles, tracks and operation of a mode.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ModeSpec {
    pub mode: TransitMode,
    /// Design passenger capacity per vehicle/train (seated + comfortable standing).
    pub vehicle_capacity: u32,
    /// Maximum cruise speed in m/s.
    pub cruise_speed_mps: f32,
    /// Service acceleration in m/s².
    pub accel_mps2: f32,
    /// Service braking deceleration in m/s².
    pub decel_mps2: f32,
    /// Average station dwell time in seconds.
    pub dwell_time_s: f32,
    /// Hard maximum longitudinal grade in percent (`%`).
    pub max_grade_pct: f32,
    /// Minimum horizontal curve radius in meters.
    pub min_curve_radius_m: f32,
    /// Recommended minimum station spacing in meters.
    pub min_station_spacing_m: f32,
    /// Recommended maximum station spacing in meters.
    pub max_station_spacing_m: f32,
    /// Minimum directional street carriageway width in meters (for surface rail/BRT).
    pub min_road_width_m: f32,
    /// Physical minimum headway in seconds (signaling / turnback ceiling).
    pub min_headway_s: u32,
    /// Terminal layover / driver recovery fraction added to round-trip cycle time.
    pub recovery_ratio: f32,
    /// Maintenance spare fleet ratio added to peak vehicle requirement.
    pub spare_fleet_ratio: f32,
    /// True if mode travels on the street `RoadGraph`; false for independent underground Metro.
    pub uses_road_network: bool,
    /// Default vertical access / platform entry overhead in seconds (at surface).
    pub base_access_s: f32,
}

impl std::str::FromStr for TransitMode {
    type Err = String;

    fn from_str(name: &str) -> Result<Self, String> {
        let name = name.trim().to_ascii_lowercase();
        let mode = Self::ALL
            .into_iter()
            .find(|mode| format!("{mode:?}").to_ascii_lowercase() == name);
        mode.ok_or_else(|| format!("unknown mode '{name}', expected bus, brt, tram or metro"))
    }
}

impl TransitMode {
    /// From the cheapest to the most powerful.
    pub const ALL: [Self; 4] = [Self::Bus, Self::Brt, Self::Tram, Self::Metro];

    pub const fn spec(self) -> ModeSpec {
        match self {
            Self::Bus => ModeSpec {
                mode: Self::Bus,
                vehicle_capacity: 85,
                cruise_speed_mps: 38.0 / 3.6,
                accel_mps2: 1.0,
                decel_mps2: 1.2,
                dwell_time_s: 24.0,
                max_grade_pct: 12.0,
                min_curve_radius_m: 12.0,
                min_station_spacing_m: 220.0,
                max_station_spacing_m: 1200.0,
                min_road_width_m: 3.0,
                min_headway_s: 60,
                recovery_ratio: 0.12,
                spare_fleet_ratio: 0.12,
                uses_road_network: true,
                base_access_s: 15.0,
            },
            Self::Brt => ModeSpec {
                mode: Self::Brt,
                vehicle_capacity: 160,
                cruise_speed_mps: 48.0 / 3.6,
                accel_mps2: 1.0,
                decel_mps2: 1.2,
                dwell_time_s: 18.0,
                max_grade_pct: 10.0,
                min_curve_radius_m: 14.0,
                min_station_spacing_m: 350.0,
                max_station_spacing_m: 1800.0,
                min_road_width_m: 5.8,
                min_headway_s: 60,
                recovery_ratio: 0.12,
                spare_fleet_ratio: 0.12,
                uses_road_network: true,
                base_access_s: 20.0,
            },
            Self::Tram => ModeSpec {
                mode: Self::Tram,
                vehicle_capacity: 220,
                cruise_speed_mps: 52.0 / 3.6,
                accel_mps2: 1.1,
                decel_mps2: 1.3,
                dwell_time_s: 19.0,
                max_grade_pct: 7.5,
                min_curve_radius_m: 22.0,
                min_station_spacing_m: 320.0,
                max_station_spacing_m: 1600.0,
                min_road_width_m: 6.0,
                min_headway_s: 150,
                recovery_ratio: 0.12,
                spare_fleet_ratio: 0.12,
                uses_road_network: true,
                base_access_s: 20.0,
            },
            Self::Metro => ModeSpec {
                mode: Self::Metro,
                vehicle_capacity: 950,
                cruise_speed_mps: 80.0 / 3.6,
                accel_mps2: 1.2,
                decel_mps2: 1.2,
                dwell_time_s: 26.0,
                max_grade_pct: 4.0,
                min_curve_radius_m: 250.0,
                min_station_spacing_m: 600.0,
                max_station_spacing_m: 3500.0,
                min_road_width_m: 0.0,
                min_headway_s: 90,
                recovery_ratio: 0.12,
                spare_fleet_ratio: 0.14,
                uses_road_network: false,
                base_access_s: 35.0,
            },
        }
    }

    /// Colors for the lines of a mode: shades of one hue, so that the mode stays recognizable.
    pub const fn color_palette(self) -> [[u8; 3]; 8] {
        match self {
            Self::Bus => [
                [56, 189, 248],
                [59, 130, 246],
                [34, 211, 238],
                [125, 211, 252],
                [45, 112, 245],
                [103, 232, 249],
                [96, 165, 250],
                [6, 182, 212],
            ],
            Self::Brt => [
                [249, 115, 22],
                [251, 191, 36],
                [234, 88, 12],
                [253, 186, 116],
                [245, 158, 11],
                [252, 211, 77],
                [251, 146, 60],
                [217, 119, 6],
            ],
            Self::Tram => [
                [52, 211, 153],
                [134, 239, 172],
                [16, 185, 129],
                [45, 212, 191],
                [74, 222, 128],
                [110, 231, 183],
                [22, 163, 74],
                [94, 234, 212],
            ],
            Self::Metro => [
                [244, 63, 94],
                [168, 85, 247],
                [236, 72, 153],
                [251, 113, 133],
                [192, 132, 252],
                [232, 121, 249],
                [225, 29, 72],
                [244, 114, 182],
            ],
        }
    }

    /// The first color of the palette.
    pub const fn default_color(self) -> [u8; 3] {
        self.color_palette()[0]
    }
}

/// Running time between two stops: accelerate, cruise and brake.
pub fn kinematic_segment_time_s(dist_m: f32, spec: &ModeSpec, speed_cap_mps: Option<f32>) -> f32 {
    if dist_m <= 1.0 {
        return 0.0;
    }
    let v_max = match speed_cap_mps {
        Some(cap) => spec.cruise_speed_mps.min(cap.max(2.0)),
        None => spec.cruise_speed_mps,
    };
    let a = spec.accel_mps2.max(0.2);
    let d = spec.decel_mps2.max(0.2);
    let d_accel = 0.5 * v_max * v_max / a;
    let d_decel = 0.5 * v_max * v_max / d;
    if d_accel + d_decel >= dist_m {
        // The stops are too close to reach the cruising speed.
        let v_peak = (2.0 * dist_m * (a * d) / (a + d)).sqrt();
        v_peak / a + v_peak / d
    } else {
        let cruise_d = dist_m - d_accel - d_decel;
        v_max / a + v_max / d + cruise_d / v_max
    }
}

/// Escalators move at 0.65 m/s on an incline of 30 degrees.
pub const ESCALATOR_VERTICAL_SPEED_MPS: f32 = 0.33;

/// Time from the entrance of a station to the platform.
pub fn station_vertical_access_s(mode: TransitMode, depth_below_surface_m: f32) -> f32 {
    mode.spec().base_access_s + station_vertical_egress_s(depth_below_surface_m)
}

/// Time from the platform to the street.
pub fn station_vertical_egress_s(depth_below_surface_m: f32) -> f32 {
    depth_below_surface_m.max(0.0) / ESCALATOR_VERTICAL_SPEED_MPS
}
