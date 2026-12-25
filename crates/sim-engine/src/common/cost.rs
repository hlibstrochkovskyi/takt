use super::config::{SimConfig, NUM_ROUTING_PERIODS};
use core_types::MetersXY;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum TravelMode {
    Car = 0,
    Walk = 1,
    Transit = 2,
    Bike = 3,
}

/// Routing period of a second of the day: night until 6:00, morning peak until 10:00, midday
/// until 15:00, afternoon peak until 19:00, evening until 22:00 and late evening.
pub fn routing_period(sec: u32) -> usize {
    const START_HOUR: [u32; NUM_ROUTING_PERIODS] = [0, 6, 10, 15, 19, 22];
    START_HOUR
        .iter()
        .rposition(|h| sec / 3600 >= *h)
        .unwrap_or(0)
}

/// Value of time of the three equally common income classes relative to the mean. The mean of
/// the reciprocals is one, which keeps the average weight of money.
pub const VOT_CLASS_MULTS: [f32; 3] = [0.68, 1.05, 1.72];

/// Seconds that are worth as much as `usd` to an average traveller.
fn money_s(usd: f32, config: &SimConfig) -> f32 {
    usd.max(0.0) / config.value_of_time_usd_per_hr.max(5.0) * 3600.0
}

pub fn car_cost_min(drive_s: f32, parking_s: f32, vot_mult: f32, config: &SimConfig) -> f32 {
    (drive_s + parking_s + config.car_monetary_equiv_s / vot_mult) / 60.0
}

pub fn walk_cost_min(walk_s: f32, config: &SimConfig) -> f32 {
    walk_s * config.walk_discomfort_mult / 60.0
}

pub fn bike_cost_min(ride_s: f32, config: &SimConfig) -> f32 {
    (ride_s * config.bike_discomfort_mult + config.bike_overhead_s) / 60.0
}

/// `perceived_s` is the weighted time of the journey including walking, waiting and transfers.
pub fn transit_cost_min(perceived_s: f32, vot_mult: f32, config: &SimConfig) -> f32 {
    (perceived_s + money_s(config.transit_fare_usd, config) / vot_mult) / 60.0
}

/// Cordon toll in minutes of an average traveller. Due when the straight line between origin and
/// destination enters, leaves or crosses the zone.
pub fn car_cordon_toll_min(origin: MetersXY, dest: MetersXY, config: &SimConfig) -> f32 {
    let Some(center) = config
        .cordon_center
        .filter(|_| config.cordon_radius_m > 10.0)
    else {
        return 0.0;
    };
    let inside = |p: MetersXY| p.distance_sq(center) <= config.cordon_radius_m.powi(2);
    let crosses = inside(origin) != inside(dest) || {
        let (dx, dy) = (dest.x - origin.x, dest.y - origin.y);
        let along = (center.x - origin.x) * dx + (center.y - origin.y) * dy;
        let t = (along / (dx * dx + dy * dy).max(1.0)).clamp(0.0, 1.0);
        let nearest = MetersXY::new(origin.x + t * dx, origin.y + t * dy);
        !inside(origin) && inside(nearest)
    };
    if crosses {
        money_s(config.cordon_toll_usd, config) / 60.0
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periods_cover_the_day() {
        let hours = [0, 5, 6, 9, 10, 14, 15, 18, 19, 21, 22, 23, 30];
        let periods = hours.map(|h| routing_period(h * 3600 + 3599));
        assert_eq!(periods, [0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 5]);
    }

    #[test]
    fn money_weighs_less_for_a_high_value_of_time_but_the_same_on_average() {
        let config = SimConfig::default();
        let money = |vot| car_cost_min(600.0, 0.0, vot, &config) - 10.0;
        assert!(money(VOT_CLASS_MULTS[0]) > 2.0 * money(VOT_CLASS_MULTS[2]));
        let mean = VOT_CLASS_MULTS.map(money).iter().sum::<f32>() / 3.0;
        assert!((mean / money(1.0) - 1.0).abs() < 0.02);
    }

    #[test]
    fn toll_is_due_for_entering_leaving_and_crossing() {
        let config = SimConfig {
            cordon_center: Some(MetersXY::new(0.0, 0.0)),
            cordon_radius_m: 500.0,
            cordon_toll_usd: 5.0,
            value_of_time_usd_per_hr: 30.0,
            ..Default::default()
        };
        let toll = |a: (f32, f32), b: (f32, f32)| {
            car_cordon_toll_min(MetersXY::new(a.0, a.1), MetersXY::new(b.0, b.1), &config)
        };
        assert!((toll((-900.0, 0.0), (0.0, 0.0)) - 10.0).abs() < 1e-3);
        assert!((toll((0.0, 0.0), (-900.0, 0.0)) - 10.0).abs() < 1e-3);
        assert!((toll((-900.0, 100.0), (900.0, 100.0)) - 10.0).abs() < 1e-3);
        assert_eq!(toll((-900.0, 0.0), (-700.0, 0.0)), 0.0);
        assert_eq!(toll((-900.0, 600.0), (900.0, 600.0)), 0.0);
        assert_eq!(toll((-100.0, 0.0), (100.0, 0.0)), 0.0);
    }
}
