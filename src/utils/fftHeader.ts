const FFT_HEADER_BYTES = 40;
const FFT_GRID_COLS_OFFSET = 20;
const FFT_GRID_ROWS_OFFSET = 24;
const FFT_FLAGS_OFFSET = 28;
const FFT_WINDOWED_FLAG = 1;
const FFT_DOWNSAMPLED_FLAG = 2;
const FFT_BINNED_FLAG = 4;
const FFT_BIN_COLS_SHIFT = 8;
const FFT_BIN_ROWS_SHIFT = 16;
const FFT_BIN_FACTOR_MASK = 0xff;

export interface FftGrid {
  grid_width: number;
  grid_height: number;
  windowed: boolean;
  downsampled: boolean;
  bin_cols: number;
  bin_rows: number;
}

function binFactor(flags: number, shift: number): number {
  if ((flags & FFT_BINNED_FLAG) === 0) return 1;
  return Math.max(1, (flags >>> shift) & FFT_BIN_FACTOR_MASK);
}

export function cyclesPerImagePixel(position: number, extent: number, binFactor: number | undefined): number {
  return (position - extent / 2) / extent / Math.max(1, binFactor ?? 1);
}

export function parseFftGrid(bytes: Uint8Array): FftGrid {
  if (bytes.length < FFT_HEADER_BYTES) {
    throw new Error(`FFT: response too small (${bytes.length} bytes)`);
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const flags = view.getUint32(FFT_FLAGS_OFFSET, true);
  return {
    grid_width: view.getUint32(FFT_GRID_COLS_OFFSET, true),
    grid_height: view.getUint32(FFT_GRID_ROWS_OFFSET, true),
    windowed: (flags & FFT_WINDOWED_FLAG) !== 0,
    downsampled: (flags & FFT_DOWNSAMPLED_FLAG) !== 0,
    bin_cols: binFactor(flags, FFT_BIN_COLS_SHIFT),
    bin_rows: binFactor(flags, FFT_BIN_ROWS_SHIFT),
  };
}
