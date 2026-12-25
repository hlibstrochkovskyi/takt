//! Vehicle loads, crowding discomfort and denied boardings of one transit service.
//!
//! A "service" is either one scheduled run or all departures of a frequency-based route in one
//! time slot. The full simulation and the fast evaluator use the same rules.

/// Passengers who ride from stop `board` to stop `alight` of a service.
#[derive(Debug, Clone, Copy)]
pub struct Ride {
    /// Sort key that identifies the service.
    pub service: u64,
    pub board: u16,
    pub alight: u16,
    pub passengers: f32,
}

/// Load situation at one stop and on the segment behind it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StopLoad {
    /// Passengers who want to board here.
    pub boarding: f32,
    /// Boarding passengers left behind because the vehicles are full.
    pub denied: f32,
    /// Passengers on board plus those left behind, relative to capacity. Above 1 if people
    /// cannot board.
    pub load: f32,
}

impl StopLoad {
    /// Extra wait as a multiple of the headway. Each vehicle leaves the same share behind, so the
    /// number of missed vehicles is geometrically distributed.
    pub fn missed_vehicles(&self) -> f32 {
        if self.denied <= 0.0 || self.boarding <= 0.0 {
            return 0.0;
        }
        let missed = self.denied / self.boarding;
        (missed / (1.0 - missed).max(0.1)).min(3.0)
    }
}

/// Perceived in-vehicle time multiplier for a load factor (standing starts near 75%).
#[inline]
pub fn crowding_multiplier(load: f32) -> f32 {
    1.0 + 0.45 * (load.min(1.0) - 0.75).max(0.0) / 0.25
}

/// Loads a service stop by stop. Passengers left behind do not ride, so they neither fill the
/// following segments nor count as denied again. `rides` must be sorted by boarding stop.
pub fn load_service(rides: &[Ride], num_stops: usize, capacity: f32) -> Vec<StopLoad> {
    let capacity = capacity.max(1e-3);
    let mut stops = vec![StopLoad::default(); num_stops];
    let mut leaving = vec![0.0f32; num_stops];
    let mut on_board = 0.0f32;
    let mut next = 0;
    for s in 0..num_stops {
        on_board = (on_board - leaving[s]).max(0.0);
        let first = next;
        while next < rides.len() && rides[next].board as usize == s {
            next += 1;
        }
        let group = &rides[first..next];
        let boarding: f32 = group.iter().map(|r| r.passengers).sum();
        let admitted = boarding.min((capacity - on_board).max(0.0));
        if boarding > 0.0 {
            let share = admitted / boarding;
            for r in group {
                leaving[(r.alight as usize).min(num_stops - 1)] += r.passengers * share;
            }
        }
        stops[s] = StopLoad {
            boarding,
            denied: boarding - admitted,
            load: (on_board + boarding) / capacity,
        };
        on_board += admitted;
    }
    stops
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ride(board: u16, alight: u16, passengers: f32) -> Ride {
        Ride {
            service: 0,
            board,
            alight,
            passengers,
        }
    }

    #[test]
    fn passengers_left_behind_are_counted_once_and_do_not_ride_on() {
        // 150 people want to ride 0 -> 3 and 20 people 1 -> 3 on vehicles with 100 places.
        let stops = load_service(&[ride(0, 3, 150.0), ride(1, 3, 20.0)], 4, 100.0);
        assert_eq!(stops[0].denied, 50.0);
        assert_eq!(stops[0].load, 1.5);
        assert_eq!(stops[1].denied, 20.0);
        assert_eq!(stops[1].load, 1.2);
        assert_eq!(
            stops[2],
            StopLoad {
                boarding: 0.0,
                denied: 0.0,
                load: 1.0
            }
        );
        assert_eq!(stops[3].load, 0.0);
    }

    #[test]
    fn free_places_after_alighting_can_be_used_again() {
        let stops = load_service(&[ride(0, 1, 90.0), ride(1, 2, 90.0)], 3, 100.0);
        assert!(stops.iter().all(|s| s.denied == 0.0));
        assert!((stops[1].load - 0.9).abs() < 1e-6);
    }

    #[test]
    fn waiting_grows_with_the_share_left_behind() {
        let wait = |demand| load_service(&[ride(0, 1, demand)], 2, 100.0)[0].missed_vehicles();
        assert_eq!(wait(100.0), 0.0);
        assert!((wait(200.0) - 1.0).abs() < 1e-5);
        assert_eq!(wait(10_000.0), 3.0);
        assert!(crowding_multiplier(0.5) == 1.0 && crowding_multiplier(2.0) == 1.45);
    }
}
