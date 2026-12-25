//! Costs, revenue and emissions of a transit network in US dollars. The unit costs are rounded
//! planning values for Central Europe, to be scaled with `EconConfig::regional_cost_mult`.

mod unit_costs;

use core_types::{CityWorld, LineId};
use serde::{Deserialize, Serialize};
use transit_model::{TransitLine, TransitMode, TransitNetwork};
use unit_costs::{station_cost_m, UnitCosts};

/// Working days that carry as many passengers as a whole year.
pub const ANNUAL_EQUIVALENT_DAYS: f64 = 310.0;

/// Well-to-wheel emissions of an average car in the EU per kilometre.
pub const CAR_CO2_KG_PER_VKT: f64 = 0.195;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum BudgetMode {
    /// Costs are computed but not limited.
    InfiniteSandbox,
    /// Limits on the total investment and the annual operating cost after fares, in million USD.
    RealisticBudget {
        max_capex_m: f64,
        max_annual_opex_m: f64,
    },
}

impl BudgetMode {
    /// Without a limit if both are missing, `None` if one of them makes no sense.
    pub fn from_limits(capex_m: Option<f64>, annual_opex_m: Option<f64>) -> Option<Self> {
        if capex_m.is_none() && annual_opex_m.is_none() {
            return Some(Self::InfiniteSandbox);
        }
        let limit = |value: Option<f64>| value.unwrap_or(f64::INFINITY);
        let (max_capex_m, max_annual_opex_m) = (limit(capex_m), limit(annual_opex_m));
        (max_capex_m >= 0.0 && max_annual_opex_m >= 0.0).then_some(Self::RealisticBudget {
            max_capex_m,
            max_annual_opex_m,
        })
    }
}

impl Default for BudgetMode {
    fn default() -> Self {
        Self::InfiniteSandbox
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EconConfig {
    pub budget_mode: BudgetMode,
    pub horizon_years: u32,
    /// Real discount rate per year.
    pub discount_rate: f64,
    /// Average fare per journey, transfers included.
    pub fare_per_boarding_usd: f64,
    /// Subtract the fares from the operating cost.
    pub include_farebox_revenue: bool,
    /// Prices relative to Central Europe, e.g. 1.8 for North America.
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

/// Costs of one line in million USD. Existing lines need no investment.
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
    /// Part of the operating cost that grows with the number of departures.
    #[serde(default)]
    pub annual_running_m: f64,
    pub annual_co2_tons: f64,
}

/// Result of `evaluate_economics`. Fields ending in `_m` are in million USD.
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
    /// Operating cost after fares, negative if the network makes a profit.
    pub net_annual_subsidy_m: f64,
    /// Present value of investment, renewal and operation within the horizon, less the value that
    /// tracks, stations and vehicles still have at its end.
    pub npv_gross_cost_m: f64,
    /// The same after fares.
    pub npv_net_cost_m: f64,
    /// `npv_net_cost_m` as an annuity per journey.
    pub cost_per_boarding_usd: f64,
    /// Fares as a share of the operating cost.
    pub farebox_recovery_ratio: f64,
    pub annual_transit_co2_tons: f64,
    /// Avoided car traffic less the emissions of the transit vehicles.
    pub annual_co2_saved_tons: f64,
    pub within_budget: bool,
    pub capex_utilization_pct: f64,
    pub opex_utilization_pct: f64,
    pub lines: Vec<LineEconBreakdown>,
}

/// Present value of one dollar per year over `years` years.
pub fn pv_annuity_factor(years: u32, discount_rate: f64) -> f64 {
    let n = years.max(1) as f64;
    let r = discount_rate.clamp(0.0, 0.25);
    if r <= 1e-9 {
        n
    } else {
        (1.0 - (1.0 + r).powf(-n)) / r
    }
}

/// Annual cost of the vehicles and their operation in million USD, which is proportional to the
/// frequency of the line.
pub fn annual_service_cost_m(line: &LineEconBreakdown, discount_rate: f64) -> f64 {
    let life_years = UnitCosts::of(line.mode).vehicle_life_years;
    line.annual_running_m + line.fleet_capex_m / pv_annuity_factor(life_years, discount_rate)
}

/// Present value of buying an asset now and again whenever it is worn out, less the value left at
/// the end of the horizon, which falls linearly over its life.
fn life_cycle_cost(price: f64, life_years: u32, horizon_years: u32, discount_rate: f64) -> f64 {
    let discounted = |value: f64, year: u32| value / (1.0 + discount_rate).powi(year as i32);
    let mut cost = 0.0;
    let mut year = 0;
    while year < horizon_years {
        cost += discounted(price, year);
        year += life_years;
    }
    let unused = (year - horizon_years) as f64 / life_years as f64;
    cost - discounted(price * unused, horizon_years)
}

/// Prices the network. `daily_boardings` are journeys, so transfers do not count twice.
/// `daily_car_vkt_saved_km` is the car traffic avoided compared to a city without the network.
pub fn evaluate_economics(
    world: &CityWorld,
    net: &TransitNetwork,
    cfg: &EconConfig,
    daily_boardings: u32,
    daily_car_vkt_saved_km: f64,
) -> EconomicsSummary {
    let price_level = cfg.regional_cost_mult.clamp(0.25, 4.0);
    let horizon = cfg.horizon_years.max(1);
    let rate = cfg.discount_rate.clamp(0.0, 0.25);
    let mut sum = EconomicsSummary {
        horizon_years: horizon,
        discount_rate: rate,
        ..Default::default()
    };
    let mut assets_npv_m = 0.0;
    let mut invest = |price: f64, life_years: u32| {
        assets_npv_m += life_cycle_cost(price, life_years, horizon, rate);
    };

    for line in &net.lines {
        let costs = UnitCosts::of(line.mode);
        let priced = price_line(world, net, line, price_level);
        invest(priced.infra_capex_m, costs.track_life_years);
        invest(priced.station_capex_m, costs.stop_life_years);
        invest(priced.fleet_capex_m, costs.vehicle_life_years);
        sum.capex_infra_m += priced.infra_capex_m;
        sum.capex_stations_m += priced.station_capex_m;
        sum.capex_fleet_m += priced.fleet_capex_m;
        sum.annual_opex_m += priced.annual_opex_m;
        sum.annual_transit_co2_tons += priced.annual_co2_tons;
        sum.lines.push(priced);
    }
    for depot in &net.depots {
        let costs = UnitCosts::of(depot.mode);
        if !depot.is_existing {
            let land = depot.land_cost_mult.clamp(0.8, 5.0) as f64;
            let stabling_m = depot.capacity_vehicles as f64 * costs.depot_per_vehicle_m;
            let price = (costs.depot_m * land + stabling_m) * price_level;
            invest(price, unit_costs::DEPOT_LIFE_YEARS);
            sum.capex_depots_m += price;
        }
        sum.annual_opex_m += costs.depot_upkeep_m * price_level;
    }
    sum.capex_total_m =
        sum.capex_infra_m + sum.capex_stations_m + sum.capex_fleet_m + sum.capex_depots_m;

    let annual_journeys = daily_boardings as f64 * ANNUAL_EQUIVALENT_DAYS;
    if cfg.include_farebox_revenue {
        sum.annual_farebox_m = annual_journeys * cfg.fare_per_boarding_usd.max(0.0) / 1e6;
    }
    sum.net_annual_subsidy_m = sum.annual_opex_m - sum.annual_farebox_m;
    let annuity = pv_annuity_factor(horizon, rate);
    sum.npv_gross_cost_m = assets_npv_m + sum.annual_opex_m * annuity;
    sum.npv_net_cost_m = assets_npv_m + sum.net_annual_subsidy_m * annuity;
    if sum.annual_opex_m > 0.0 {
        sum.farebox_recovery_ratio = sum.annual_farebox_m / sum.annual_opex_m;
    }
    if annual_journeys > 0.0 {
        sum.cost_per_boarding_usd = sum.npv_net_cost_m / annuity * 1e6 / annual_journeys;
    }

    check_budget(cfg, &mut sum);
    let avoided_kg = daily_car_vkt_saved_km * ANNUAL_EQUIVALENT_DAYS * CAR_CO2_KG_PER_VKT;
    sum.annual_co2_saved_tons = avoided_kg / 1_000.0 - sum.annual_transit_co2_tons;
    sum
}

fn price_line(
    world: &CityWorld,
    net: &TransitNetwork,
    line: &TransitLine,
    price_level: f64,
) -> LineEconBreakdown {
    let costs = UnitCosts::of(line.mode);
    let round_trip_km = line.round_trip_length_m(world, &net.stops) as f64 / 1000.0;
    let round_trip_s = line.planning_round_trip_s(world, &net.stops);
    let (_, total_fleet) = line.fleet_requirement_from_round_trip(round_trip_s);
    // Where the two directions take different streets, a route kilometre and a stop consist of one
    // half in each. This way, reversing a line does not change its price.
    let paired = !line.is_loop && !line.reverse_stops.is_empty();
    let (route_km, stops) = if paired {
        let platforms = line.forward_stops.len() + line.reverse_stops.len();
        (0.5 * round_trip_km, 0.5 * platforms as f64)
    } else {
        let one_way_km = line.one_way_length_m(world, &net.stops) as f64 / 1000.0;
        (one_way_km, line.forward_stops.len() as f64)
    };

    let is_existing = line.lock_state.is_existing();
    let (mut infra, mut stations, mut fleet) = (0.0, 0.0, 0.0);
    if !is_existing {
        infra = unit_costs::track_cost_m(line, route_km) * price_level;
        stations = if line.mode == TransitMode::Metro {
            let stations = line
                .forward_stops
                .iter()
                .filter_map(|s| net.stops.get(s.as_usize()));
            stations
                .map(|stop| station_cost_m(stop.depth_m() as f64))
                .sum::<f64>()
        } else {
            stops * costs.stop_m
        } * price_level;
        // Vehicles are traded internationally.
        fleet = total_fleet as f64 * costs.vehicle_m;
    }

    let (daily_km, daily_hours) =
        daily_service(world, net, line, round_trip_s as f64, round_trip_km);
    let annual_veh_km = daily_km * ANNUAL_EQUIVALENT_DAYS;
    let annual_hours = daily_hours * ANNUAL_EQUIVALENT_DAYS;
    let running_m = (annual_veh_km * costs.per_km_usd + annual_hours * costs.per_hour_usd) / 1e6;
    let upkeep_m = route_km * costs.route_km_upkeep_m + stops * costs.stop_upkeep_m;
    LineEconBreakdown {
        line_id: line.id,
        name: line.name.clone(),
        mode: line.mode,
        is_existing,
        length_km: route_km,
        total_fleet,
        infra_capex_m: infra,
        station_capex_m: stations,
        fleet_capex_m: fleet,
        total_capex_m: infra + stations + fleet,
        annual_veh_km,
        annual_opex_m: (running_m + upkeep_m) * price_level,
        annual_running_m: running_m * price_level,
        annual_co2_tons: annual_veh_km * costs.co2_kg_per_km / 1_000.0,
    }
}

/// Vehicle kilometres and paid hours, including the breaks at the terminals, on a working day.
fn daily_service(
    world: &CityWorld,
    net: &TransitNetwork,
    line: &TransitLine,
    peak_round_trip_s: f64,
    round_trip_km: f64,
) -> (f64, f64) {
    let paid_hours = |run_s: f64| run_s * (1.0 + line.mode.spec().recovery_ratio as f64) / 3600.0;
    if !line.timetable.is_empty() {
        let run_s = line
            .timetable
            .iter()
            .filter_map(|run| Some(run.last()?[0].saturating_sub(run.first()?[1]) as f64));
        let one_way_km = line.one_way_length_m(world, &net.stops) as f64 / 1000.0;
        let km = line.timetable.len() as f64 * one_way_km;
        return (km, paid_hours(run_s.sum()));
    }
    let departures = line.service.daily_departures_per_dir() as f64;
    let peak = line.service.departures_between(23_400, 34_200)
        + line.service.departures_between(57_600, 68_400);
    let off_peak = (departures - peak as f64).max(0.0);
    let free_flow_s = line.round_trip_free_flow_time_s(world, &net.stops) as f64;
    let peak_s = peak_round_trip_s.max(free_flow_s);
    // Some of the peak congestion remains during the day.
    let off_peak_s = 0.65 * free_flow_s + 0.35 * peak_s;
    let run_s = peak as f64 * peak_s + off_peak * off_peak_s;
    (departures * round_trip_km, paid_hours(run_s))
}

fn check_budget(cfg: &EconConfig, sum: &mut EconomicsSummary) {
    sum.within_budget = true;
    let BudgetMode::RealisticBudget {
        max_capex_m,
        max_annual_opex_m,
    } = cfg.budget_mode
    else {
        return;
    };
    // Share of the limit in percent. A limit may be infinite or zero.
    let used_pct = |cost: f64, limit: f64| {
        if cost <= 0.0 || limit == f64::INFINITY {
            0.0
        } else {
            (cost / limit.max(0.0) * 100.0).min(999.0)
        }
    };
    let opex = sum.net_annual_subsidy_m.max(0.0);
    sum.capex_utilization_pct = used_pct(sum.capex_total_m, max_capex_m);
    sum.opex_utilization_pct = used_pct(opex, max_annual_opex_m);
    sum.within_budget = sum.capex_total_m <= max_capex_m.max(0.0) + 1e-6
        && opex <= max_annual_opex_m.max(0.0) + 1e-6;
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::synthetic::{build_grid_city, build_steep_hill_city};
    use core_types::MetersXY;
    use transit_model::LockState;

    fn network(
        world: &CityWorld,
        mode: TransitMode,
        lock: LockState,
        xs: &[f32],
    ) -> TransitNetwork {
        let mut net = TransitNetwork::default();
        net.add_depot(
            world,
            "Depot".into(),
            mode,
            MetersXY::new(-600.0, 600.0),
            20,
        );
        let points: Vec<_> = xs.iter().map(|&x| MetersXY::new(x, 0.0)).collect();
        net.add_line_from_waypoints(world, "L".into(), mode, &points, false, false, lock, None);
        net
    }

    fn budget(max_capex_m: f64, max_annual_opex_m: f64) -> EconConfig {
        EconConfig {
            budget_mode: BudgetMode::RealisticBudget {
                max_capex_m,
                max_annual_opex_m,
            },
            ..Default::default()
        }
    }

    #[test]
    fn an_asset_that_outlives_the_horizon_only_costs_the_years_in_use() {
        // Without interest, half of the life is half of the price.
        assert!((life_cycle_cost(100.0, 50, 25, 0.0) - 50.0).abs() < 1e-9);
        // Two and a half lives.
        assert!((life_cycle_cost(100.0, 10, 25, 0.0) - 250.0).abs() < 1e-9);
        // Interest makes early payments and late returns more expensive.
        let cost = life_cycle_cost(100.0, 50, 25, 0.04);
        assert!((cost - (100.0 - 50.0 / 1.04f64.powi(25))).abs() < 1e-9);
    }

    #[test]
    fn a_deep_metro_breaks_a_budget_that_a_bus_line_keeps() {
        let hill = build_steep_hill_city();
        let metro = network(
            &hill,
            TransitMode::Metro,
            LockState::Proposed,
            &[-500.0, 0.0, 500.0],
        );
        let cfg = budget(150.0, 40.0);
        let sum = evaluate_economics(&hill, &metro, &cfg, 40_000, 120_000.0);
        assert!(sum.capex_total_m > 350.0 && !sum.within_budget);
        assert!(sum.capex_utilization_pct > 200.0);
        assert!(sum.annual_farebox_m > 20.0 && sum.annual_co2_saved_tons > 0.0);
        assert!(sum.npv_net_cost_m < sum.npv_gross_cost_m);

        let grid = build_grid_city(8, 400.0);
        let bus = network(
            &grid,
            TransitMode::Bus,
            LockState::Proposed,
            &[-1000.0, 1000.0],
        );
        assert!(evaluate_economics(&grid, &bus, &cfg, 12_000, 25_000.0).within_budget);
        assert!(!evaluate_economics(&grid, &bus, &budget(0.0, 40.0), 0, 0.0).within_budget);
    }

    #[test]
    fn existing_lines_only_cost_operation() {
        let grid = build_grid_city(8, 400.0);
        let bus = network(
            &grid,
            TransitMode::Bus,
            LockState::ExistingLocked,
            &[-1000.0, 1000.0],
        );
        let sum = evaluate_economics(&grid, &bus, &EconConfig::default(), 0, 0.0);
        assert_eq!(sum.lines[0].total_capex_m, 0.0);
        assert!(sum.lines[0].annual_opex_m > 0.0);
    }

    #[test]
    fn congestion_raises_the_operating_cost() {
        let grid = build_grid_city(8, 400.0);
        let mut bus = network(
            &grid,
            TransitMode::Bus,
            LockState::Proposed,
            &[-1000.0, 1000.0],
        );
        let opex = |net: &TransitNetwork| {
            let sum = evaluate_economics(&grid, net, &EconConfig::default(), 0, 0.0);
            sum.lines[0].annual_opex_m
        };
        let before = opex(&bus);
        let free_flow_s = bus.lines[0].round_trip_free_flow_time_s(&grid, &bus.stops);
        bus.lines[0].planning_cycle_s = Some(2.5 * free_flow_s);
        assert!(opex(&bus) > 1.25 * before);
    }

    #[test]
    fn the_price_level_scales_everything_but_vehicles() {
        let grid = build_grid_city(8, 400.0);
        let tram = network(
            &grid,
            TransitMode::Tram,
            LockState::Proposed,
            &[-1000.0, 1000.0],
        );
        let priced = |regional_cost_mult: f64| {
            let cfg = EconConfig {
                regional_cost_mult,
                ..Default::default()
            };
            evaluate_economics(&grid, &tram, &cfg, 0, 0.0)
        };
        let (one, two) = (priced(1.0), priced(2.0));
        assert!((two.annual_opex_m / one.annual_opex_m - 2.0).abs() < 1e-9);
        assert!((two.capex_depots_m / one.capex_depots_m - 2.0).abs() < 1e-9);
        assert_eq!(two.capex_fleet_m, one.capex_fleet_m);
    }
}
