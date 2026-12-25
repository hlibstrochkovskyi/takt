use super::output::{percentile_idx, SimXRayIndex};
use super::plans::{DayLeg, NEVER};
use super::tours::Schedule;
use crate::common::{SimMetrics, TravelMode, SECONDS_PER_DAY};
use crate::crowding::TransitSummary;

/// Totals over the travelled car legs in seconds and metres.
#[derive(Default)]
struct Driving {
    time_s: f64,
    free_flow_s: f64,
    distance_m: f64,
    trips: u32,
}

#[derive(Default)]
struct Riding {
    time_s: f64,
    transfers: u64,
    trips: u32,
}

/// Mean, median and 90th percentile in minutes.
fn time_statistics(times_s: &mut [f32]) -> [f32; 3] {
    if times_s.is_empty() {
        return [0.0; 3];
    }
    let mean = times_s.iter().map(|&t| t as f64).sum::<f64>() / times_s.len() as f64;
    let mut percentile = |share| {
        let i = percentile_idx(times_s.len(), share);
        *times_s.select_nth_unstable_by(i, f32::total_cmp).1 / 60.0
    };
    [mean as f32 / 60.0, percentile(0.5), percentile(0.9)]
}

fn ratio(sum: f64, by: f64) -> f32 {
    if by > 0.0 {
        (sum / by) as f32
    } else {
        0.0
    }
}

/// Fills `SimMetrics` except for the network-wide figures of the queue simulation, and the
/// per-trip results for the inspector.
pub(super) fn evaluate_day(
    schedule: &Schedule,
    day: &[DayLeg],
    transit: TransitSummary,
    scale: u32,
) -> (SimMetrics, SimXRayIndex) {
    let n = day.len();
    let mut xray = SimXRayIndex {
        trip_mode: vec![255; n],
        trip_duration_s: vec![0.0; n],
        departure_s: vec![0; n],
        completed: vec![false; n],
        ..SimXRayIndex::default()
    };
    // Trips by mode, indexed by `TravelMode`.
    let mut by_mode = [0u32; 4];
    let (mut unreachable, mut active) = (0u32, 0u32);
    let (mut deferred, mut deferred_transit) = (0u32, 0u32);
    let mut times_s = Vec::with_capacity(n);
    let mut driving = Driving::default();
    let mut riding = Riding::default();
    let mut hourly_departures = vec![0u32; 24];
    let mut hourly = [(0.0f64, 0.0f64); 24];

    for (leg, done) in schedule.legs.iter().zip(day) {
        let trip = leg.trip as usize;
        xray.departure_s[trip] = done.departure_s;
        let Some(mode) = done.plan.mode() else {
            unreachable += 1;
            continue;
        };
        xray.trip_mode[trip] = mode as u8;
        by_mode[mode as usize] += 1;
        if done.departure_s >= SECONDS_PER_DAY {
            deferred += 1;
            deferred_transit += u32::from(mode == TravelMode::Transit);
            continue;
        }
        let hour = (done.departure_s / 3600) as usize;
        hourly_departures[hour] += scale;
        if let (Some(route), true) = (done.plan.car_route(), done.arrival_s != NEVER) {
            let parked = done.arrival_s as f64 - (leg.parking_s.ceil() as f64);
            let seconds = (parked - done.departure_s as f64).max(1.0);
            driving.time_s += seconds;
            driving.free_flow_s += route.free_flow_s as f64;
            driving.distance_m += route.length_m as f64;
            driving.trips += 1;
            hourly[hour].0 += route.length_m as f64;
            hourly[hour].1 += seconds;
        }
        if done.arrival_s >= SECONDS_PER_DAY {
            // The arrival is unknown, only the time until midnight is observed.
            active += 1;
            xray.trip_duration_s[trip] = (SECONDS_PER_DAY - done.departure_s) as f32;
            continue;
        }
        let seconds = (done.arrival_s - done.departure_s) as f32;
        xray.completed[trip] = true;
        xray.trip_duration_s[trip] = seconds;
        times_s.push(seconds);
        if let Some(ride) = done.plan.ride() {
            riding.time_s += seconds as f64;
            riding.transfers += ride.transfers() as u64;
            riding.trips += 1;
        }
    }

    let trips_by = |mode: TravelMode| by_mode[mode as usize] * scale;
    let reachable = by_mode.iter().sum::<u32>().max(1) as f32;
    let share = |mode: TravelMode| by_mode[mode as usize] as f32 / reachable * 100.0;
    let completed_cars = xray
        .completed
        .iter()
        .zip(&xray.trip_mode)
        .filter(|(&done, &mode)| done && mode == TravelMode::Car as u8)
        .count() as u32;
    let [mean, median, p90] = time_statistics(&mut times_s);
    let metrics = SimMetrics {
        total_trips: n as u32 * scale,
        car_trips: trips_by(TravelMode::Car),
        walk_trips: trips_by(TravelMode::Walk),
        bike_trips: trips_by(TravelMode::Bike),
        transit_trips: trips_by(TravelMode::Transit),
        completed_car_trips: completed_cars * scale,
        active_at_midnight: active * scale,
        deferred_trips: deferred * scale,
        deferred_transit_trips: deferred_transit * scale,
        unreachable_trips: unreachable * scale,
        car_share_pct: share(TravelMode::Car),
        walk_share_pct: share(TravelMode::Walk),
        bike_share_pct: share(TravelMode::Bike),
        transit_share_pct: share(TravelMode::Transit),
        avg_travel_time_min: mean,
        p50_travel_time_min: median,
        p90_travel_time_min: p90,
        avg_car_time_min: ratio(driving.time_s / 60.0, driving.trips as f64),
        avg_transit_time_min: ratio(riding.time_s / 60.0, riding.trips as f64),
        avg_car_speed_kmh: ratio(driving.distance_m * 3.6, driving.time_s),
        congestion_index: (ratio(driving.time_s, driving.free_flow_s) - 1.0).max(0.0),
        avg_transit_transfers: ratio(riding.transfers as f64, riding.trips as f64),
        denied_boardings: transit.denied,
        peak_crowding_ratio: transit.peak_load,
        line_ridership: transit.lines,
        hourly_departures,
        hourly_avg_speed_kmh: hourly
            .iter()
            .map(|&(distance, time)| ratio(distance * 3.6, time))
            .collect(),
        ..SimMetrics::default()
    };
    (metrics, xray)
}
