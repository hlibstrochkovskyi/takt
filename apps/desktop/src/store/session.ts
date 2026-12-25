import type { DecodedEdgeLoads, DecodedRoadBuffers, DecodedTrajectories } from "../ipc/binary";
import type {
  AgentTourDto,
  DemandBrushEntry,
  EconomicsSummary,
  EditorTool,
  IsochroneResult,
  LineProfileDto,
  LoadedCityPayload,
  OptimizationPayloadDto,
  OptimizerProgress,
  PreviewLineDto,
  ScenarioDiff,
  SelectLinkResultDto,
  SimProgress,
  SimulationPayload,
  TransitNetworkSnapshotDto,
  TransitStopDto,
} from "../ipc/types";

/** Settings and network that the latest simulation was run with. */
export interface SimRunProvenance {
  population: number;
  cordonEnabled: boolean;
  cordonTollUsd: number;
  cordonRadiusM: number;
  brushCount: number;
  transitSnapshot: TransitNetworkSnapshotDto | null;
}

/** Everything that belongs to the open city. */
export interface Session {
  activeCity: LoadedCityPayload | null;
  roadBuffers: DecodedRoadBuffers | null;
  demandBrushes: DemandBrushEntry[];

  editorTool: EditorTool;
  draftWaypoints: [number, number][];
  transitSnapshot: TransitNetworkSnapshotDto | null;
  bikeAccessEnabled: boolean;
  parkAndRideEnabled: boolean;
  isImportingOsm: boolean;
  gtfsStatusMessage: string | null;

  isSimulating: boolean;
  simProgress: SimProgress | null;
  simResult: SimulationPayload | null;
  simRunProvenance: SimRunProvenance | null;
  /** The population, the network or another input changed after the simulation. */
  simStale: boolean;
  edgeLoads: DecodedEdgeLoads | null;
  trajectories: DecodedTrajectories | null;
  isPlaying: boolean;

  isochroneResult: IsochroneResult | null;
  isochroneOriginLonLat: [number, number] | null;
  isochroneDepS: number | null;

  selectedLineId: number | null;
  selectedLineProfile: LineProfileDto | null;
  selectLinkResult: SelectLinkResultDto | null;
  inspectedStop: TransitStopDto | null;
  inspectedAgent: AgentTourDto | null;
  followAgent: boolean;

  economicsSummary: EconomicsSummary | null;
  /** The simulation whose ridership the economics rest on. */
  economicsSummaryRunId: number | null;
  pinnedBaselineName: string | null;
  userClearedBaseline: boolean;
  baselineEdgeLoads: DecodedEdgeLoads | null;
  scenarioDiff: ScenarioDiff | null;

  isOptimizing: boolean;
  optProgress: OptimizerProgress | null;
  optPreviewLines: PreviewLineDto[];
  optResult: OptimizationPayloadDto | null;
  /** The proposals no longer fit the settings or the network. */
  optStale: boolean;
  appliedParetoId: number | null;
}

/** Only one thing on the map is inspected at a time. */
export const nothingInspected = {
  selectedLineId: null,
  selectedLineProfile: null,
  selectLinkResult: null,
  inspectedStop: null,
  inspectedAgent: null,
  followAgent: false,
};

export const emptySession: Session = {
  ...nothingInspected,
  activeCity: null,
  roadBuffers: null,
  demandBrushes: [],

  editorTool: "inspect",
  draftWaypoints: [],
  transitSnapshot: null,
  bikeAccessEnabled: false,
  parkAndRideEnabled: false,
  isImportingOsm: false,
  gtfsStatusMessage: null,

  isSimulating: false,
  simProgress: null,
  simResult: null,
  simRunProvenance: null,
  simStale: false,
  edgeLoads: null,
  trajectories: null,
  isPlaying: false,

  isochroneResult: null,
  isochroneOriginLonLat: null,
  isochroneDepS: null,

  economicsSummary: null,
  economicsSummaryRunId: null,
  pinnedBaselineName: null,
  userClearedBaseline: false,
  baselineEdgeLoads: null,
  scenarioDiff: null,

  isOptimizing: false,
  optProgress: null,
  optPreviewLines: [],
  optResult: null,
  optStale: false,
  appliedParetoId: null,
};
