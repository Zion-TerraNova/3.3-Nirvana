/**
 * GPU enumerace (F9c).
 *
 * Primární zdroj je **JSON** z mineru (`--print-hardware-json`) — deterministic
 * a bez parsování boxů. Fallback je lidský výstup `auto_detect` (box
 * `GPU: …` + `backend=… CUs=… VRAM=…`) a kv-tabulka z `banner.rs` (jen build
 * s `tui`). Historie: 3.3 skelet parsoval formát, který release build
 * (bez `tui`) nikdy netiskne, takže vracel vždy 0 karet.
 *
 * Bez Electronu — `runProbe` je injektovaná (testy posílají reálné výstupy).
 */

export interface GpuDevice {
  index: number;
  name: string;
  backend: string;
  cus: number;
  mhz: number;
  vramMb: number;
}

export interface HardwareProfile {
  cpuModel: string;
  cpuPhysical: number;
  cpuLogical: number;
  arch: string;
  ramBytes: number;
  gpuBackend: string;
  hasGpu: boolean;
  devices: GpuDevice[];
  plan: {
    modeName: string;
    gpuWorkSize: number;
    minerThreads: number;
    extCpuThreads: number;
    stream1: boolean;
    stream2: boolean;
    stream3: boolean;
  } | null;
}

const ANSI = /\x1b\[[0-9;]*m/g;
const stripAnsi = (line: string): string => line.replace(ANSI, '');

/** JSON z `--print-hardware-json` (preferovaná cesta). */
export function parseHardwareJson(stdout: string): HardwareProfile | null {
  const start = stdout.indexOf('{');
  const end = stdout.lastIndexOf('}');
  if (start < 0 || end <= start) return null;
  try {
    const raw = JSON.parse(stdout.slice(start, end + 1)) as {
      cpu?: {
        model?: string;
        physical_cores?: number;
        logical_cores?: number;
        arch?: string;
      };
      ram_bytes?: number;
      gpu_backend?: string;
      has_gpu?: boolean;
      gpu?: Array<{
        index?: number;
        name?: string;
        backend?: string;
        compute_units?: number;
        vram_mb?: number;
      }>;
      plan?: {
        mode_name?: string;
        gpu_work_size?: number;
        miner_threads?: number;
        ext_cpu_threads?: number;
        stream1_enabled?: boolean;
        stream2_enabled?: boolean;
        stream3_enabled?: boolean;
      };
    };
    if (!raw || typeof raw !== 'object') return null;
    const devices: GpuDevice[] = (raw.gpu ?? []).map((d, i) => ({
      index: d.index ?? i,
      name: d.name ?? 'GPU',
      backend: d.backend ?? raw.gpu_backend ?? '',
      cus: d.compute_units ?? 0,
      mhz: 0,
      vramMb: d.vram_mb ?? 0,
    }));
    return {
      cpuModel: raw.cpu?.model ?? 'unknown',
      cpuPhysical: raw.cpu?.physical_cores ?? 0,
      cpuLogical: raw.cpu?.logical_cores ?? 0,
      arch: raw.cpu?.arch ?? '',
      ramBytes: raw.ram_bytes ?? 0,
      gpuBackend: raw.gpu_backend ?? '',
      hasGpu: raw.has_gpu ?? devices.length > 0,
      devices,
      plan: raw.plan
        ? {
            modeName: raw.plan.mode_name ?? '',
            gpuWorkSize: raw.plan.gpu_work_size ?? 0,
            minerThreads: raw.plan.miner_threads ?? 0,
            extCpuThreads: raw.plan.ext_cpu_threads ?? 0,
            stream1: raw.plan.stream1_enabled ?? true,
            stream2: raw.plan.stream2_enabled ?? false,
            stream3: raw.plan.stream3_enabled ?? false,
          }
        : null,
    };
  } catch {
    return null;
  }
}

const BOX_GPU = /^\s*[║|]?\s*GPU:\s*(.+?)\s*[║|]?\s*$/;
const BOX_BACKEND = /backend=(\S+)\s+CUs=(\d+)\s+VRAM=([0-9.]+\s*[GM]B)/;
const BOX_ROW = /^\s*[║|]\s{2,}(\S.*?)\s{2,}[║|]\s*$/;
const KV_GPU = /gpu\[(\d+)\]\s+(.+?)\s*\|\s*(\d+)\s*CUs?\s*\|\s*([\d.]+)\s*MHz\s*\|\s*([\d.]+)\s*GiB/;

function parseVram(text: string): number {
  const m = text.match(/([0-9.]+)\s*(GB|MB)/i);
  if (!m) return 0;
  const value = Number.parseFloat(m[1]);
  if (!Number.isFinite(value)) return 0;
  return Math.round(/GB/i.test(m[2]) ? value * 1024 : value);
}

/**
 * Fallback: lidský výstup mineru.
 *
 * `auto_detect` tiskne:
 *   ║  GPU:  Apple M1                          ║
 *   ║        backend=Metal CUs=8 VRAM=5 GB     ║
 * a pro víc karet jen `║      <name>  ║` bez `GPU:` labelu.
 */
export function parseHumanOutput(rawLines: readonly string[]): GpuDevice[] {
  const lines = rawLines.map(stripAnsi);
  const devices: GpuDevice[] = [];
  let pendingName: string | null = null;

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];

    const kv = line.match(KV_GPU);
    if (kv) {
      devices.push({
        index: Number(kv[1]),
        name: kv[2].trim(),
        backend: '',
        cus: Number(kv[3]),
        mhz: Number(kv[4]),
        vramMb: Math.round(Number(kv[5]) * 1024),
      });
      continue;
    }

    const gpuLabel = line.match(BOX_GPU);
    if (gpuLabel) {
      const name = gpuLabel[1].trim();
      if (/^none/i.test(name)) {
        pendingName = null;
      } else {
        pendingName = name;
      }
      continue;
    }

    const backend = line.match(BOX_BACKEND);
    if (backend && pendingName) {
      devices.push({
        index: devices.length,
        name: pendingName,
        backend: backend[1],
        cus: Number(backend[2]),
        mhz: 0,
        vramMb: parseVram(backend[3]),
      });
      pendingName = null;
      continue;
    }

    // Multi-GPU: jméno karty na samostatném řádku bez `GPU:` labelu.
    if (!pendingName) {
      const row = line.match(BOX_ROW);
      if (row && !/[=:]/.test(row[1]) && !/^(CPU|Mode|Backend|SIMD|gpu)/i.test(row[1])) {
        const next = lines[i + 1] ?? '';
        if (BOX_BACKEND.test(next)) pendingName = row[1].trim();
      }
    }
  }

  return devices;
}

/** Z lidského výstupu vytáhne i CPU a back-end (když JSON není k dispozici). */
function parseHumanCpu(rawLines: readonly string[]): Partial<HardwareProfile> {
  const lines = rawLines.map(stripAnsi);
  const out: Partial<HardwareProfile> = {};
  for (const line of lines) {
    const cpu = line.match(/CPU:\s*(.+?)\s{2,}/);
    if (cpu && !out.cpuModel) out.cpuModel = cpu[1].trim();
    const cores = line.match(/cores=(\d+)\/(\d+)\s+arch=(.+?)\s+ram=(.+?)\s{2,}/);
    if (cores) {
      out.cpuPhysical = Number(cores[1]);
      out.cpuLogical = Number(cores[2]);
      out.arch = cores[3].trim();
    }
    const backend = line.match(/backend=(\S+)\s+CUs=/);
    if (backend && !out.gpuBackend) out.gpuBackend = backend[1];
  }
  return out;
}

export interface GpuProbeResult {
  devices: GpuDevice[];
  /** True = list je z last-good cache (průzkum selhal). */
  stale: boolean;
}

/**
 * Last-good cache (3.2 vzor): 60 s fresh okno; prázdný výsledek posune
 * `freshAt` o −55 s, aby příští dotaz znovu prozkoumal, ale list nezmizel.
 */
export class GpuProbeCache {
  private devices: GpuDevice[] | null = null;
  private freshAt = 0;
  private static readonly FRESH_MS = 60_000;
  private static readonly STALE_SHIFT_MS = 55_000;

  constructor(
    /** Injektovaný průzkum — vrací stdout mineru. */
    private readonly runProbe: () => Promise<string[]>,
  ) {}

  get cached(): GpuDevice[] | null {
    return this.devices;
  }

  async list(force = false): Promise<GpuProbeResult> {
    const now = Date.now();
    if (!force && this.devices?.length && now - this.freshAt < GpuProbeCache.FRESH_MS) {
      return { devices: this.devices, stale: false };
    }
    let found: GpuDevice[] = [];
    try {
      const lines = await this.runProbe();
      const json = parseHardwareJson(lines.join('\n'));
      found = json ? json.devices : parseHumanOutput(lines);
    } catch {
      /* průzkum selhal → last-good níže */
    }
    if (found.length > 0 || !this.devices?.length) {
      this.devices = found;
      this.freshAt = now;
      return { devices: found, stale: false };
    }
    this.freshAt = now - GpuProbeCache.STALE_SHIFT_MS;
    return { devices: this.devices, stale: true };
  }
}

/** Kompletní profil z výstupu `--print-hardware-json` (nebo fallback). */
export function parseProbeOutput(stdout: string): HardwareProfile | null {
  const json = parseHardwareJson(stdout);
  if (json) return json;
  const lines = stdout.split(/\r?\n/);
  const devices = parseHumanOutput(lines);
  const cpu = parseHumanCpu(lines);
  if (devices.length === 0 && !cpu.cpuModel) return null;
  return {
    cpuModel: cpu.cpuModel ?? 'unknown',
    cpuPhysical: cpu.cpuPhysical ?? 0,
    cpuLogical: cpu.cpuLogical ?? 0,
    arch: cpu.arch ?? '',
    ramBytes: 0,
    gpuBackend: cpu.gpuBackend ?? '',
    hasGpu: devices.length > 0,
    devices,
    plan: null,
  };
}
