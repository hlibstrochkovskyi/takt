use super::config::SimConfig;
use super::cost::TravelMode;

/// Generalized cost by mode in minutes. `None` if the mode is not available.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ModeCosts {
    pub car: Option<f32>,
    pub walk: Option<f32>,
    pub transit: Option<f32>,
    pub bike: Option<f32>,
}

/// Choice probabilities of a nested logit model in which walking and cycling share a nest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModeShares {
    pub car: f32,
    pub walk: f32,
    pub transit: f32,
    pub bike: f32,
    /// Expected minimum cost in minutes (logsum). Differences are changes in consumer surplus.
    pub logsum_min: f32,
}

/// `exp(-scale · (cost - best))`, zero for a missing alternative.
fn weight(cost: Option<f32>, best: f32, scale: f32) -> f32 {
    cost.map_or(0.0, |c| (-scale * (c - best)).exp())
}

fn cheapest(costs: &[Option<f32>]) -> Option<f32> {
    costs.iter().flatten().copied().reduce(f32::min)
}

impl ModeShares {
    /// Returns `None` if no mode is available.
    pub fn of(costs: &ModeCosts, config: &SimConfig) -> Option<Self> {
        let theta = config.mnl_theta_per_min.max(1e-4);
        let mu = config.active_nest_mu.clamp(0.25, 1.0);

        let mut walk_in_nest = 0.0;
        let active = cheapest(&[costs.walk, costs.bike]).map(|best| {
            let walk = weight(costs.walk, best, theta / mu);
            let sum = walk + weight(costs.bike, best, theta / mu);
            walk_in_nest = walk / sum;
            best - mu / theta * sum.ln()
        });

        let best = cheapest(&[costs.car, active, costs.transit])?;
        let car = weight(costs.car, best, theta);
        let nest = weight(active, best, theta);
        let transit = weight(costs.transit, best, theta);
        let sum = car + nest + transit;
        Some(Self {
            car: car / sum,
            walk: nest / sum * walk_in_nest,
            transit: transit / sum,
            bike: nest / sum * (1.0 - walk_in_nest),
            logsum_min: best - sum.ln() / theta,
        })
    }

    /// Picks a mode by a uniform draw from `[0, 1)`.
    pub fn choose(&self, draw: f32) -> TravelMode {
        let modes = [
            (self.car, TravelMode::Car),
            (self.walk, TravelMode::Walk),
            (self.bike, TravelMode::Bike),
            (self.transit, TravelMode::Transit),
        ];
        let mut left = draw;
        let mut last = TravelMode::Car;
        for (share, mode) in modes.into_iter().filter(|(share, _)| *share > 0.0) {
            if left < share {
                return mode;
            }
            left -= share;
            last = mode;
        }
        last
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shares(costs: [Option<f32>; 4], mu: f32) -> ModeShares {
        let [car, walk, transit, bike] = costs;
        let config = SimConfig {
            mnl_theta_per_min: 0.18,
            active_nest_mu: mu,
            ..Default::default()
        };
        let costs = ModeCosts {
            car,
            walk,
            transit,
            bike,
        };
        ModeShares::of(&costs, &config).unwrap()
    }

    #[test]
    fn a_nest_scale_of_one_is_the_plain_logit() {
        let costs: [f32; 4] = [22.0, 18.0, 20.0, 16.0];
        let s = shares(costs.map(Some), 1.0);
        let sum: f32 = costs.iter().map(|c| (-0.18 * c).exp()).sum();
        for (share, cost) in [s.car, s.walk, s.transit, s.bike].into_iter().zip(costs) {
            assert!((share - (-0.18 * cost).exp() / sum).abs() < 1e-5);
        }
        assert!((s.logsum_min + sum.ln() / 0.18).abs() < 1e-3);
    }

    #[test]
    fn a_new_bike_option_takes_more_from_walking_than_from_transit() {
        let before = [Some(20.0), Some(16.0), Some(19.0), None];
        let after = [Some(20.0), Some(16.0), Some(19.0), Some(15.0)];
        let relative_loss = |mu| {
            let (a, b) = (shares(before, mu), shares(after, mu));
            (1.0 - b.walk / a.walk, 1.0 - b.transit / a.transit)
        };
        let (walk, transit) = relative_loss(1.0);
        assert!((walk - transit).abs() < 1e-4);
        let (walk, transit) = relative_loss(0.65);
        assert!(walk > transit + 0.1, "walk {walk}, transit {transit}");
    }

    #[test]
    fn an_additional_mode_lowers_the_expected_cost() {
        let without = shares([Some(22.0), Some(28.0), None, Some(19.0)], 0.7);
        let with = shares([Some(22.0), Some(28.0), Some(16.0), Some(19.0)], 0.7);
        assert!(with.logsum_min < without.logsum_min - 1.0);
    }

    #[test]
    fn draws_reproduce_the_shares() {
        let s = shares([Some(22.0), Some(18.0), None, Some(16.0)], 0.65);
        let mut count = [0; 4];
        for i in 0..10_000 {
            count[s.choose(i as f32 / 10_000.0) as usize] += 1;
        }
        for (mode, share) in [
            (TravelMode::Car, s.car),
            (TravelMode::Walk, s.walk),
            (TravelMode::Bike, s.bike),
            (TravelMode::Transit, 0.0),
        ] {
            assert!((count[mode as usize] as f32 / 10_000.0 - share).abs() < 1e-3);
        }
        assert_eq!(s.choose(0.999_999_9), TravelMode::Bike);
    }

    #[test]
    fn nothing_available_means_no_choice() {
        assert_eq!(
            ModeShares::of(&ModeCosts::default(), &SimConfig::default()),
            None
        );
    }
}
