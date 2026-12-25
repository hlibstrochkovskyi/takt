use core_types::{CityWorld, LineId};
use serde::{Deserialize, Serialize};
use transit_model::{LockState, TransitMode, TransitNetwork};

/// Equivalent weekday operating days per year (250 weekdays + scaled weekend/holiday service).
pub const ANNUAL_EQUIVALENT_DAYS: f64 = 310.0;

/// Average urban stop-and-go passenger car WTW lifecycle CO2 emissions (kg CO2 per vehicle-km, EEA/JRC EU fleet avg).
pub const CAR_CO2_KG_PER_VKT: f64 = 0.195;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum BudgetMode {
    /// No financial ceiling; costs are still computed and displayed transparently.
    InfiniteSandbox,
    /// Hard engineering/fiscal caps on total CAPEX ($M) and net annual OPEX ($M/yr).
    RealisticBudget {
        max_capex_m: f64,
        max_annual_opex_m: f64,
    },
}

impl Default for BudgetMode {
    fn default() -> Self {
        Self::InfiniteSandbox
    }
}

/// Configurable civil-engineering, fleet, operating, and fiscal parameters (all costs in USD millions unless noted).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EconConfig {
    pub budget_mode: BudgetMode,
    /// Analysis horizon in years (typically 20–30 years).
    pub horizon_years: u32,
    /// Annual real discount rate for NPV calculation (default 4.0% = 0.04).
    pub discount_rate: f64,
    /// Flat fare per served journey in USD (`0.0` disables farebox revenue).
    pub fare_per_boarding_usd: f64,
    /// Whether farebox revenue offsets annual OPEX when evaluating budget feasibility & Net NPV.
    pub include_farebox_revenue: bool,
    /// Regional construction cost multiplier (`1.0` = Central Europe / baseline, `1.8` = North America).
    pub regional_cost_mult: f64,
}

impl Default for EconConfig {
    fn default() -> Self {
        Self {
            budget_mode: BudgetMode::InfiniteSandbox,
            horizon_years: 25,
            discount_rate: 0.04,
            fare_per_boarding_usd: 1.75,
            include_farebox_revenue: true,
            regional_cost_mult: 1.0,
        }
    }
}

/// Per-line capital and operating cost breakdown (USD millions).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LineEconBreakdown {
    pub line_id: LineId,
    pub name: String,
    pub mode: TransitMode,
    pub is_existing: bool,
    pub length_km: f64,
    pub total_fleet: u32,
    pub infra_capex_m: f64,
    pub station_capex_m: f64,
    pub fleet_capex_m: f64,
    pub total_capex_m: f64,
    pub annual_veh_km: f64,
    pub annual_opex_m: f64,
    pub annual_co2_tons: f64,
}

/// Complete financial & environmental evaluation of a `TransitNetwork` over the planning horizon.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EconomicsSummary {
    pub horizon_years: u32,
    pub discount_rate: f64,
    pub capex_infra_m: f64,
    pub capex_stations_m: f64,
    pub capex_fleet_m: f64,
    pub capex_depots_m: f64,
    pub capex_total_m: f64,
    pub annual_opex_m: f64,
    pub annual_farebox_m: f64,
    /// `annual_opex_m - annual_farebox_m` (can be negative if farebox exceeds OPEX!).
    pub net_annual_subsidy_m: f64,
    /// Present value of CAPEX + gross OPEX over `horizon_years` (USD millions).
    pub npv_gross_cost_m: f64,
    /// Present value of CAPEX + net OPEX (after farebox revenue, if enabled) (USD millions).
    pub npv_net_cost_m: f64,
    /// Total annualized cost (amortized CAPEX + net OPEX) divided by annual served journeys (USD/rider).
    pub cost_per_boarding_usd: f64,
    /// Farebox recovery ratio (`annual_farebox_m / annual_opex_m`), `0.0` if OPEX == 0.
    pub farebox_recovery_ratio: f64,
    /// Annual transit vehicle CO2 emissions (metric tons/year).
    pub annual_transit_co2_tons: f64,
    /// Annual net CO2 saved compared to baseline car VKT (metric tons/year; positive = greener).
    pub annual_co2_saved_tons: f64,
    pub within_budget: bool,
    pub capex_utilization_pct: f64,
    pub opex_utilization_pct: f64,
    pub lines: Vec<LineEconBreakdown>,
}

/// Present-value annuity factor `sum_{t=1..=N} (1 + r)^(-t)`.
#[inline]
pub fn pv_annuity_factor(years: u32, discount_rate: f64) -> f64 {
    let n = years.max(1) as f64;
    let r = discount_rate.clamp(0.0, 0.25);
    if r <= 1e-9 {
        n
    } else {
        (1.0 - (1.0 + r).powf(-n)) / r
    }
}

/// Evaluates CAPEX, 24h annualized OPEX, optional farebox revenue, discounted NPV,
/// budget compliance, and CO2 balance for `net` on `world`.
///
/// - `daily_boardings`: served journeys per day, excluding repeat boardings on transfers.
/// - `daily_car_vkt_saved_km`: daily car VKT reduction vs no-transit baseline (for CO2 savings).
pub fn evaluate_economics(
    world: &CityWorld,
    net: &TransitNetwork,
    cfg: &EconConfig,
    daily_boardings: u32,
    daily_car_vkt_saved_km: f64,
) -> EconomicsSummary {
    let reg = cfg.regional_cost_mult.clamp(0.25, 4.0);
    let eff_horizon = cfg.horizon_years.max(1);
    let eff_discount = cfg.discount_rate.clamp(0.0, 0.25);
    let mut capex_infra_m = 0.0f64;
    let mut capex_stations_m = 0.0f64;
    let mut capex_fleet_m = 0.0f64;
    let mut capex_depots_m = 0.0f64;
    let mut renewal_npv_m = 0.0f64;
    let mut annual_opex_m = 0.0f64;
    let mut annual_transit_co2_tons = 0.0f64;
    let mut line_breakdowns = Vec::with_capacity(net.lines.len());

    // 1. Line-by-line CAPEX & 24h integrated OPEX
    for line in &net.lines {
        let is_existing = matches!(
            line.lock_state,
            LockState::ExistingLocked | LockState::ExistingEditable
        );
        let round_trip_len_km = (line.round_trip_length_m(world, &net.stops) as f64) / 1000.0;
        // Symmetric equivalent double-track/corridor length and paired-platform count so
        // reversing an asymmetric one-way couplet never alters civil CAPEX or fixed OPEX!
        let one_way_len_km = if !line.is_loop && !line.reverse_stops.is_empty() {
            0.5 * round_trip_len_km
        } else {
            (line.one_way_length_m(world, &net.stops) as f64) / 1000.0
        };
        let round_trip_s = line.planning_round_trip_s(world, &net.stops);
        let (_, total_fleet) = line.fleet_requirement_from_round_trip(round_trip_s);
        let num_stops = if !line.is_loop && !line.reverse_stops.is_empty() {
            0.5 * ((line.forward_stops.len() + line.reverse_stops.len()) as f64)
        } else {
            line.forward_stops.len() as f64
        };

        let (infra_m, stations_m, fleet_m) = if is_existing {
            (0.0, 0.0, 0.0)
        } else {
            match line.mode {
                TransitMode::Metro => {
                    let (shallow_km, deep_km, water_km) = if let Some(ref prof) = line.metro_profile
                    {
                        (
                            (prof.shallow_length_m as f64) / 1000.0,
                            (prof.deep_tbm_length_m as f64) / 1000.0,
                            (prof.water_crossing_length_m as f64) / 1000.0,
                        )
                    } else {
                        (one_way_len_km * 0.5, one_way_len_km * 0.5, 0.0)
                    };
                    // Shallow cut-and-cover ($145M/km), Deep TBM ($260M/km), Water slurry shield (+$90M/km), Turnbacks ($18M)
                    let mut infra = shallow_km * 145.0 + deep_km * 260.0 + water_km * 90.0;
                    if line.has_turnback_sidings {
                        infra += 18.0;
                    }
                    // Station civil cost ramps smoothly from shallow cut-and-cover ($55M <=15m)
                    // through transition (15..20m) to deep TBM cavern ($110M + $2.4M/m >20m).
                    let mut st_cost = 0.0f64;
                    for &sid in &line.forward_stops {
                        let depth = net
                            .stops
                            .get(sid.as_usize())
                            .map(|s| s.depth_m() as f64)
                            .unwrap_or(14.0);
                        if depth <= 15.0 {
                            st_cost += 55.0;
                        } else if depth < 20.0 {
                            let t = (depth - 15.0) / 5.0;
                            st_cost += 55.0 + t * 55.0;
                        } else {
                            st_cost += 110.0 + (depth - 20.0) * 2.4;
                        }
                    }
                    let fleet = (total_fleet as f64) * 14.0; // 6-car heavy metro trainset
                    (infra * reg, st_cost * reg, fleet)
                }
                TransitMode::Tram => {
                    // Planning assumptions for a modern Central European tramway in USD:
                    // ~$20M/km dedicated double track, ~$13M/km street-running, ~$0.9M per paired stop, ~$3.8M/tram.
                    let track_rate = if line.dedicated_lane { 20.0 } else { 13.0 };
                    let tsp_cost = if line.tsp_enabled {
                        one_way_len_km * 0.30
                    } else {
                        0.0
                    };
                    let turnback = if line.has_turnback_sidings { 2.0 } else { 0.0 };
                    let infra = (one_way_len_km * track_rate + tsp_cost + turnback) * reg;
                    let stations = num_stops * 0.90 * reg;
                    let fleet = (total_fleet as f64) * 3.8; // Low-floor articulated tram
                    (infra, stations, fleet)
                }
                TransitMode::Brt => {
                    let tsp_cost = if line.tsp_enabled {
                        one_way_len_km * 0.25
                    } else {
                        0.0
                    };
                    let infra = (one_way_len_km * 12.0 + tsp_cost) * reg;
                    let stations = num_stops * 1.8 * reg; // Off-board level-boarding BRT stations
                    let fleet = (total_fleet as f64) * 0.95; // Articulated e-BRT bus
                    (infra, stations, fleet)
                }
                TransitMode::Bus => {
                    let infra = 0.0;
                    let stations = num_stops * 0.08 * reg; // Shelters & real-time signage
                    let fleet = (total_fleet as f64) * 0.65; // Standard e-Bus
                    (infra, stations, fleet)
                }
            }
        };

        // Discounted mid-life rolling stock renewal (12yr for Bus/BRT, 30yr for Tram/Metro)
        if !is_existing && fleet_m > 0.0 {
            let veh_life_yr = match line.mode {
                TransitMode::Bus | TransitMode::Brt => 12u32,
                TransitMode::Tram | TransitMode::Metro => 30u32,
            };
            let mut yr = veh_life_yr;
            while yr < eff_horizon {
                renewal_npv_m += fleet_m / (1.0 + eff_discount).powi(yr as i32);
                yr += veh_life_yr;
            }
        }

        // Annualized 24h vehicle-km AND vehicle-hours (VDV parametric cost model:
        // distance-driven energy/maint + time-driven crew wages & shift layover!).
        let spec = line.mode.spec();
        let (daily_veh_km, daily_veh_hours) = if line.timetable.is_empty() {
            let total_deps = line.service.daily_departures_per_dir() as f64;
            let peak_deps = (line.service.departures_between(23_400, 34_200)
                + line.service.departures_between(57_600, 68_400))
                as f64;
            let offpeak_deps = (total_deps - peak_deps).max(0.0);
            let ff_rt_s = line.round_trip_free_flow_time_s(world, &net.stops) as f64;
            let pk_rt_s = (round_trip_s as f64).max(ff_rt_s);
            let offpeak_rt_s = 0.65 * ff_rt_s + 0.35 * pk_rt_s;
            let paid_s = (peak_deps * pk_rt_s + offpeak_deps * offpeak_rt_s)
                * (1.0 + spec.recovery_ratio as f64);
            (total_deps * round_trip_len_km, paid_s / 3600.0)
        } else {
            let run_s: f64 = line
                .timetable
                .iter()
                .filter_map(|run| {
                    let a = run.first()?[1];
                    let b = run.last()?[0];
                    Some(b.saturating_sub(a) as f64)
                })
                .sum();
            let paid_s = run_s * (1.0 + spec.recovery_ratio as f64);
            (
                line.timetable.len() as f64 * one_way_len_km,
                paid_s / 3600.0,
            )
        };
        let annual_veh_km = daily_veh_km * ANNUAL_EQUIVALENT_DAYS;
        let annual_veh_hours = daily_veh_hours * ANNUAL_EQUIVALENT_DAYS;

        // VDV parametric operating cost: distance rate (energy + tires/wear) + time rate (crew wages
        // & shift overhead) + fixed infra/station maintenance.
        // Traction lifecycle CO2 calibrated to ~0.25 kg CO2/kWh EU grid mix (UITP/Fraunhofer/VDV)
        // with regenerative braking:
        //   Metro ~11 kWh/train-km -> 2.75 kg/km; Articulated Tram ~4.2 kWh/km -> 1.05 kg/km;
        //   e-BRT ~1.6 kWh/km -> 0.40 kg/km; e-Bus ~1.25 kWh/km -> 0.31 kg/km.
        let (opex_per_vkm_usd, opex_per_vh_usd, fixed_km_m, fixed_station_m, co2_kg_per_vkm) =
            match line.mode {
                TransitMode::Metro => (10.5, 145.0, 0.85, 0.55, 2.75),
                TransitMode::Tram => (4.6, 95.0, 0.16, 0.025, 1.05),
                TransitMode::Brt => (3.0, 76.0, 0.09, 0.03, 0.40),
                TransitMode::Bus => (2.4, 68.0, 0.01, 0.005, 0.31),
            };
        let line_opex_m = ((annual_veh_km * opex_per_vkm_usd + annual_veh_hours * opex_per_vh_usd)
            / 1_000_000.0
            + one_way_len_km * fixed_km_m
            + num_stops * fixed_station_m)
            * reg;
        let line_co2_tons = (annual_veh_km * co2_kg_per_vkm) / 1_000.0;

        capex_infra_m += infra_m;
        capex_stations_m += stations_m;
        capex_fleet_m += fleet_m;
        annual_opex_m += line_opex_m;
        annual_transit_co2_tons += line_co2_tons;

        line_breakdowns.push(LineEconBreakdown {
            line_id: line.id,
            name: line.name.clone(),
            mode: line.mode,
            is_existing,
            length_km: one_way_len_km,
            total_fleet,
            infra_capex_m: infra_m,
            station_capex_m: stations_m,
            fleet_capex_m: fleet_m,
            total_capex_m: infra_m + stations_m + fleet_m,
            annual_veh_km,
            annual_opex_m: line_opex_m,
            annual_co2_tons: line_co2_tons,
        });
    }

    // 2. Depot CAPEX (new depots only; existing depots incur $0 initial CAPEX) & fixed stabling OPEX
    for depot in &net.depots {
        let (base_capex_m, per_veh_capex_m, annual_maint_m) = match depot.mode {
            TransitMode::Metro => (95.0, 2.2, 2.4),
            TransitMode::Tram => (28.0, 0.85, 0.9),
            TransitMode::Brt => (12.0, 0.35, 0.45),
            TransitMode::Bus => (8.0, 0.25, 0.30),
        };
        if !depot.is_existing {
            let land_m = depot.land_cost_mult.clamp(0.8, 5.0) as f64;
            capex_depots_m +=
                (base_capex_m * land_m + (depot.capacity_vehicles as f64) * per_veh_capex_m) * reg;
        }
        annual_opex_m += annual_maint_m;
    }

    let capex_total_m = capex_infra_m + capex_stations_m + capex_fleet_m + capex_depots_m;

    // 3. Farebox Revenue & Discounted 20–30yr NPV (including mid-life bus/BRT fleet renewals)
    let annual_boardings = (daily_boardings as f64) * ANNUAL_EQUIVALENT_DAYS;
    let annual_farebox_m = if cfg.include_farebox_revenue && cfg.fare_per_boarding_usd > 0.0 {
        (annual_boardings * cfg.fare_per_boarding_usd) / 1_000_000.0
    } else {
        0.0
    };
    let net_annual_subsidy_m = annual_opex_m - annual_farebox_m;

    let pv_factor = pv_annuity_factor(eff_horizon, eff_discount);
    let npv_gross_cost_m = capex_total_m + renewal_npv_m + annual_opex_m * pv_factor;
    let npv_net_cost_m = capex_total_m + renewal_npv_m + net_annual_subsidy_m * pv_factor;

    let farebox_recovery_ratio = if annual_opex_m > 1e-6 {
        annual_farebox_m / annual_opex_m
    } else {
        0.0
    };

    let annualized_net_cost_m =
        (capex_total_m + renewal_npv_m) / pv_factor.max(1e-6) + net_annual_subsidy_m;
    let cost_per_boarding_usd = if annual_boardings > 1.0 {
        (annualized_net_cost_m * 1_000_000.0) / annual_boardings
    } else {
        0.0
    };

    // 4. Budget compliance
    let (within_budget, capex_util, opex_util) = match cfg.budget_mode {
        BudgetMode::InfiniteSandbox => (true, 0.0, 0.0),
        BudgetMode::RealisticBudget {
            max_capex_m,
            max_annual_opex_m,
        } => {
            let eff_opex = if cfg.include_farebox_revenue {
                net_annual_subsidy_m.max(0.0)
            } else {
                annual_opex_m
            };
            let capex_ok = !max_capex_m.is_finite() || capex_total_m <= max_capex_m.max(0.0) + 1e-6;
            let opex_ok =
                !max_annual_opex_m.is_finite() || eff_opex <= max_annual_opex_m.max(0.0) + 1e-6;
            let ok = capex_ok && opex_ok;
            let cu = if !max_capex_m.is_finite() {
                0.0
            } else if max_capex_m > 1e-6 {
                (capex_total_m / max_capex_m) * 100.0
            } else if capex_total_m > 0.0 {
                999.0
            } else {
                0.0
            };
            let ou = if !max_annual_opex_m.is_finite() {
                0.0
            } else if max_annual_opex_m > 1e-6 {
                (eff_opex / max_annual_opex_m) * 100.0
            } else if eff_opex > 0.0 {
                999.0
            } else {
                0.0
            };
            (ok, cu, ou)
        }
    };

    // 5. Net CO2 savings (car VKT displaced minus transit fleet emissions)
    let annual_car_co2_saved_tons =
        (daily_car_vkt_saved_km * ANNUAL_EQUIVALENT_DAYS * CAR_CO2_KG_PER_VKT) / 1_000.0;
    let annual_co2_saved_tons = annual_car_co2_saved_tons - annual_transit_co2_tons;

    EconomicsSummary {
        horizon_years: eff_horizon,
        discount_rate: eff_discount,
        capex_infra_m,
        capex_stations_m,
        capex_fleet_m,
        capex_depots_m,
        capex_total_m,
        annual_opex_m,
        annual_farebox_m,
        net_annual_subsidy_m,
        npv_gross_cost_m,
        npv_net_cost_m,
        cost_per_boarding_usd,
        farebox_recovery_ratio,
        annual_transit_co2_tons,
        annual_co2_saved_tons,
        within_budget,
        capex_utilization_pct: capex_util,
        opex_utilization_pct: opex_util,
        lines: line_breakdowns,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::synthetic::{build_grid_city, build_steep_hill_city};
    use core_types::MetersXY;

    #[test]
    fn econ_distinguishes_deep_tbm_vs_bus_existing_lines_and_budget_caps() {
        let hill = build_steep_hill_city();
        let mut net = TransitNetwork::default();
        net.add_depot(
            &hill,
            "Metro Yard".into(),
            TransitMode::Metro,
            MetersXY::new(-600.0, 600.0),
            20,
        );
        // Deep metro crossing steep hill -> high CAPEX
        net.add_line_from_waypoints(
            &hill,
            "M1".into(),
            TransitMode::Metro,
            &[
                MetersXY::new(-500.0, 0.0),
                MetersXY::new(0.0, 0.0),
                MetersXY::new(500.0, 0.0),
            ],
            false,
            false,
            LockState::Proposed,
            None,
        );
        // Existing bus -> $0 CAPEX, non-zero OPEX
        net.add_line_from_waypoints(
            &hill,
            "B1".into(),
            TransitMode::Bus,
            &[MetersXY::new(-500.0, -300.0), MetersXY::new(500.0, -300.0)],
            false,
            false,
            LockState::ExistingLocked,
            None,
        );

        let cfg = EconConfig {
            budget_mode: BudgetMode::RealisticBudget {
                max_capex_m: 150.0,
                max_annual_opex_m: 40.0,
            },
            horizon_years: 25,
            discount_rate: 0.04,
            fare_per_boarding_usd: 2.0,
            include_farebox_revenue: true,
            regional_cost_mult: 1.0,
        };
        let sum = evaluate_economics(&hill, &net, &cfg, 40_000, 120_000.0);
        assert!(
            sum.capex_total_m > 350.0,
            "deep metro + depot must cost > $350M"
        );
        assert!(!sum.within_budget, "must flag capex budget overflow");
        assert_eq!(
            sum.lines[1].total_capex_m, 0.0,
            "existing line must have $0 CAPEX"
        );
        assert!(
            sum.lines[1].annual_opex_m > 0.0,
            "existing line still incurs annual OPEX"
        );
        assert!(sum.annual_farebox_m > 20.0);
        assert!(sum.npv_net_cost_m < sum.npv_gross_cost_m);
        assert!(sum.annual_co2_saved_tons > 0.0);

        // Flat grid bus-only should fit easily under $150M CAPEX
        let grid = build_grid_city(8, 400.0);
        let mut bus_net = TransitNetwork::default();
        bus_net.add_depot(
            &grid,
            "Bus Garage".into(),
            TransitMode::Bus,
            MetersXY::new(-1000.0, 1000.0),
            30,
        );
        bus_net.add_line_from_waypoints(
            &grid,
            "B1".into(),
            TransitMode::Bus,
            &[MetersXY::new(-1000.0, 0.0), MetersXY::new(1000.0, 0.0)],
            false,
            false,
            LockState::Proposed,
            None,
        );
        let bus_sum = evaluate_economics(&grid, &bus_net, &cfg, 12_000, 25_000.0);
        assert!(
            bus_sum.within_budget,
            "bus network should fit under $150M CAPEX: {:?}",
            bus_sum
        );

        // Congested peak cycle must increase annual OPEX via vehicle-hours even at identical distance!
        let mut congested_bus = bus_net.clone();
        let ff_rt = congested_bus.lines[0].round_trip_free_flow_time_s(&grid, &congested_bus.stops);
        congested_bus.lines[0].planning_cycle_s = Some(ff_rt * 2.5);
        let cong_sum = evaluate_economics(&grid, &congested_bus, &cfg, 12_000, 25_000.0);
        assert!(
            cong_sum.annual_opex_m > bus_sum.annual_opex_m * 1.25,
            "congested bus cycle must raise OPEX via driver vehicle-hours: free={:.2}M vs cong={:.2}M",
            bus_sum.annual_opex_m,
            cong_sum.annual_opex_m
        );
    }
}
