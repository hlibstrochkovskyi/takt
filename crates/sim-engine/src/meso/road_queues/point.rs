use super::*;

#[derive(Clone, Copy)]
struct Car {
    /// Next edge of the path to enter.
    pos: u32,
    end: u32,
    /// Edge whose downstream end the car has reached, `NONE` before the first edge.
    edge: u32,
    entered: u32,
    reserved: bool,
}

/// Unlimited-storage kernel. The FIFO exit time is fixed on entry, so each traversal needs one
/// event, plus one more if the car has to wait at an uncontrolled crossing.
#[allow(clippy::too_many_arguments)]
pub(super) fn run(
    graph: &RoadGraph,
    free_flow_s: &[f32],
    batch: &RoutedCarBatch,
    _veh_scale: f32,
    timing: &[LinkTiming],
    mut log: TripLog,
    record_96_bins: bool,
    ws: &mut QueueWorkspace,
) -> Result<QueueRunResult, SimError> {
    let m = graph.num_edges();
    let n = batch.trip_indices.len();
    let QueueWorkspace {
        successors,
        topology,
        crossings,
        wheel,
        bins,
        ..
    } = ws;
    let mut observer = Observer::new(m, false, record_96_bins.then_some(bins));
    wheel.reset(n);
    schedule_departures(wheel, batch, successors);

    let mut next_exit = vec![0u32; m];
    let mut cars: Vec<Car> = (0..n)
        .map(|i| {
            let (pos, end) = batch.car_path_range(i);
            Car {
                pos,
                end,
                edge: NONE,
                entered: 0,
                reserved: false,
            }
        })
        .collect();
    let mut on_links = 0usize;

    while let Some((now, id)) = wheel.pop() {
        let i = id as usize;
        let car = &mut cars[i];
        if car.edge == NONE {
            log.departure_s[i] = now / 1000;
        } else {
            let e = car.edge as usize;
            if !car.reserved {
                let node = graph.edge_targets[e].as_usize();
                let slot =
                    crossings.reserve(node, topology.edge_axis[e], now, timing[e].clearance_ms);
                if slot > now {
                    car.reserved = true;
                    if slot < DAY_MS {
                        wheel.schedule(slot, id);
                    } else {
                        observer.traversal(e, car.entered, car.entered, DAY_MS);
                        on_links += 1;
                    }
                    continue;
                }
            }
            observer.traversal(e, car.entered, car.entered, now);
            observer.total_vkt_m += graph.edge_length_m[e] as f64;
            log.edge_done(i, e, car.entered, now);
        }

        if car.pos == car.end {
            log.arrive(i, now, batch, successors, wheel);
            continue;
        }
        let e = batch.path_edges[car.pos as usize].as_usize();
        car.pos += 1;
        car.edge = e as u32;
        car.entered = now;
        car.reserved = false;
        let exit = now.saturating_add(timing[e].free_ms).max(next_exit[e]);
        // Discharge at the rate that applies when the car leaves, not when it joins the queue.
        let period = routing_period((exit / 1000).min(SECONDS_PER_DAY - 1));
        next_exit[e] = exit.saturating_add(timing[e].headway_ms[period]);
        if exit < DAY_MS {
            wheel.schedule(exit, id);
        } else {
            observer.traversal(e, now, now, DAY_MS);
            on_links += 1;
        }
    }
    finish(log, observer, free_flow_s, on_links, 0)
}
