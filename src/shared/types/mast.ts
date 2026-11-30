export type MastMissionId =
  | "jwst" | "hst" | "roman" | "roman_cgi" | "roman_spectra"
  | "iue" | "classy" | "ullyses" | "tess" | "multi_mission";

export type MastAvailability = "open" | "token" | "not_deployed" | "unsupported";

export type MastLevel = "combined" | "exposures" | "all";

export type ObjectCategoryId = "galaxies" | "galaxy_clusters" | "ism" | "star_clusters" | "stars" | "solar_system" | "fields" | "calibration";

export type ObjectTypeId =
  | "planetary_nebulae"
  | "nebulae_star_forming"
  | "young_stars_disks"
  | "exoplanets"
  | "agn_quasars"
  | "interacting_galaxies"
  | "supernovae_transients"
  | "compact_substellar";

export interface MastFilterOption {
  id: string;
  label: string;
  title: string;
}

export interface MastFilterGroup {
  id: "category" | "object_type";
  label: string;
  column: string;
  info: string;
  options: MastFilterOption[];
}

export interface MastQuickFilter {
  id: "level" | "instrument" | "filter" | "date" | "public";
  label: string;
  column: string;
  options: string[] | null;
}

export interface MastColumn {
  name: string;
  label: string;
  kind: "text" | "int" | "float" | "datetime";
  sortable: boolean;
  unit: string | null;
}

export interface MastMission {
  id: MastMissionId;
  label: string;
  availability: MastAvailability;
  capabilities: { search: boolean; images: boolean; products: boolean; downloads?: boolean };
  views: { gallery: boolean; table: boolean };
  quickFilters: MastQuickFilter[];
  defaultColumns: MastColumn[];
  note: string | null;
  checkedOn: string;
  filterGroups: MastFilterGroup[];
  downloadsNote?: string | null;
}

export interface MastResolved {
  query: string;
  canonicalName: string;
  resolver: string;
  raDeg: number;
  decDeg: number;
  objectType: string | null;
  elapsedMs: number;
  fromCache: boolean;
}

export type MastWhere =
  | { kind: "none" }
  | { kind: "position"; raDeg: number; decDeg: number; radiusArcmin: number; label: string | null }
  | { kind: "name"; name: string; radiusArcmin: number };

export interface MastFilterValues {
  level?: MastLevel;
  instrument?: string;
  filter?: string;
  dateFrom?: string;
  dateTo?: string;
  publicOnly?: boolean;
  categories?: ObjectCategoryId[];
  objectTypes?: ObjectTypeId[];
}

export interface MastQuery {
  mission: MastMissionId;
  where: MastWhere;
  program: number | null;
  datasetId: string | null;
  filters: MastFilterValues;
  preset: string | null;
  sort: { column: string; desc: boolean }[];
  offset: number;
  limit: number;
}

export interface MastPresetCondition {
  column: string;
  value: string;
}

export interface MastPreset {
  id: string;
  mission: MastMissionId;
  label: string;
  description: string;
  conditions: MastPresetCondition[];
  products: string[];
}

export type MastLevelClass = "combined" | "exposure" | "unknown";

export interface MastRow {
  datasetId: string;
  levelClass: MastLevelClass;
  level: string | null;
  instrument: string | null;
  filter: string | null;
  filters: string[];
  expType: string | null;
  target: string | null;
  program: string | null;
  observation: string | null;
  dateObs: string | null;
  expTimeS: number | null;
  sepArcmin: number | null;
  sepVerified: boolean;
  access: string | null;
  releaseDate: string | null;
  raDeg: number | null;
  decDeg: number | null;
  sRegion: string | null;
  values: Record<string, string | number | boolean | null>;
  categories: ObjectCategoryId[];
  targetDescription: string | null;
}

export interface MastSearchPage {
  requestId: string;
  mission: MastMissionId;
  columns: MastColumn[];
  rows: MastRow[];
  offset: number;
  limit: number;
  hasMore: boolean;
  totalReported: number | null;
  totalReliable: boolean;
  radiusArcmin: number | null;
  radiusClamped: boolean;
  searchPosition: { raDeg: number; decDeg: number } | null;
  applied: { conditions: Record<string, string>[]; sortBy: string[]; sortDesc: boolean[] };
  droppedConditions: string[];
  requestBody: unknown;
  messages: string[];
  unresolvedTargets: string[];
  elapsedMs: number;
  fromCache: boolean;
  levelAppliedLocally: string | null;
  unfilteredTotal: number | null;
}

export interface MastImageEntry {
  key: string;
  label: string;
  group: string;
  productFilename: string;
  thumbnailFilename: string | null;
  previewFilename: string | null;
  level: string | null;
  suffix: string;
  detector: string | null;
  filter: string | null;
  scienceGroup: string | null;
  colour: boolean;
  mastUri: string;
}

export interface MastImageSet {
  mission: MastMissionId;
  datasetId: string;
  entries: MastImageEntry[];
  groups: { key: string; label: string; count: number }[];
  defaultGroup: string;
  representative: number | null;
  elapsedMs: number;
  fromCache: boolean;
}

export interface MastQuickWcs {
  centreRaDeg: number;
  centreDecDeg: number;
  pixelScaleArcsec: number;
  fieldArcmin: [number, number];
  orientation: "cd_matrix" | "unreliable";
  ctype: string;
}

export interface MastImageRef {
  requestId: string;
  path: string;
  width: number;
  height: number;
  bytes: number;
  filename: string;
  wcs: MastQuickWcs | null;
  imageCount: number | null;
  elapsedMs: number;
  fromCache: boolean;
}

export interface MastPreviewRef extends MastImageRef {
  size: "pane" | "large";
  channels: 1 | 3;
  source: { width: number; height: number; bytes: number };
}

export type MastProductClass =
  | "image" | "cube" | "spectrum" | "ramp" | "catalog" | "preview"
  | "association" | "auxiliary" | "reference" | "guidestar" | "other";

export interface MastCalibration {
  calibrationSoftwareVersion: string;
  crdsContext: string;
  crdsSoftwareVersion: string;
}

export interface MastProduct {
  datasetId: string;
  filename: string;
  sizeBytes: number;
  category: string;
  type: string;
  suffix: string;
  cls: MastProductClass;
  opensAs: "image" | "cube" | "spectrum" | "ramp" | "catalog" | null;
  access: string;
  mastUri: string;
  downloadUrl: string;
  badges: "hap_aligned"[];
  calibration?: MastCalibration;
}

export interface MastProductList {
  mission: MastMissionId;
  datasetIds: string[];
  products: MastProduct[];
  groups: { cls: MastProductClass; count: number; bytes: number; defaultVisible: boolean }[];
  totalCount: number;
  totalBytes: number;
  elapsedMs: number;
  fromCache: boolean;
  cachedUntil: string | null;
}

export interface MastTokenStatus {
  present: boolean;
  authorized: boolean | null;
}

export interface MastCacheInfo {
  bytes: number;
  files: number;
}

export interface MastProgressEvent {
  requestId: string;
  received: number;
  total: number | null;
  stage: "download" | "decode" | "ready";
}

export type MastErrorCode =
  | "mast_network" | "mast_timeout" | "mast_cancelled" | "mast_rate_limited"
  | "mast_server" | "mast_rejected" | "mast_unauthorized" | "mast_no_image"
  | "mast_not_deployed" | "mast_decode" | "mast_too_large" | "mast_not_image"
  | "mast_bad_input" | "mast_token_rejected" | "mast_cache"
  | "mast_size_mismatch" | "mast_busy" | "mast_stale" | "mast_quota" | "mast_uri_refused"
  | "mast_peek_incomplete";

export interface MastErrorContext {
  status?: number;
  retryAfterSec?: number;
  detail?: string;
  mission?: MastMissionId;
  operation?: string;
  timeoutSec?: number;
  bytes?: number;
  consecutive?: number;
  attempts?: number;
  elapsedMs?: number;
  host?: string;
}

export interface MastError {
  code: MastErrorCode;
  message: string;
  context: MastErrorContext;
}

export type MastOpensAs = "image" | "cube" | "spectrum" | "ramp" | "catalog";

export type MastDownloadState = "queued" | "downloading" | "done" | "error" | "cancelled";

export type MastDownloadAction = "resume" | "retry" | "replace" | "redownload";

export interface MastDownloadInput {
  datasetId: string;
  filename: string;
  program: string | null;
  sizeBytes: number;
  uri: string | null;
  opensAs: MastOpensAs | null;
  replace: boolean;
  calibration?: MastCalibration | null;
}

export interface MastDownloadItem {
  id: string;
  requestId: string;
  mission: MastMissionId;
  datasetId: string;
  filename: string;
  program: string | null;
  uri: string;
  sizeBytes: number;
  opensAs: MastOpensAs | null;
  open: boolean;
  replace: boolean;
  state: MastDownloadState;
  received: number;
  total: number | null;
  path: string;
  resumedFrom: number;
  reused: boolean;
  verified: boolean | null;
  action: MastDownloadAction | null;
  error: MastError | null;
  calibration?: MastCalibration;
  partBytes?: number;
}

export interface MastFootprintInput {
  datasetId: string;
  sRegion: string | null;
  polygons: [number, number][][] | null;
  targtype: string | null;
}

export interface MastBoundingCone {
  ra: number;
  dec: number;
  radiusDeg: number;
}

export interface MastFootprint {
  datasetId: string;
  polygons: [number, number][][];
  onImage: boolean;
  vertices: number;
  cone: MastBoundingCone | null;
  note: string | null;
}

export interface MastFootprintSet {
  path: string;
  width: number;
  height: number;
  footprints: MastFootprint[];
}

export interface MastFootprintNote {
  datasetId: string;
  note: string;
}

export interface MastFootprintRegions {
  regText: string;
  polygons: number;
  notes: MastFootprintNote[];
}

export interface MastPeekHdu {
  index: number;
  extname: string | null;
  extver: number | null;
  bitpix: number;
  dims: number[];
  wcsError: string | null;
}

export interface MastPeekFootprint {
  hdu: number;
  corners: [number, number][];
  center: [number, number];
  fovArcmin: [number, number];
}

export interface MastPeek {
  datasetId: string;
  filename: string;
  uri: string;
  dims: number[];
  bitpix: number | null;
  bunit: string | null;
  exptime: number | null;
  dateObs: string | null;
  filter: string | null;
  instrume: string | null;
  footprints: MastPeekFootprint[];
  hdus: MastPeekHdu[];
  bytesFetched: number;
  ranges: number;
  fileBytes: number | null;
  complete: boolean;
  rangeIgnored: boolean;
  note: string | null;
  etag: string | null;
  elapsedMs: number;
  fromCache: boolean;
}
