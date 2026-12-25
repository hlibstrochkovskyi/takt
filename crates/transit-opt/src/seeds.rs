//! Networks from which the search starts.

use crate::corridors::CorridorRole::{self, Feeder, Ring, Trunk};
use crate::design::{DesignSpace, Genome, LineSpec};
use transit_model::TransitMode::{self, Brt, Bus, Metro, Tram};

/// Largest part of a line that may duplicate another one.
pub(crate) const MAX_OVERLAP: f32 = 0.55;

/// Adds the most important corridors of a kind until `share` of all lines is used.
struct Stage {
    role: CorridorRole,
    share: f32,
    mode: TransitMode,
}

const fn stage(role: CorridorRole, share: f32, mode: TransitMode) -> Stage {
    Stage { role, share, mode }
}

/// Typical ways to structure a network, from buses only to a metro with trams and feeders.
const STRATEGIES: [&[Stage]; 5] = [
    &[
        stage(Trunk, 0.6, Bus),
        stage(Ring, 0.8, Bus),
        stage(Feeder, 1.0, Bus),
    ],
    &[
        stage(Trunk, 0.4, Brt),
        stage(Ring, 0.6, Bus),
        stage(Feeder, 1.0, Bus),
    ],
    &[
        stage(Trunk, 0.4, Tram),
        stage(Ring, 0.6, Bus),
        stage(Feeder, 1.0, Bus),
    ],
    &[
        stage(Trunk, 0.2, Metro),
        stage(Trunk, 0.5, Tram),
        stage(Feeder, 1.0, Bus),
    ],
    &[
        stage(Trunk, 0.3, Tram),
        stage(Trunk, 0.7, Brt),
        stage(Trunk, 1.0, Bus),
    ],
];

/// The retained network alone, every strategy as a medium and a full network, and single lines on
/// the most important corridors, which show what each corridor is worth.
pub(crate) fn starting_genomes(space: &DesignSpace) -> Vec<Genome> {
    /// Corridors tried with the cheapest mode, and those tried with all others but a metro.
    const CORRIDORS: usize = 24;
    const WITH_ALL_MODES: usize = 8;
    let most = space.config.max_new_lines;
    let mut genomes = vec![Genome::new()];
    if most == 0 {
        return genomes;
    }
    for lines in [most.div_ceil(2), most] {
        genomes.extend(STRATEGIES.map(|strategy| compose(space, strategy, lines)));
    }
    let modes = space
        .config
        .allowed_modes
        .iter()
        .filter(|&&mode| mode != Metro || !space.allows(Bus));
    for (k, &mode) in modes.enumerate() {
        let corridors = if k == 0 { CORRIDORS } else { WITH_ALL_MODES };
        let possible = (0..space.corridors.len()).filter(|&c| space.routes.supports(c, mode));
        genomes.extend(
            possible
                .take(corridors)
                .map(|c| vec![LineSpec::new(c, mode)]),
        );
    }
    genomes
}

/// Medium and full networks of the lines that have the highest score on their own.
pub(crate) fn combine_lines(space: &DesignSpace, mut lines: Vec<(f64, LineSpec)>) -> Vec<Genome> {
    lines.sort_by(|a, b| b.0.total_cmp(&a.0));
    let most = space.config.max_new_lines;
    let combine = |size: usize| {
        let mut genome = Genome::new();
        for (_, line) in &lines {
            let fits = space.overlap(&genome, line.corridor, line.mode) <= MAX_OVERLAP;
            if genome.len() < size && fits {
                genome.push(line.clone());
            }
        }
        genome
    };
    [most.div_ceil(3), most.div_ceil(2), most]
        .map(combine)
        .to_vec()
}

fn compose(space: &DesignSpace, strategy: &[Stage], lines: usize) -> Genome {
    let mut genome = Genome::new();
    for stage in strategy {
        let target = (stage.share * lines as f32).ceil() as usize;
        for (c, corridor) in space.corridors.iter().enumerate() {
            if genome.len() >= target {
                break;
            }
            let used = genome.iter().any(|line| line.corridor == c);
            if corridor.role != stage.role || used {
                continue;
            }
            let Some(mode) = space.mode_for(c, stage.mode) else {
                continue;
            };
            if space.overlap(&genome, c, mode) <= MAX_OVERLAP {
                genome.push(LineSpec::new(c, mode));
            }
        }
    }
    genome
}
