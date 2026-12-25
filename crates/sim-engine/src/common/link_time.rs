//! Volume-delay function for estimates without a queue simulation.

const BPR_ALPHA: f32 = 0.15;
const MEAN_OVERLOAD_DELAY_S: f32 = 900.0;

/// Mean link travel time of a period in which `load` is the peak-hour volume relative to
/// capacity. Below capacity this is the BPR curve. Above it a queue builds up for about an hour,
/// which delays the vehicles of the period by a quarter of the excess hour on average.
#[inline]
pub fn volume_delay_s(free_flow_s: f32, load: f32) -> f32 {
    let undersaturated = load.clamp(0.0, 1.0).powi(4);
    free_flow_s * (1.0 + BPR_ALPHA * undersaturated) + MEAN_OVERLOAD_DELAY_S * (load - 1.0).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_grows_with_the_load() {
        assert_eq!(volume_delay_s(20.0, 0.0), 20.0);
        let mut last = 0.0;
        for load in [0.3, 0.8, 1.0, 1.1, 2.0, 5.0] {
            let time = volume_delay_s(20.0, load);
            assert!(time > last);
            last = time;
        }
    }
}
