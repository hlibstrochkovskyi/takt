use transit_model::{TransitLine, TransitMode};

pub const DEPOT_LIFE_YEARS: u32 = 50;

/// Prices in million USD unless the name says otherwise.
pub struct UnitCosts {
    pub vehicle_m: f64,
    pub vehicle_life_years: u32,
    /// Pair of platforms. Metro stations depend on the depth, see `station_cost_m`.
    pub stop_m: f64,
    pub stop_life_years: u32,
    pub track_life_years: u32,
    /// Energy, tyres and maintenance.
    pub per_km_usd: f64,
    /// Crew and administration.
    pub per_hour_usd: f64,
    /// Annual upkeep of the route and of each stop.
    pub route_km_upkeep_m: f64,
    pub stop_upkeep_m: f64,
    /// Electric traction at 0.25 kg CO₂ per kWh.
    pub co2_kg_per_km: f64,
    pub depot_m: f64,
    pub depot_per_vehicle_m: f64,
    /// Annual upkeep of a depot.
    pub depot_upkeep_m: f64,
}

const METRO: UnitCosts = UnitCosts {
    vehicle_m: 14.0,
    vehicle_life_years: 30,
    stop_m: 0.0,
    stop_life_years: 80,
    track_life_years: 80,
    per_km_usd: 10.5,
    per_hour_usd: 145.0,
    route_km_upkeep_m: 0.85,
    stop_upkeep_m: 0.55,
    co2_kg_per_km: 2.75,
    depot_m: 95.0,
    depot_per_vehicle_m: 2.2,
    depot_upkeep_m: 2.4,
};

const TRAM: UnitCosts = UnitCosts {
    vehicle_m: 3.8,
    vehicle_life_years: 30,
    stop_m: 0.9,
    stop_life_years: 30,
    track_life_years: 40,
    per_km_usd: 4.6,
    per_hour_usd: 95.0,
    route_km_upkeep_m: 0.16,
    stop_upkeep_m: 0.025,
    co2_kg_per_km: 1.05,
    depot_m: 28.0,
    depot_per_vehicle_m: 0.85,
    depot_upkeep_m: 0.9,
};

const BRT: UnitCosts = UnitCosts {
    vehicle_m: 0.95,
    vehicle_life_years: 12,
    stop_m: 1.8,
    stop_life_years: 30,
    track_life_years: 40,
    per_km_usd: 3.0,
    per_hour_usd: 76.0,
    route_km_upkeep_m: 0.09,
    stop_upkeep_m: 0.03,
    co2_kg_per_km: 0.40,
    depot_m: 12.0,
    depot_per_vehicle_m: 0.35,
    depot_upkeep_m: 0.45,
};

const BUS: UnitCosts = UnitCosts {
    vehicle_m: 0.65,
    vehicle_life_years: 12,
    stop_m: 0.08,
    stop_life_years: 30,
    track_life_years: 40,
    per_km_usd: 2.4,
    per_hour_usd: 68.0,
    route_km_upkeep_m: 0.01,
    stop_upkeep_m: 0.005,
    co2_kg_per_km: 0.31,
    depot_m: 8.0,
    depot_per_vehicle_m: 0.25,
    depot_upkeep_m: 0.30,
};

impl UnitCosts {
    pub fn of(mode: TransitMode) -> &'static Self {
        match mode {
            TransitMode::Metro => &METRO,
            TransitMode::Tram => &TRAM,
            TransitMode::Brt => &BRT,
            TransitMode::Bus => &BUS,
        }
    }
}

/// Tunnels, tracks and lanes with signal priority and turnback sidings.
pub fn track_cost_m(line: &TransitLine, route_km: f64) -> f64 {
    let priority = |per_km: f64| if line.tsp_enabled { per_km } else { 0.0 };
    let sidings = |price: f64| {
        if line.has_turnback_sidings {
            price
        } else {
            0.0
        }
    };
    match line.mode {
        TransitMode::Metro => {
            let (shallow_km, deep_km, water_km) = match &line.metro_profile {
                Some(profile) => (
                    profile.shallow_length_m as f64 / 1000.0,
                    profile.deep_tbm_length_m as f64 / 1000.0,
                    profile.water_crossing_length_m as f64 / 1000.0,
                ),
                None => (0.5 * route_km, 0.5 * route_km, 0.0),
            };
            // Cut and cover, bored tunnel, and the extra cost of boring under water.
            145.0 * shallow_km + 260.0 * deep_km + 90.0 * water_km + sidings(18.0)
        }
        TransitMode::Tram => {
            let track = if line.dedicated_lane { 20.0 } else { 13.0 };
            route_km * (track + priority(0.30)) + sidings(2.0)
        }
        TransitMode::Brt => route_km * (12.0 + priority(0.25)),
        TransitMode::Bus => 0.0,
    }
}

/// Underground station: open pit down to 15 m, mined cavern from 20 m.
pub fn station_cost_m(depth_m: f64) -> f64 {
    if depth_m <= 15.0 {
        55.0
    } else if depth_m < 20.0 {
        55.0 + 11.0 * (depth_m - 15.0)
    } else {
        110.0 + 2.4 * (depth_m - 20.0)
    }
}
