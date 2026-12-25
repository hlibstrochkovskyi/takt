//! Changes that the search tries on a network.

use crate::corridors::CorridorRole;
use crate::design::{Candidate, DesignSpace, Genome, LineSpec, MAX_PEAK_HEADWAY_S};
use crate::headways::{capacity_headway_s, tune_headways};
use demand_gen::SplitMix64;
use transit_model::TransitMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Move {
    Add,
    AddFeeder,
    AddTwo,
    Remove,
    /// Next more or less powerful mode on the same corridor.
    ChangeMode,
    /// Another corridor for a line.
    Relocate,
    /// Optimal frequencies for the present ridership.
    TuneHeadways,
    ShiftHeadway,
    /// Tram tracks separate from or shared with cars, signal priority for rapid buses.
    ToggleLane,
}

pub(crate) const MOVES: [Move; 9] = [
    Move::Add,
    Move::AddFeeder,
    Move::AddTwo,
    Move::Remove,
    Move::ChangeMode,
    Move::Relocate,
    Move::TuneHeadways,
    Move::ShiftHeadway,
    Move::ToggleLane,
];

pub(crate) fn pick(rng: &mut SplitMix64, count: usize) -> usize {
    (rng.next_f64() * count as f64) as usize
}

impl Move {
    /// `None` if the move does not apply to the network.
    pub fn apply(
        self,
        parent: &Candidate,
        space: &DesignSpace,
        rng: &mut SplitMix64,
    ) -> Option<Genome> {
        let mut genome = parent.genome.clone();
        let room = space.config.max_new_lines - genome.len();
        if genome.is_empty() && !matches!(self, Self::Add | Self::AddFeeder | Self::AddTwo) {
            return None;
        }
        match self {
            Self::Add if room >= 1 => add_line(&mut genome, parent, space, rng, false)?,
            Self::AddFeeder if room >= 1 => add_line(&mut genome, parent, space, rng, true)?,
            Self::AddTwo if room >= 2 => {
                add_line(&mut genome, parent, space, rng, false)?;
                add_line(&mut genome, parent, space, rng, false)?;
            }
            Self::Add | Self::AddFeeder | Self::AddTwo => return None,
            Self::Remove => {
                genome.remove(line_to_drop(parent, space, rng));
            }
            Self::ChangeMode => {
                let line = pick(rng, genome.len());
                let spec = &genome[line];
                let up = rng.next_f64() < 0.5;
                let mode = neighbour_mode(space, spec, up).or(neighbour_mode(space, spec, !up))?;
                genome[line] = LineSpec::new(spec.corridor, mode);
            }
            Self::Relocate => {
                let line = genome.remove(pick(rng, parent.genome.len()));
                let feeder = space.corridors[line.corridor].role == CorridorRole::Feeder;
                add_line(&mut genome, parent, space, rng, feeder)?;
            }
            Self::TuneHeadways => genome = tune_headways(parent, space),
            Self::ShiftHeadway => shift_headway(&mut genome, parent, space, rng),
            Self::ToggleLane => {
                let suitable: Vec<usize> = (0..genome.len())
                    .filter(|&i| matches!(genome[i].mode, TransitMode::Tram | TransitMode::Brt))
                    .collect();
                if suitable.is_empty() {
                    return None;
                }
                let line = &mut genome[suitable[pick(rng, suitable.len())]];
                match line.mode {
                    TransitMode::Tram => line.own_lane = !line.own_lane,
                    _ => line.signal_priority = !line.signal_priority,
                }
            }
        }
        (genome != parent.genome).then_some(genome)
    }
}

/// Adds one of the corridors with the most remaining car traffic that no line covers yet.
fn add_line(
    genome: &mut Genome,
    parent: &Candidate,
    space: &DesignSpace,
    rng: &mut SplitMix64,
    feeder: bool,
) -> Option<()> {
    const SHORTLIST: usize = 6;
    let modes = &space.config.allowed_modes;
    let preferred = modes[pick(rng, modes.len())];
    let mut options: Vec<(f32, usize, TransitMode)> = space
        .corridors
        .iter()
        .enumerate()
        .filter(|(c, corridor)| {
            let is_feeder = corridor.role == CorridorRole::Feeder;
            is_feeder == feeder && genome.iter().all(|line| line.corridor != *c)
        })
        .filter_map(|(c, _)| {
            let mode = space.mode_for(c, preferred)?;
            let new = 1.0 - space.overlap(genome, c, mode);
            Some((
                space.routes.demand_in_reach(c, &parent.unmet_by_zone) * new * new,
                c,
                mode,
            ))
        })
        .collect();
    options.sort_by(|a, b| b.0.total_cmp(&a.0));
    options.truncate(SHORTLIST);
    if options.is_empty() {
        return None;
    }
    let (_, corridor, mode) = options[pick(rng, options.len())];
    genome.push(LineSpec::new(corridor, mode));
    Some(())
}

/// Mostly the line with the fewest passengers for its cost, sometimes any other.
fn line_to_drop(parent: &Candidate, space: &DesignSpace, rng: &mut SplitMix64) -> usize {
    let lines = parent.genome.len();
    if rng.next_f64() < 0.3 {
        return pick(rng, lines);
    }
    let riders_per_cost =
        |&i: &usize| parent.riders(space, i) as f64 / parent.annual_cost_m(space, i);
    let worst = (0..lines).min_by(|a, b| riders_per_cost(a).total_cmp(&riders_per_cost(b)));
    worst.unwrap_or(0)
}

fn neighbour_mode(space: &DesignSpace, spec: &LineSpec, up: bool) -> Option<TransitMode> {
    let buildable = |mode: &&TransitMode| space.routes.supports(spec.corridor, **mode);
    let modes = &space.config.allowed_modes;
    if up {
        modes
            .iter()
            .filter(|&&mode| mode > spec.mode)
            .find(buildable)
            .copied()
    } else {
        modes
            .iter()
            .rev()
            .filter(|&&mode| mode < spec.mode)
            .find(buildable)
            .copied()
    }
}

fn shift_headway(
    genome: &mut Genome,
    parent: &Candidate,
    space: &DesignSpace,
    rng: &mut SplitMix64,
) {
    let i = pick(rng, genome.len());
    let spec = &mut genome[i];
    let factor = if rng.next_f64() < 0.5 { 0.75 } else { 1.33 };
    let shortest = spec.mode.spec().min_headway_s;
    let wanted = (spec.peak_headway_s as f32 * factor / 30.0).round() as u32 * 30;
    let longest = match factor > 1.0 {
        true => capacity_headway_s(spec.peak_headway_s, parent.peak_load(space, i)),
        false => MAX_PEAK_HEADWAY_S,
    };
    spec.peak_headway_s = wanted.min(longest).max(shortest);
}
