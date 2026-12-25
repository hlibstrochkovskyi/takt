import { Play } from "lucide-react";
import type { LoadedCityPayload } from "../../ipc/types";
import { useStoreFields } from "../../store/appStore";
import { MAX_POPULATION, populationWithBrushes } from "../../store/demand";
import { PrecisionSlider, ProgressBox, SectionHeader, SegmentedControl } from "../ui";

export function SimulationPanel({ city }: { city: LoadedCityPayload }) {
  const s = useStoreFields(
    "simStale",
    "simIters",
    "pointQueues",
    "maxVisualTrips",
    "isSimulating",
    "isIngesting",
    "simProgress",
    "setSimIters",
    "setPointQueues",
    "setMaxVisualTrips",
    "run24hSimulation",
    "cancelCurrentSimulation",
  );
  return (
    <div className="space-y-2.5">
      <SectionHeader
        title="Simulation"
        right={
          s.simStale && (
            <span className="font-mono text-[10px] font-medium text-amber-300">Outdated</span>
          )
        }
      />
      <div className="space-y-2">
        <PopulationSlider estimate={city.stats.estimated_population} />
        <div className="flex items-center justify-between text-[11px] text-[var(--takt-text-2)]">
          Road queues
          <div className="w-32">
            <SegmentedControl
              ariaLabel="Road queues"
              value={s.pointQueues ? "point" : "spillback"}
              onChange={(kind) => s.setPointQueues(kind === "point")}
              options={[
                {
                  value: "point",
                  label: "Point",
                  title: "Capacity-limited flow with unlimited queue storage",
                },
                {
                  value: "spillback",
                  label: "Spillback",
                  title: "Full streets can block upstream intersections",
                },
              ]}
            />
          </div>
        </div>
        <PrecisionSlider
          label="Iterations"
          valueDisplay={`${s.simIters} iter`}
          value={s.simIters}
          min={1}
          max={10}
          step={1}
          onChange={s.setSimIters}
        />
        <PrecisionSlider
          label="Rendered Agents"
          valueDisplay={`${(s.maxVisualTrips / 1000).toFixed(0)}k`}
          value={s.maxVisualTrips}
          min={12_000}
          max={150_000}
          step={6_000}
          onChange={s.setMaxVisualTrips}
        />
      </div>

      <button
        type="button"
        disabled={s.isSimulating || s.isIngesting}
        onClick={() => void s.run24hSimulation()}
        className="takt-btn-primary flex w-full items-center justify-center gap-1.5 rounded-[6px] py-1.5 text-[12px] font-semibold disabled:opacity-35"
      >
        <Play className="h-3 w-3" strokeWidth={2.2} />
        {s.simStale ? "Re-run 24h" : "Run 24h"}
      </button>
      {s.isSimulating && s.simProgress && (
        <ProgressBox
          title={`Iteration ${s.simProgress.iteration}/${s.simProgress.total_iterations}`}
          progress={s.simProgress}
          onCancel={() => void s.cancelCurrentSimulation()}
        />
      )}
    </div>
  );
}

function PopulationSlider({ estimate }: { estimate: number }) {
  const { simPopulation, demandBrushes, setSimPopulation } = useStoreFields(
    "simPopulation",
    "demandBrushes",
    "setSimPopulation",
  );
  const wanted = populationWithBrushes(simPopulation, demandBrushes);
  const added = Math.min(MAX_POPULATION, wanted) - simPopulation;
  return (
    <PrecisionSlider
      label="Population"
      value={simPopulation}
      min={5_000}
      max={MAX_POPULATION}
      step={5_000}
      onChange={setSimPopulation}
      rightExtra={
        estimate > 0 &&
        simPopulation !== estimate && (
          <button
            type="button"
            onClick={() => setSimPopulation(estimate)}
            className="rounded-[4px] bg-white/[0.07] px-1 py-0.5 text-[10px] text-[var(--takt-text-2)] hover:text-[var(--takt-text)]"
            title="Reset to estimated urban population"
          >
            Auto
          </button>
        )
      }
      valueDisplay={
        <>
          {simPopulation.toLocaleString()}
          {added > 0 && (
            <span
              className="ml-1 text-amber-300"
              title={
                wanted > MAX_POPULATION
                  ? "Added by brushes (capped at 2M)"
                  : "Added by demand brushes"
              }
            >
              +{(added / 1000).toFixed(1)}k
            </span>
          )}
        </>
      }
    />
  );
}
