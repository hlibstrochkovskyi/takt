//! Comparison of modelled traffic with counts, and fitting of the mode choice to them.

use crate::common::{SimConfig, NUM_ROUTING_PERIODS, PERIOD_HOURS};
use crate::error::SimError;
use crate::fast::FastEvalContext;
use crate::meso::road_queues::DEFAULT_CAR_OCCUPANCY;
use core_types::{AccessMask, CityWorld, EdgeId, LonLat, MetersXY};
use demand_gen::DemandModel;
use serde::{Deserialize, Serialize};
use std::ops::RangeInclusive;
use transit_model::TransitNetwork;

/// Counts farther from any street are rejected.
const MAX_SNAP_M: f32 = 75.0;

/// Difference of two hourly flows that tolerates larger relative errors on quiet streets:
/// `sqrt(2 (m - c)² / (m + c))`. British guidance (TAG unit M3.1) asks for less than 5 at 85 % of
/// the counts.
pub fn geh_statistic(modeled: f64, observed: f64) -> f64 {
    let sum = modeled + observed;
    if sum > 0.0 {
        (2.0 * (modeled - observed).powi(2) / sum).sqrt()
    } else {
        0.0
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CountSite {
    Edge(u32),
    /// Belongs to the nearest street. On two-way streets the bearing in degrees clockwise from
    /// north selects the direction. Without it, either one may be used.
    Point {
        lon: f64,
        lat: f64,
        bearing_deg: Option<f32>,
    },
}

/// Mean flow in one direction during a routing period.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrafficCount {
    pub label: String,
    pub site: CountSite,
    pub period: usize,
    pub vehicles_per_hour: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CountComparison {
    pub label: String,
    pub edge: u32,
    pub snap_dist_m: f32,
    pub modeled: f64,
    pub observed: f64,
    pub geh: f64,
}

impl CountComparison {
    pub fn error_pct(&self) -> Option<f64> {
        (self.observed > 0.0).then_some(100.0 * (self.modeled / self.observed - 1.0))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalibrationReport {
    pub items: Vec<CountComparison>,
    /// Counts without a street nearby.
    pub rejected: usize,
    pub median_geh: f64,
    pub mean_geh: f64,
    pub max_geh: f64,
    pub pct_geh_under_5: f64,
    pub pct_geh_under_10: f64,
    pub rmse: f64,
    pub r_squared: f64,
    pub mean_abs_error_pct: f64,
}

impl CalibrationReport {
    /// `None` without a single comparison.
    fn new(items: Vec<CountComparison>, rejected: usize) -> Option<Self> {
        let n = items.len() as f64;
        let mean =
            |values: &dyn Fn(&CountComparison) -> f64| items.iter().map(values).sum::<f64>() / n;
        let mut geh: Vec<f64> = items.iter().map(|item| item.geh).collect();
        geh.sort_by(f64::total_cmp);
        let max_geh = *geh.last()?;
        let median_geh = 0.5 * (geh[(geh.len() - 1) / 2] + geh[geh.len() / 2]);
        let mean_observed = mean(&|i| i.observed);
        let variance = mean(&|i| (i.observed - mean_observed).powi(2));
        let mean_square_error = mean(&|i| (i.modeled - i.observed).powi(2));
        let errors: Vec<f64> = items
            .iter()
            .filter_map(CountComparison::error_pct)
            .collect();
        Some(Self {
            rejected,
            median_geh,
            mean_geh: mean(&|i| i.geh),
            max_geh,
            pct_geh_under_5: 100.0 * mean(&|i| f64::from(i.geh < 5.0)),
            pct_geh_under_10: 100.0 * mean(&|i| f64::from(i.geh < 10.0)),
            rmse: mean_square_error.sqrt(),
            r_squared: if variance > 0.0 {
                1.0 - mean_square_error / variance
            } else {
                0.0
            },
            mean_abs_error_pct: errors.iter().map(|e| e.abs()).sum::<f64>()
                / errors.len().max(1) as f64,
            items,
        })
    }

    /// The criterion of the British guidance, for which no count may be left out.
    pub fn passes(&self) -> bool {
        self.rejected == 0 && self.pct_geh_under_5 >= 85.0
    }
}

/// Vehicles per hour and edge from the car trips per routing period.
pub fn period_trips_to_vph(period_edge_trips: &[Vec<f32>]) -> Vec<Vec<f32>> {
    period_edge_trips
        .iter()
        .zip(PERIOD_HOURS)
        .map(|(trips, hours)| {
            trips
                .iter()
                .map(|t| t / (hours * DEFAULT_CAR_OCCUPANCY))
                .collect()
        })
        .collect()
}

fn distance_to_segment(p: MetersXY, a: MetersXY, b: MetersXY) -> f32 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let along = (p.x - a.x) * dx + (p.y - a.y) * dy;
    let t = (along / (dx * dx + dy * dy).max(1e-6)).clamp(0.0, 1.0);
    p.distance_to(MetersXY::new(a.x + t * dx, a.y + t * dy))
}

/// Nearest edge open to cars and its distance. With a bearing, only edges whose nearest stretch
/// points within 60° of it are considered.
fn snap_to_street(world: &CityWorld, at: MetersXY, bearing_deg: Option<f32>) -> Option<(u32, f32)> {
    let heading = bearing_deg.map(|deg| deg.to_radians().sin_cos());
    let distance = |edge: u32| {
        let points = world.geometry.edge_points(EdgeId::new(edge));
        let nearest = points
            .windows(2)
            .map(|w| (distance_to_segment(at, w[0], w[1]), w[0], w[1]))
            .min_by(|a, b| a.0.total_cmp(&b.0))?;
        let (d, a, b) = nearest;
        let along = heading.is_none_or(|(east, north)| {
            (b.x - a.x) * east + (b.y - a.y) * north >= 0.5 * a.distance_to(b)
        });
        (d <= MAX_SNAP_M && along).then_some((edge, d))
    };
    (0..world.graph.num_edges() as u32)
        .filter(|&e| world.graph.edge_access[e as usize].contains(AccessMask::CAR))
        .filter_map(distance)
        .min_by(|a, b| a.1.total_cmp(&b.1))
}

/// Compares modelled flows by period and edge with counts. `None` if no count could be used.
pub fn compare_with_counts(
    world: &CityWorld,
    period_edge_vph: &[Vec<f32>],
    counts: &[TrafficCount],
) -> Option<CalibrationReport> {
    let compare = |count: &TrafficCount| {
        let (edge, snap_dist_m) = match count.site {
            CountSite::Edge(edge) => (edge, 0.0),
            CountSite::Point {
                lon,
                lat,
                bearing_deg,
            } => {
                let at = world.meta.proj.to_local(LonLat::new(lon, lat));
                snap_to_street(world, at, bearing_deg)?
            }
        };
        let modeled = *period_edge_vph.get(count.period)?.get(edge as usize)? as f64;
        let observed = count.vehicles_per_hour;
        Some(CountComparison {
            label: count.label.clone(),
            edge,
            snap_dist_m,
            modeled,
            observed,
            geh: geh_statistic(modeled, observed),
        })
    };
    let items: Vec<_> = counts.iter().filter_map(compare).collect();
    let rejected = counts.len() - items.len();
    CalibrationReport::new(items, rejected)
}

/// Reads counts from CSV. The columns are `label,edge_id,period,vph`, `label,lon,lat,period,vph` or
/// `label,lon,lat,bearing,period,vph`. A header, empty lines and lines starting with `#` are
/// ignored.
pub fn parse_traffic_counts_csv(csv: &str) -> Result<Vec<TrafficCount>, SimError> {
    let lines = csv
        .lines()
        .zip(1..)
        .map(|(line, number)| (line.trim(), number))
        .filter(|(line, _)| !line.is_empty() && !line.starts_with('#'));
    let mut counts = Vec::new();
    for (i, (line, number)) in lines.enumerate() {
        let columns: Vec<&str> = line.split(',').map(str::trim).collect();
        let is_header = i == 0 && columns.last().is_some_and(|c| c.parse::<f64>().is_err());
        if is_header {
            continue;
        }
        let count = parse_count(&columns)
            .map_err(|problem| SimError::InvalidConfig(format!("CSV line {number}: {problem}")))?;
        counts.push(count);
    }
    Ok(counts)
}

fn parse_count(columns: &[&str]) -> Result<TrafficCount, String> {
    fn number<T: std::str::FromStr>(name: &str, text: &str) -> Result<T, String> {
        text.parse().map_err(|_| format!("invalid {name} '{text}'"))
    }
    let point = |lon: &str, lat: &str, bearing_deg| {
        let (lon, lat) = (number::<f64>("lon", lon)?, number::<f64>("lat", lat)?);
        if (-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat) {
            Ok(CountSite::Point {
                lon,
                lat,
                bearing_deg,
            })
        } else {
            Err(format!("no such place: {lon}, {lat}"))
        }
    };
    let (label, site, period, flow) = match *columns {
        [label, edge, period, flow] => (
            label,
            CountSite::Edge(number("edge_id", edge)?),
            period,
            flow,
        ),
        [label, lon, lat, period, flow] => (label, point(lon, lat, None)?, period, flow),
        [label, lon, lat, bearing, period, flow] => {
            let bearing = if bearing.is_empty() {
                None
            } else {
                Some(number("bearing", bearing)?)
            };
            (label, point(lon, lat, bearing)?, period, flow)
        }
        _ => return Err(format!("expected 4, 5 or 6 columns, got {}", columns.len())),
    };
    let count = TrafficCount {
        label: label.to_string(),
        site,
        period: number("period", period)?,
        vehicles_per_hour: number("vph", flow)?,
    };
    if count.period >= NUM_ROUTING_PERIODS {
        return Err(format!("period must be below {NUM_ROUTING_PERIODS}"));
    }
    if !count.vehicles_per_hour.is_finite() || count.vehicles_per_hour < 0.0 {
        return Err("vph must not be negative".into());
    }
    Ok(count)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParameterCalibrationResult {
    pub initial_report: CalibrationReport,
    pub calibrated_report: CalibrationReport,
    pub calibrated_config: SimConfig,
    pub evaluations: u32,
}

/// Parameter that is varied to fit the counts.
struct Knob {
    value: fn(&mut SimConfig) -> &mut f32,
    step: f32,
    range: RangeInclusive<f32>,
}

const KNOBS: [Knob; 3] = [
    Knob {
        value: |c| &mut c.car_monetary_equiv_s,
        step: 240.0,
        range: 0.0..=2_400.0,
    },
    Knob {
        value: |c| &mut c.mnl_theta_per_min,
        step: 0.03,
        range: 0.03..=0.35,
    },
    Knob {
        value: |c| &mut c.bike_discomfort_mult,
        step: 0.25,
        range: 0.8..=2.5,
    },
];
/// The search ends when the steps have shrunk to this share.
const SMALLEST_STEP: f32 = 0.1;

/// Varies one parameter at a time and keeps what lowers the mean GEH. `max_rounds` of 0 only
/// compares.
pub fn calibrate_sim_parameters(
    world: &CityWorld,
    demand: &DemandModel,
    transit: &TransitNetwork,
    initial_config: SimConfig,
    measured_period_tt: Option<&[Vec<f32>]>,
    counts: &[TrafficCount],
    max_rounds: usize,
) -> Result<ParameterCalibrationResult, SimError> {
    let mut evaluations = 0;
    let mut evaluate = |config: &SimConfig| {
        evaluations += 1;
        let context = FastEvalContext::build(world, demand, config.clone(), measured_period_tt);
        let (_, trips) = context.evaluate_with_edge_volumes(world, transit);
        compare_with_counts(world, &period_trips_to_vph(&trips), counts).ok_or_else(|| {
            SimError::InvalidConfig("none of the traffic counts is near a street".into())
        })
    };
    let initial_report = evaluate(&initial_config)?;
    let mut best = (initial_config, initial_report.clone());
    let mut scale = 1.0;
    for _ in 0..max_rounds {
        let before = best.1.mean_geh;
        for knob in &KNOBS {
            for direction in [-1.0, 1.0] {
                let mut config = best.0.clone();
                let value = (knob.value)(&mut config);
                let new = (*value + direction * scale * knob.step)
                    .clamp(*knob.range.start(), *knob.range.end());
                if std::mem::replace(value, new) == new {
                    continue;
                }
                let report = evaluate(&config)?;
                if report.mean_geh < best.1.mean_geh {
                    best = (config, report);
                    break;
                }
            }
        }
        if best.1.mean_geh > 0.999 * before {
            scale *= 0.5;
            if scale < SMALLEST_STEP {
                break;
            }
        }
    }
    let (calibrated_config, calibrated_report) = best;
    Ok(ParameterCalibrationResult {
        initial_report,
        calibrated_report,
        calibrated_config,
        evaluations,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::synthetic::build_grid_city;
    use demand_gen::{generate_demand, DemandConfig};

    #[test]
    fn geh_follows_its_definition() {
        assert!((geh_statistic(1_100.0, 1_000.0) - (20_000.0f64 / 2_100.0).sqrt()).abs() < 1e-9);
        assert_eq!(geh_statistic(0.0, 0.0), 0.0);
    }

    #[test]
    fn counts_are_read_from_all_three_layouts() {
        let csv = "# comment\nlabel,edge_id,period,vph\nA,7,1,450\n\nB,8.6,49.9,3,300\nC,8.6,49.9,90,3,310\nD,8.6,49.9,,3,320\n";
        let counts = parse_traffic_counts_csv(csv).unwrap();
        let point = |bearing_deg| CountSite::Point {
            lon: 8.6,
            lat: 49.9,
            bearing_deg,
        };
        let sites: Vec<_> = counts.iter().map(|c| c.site.clone()).collect();
        assert_eq!(
            sites,
            [
                CountSite::Edge(7),
                point(None),
                point(Some(90.0)),
                point(None)
            ]
        );
        assert_eq!((counts[0].period, counts[0].vehicles_per_hour), (1, 450.0));
        for bad in [
            "A,0,9,100",
            "A,0,1,-5",
            "A,200,0,1,5",
            "A,0,1",
            "h\nA,0,1,x",
        ] {
            assert!(parse_traffic_counts_csv(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_bearing_selects_the_direction() {
        let city = build_grid_city(4, 300.0);
        let edge = (0..city.graph.num_edges() as u32)
            .find(|&e| city.graph.edge_access[e as usize].contains(AccessMask::CAR))
            .unwrap();
        let points = city.geometry.edge_points(EdgeId::new(edge));
        let (a, b) = (points[0], points[points.len() - 1]);
        let middle = MetersXY::new(0.5 * (a.x + b.x), 0.5 * (a.y + b.y));
        let bearing = (b.x - a.x).atan2(b.y - a.y).to_degrees();
        assert_eq!(
            snap_to_street(&city, middle, Some(bearing)).unwrap().0,
            edge
        );
        let (opposite, _) = snap_to_street(&city, middle, Some(bearing + 180.0)).unwrap();
        assert_eq!(
            city.graph.edge_sources[opposite as usize],
            city.graph.edge_targets[edge as usize]
        );
        assert!(snap_to_street(&city, MetersXY::new(9e4, 9e4), None).is_none());
    }

    #[test]
    fn calibration_recovers_flows_of_a_known_configuration() {
        let city = build_grid_city(6, 300.0);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 6_000,
                agent_scale: 1,
                ..Default::default()
            },
        )
        .unwrap();
        let transit = TransitNetwork::default();
        let truth = SimConfig::default();
        let context = FastEvalContext::build(&city, &demand, truth.clone(), None);
        let (_, trips) = context.evaluate_with_edge_volumes(&city, &transit);
        let flows = period_trips_to_vph(&trips);
        let counts: Vec<_> = (0..city.graph.num_edges())
            .filter(|&e| flows[1][e] > 10.0)
            .map(|e| TrafficCount {
                label: String::new(),
                site: CountSite::Edge(e as u32),
                period: 1,
                vehicles_per_hour: flows[1][e] as f64,
            })
            .collect();
        let report = compare_with_counts(&city, &flows, &counts).unwrap();
        assert!(report.passes() && report.max_geh < 1e-6 && report.r_squared > 0.999);

        let start = SimConfig {
            car_monetary_equiv_s: truth.car_monetary_equiv_s + 600.0,
            ..truth
        };
        let result =
            calibrate_sim_parameters(&city, &demand, &transit, start, None, &counts, 6).unwrap();
        assert!(result.calibrated_report.mean_geh < 0.35 * result.initial_report.mean_geh);

        let nowhere = [TrafficCount {
            site: CountSite::Edge(u32::MAX),
            ..counts[0].clone()
        }];
        assert!(compare_with_counts(&city, &flows, &nowhere).is_none());
    }
}
