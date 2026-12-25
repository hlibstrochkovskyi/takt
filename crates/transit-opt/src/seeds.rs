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

/// The retained network alone, then every strategy as a small, a medium and a full network.
pub(crate) fn starting_genomes(space: &DesignSpace) -> Vec<Genome> {
    let most = space.config.max_new_lines;
    let mut genomes = vec![Genome::new()];
    for lines in [1, most.div_ceil(2), most] {
        for strategy in STRATEGIES {
            let genome = compose(space, strategy, lines.min(most));
            if !genomes.contains(&genome) {
                genomes.push(genome);
            }
        }
    }
    genomes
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
