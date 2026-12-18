import {
  useState,
  useCallback,
  useRef,
  useEffect,
  useMemo,
  memo,
} from "react";
import {
  FolderOpen,
  PanelLeftClose,
  PanelLeftOpen,
  Download,
  Loader2,
  CheckCircle2,
  XCircle,
  Clock,
  GripVertical,
  Filter,
  Timer,
  Aperture,
  Search,
  SlidersHorizontal,
  Pin,
  X,
  Activity,
  ChevronDown,
  Table,
} from "lucide-react";
import "./metadata-file-list.css";

export interface FileMetadata {
  filter?: string;
  exptime?: number;
  instrument?: string;
  detector?: string;
  bitpix?: number;
  naxis?: number[];
  dateObs?: string;
}

export interface MetadataFile {
  id: string;
  name: string;
  path: string;
  size: number;
  status: "queued" | "processing" | "done" | "error" | "spectrum" | "table";
  error?: string;
  spectrum?: Spectrum1dKind;
  table?: TableProbe;
  layer?: LayerGuess | null;
  metadata?: FileMetadata;
  previewUrl?: string;
  rowOrder?: RowOrder;
  dimensions?: [number, number];
  elapsed_ms?: number;
}

import { fileSearchText, metadataFilterable, type FilterMode } from "../../hooks/useProductFilter";
import { isSelectableStatus, nextSelectableIndex } from "../../utils/fileSelection";
import { layerTag, spectrumRowNote, tableRowAction, tableRowText, tableRowTitle, type TableRouteKind } from "../../utils/fileKinds";
import type { LayerGuess } from "../../shared/types/layers";
import type { Spectrum1dKind } from "../../shared/types/spectrum1d";
import type { TableProbe } from "../../shared/types/tables";
import { fileListNames } from "../../utils/fileListNames";
import { rowTops, rowWindow } from "../../utils/fileListRows";
import { getFilterColor } from "../../utils/filterColors";
import { DEFAULT_ROW_ORDER, rasterFlip, type RowOrder } from "../../utils/pixelMapping";

const OPEN_TABLE_TITLE = "Select its cube, open the Spectra tool and compare this x1d with the cube spectrum";
const OPEN_SPECTRUM_TITLE = "Select this spectrum and open the Spectra tool";
const OPEN_SERIES_LABEL = "Open time series";
const OPEN_SERIES_TITLE = "Select these time-series spectra and open the Spectra tool";
const MATCH_MODES: readonly { mode: FilterMode; label: string; title: string }[] = [
  { mode: "and", label: "AND", title: "Match all selected filters" },
  { mode: "or", label: "OR", title: "Match any selected filter" },
];

interface MetadataFileListProps {
  files: MetadataFile[];
  totalFiles?: number;
  selectedId: string | null;
  onSelect: (id: string) => void;
  onExportZip?: () => void;
  collapsed?: boolean;
  onToggle?: () => void;
  isExporting?: boolean;
  zipProgress?: number;
  downloaded?: boolean;
  exportError?: string | null;
  groupByInstrument?: boolean;
  productTypes?: string[];
  customChips?: string[];
  activeFilters?: string[];
  filterMode?: FilterMode;
  onToggleFilter?: (filter: string) => void;
  onToggleMode?: () => void;
  onClearFilters?: () => void;
  onAddCustomChip?: (text: string) => void;
  onRemoveCustomChip?: (text: string) => void;
  onOpenSpectrum?: (id: string) => void;
  onOpenTable?: (id: string) => void;
  onTableAction?: (id: string, kind: TableRouteKind) => void;
  comparableX1d?: ReadonlySet<string>;
}

const STATUS_CONFIG = {
  queued: { icon: Clock, color: "text-zinc-500", accentColor: "" },
  processing: { icon: Loader2, color: "", accentColor: "var(--ab-teal)" },
  done: { icon: CheckCircle2, color: "", accentColor: "var(--ab-green)" },
  error: { icon: XCircle, color: "text-red-400", accentColor: "" },
  spectrum: { icon: Activity, color: "text-fuchsia-300", accentColor: "" },
  table: { icon: Table, color: "", accentColor: "var(--ab-sky)" },
};

const TABLE_STATUS_DOT_STYLE: React.CSSProperties = { background: "var(--ab-sky)" };

function filterChipStyle(filter: string): React.CSSProperties {
  const color = getFilterColor(filter);
  return {
    color,
    background: `color-mix(in srgb, ${color} 8%, transparent)`,
    borderColor: `color-mix(in srgb, ${color} 19%, transparent)`,
  };
}

const START_CLIP_STYLE: React.CSSProperties = { direction: "rtl", textAlign: "left" };

const ITEM_HEIGHT = 72;
const TWO_ACTION_ITEM_HEIGHT = 92;
const OVERSCAN = 4;

interface MetadataFileItemProps {
  file: MetadataFile;
  displayName: string;
  clipStart: boolean;
  isSelected: boolean;
  height: number;
  onSelect: (id: string) => void;
  onOpenSpectrum?: (id: string) => void;
  onOpenTable?: (id: string) => void;
  onTableAction?: (id: string, kind: TableRouteKind) => void;
  siblingCubeLoaded: boolean;
}

function MetadataFileItem({ file, displayName, clipStart, isSelected, height, onSelect, onOpenSpectrum, onOpenTable, onTableAction, siblingCubeLoaded }: MetadataFileItemProps) {
  const [thumbError, setThumbError] = useState(false);
  const [thumbLoaded, setThumbLoaded] = useState(false);

  const status = file.status;
  const config = STATUS_CONFIG[status];
  const Icon = config.icon;
  const isClickable = isSelectableStatus(status);
  const meta = file.metadata;
  const note = spectrumRowNote(file);
  const tableAction = file.table ? tableRowAction(file.table) : null;
  const tag = layerTag(file.layer);

  useEffect(() => {
    setThumbError(false);
    setThumbLoaded(false);
  }, [file.previewUrl]);

  const handleClick = useCallback(() => {
    if (isClickable) onSelect(file.id);
  }, [isClickable, onSelect, file.id]);

  const handleDragStart = useCallback(
    (e: React.DragEvent) => {
      e.dataTransfer.setData(
        "application/astroburst-file",
        JSON.stringify({
          id: file.id,
          path: file.path,
          name: file.name,
          filter: meta?.filter,
          instrument: meta?.instrument,
          exptime: meta?.exptime,
          previewUrl: file.previewUrl,
          rowOrder: file.rowOrder,
        }),
      );
      e.dataTransfer.effectAllowed = "copy";
    },
    [file, meta],
  );

  return (
    <div
      id={`mfl-opt-${file.id}`}
      role="option"
      aria-selected={isSelected}
      className={`ab-mfl-item ${isSelected ? "ab-mfl-item-selected" : ""} ${isClickable ? "ab-mfl-item-clickable" : ""}`}
      style={{ height, overflow: "hidden" }}
      onClick={handleClick}
      draggable={status === "done"}
      onDragStart={handleDragStart}
    >
      <div className="ab-mfl-grip">
        {status === "done" ? (
          <GripVertical size={12} className="text-zinc-700 group-hover:text-zinc-500" />
        ) : (
          <div className="w-3" />
        )}
      </div>

      <div className="ab-mfl-thumb">
        {status === "done" && file.previewUrl && !thumbError ? (
          <img
            src={file.previewUrl}
            alt=""
            loading="lazy"
            decoding="async"
            className={`ab-mfl-thumb-img ${thumbLoaded ? "opacity-100" : "opacity-0"}`}
            style={{ transform: rasterFlip(file.rowOrder ?? DEFAULT_ROW_ORDER) }}
            onLoad={() => setThumbLoaded(true)}
            onError={() => setThumbError(true)}
          />
        ) : (
          <div className="ab-mfl-thumb-placeholder">
            <Icon
              size={14}
              className={`${config.color} ${status === "processing" ? "animate-spin" : ""}`}
              style={config.accentColor ? { color: config.accentColor } : undefined}
            />
          </div>
        )}
      </div>

      <div className="ab-mfl-content">
        <div className="ab-mfl-row-primary">
          <span className="ab-mfl-filename" title={file.path || file.name} style={clipStart ? START_CLIP_STYLE : undefined}>
            <bdi>{displayName}</bdi>
          </span>
          <div className="ab-mfl-status-dot" data-status={status} style={status === "table" ? TABLE_STATUS_DOT_STYLE : undefined} />
        </div>

        <div className="ab-mfl-row-meta">
          {status === "done" && (
            <>
              {tag && (
                <span className="ab-mfl-chip ab-mfl-chip-neutral" title={tag.title}>{tag.text}</span>
              )}
              {meta?.filter && (
                <span className="ab-mfl-chip" style={filterChipStyle(meta.filter)}>
                  <Filter size={8} />
                  {meta.filter}
                </span>
              )}
              {meta?.exptime != null && (
                <span className="ab-mfl-chip ab-mfl-chip-neutral">
                  <Timer size={8} />
                  {meta.exptime}s
                </span>
              )}
              {meta?.instrument && (
                <span className="ab-mfl-chip ab-mfl-chip-neutral">
                  <Aperture size={8} />
                  {meta.instrument}
                </span>
              )}
              {file.dimensions && (
                <span className="ab-mfl-chip ab-mfl-chip-dim">
                  {file.dimensions[0]}x{file.dimensions[1]}
                </span>
              )}
            </>
          )}
          {status === "processing" && (
            <span className="ab-mfl-processing-text">Processing...</span>
          )}
          {status === "queued" && (
            <span className="ab-mfl-queued-text">Queued</span>
          )}
          {status === "error" && (
            <span className="ab-mfl-error-text" title={file.error}>{file.error}</span>
          )}
          {status === "table" && file.table && (
            <>
              <span className="ab-mfl-spectrum-text" title={tableRowTitle(file.table)}>{tableRowText(file.table)}</span>
              {tableAction && onTableAction && (
                <button
                  type="button"
                  className="ab-mfl-chip ab-mfl-chip-neutral"
                  title={tableAction.title}
                  onClick={(e) => {
                    e.stopPropagation();
                    onTableAction(file.id, tableAction.kind);
                  }}
                >
                  {tableAction.label}
                </button>
              )}
            </>
          )}
          {status === "spectrum" && (
            <>
              <span className="ab-mfl-spectrum-text" title={note.title}>{note.text}</span>
              {onOpenSpectrum && (
                <button
                  type="button"
                  className="ab-mfl-chip ab-mfl-chip-neutral"
                  title={note.series ? OPEN_SERIES_TITLE : OPEN_SPECTRUM_TITLE}
                  onClick={(e) => {
                    e.stopPropagation();
                    onOpenSpectrum(file.id);
                  }}
                >
                  {note.series ? OPEN_SERIES_LABEL : "Open as spectrum"}
                </button>
              )}
              {onOpenTable && siblingCubeLoaded && !note.series && (
                <button
                  type="button"
                  className="ab-mfl-chip ab-mfl-chip-neutral"
                  title={OPEN_TABLE_TITLE}
                  onClick={(e) => {
                    e.stopPropagation();
                    onOpenTable(file.id);
                  }}
                >
                  Compare with its cube
                </button>
              )}
            </>
          )}
        </div>
      </div>

      {isSelected && isClickable && (
        <div className="ab-mfl-active-bar" />
      )}
    </div>
  );
}

const MemoFileItem = memo(MetadataFileItem, (prev, next) =>
  prev.file.id === next.file.id
  && prev.displayName === next.displayName
  && prev.clipStart === next.clipStart
  && prev.isSelected === next.isSelected
  && prev.height === next.height
  && prev.file.status === next.file.status
  && prev.file.previewUrl === next.file.previewUrl
  && prev.file.error === next.file.error
  && prev.file.spectrum === next.file.spectrum
  && prev.file.table === next.file.table
  && prev.file.layer === next.file.layer
  && prev.onOpenSpectrum === next.onOpenSpectrum
  && prev.onOpenTable === next.onOpenTable
  && prev.onTableAction === next.onTableAction
  && prev.siblingCubeLoaded === next.siblingCubeLoaded,
);

function MetadataFileList({
                            files,
                            totalFiles,
                            selectedId,
                            onSelect,
                            onExportZip,
                            collapsed = false,
                            onToggle,
                            isExporting = false,
                            zipProgress = 0,
                            downloaded = false,
                            exportError = null,
                            productTypes = [],
                            customChips = [],
                            activeFilters = [],
                            filterMode = "or",
                            onToggleFilter,
                            onToggleMode,
                            onClearFilters,
                            onAddCustomChip,
                            onRemoveCustomChip,
                            onOpenSpectrum,
                            onOpenTable,
                            onTableAction,
                            comparableX1d,
                          }: MetadataFileListProps) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewHeight, setViewHeight] = useState(600);
  const [searchQuery, setSearchQuery] = useState("");
  const [filtersOpen, setFiltersOpen] = useState(false);
  const rafRef = useRef<number | null>(null);

  const doneCount = useMemo(() => files.filter((f) => f.status === "done").length, [files]);

  const displayNames = useMemo(() => {
    const names = fileListNames(files);
    return new Map(files.map((f, i) => [f.id, names[i]]));
  }, [files]);

  const filteredFiles = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    if (!q) return files;
    return files.filter((f) => fileSearchText(metadataFilterable(f)).includes(q));
  }, [files, searchQuery]);

  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const ro = new ResizeObserver(([entry]) => setViewHeight(entry.contentRect.height));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const handleScroll = useCallback(() => {
    if (rafRef.current) return;
    rafRef.current = requestAnimationFrame(() => {
      rafRef.current = null;
      if (scrollRef.current) setScrollTop(scrollRef.current.scrollTop);
    });
  }, []);

  useEffect(() => {
    return () => { if (rafRef.current) cancelAnimationFrame(rafRef.current); };
  }, []);

  const tops = useMemo(
    () =>
      rowTops(
        filteredFiles.map((f) =>
          f.status === "spectrum" && onOpenSpectrum && onOpenTable && comparableX1d?.has(f.id) && !spectrumRowNote(f).series ? TWO_ACTION_ITEM_HEIGHT : ITEM_HEIGHT,
        ),
      ),
    [filteredFiles, onOpenSpectrum, onOpenTable, comparableX1d],
  );
  const { start: startIdx, end: endIdx } = rowWindow(tops, scrollTop, viewHeight, OVERSCAN);
  const visibleFiles = useMemo(
    () => filteredFiles.slice(startIdx, endIdx),
    [filteredFiles, startIdx, endIdx],
  );

  const handleListKeyDown = useCallback((e: React.KeyboardEvent) => {
    if (e.key === "Enter") {
      if (e.target !== e.currentTarget) return;
      const row = filteredFiles.find((f) => f.id === selectedId);
      if (row?.status === "spectrum" && onOpenSpectrum) {
        e.preventDefault();
        onOpenSpectrum(row.id);
      }
      return;
    }
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    e.preventDefault();
    const dir = e.key === "ArrowDown" ? 1 : -1;
    const idx = nextSelectableIndex(filteredFiles, filteredFiles.findIndex((f) => f.id === selectedId), dir);
    if (idx === null) return;
    onSelect(filteredFiles[idx].id);
    const el = scrollRef.current;
    if (el) {
      const top = tops[idx];
      const bottom = tops[idx + 1];
      if (top < el.scrollTop) el.scrollTop = top;
      else if (bottom > el.scrollTop + el.clientHeight) el.scrollTop = bottom - el.clientHeight;
    }
  }, [filteredFiles, selectedId, onSelect, onOpenSpectrum, tops]);

  const searchTerm = searchQuery.trim();
  const isFiltered = activeFilters.length > 0;
  const isNarrowed = isFiltered || searchTerm.length > 0;
  const total = totalFiles ?? files.length;

  const handlePinSearch = useCallback(() => {
    const q = searchQuery.trim();
    if (!q) return;
    onAddCustomChip?.(q);
    setFiltersOpen(true);
    setSearchQuery("");
  }, [searchQuery, onAddCustomChip]);

  const handleSearchKeyDown = useCallback((e: React.KeyboardEvent) => {
    if (e.key === "Enter") {
      e.preventDefault();
      handlePinSearch();
    }
  }, [handlePinSearch]);

  if (collapsed) {
    return (
      <div className="flex flex-col items-center h-full py-2 gap-2">
        <button
          onClick={onToggle}
          className="p-2 rounded hover:bg-zinc-800 transition-colors text-zinc-500 hover:text-zinc-300"
          title="Show file panel"
        >
          <PanelLeftOpen size={16} />
        </button>
        <div className="w-px flex-1" style={{ background: "var(--ab-border)" }} />
        <div className="flex flex-col items-center gap-1">
          <FolderOpen size={14} className="text-zinc-600" />
          <span
            className="text-[9px] font-mono text-zinc-600"
            style={{ writingMode: "vertical-rl", textOrientation: "mixed" }}
          >
            {files.length} files
          </span>
        </div>
      </div>
    );
  }

  return (
    <div className="ab-mfl-root">
      <div className="ab-mfl-header">
        <div className="flex items-center gap-2">
          <FolderOpen size={15} style={{ color: "var(--ab-teal)" }} />
          <h2 className="ab-mfl-title">Files</h2>
          <span
            className="text-[10px] font-mono px-1.5 py-0.5 rounded"
            style={{ color: "var(--ab-teal)", background: "rgba(20,184,166,0.08)" }}
          >
            {isNarrowed ? `${filteredFiles.length}/${total}` : files.length}
          </span>
        </div>
        <button
          onClick={onToggle}
          title="Hide file panel"
          aria-label="Hide file panel"
          className="p-1 rounded hover:bg-zinc-800 transition-colors text-zinc-600 hover:text-zinc-300"
        >
          <PanelLeftClose size={14} />
        </button>
      </div>

      <div className="ab-mfl-search-row">
        <div className="ab-mfl-search">
          <Search size={13} className="ab-mfl-search-icon" />
          <input
            type="text"
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            onKeyDown={handleSearchKeyDown}
            placeholder="Search files, filters, instruments..."
            aria-label="Search files, filters, instruments"
            className="ab-mfl-search-input"
          />
          {searchQuery.trim() && (
            <button
              onClick={() => setSearchQuery("")}
              className="ab-mfl-search-clear"
              title="Clear search"
              aria-label="Clear search"
            >
              <X size={10} />
            </button>
          )}
        </div>
        {searchQuery.trim() && (
          <button
            onClick={handlePinSearch}
            className="ab-mfl-pin-btn"
            title={`Pin "${searchQuery.trim()}" as persistent filter (Enter)`}
            aria-label={`Pin "${searchQuery.trim()}" as persistent filter`}
          >
            <Pin size={10} />
          </button>
        )}
      </div>

      {(productTypes.length > 1 || customChips.length > 0 || isFiltered) && (
        <details className="ab-mfl-filters" open={filtersOpen} onToggle={(e) => setFiltersOpen(e.currentTarget.open)}>
          <summary className="ab-mfl-filters-summary">
            <SlidersHorizontal size={12} />
            <span>Filters</span>
            <span className="ab-mfl-filters-status" data-active={isFiltered ? "true" : undefined} title={activeFilters.join(", ")}>
              {isFiltered ? `${activeFilters.length} active` : "All files"}
              {activeFilters.length >= 2 && <span className="ab-mfl-filters-mode"> · {filterMode === "and" ? "Match all" : "Match any"}</span>}
            </span>
            <ChevronDown size={12} className="ab-mfl-filters-chevron" />
          </summary>
          <div className="ab-mfl-filter-chips ab-mfl-filter-options">
            {productTypes.map((pt) => (
              <button
                key={pt}
                onClick={() => onToggleFilter?.(pt)}
                className={`ab-mfl-product-chip ${activeFilters.includes(pt) ? "ab-mfl-product-chip-active" : ""}`}
                title={`Filter by ${pt} product type`}
                aria-pressed={activeFilters.includes(pt)}
              >
                {pt}
              </button>
            ))}
            {customChips.map((chip) => (
              <span key={chip} className="ab-mfl-custom-chip-wrapper">
                <button
                  onClick={() => onToggleFilter?.(chip)}
                  className={`ab-mfl-product-chip ab-mfl-product-chip-custom ${activeFilters.includes(chip) ? "ab-mfl-product-chip-active" : ""}`}
                  title={`Filter by "${chip}"`}
                  aria-pressed={activeFilters.includes(chip)}
                >
                  {chip}
                </button>
                <button
                  onClick={() => onRemoveCustomChip?.(chip)}
                  className="ab-mfl-chip-remove"
                  title={`Remove "${chip}" filter`}
                  aria-label={`Remove "${chip}" filter`}
                >
                  <X size={8} />
                </button>
              </span>
            ))}
            {activeFilters.length >= 2 && (
              <div role="group" aria-label="Match mode" className="ab-mfl-mode-toggle">
                {MATCH_MODES.map(({ mode, label, title }) => (
                  <button
                    key={mode}
                    type="button"
                    onClick={() => {
                      if (mode !== filterMode) onToggleMode?.();
                    }}
                    className={`ab-mfl-mode-opt ${filterMode === mode ? "ab-mfl-mode-opt-active" : ""}`}
                    title={title}
                    aria-pressed={filterMode === mode}
                  >
                    {label}
                  </button>
                ))}
              </div>
            )}
            {activeFilters.length > 0 && (
              <button
                onClick={() => onClearFilters?.()}
                className="ab-mfl-product-chip ab-mfl-product-chip-clear"
                title="Clear all filters"
                aria-label="Clear all filters"
              >
                Clear
              </button>
            )}
          </div>
        </details>
      )}

      <div
        ref={scrollRef}
        className="ab-mfl-scroll"
        style={{ minHeight: ITEM_HEIGHT }}
        onScroll={handleScroll}
        tabIndex={0}
        role="listbox"
        aria-label="Processed files"
        aria-activedescendant={selectedId ? `mfl-opt-${selectedId}` : undefined}
        onKeyDown={handleListKeyDown}
      >
        {filteredFiles.length === 0 ? (
          <div className="flex flex-col items-center justify-center gap-2 py-10 px-4 text-center">
            {total === 0 ? (
              <span className="text-[11px] text-zinc-600">No files loaded</span>
            ) : searchTerm ? (
              <>
                <span className="text-[11px] text-zinc-600">No files match &ldquo;{searchTerm}&rdquo;</span>
                <button
                  onClick={() => setSearchQuery("")}
                  className="text-[10px] px-2 py-1 rounded text-zinc-400 hover:text-zinc-200"
                  style={{ background: "rgba(255,255,255,0.03)", border: "1px solid var(--ab-border)" }}
                >
                  Clear search
                </button>
              </>
            ) : (
              <span className="text-[11px] text-zinc-600">No files match the active filters</span>
            )}
          </div>
        ) : (
          <div style={{ height: tops[filteredFiles.length], position: "relative" }}>
            <div style={{ position: "absolute", top: tops[startIdx], left: 0, right: 0 }}>
              {visibleFiles.map((file, i) => (
                <MemoFileItem
                  key={file.id}
                  file={file}
                  displayName={displayNames.get(file.id)?.text ?? file.name}
                  clipStart={displayNames.get(file.id)?.clipStart ?? false}
                  isSelected={file.id === selectedId}
                  height={tops[startIdx + i + 1] - tops[startIdx + i]}
                  onSelect={onSelect}
                  onOpenSpectrum={onOpenSpectrum}
                  onOpenTable={onOpenTable}
                  onTableAction={onTableAction}
                  siblingCubeLoaded={comparableX1d?.has(file.id) ?? false}
                />
              ))}
            </div>
          </div>
        )}
      </div>

      {doneCount > 0 && (
        <div className="ab-mfl-footer">
          <button
            onClick={onExportZip}
            disabled={doneCount === 0 || isExporting}
            className="ab-mfl-export-btn"
            data-ready={doneCount > 0 && !isExporting && !downloaded ? "true" : "false"}
          >
            {downloaded ? (
              <><Download size={12} /> Downloaded</>
            ) : isExporting ? (
              <><Loader2 size={12} className="animate-spin" /> Exporting {Math.round(zipProgress)}%</>
            ) : (
              <><Download size={12} /> Download ZIP ({doneCount})</>
            )}
          </button>
          {exportError && (
            <p className="mt-1 text-[10px] text-red-400 leading-snug" role="alert">{exportError}</p>
          )}
        </div>
      )}
    </div>
  );
}

export default memo(MetadataFileList);
