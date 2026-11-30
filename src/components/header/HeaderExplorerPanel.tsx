import { useState, useCallback, useEffect, useMemo, useRef, type CSSProperties } from "react";
import { useTimedFlag, useTimedNotice } from "../../hooks/useTimedNotice";
import type { LucideIcon } from "lucide-react";
import {
  FileSearch, ChevronRight, Search, Telescope,
  Camera, Image, Globe, Cpu, MoreHorizontal, Sparkles, Zap,
  Copy, Check, X, ClipboardCopy,
} from "lucide-react";
import type { ProcessedFile, HeaderData } from "../../shared/types";
import { assignableChannel } from "../../utils/channelMapping";
import { groupHeaderCards, headerCardLine, isCommentaryKey } from "../../utils/headerCards";
import { CHANNEL_TONES, CONFIDENCE_TONES, FAILURE_TEXT, tint } from "./hduPalette";
import "./header-panels.css";

const COPIED_FEEDBACK_MS = 1500;
const COPIED_ALL_FEEDBACK_MS = 2000;

interface CategoryMeta {
  label: string;
  icon: LucideIcon;
  color: string;
  glow: string;
}

const CATEGORY_META: Record<string, CategoryMeta> = {
  observation: { label: "Observation", icon: Telescope, color: "var(--ab-amber)", glow: tint("--ab-amber", 8) },
  instrument: { label: "Instrument", icon: Camera, color: "var(--ab-cyan)", glow: tint("--ab-cyan", 8) },
  image: { label: "Image", icon: Image, color: "var(--ab-rose)", glow: tint("--ab-rose", 8) },
  wcs: { label: "WCS / Astrometry", icon: Globe, color: "var(--ab-emerald)", glow: tint("--ab-emerald", 8) },
  processing: { label: "Processing", icon: Cpu, color: "var(--ab-violet)", glow: tint("--ab-violet", 8) },
  other: { label: "Other", icon: MoreHorizontal, color: "var(--ab-sky)", glow: tint("--ab-sky", 6) },
};

const CATEGORY_ORDER = Object.keys(CATEGORY_META);
const COPY_ALL_KEY_WIDTH = 8;

const IMPORTANT_KEYS = new Set([
  "FILTER", "EXPTIME", "DATE-OBS", "OBJECT", "TARGNAME",
  "TELESCOP", "INSTRUME", "NAXIS1", "NAXIS2", "BITPIX",
]);

interface HeaderExplorerPanelProps {
  file: ProcessedFile | null;
  onLoadHeader: (path: string) => Promise<void> | void;
  headerData: HeaderData | null;
  isLoading?: boolean;
  onAssignChannel?: (channel: string, path: string) => void;
}

export default function HeaderExplorerPanel({
                                              file,
                                              onLoadHeader,
                                              headerData,
                                              isLoading = false,
                                              onAssignChannel,
                                            }: HeaderExplorerPanelProps) {
  const [search, setSearch] = useState("");
  const [expanded, setExpanded] = useState<Record<string, boolean>>({
    observation: true,
    instrument: true,
    image: false,
    wcs: false,
    processing: false,
    other: false,
  });
  const [copiedIndex, showCopiedIndex] = useTimedNotice<number>(COPIED_FEEDBACK_MS);
  const [copiedAll, flagCopiedAll] = useTimedFlag(COPIED_ALL_FEEDBACK_MS);
  const [loadError, setLoadError] = useState(false);
  const onLoadHeaderRef = useRef(onLoadHeader);
  onLoadHeaderRef.current = onLoadHeader;
  const prevPathRef = useRef<string | null>(null);
  const searchRef = useRef<HTMLInputElement>(null);

  const runLoad = useCallback((path: string) => {
    setLoadError(false);
    const result = onLoadHeaderRef.current?.(path);
    if (result && typeof (result as Promise<void>).catch === "function") {
      (result as Promise<void>).catch(() => setLoadError(true));
    }
  }, []);

  useEffect(() => {
    if (!file?.path || file.path === prevPathRef.current) return;
    prevPathRef.current = file.path;
    setSearch("");
    runLoad(file.path);
  }, [file?.path, runLoad]);

  const toggleCategory = useCallback((cat: string) => {
    setExpanded((prev) => ({ ...prev, [cat]: !prev[cat] }));
  }, []);

  const expandAll = useCallback(() => {
    setExpanded((prev) => {
      const allExpanded = Object.values(prev).every(Boolean);
      const next: Record<string, boolean> = {};
      for (const key of Object.keys(prev)) next[key] = !allExpanded;
      return next;
    });
  }, []);

  const handleCopy = useCallback((index: number, key: string, value: string) => {
    navigator.clipboard?.writeText(headerCardLine(key, value));
    showCopiedIndex(index);
  }, [showCopiedIndex]);

  const handleCopyAll = useCallback(() => {
    if (!headerData?.cards) return;
    const text = headerData.cards
      .map((c) => headerCardLine(c.key, c.value, COPY_ALL_KEY_WIDTH))
      .join("\n");
    navigator.clipboard?.writeText(text);
    flagCopiedAll();
  }, [headerData?.cards, flagCopiedAll]);

  const groups = useMemo(
    () => groupHeaderCards(headerData?.cards ?? [], headerData?.categories ?? {}, CATEGORY_ORDER, search),
    [headerData?.cards, headerData?.categories, search],
  );

  const totalVisible = useMemo(() => groups.reduce((sum, group) => sum + group.rows.length, 0), [groups]);
  const searching = search.trim() !== "";

  const handleAssign = useCallback((channel: string) => {
    if (onAssignChannel && file?.path) onAssignChannel(channel, file.path);
  }, [onAssignChannel, file?.path]);

  if (!file) {
    return (
      <div className="ab-panel p-8 flex flex-col items-center justify-center gap-3 animate-fade-in">
        <div
          className="w-10 h-10 rounded-xl flex items-center justify-center"
          style={{ background: "rgba(20,184,166,0.06)", border: "1px solid rgba(20,184,166,0.1)" }}
        >
          <FileSearch size={18} style={{ color: "var(--ab-teal)", opacity: 0.5 }} />
        </div>
        <p className="text-[11px] text-zinc-500">Select a FITS file to explore headers</p>
      </div>
    );
  }

  return (
    <div className="ab-panel overflow-hidden flex flex-col" style={{ maxHeight: "100%" }}>
      <div className="ab-panel-header">
        <div className="flex items-center gap-2">
          <FileSearch size={12} style={{ color: "var(--ab-amber)" }} />
          <span className="text-[11px] font-semibold text-zinc-300 uppercase tracking-wider">
            Header Explorer
          </span>
        </div>
        <div className="flex items-center gap-2">
          {headerData && searching && (
            <span className="text-[10px] font-mono text-zinc-500">
              {totalVisible} of {headerData.total_cards}
            </span>
          )}
          {headerData?.cards && headerData.cards.length > 0 && (
            <button
              onClick={handleCopyAll}
              className="p-1 rounded hover:bg-zinc-800/60 transition-colors"
              title="Copy all headers"
            >
              {copiedAll
                ? <Check size={11} style={{ color: "var(--ab-emerald)" }} />
                : <ClipboardCopy size={11} className="text-zinc-500 hover:text-zinc-300" />}
            </button>
          )}
        </div>
      </div>

      {isLoading && (
        <div className="px-4 py-6 flex flex-col items-center gap-2">
          <div className="relative w-6 h-6">
            <div
              className="absolute inset-0 rounded-full animate-spin"
              style={{ border: "2px solid transparent", borderTopColor: "var(--ab-amber)", borderRightColor: "rgba(245,158,11,0.3)" }}
            />
          </div>
          <span className="text-[11px] text-zinc-500">Reading FITS header...</span>
        </div>
      )}

      {loadError && !isLoading && !headerData && (
        <div className="px-4 py-6 flex flex-col items-center gap-3">
          <div
            className="w-8 h-8 rounded-lg flex items-center justify-center"
            style={{ background: tint("--ab-rose", 8), border: `1px solid ${tint("--ab-rose", 15)}` }}
          >
            <X size={14} style={{ color: FAILURE_TEXT }} />
          </div>
          <p className="text-[11px] text-zinc-400">Failed to read header</p>
          <button
            onClick={() => runLoad(file.path)}
            className="text-[10px] font-medium px-4 py-1.5 rounded-md transition-all"
            style={{ background: "rgba(20,184,166,0.1)", border: "1px solid rgba(20,184,166,0.2)", color: "var(--ab-teal)" }}
          >
            Retry
          </button>
        </div>
      )}

      {headerData && !isLoading && (
        <>
          <div className="px-3 py-2 flex-shrink-0 space-y-2" style={{ borderBottom: "1px solid var(--ab-border)" }}>
            <div className="flex items-center gap-2">
              <span className="text-[11px] text-zinc-300 font-mono truncate flex-1">
                {headerData.file_name}
              </span>
              <button
                onClick={expandAll}
                className="text-[9px] font-medium px-2 py-0.5 rounded transition-colors text-zinc-500 hover:text-zinc-300 hover:bg-zinc-800/40"
              >
                {Object.values(expanded).every(Boolean) ? "Collapse all" : "Expand all"}
              </button>
            </div>

            {headerData.filter_detection && (
              <FilterDetectionBadge
                detection={headerData.filter_detection}
                onAssign={onAssignChannel ? handleAssign : undefined}
              />
            )}

            {!headerData.filter_detection && headerData.filename_hint && (
              <div
                className="flex items-center gap-2 px-3 py-2 rounded-md"
                style={{ background: "rgba(113,113,122,0.06)", border: "1px solid rgba(113,113,122,0.12)" }}
              >
                <Zap size={11} className="text-zinc-500 shrink-0" />
                <span className="text-[10px] text-zinc-400">
                  Filename hint: <span className="font-mono text-zinc-300">{headerData.filename_hint}</span>
                </span>
              </div>
            )}

            <div className="relative">
              <Search size={12} className="absolute left-2.5 top-1/2 -translate-y-1/2 text-zinc-500 pointer-events-none" />
              <input
                ref={searchRef}
                type="text"
                value={search}
                onChange={(e) => setSearch(e.target.value)}
                placeholder="Search keywords or values..."
                aria-label="Search keywords or values"
                className="w-full pl-8 pr-8 py-1.5 text-[11px] text-zinc-300 rounded-md placeholder:text-zinc-600 transition-colors"
                style={{
                  background: "rgba(24,24,32,0.8)",
                  border: search ? "1px solid rgba(20,184,166,0.25)" : "1px solid rgba(63,63,70,0.4)",
                }}
              />
              {search && (
                <button
                  type="button"
                  aria-label="Clear search"
                  onClick={() => { setSearch(""); searchRef.current?.focus(); }}
                  className="absolute right-2.5 top-1/2 -translate-y-1/2 text-zinc-500 hover:text-zinc-300 transition-colors"
                >
                  <X size={12} />
                </button>
              )}
            </div>

            {search && (
              <div className="text-[10px] text-zinc-500 px-1">
                {totalVisible === 0
                  ? <span style={{ color: FAILURE_TEXT }}>No matches</span>
                  : <>{totalVisible} {totalVisible === 1 ? "match" : "matches"} found</>}
              </div>
            )}
          </div>

          <div className="flex-1 overflow-y-auto min-h-0">
            {groups.map(({ category: cat, rows }) => {
              const meta = CATEGORY_META[cat] || CATEGORY_META.other;
              const Icon = meta.icon;
              const isOpen = search ? true : expanded[cat];
              const count = rows.length;

              return (
                <div key={cat} style={{ borderBottom: "1px solid rgba(63,63,70,0.15)" }}>
                  <button
                    onClick={() => !search && toggleCategory(cat)}
                    className="w-full flex items-center gap-2 px-3 py-2 transition-colors"
                    style={{
                      background: isOpen ? meta.glow : "transparent",
                      cursor: search ? "default" : "pointer",
                    }}
                  >
                    <span className="transition-transform" style={{ transform: isOpen ? "rotate(90deg)" : "rotate(0deg)" }}>
                      <ChevronRight size={10} className="text-zinc-500" />
                    </span>
                    <Icon size={12} style={{ color: meta.color }} />
                    <span className="text-[10px] font-semibold uppercase tracking-wider" style={{ color: meta.color }}>
                      {meta.label}
                    </span>
                    <span className="ml-auto text-[10px] font-mono" style={{ color: meta.color, opacity: 0.5 }}>
                      {count}
                    </span>
                  </button>

                  {isOpen && (
                    <div className="pb-1">
                      {rows.map(({ index, key, value }) => {
                        const isHighlight = IMPORTANT_KEYS.has(key.toUpperCase());
                        const displayValue = isCommentaryKey(key) ? value : value.replace(/^'|'$/g, "").trim();

                        return (
                          <div
                            key={index}
                            className="ab-header-card-row group flex items-center gap-2 mx-1 px-2 py-[3px] rounded transition-colors"
                            data-important={isHighlight || undefined}
                          >
                            <span
                              className="text-[10px] font-mono w-[88px] shrink-0 truncate"
                              style={{
                                color: isHighlight ? "var(--ab-amber)" : "var(--ab-text-3)",
                                fontWeight: isHighlight ? 600 : 400,
                              }}
                              title={key}
                            >
                              {key}
                            </span>
                            <span
                              className="text-[10px] font-mono flex-1 truncate select-text"
                              style={{ color: "var(--ab-text-1)" }}
                              title={displayValue}
                            >
                              {displayValue}
                            </span>
                            <button
                              onClick={() => handleCopy(index, key, displayValue)}
                              className="opacity-0 group-hover:opacity-100 focus-visible:opacity-100 p-0.5 rounded transition-all hover:bg-zinc-700/40"
                              title={`Copy ${key}`}
                            >
                              {copiedIndex === index
                                ? <Check size={10} style={{ color: "var(--ab-emerald)" }} />
                                : <Copy size={10} className="text-zinc-500" />}
                            </button>
                          </div>
                        );
                      })}
                    </div>
                  )}
                </div>
              );
            })}

            {totalVisible === 0 && !search && !isLoading && (
              <div className="px-4 py-8 text-center text-[11px] text-zinc-600">
                No header data available
              </div>
            )}
          </div>
        </>
      )}
    </div>
  );
}

function FilterDetectionBadge({
                                detection,
                                onAssign,
                              }: {
  detection: NonNullable<HeaderData["filter_detection"]>;
  onAssign?: (channel: string) => void;
}) {
  const ch = assignableChannel(detection.hubble_channel);
  const style = CHANNEL_TONES[ch ?? "B"];
  const conf = CONFIDENCE_TONES[detection.confidence] || CONFIDENCE_TONES.Low;

  return (
    <div
      className="flex items-center gap-2.5 px-3 py-2 rounded-lg animate-fade-in"
      style={{ background: style.bg, border: `1px solid ${style.border}`, boxShadow: `0 0 20px ${style.glow}` }}
    >
      <Sparkles size={12} style={{ color: style.text, flexShrink: 0 }} />
      <div className="flex-1 min-w-0">
        <div className="text-[11px] font-medium" style={{ color: style.text }}>
          {ch ? `${detection.filter} → Channel ${ch}` : detection.filter}
        </div>
        <div className="text-[9px] text-zinc-500 font-mono truncate">
          {detection.matched_keyword}: {detection.matched_value}
        </div>
      </div>
      <span
        className="text-[9px] font-medium px-2 py-0.5 rounded-full shrink-0"
        style={{ background: conf.bg, color: conf.text }}
      >
        {detection.confidence}
      </span>
      {onAssign && ch && (
        <button
          onClick={() => onAssign(ch)}
          className="ab-header-assign text-[10px] font-medium px-3 py-1 rounded-md shrink-0 transition-all"
          style={{
            "--ab-chip-edge": style.border,
            "--ab-chip-bg": style.bg,
            "--ab-chip-glow": style.glow,
            color: style.text,
            border: `1px solid ${style.border}`,
          } as CSSProperties}
        >
          Assign {ch}
        </button>
      )}
    </div>
  );
}
