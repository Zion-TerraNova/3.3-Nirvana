/**
 * Telemetrie GPU — teplota, vytížení, příkon, ventilátor, VRAM.
 *
 * Odkud: `nvidia-smi` (NVIDIA) nebo `rocm-smi` (AMD) na Linuxu/Windows.
 * Na macOS Apple Silicon **teplotu GPU bez rootu nezískáme** (`powermetrics`
 * chce sudo), takže se vrací `source: 'unavailable'` s vysvětlením — UI to
 * vypíše jako „nedostupné na macOS", ne jako chybu.
 *
 * Nikdy nehází: cokoli selže, vrací prázdný seznam + důvod. Volá se z main
 * procesu (IPC) a výsledek jde do rendereru jako čistá data.
 */

import { execFile } from 'node:child_process';
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { promisify } from 'node:util';

const run = promisify(execFile);

export interface GpuTelemetry {
  index: number;
  name: string;
  tempC: number | null;
  utilPct: number | null;
  powerW: number | null;
  fanPct: number | null;
  /** Otáčky ventilátoru (AMD přes SRBMiner); null když zdroj neposkytuje. */
  fanRpm: number | null;
  /** Grafický clock v MHz (nvidia-smi); null když zdroj neposkytuje. */
  clockMhz: number | null;
  /** Paměťový clock v MHz (nvidia-smi); null když zdroj neposkytuje. */
  memClockMhz: number | null;
  memUsedMb: number | null;
  memTotalMb: number | null;
}

export interface Telemetry {
  source: 'nvidia' | 'rocm' | 'mixed' | 'unavailable';
  note: string | null;
  gpus: GpuTelemetry[];
  at: number;
}

const EMPTY: GpuTelemetry = {
  index: 0,
  name: '',
  tempC: null,
  utilPct: null,
  powerW: null,
  fanPct: null,
  fanRpm: null,
  clockMhz: null,
  memClockMhz: null,
  memUsedMb: null,
  memTotalMb: null,
};

/** `"[N/A]"` / `"[Not Supported]"` → null (nvidia-smi to takhle vrací). */
function num(raw: string | undefined): number | null {
  if (!raw) return null;
  const cleaned = raw.trim().replace(/[[\]]/g, '');
  if (!cleaned || /^n\/?a$/i.test(cleaned) || /not supported/i.test(cleaned)) return null;
  const value = Number.parseFloat(cleaned);
  return Number.isFinite(value) ? value : null;
}

async function fromNvidia(): Promise<GpuTelemetry[] | null> {
  try {
    const { stdout } = await run(
      'nvidia-smi',
      [
        '--query-gpu=index,name,temperature.gpu,utilization.gpu,power.draw,fan.speed,clocks.current.graphics,clocks.current.memory,memory.used,memory.total',
        '--format=csv,noheader,nounits',
      ],
      { timeout: 4000, windowsHide: true },
    );
    const gpus = stdout
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean)
      .map((line) => {
        const [index, name, temp, util, power, fan, clock, memClock, used, total] = line.split(',').map((x) => x.trim());
        return {
          ...EMPTY,
          index: Number.parseInt(index, 10) || 0,
          name: name ?? '',
          tempC: num(temp),
          utilPct: num(util),
          powerW: num(power),
          fanPct: num(fan),
          fanRpm: null,
          clockMhz: num(clock),
          memClockMhz: num(memClock),
          memUsedMb: num(used),
          memTotalMb: num(total),
        } satisfies GpuTelemetry;
      });
    return gpus.length > 0 ? gpus : null;
  } catch {
    return null;
  }
}

interface RocmCard {
  Temperature?: { 'Edge Temperature'?: { value?: string | number }; 'Junction Temperature'?: { value?: string | number } };
  'GPU use (%)'?: string | number;
  'Average Graphics Package Power'?: string | number;
  'Current Fan Speed'?: { value?: string | number };
  'VRAM Total Used Memory'?: string | number;
  'VRAM Total Memory'?: string | number;
}

async function fromRocm(): Promise<GpuTelemetry[] | null> {
  try {
    const { stdout } = await run(
      'rocm-smi',
      ['--showtemp', '--showuse', '--showpower', '--showfan', '--showmeminfo', 'vram', '--json'],
      { timeout: 5000 },
    );
    const parsed = JSON.parse(stdout) as Record<string, RocmCard>;
    const gpus: GpuTelemetry[] = [];
    for (const [key, card] of Object.entries(parsed)) {
      if (!/^\d+$/.test(key)) continue;
      const temp = card.Temperature?.['Edge Temperature']?.value ?? card.Temperature?.['Junction Temperature']?.value;
      const fan = card['Current Fan Speed']?.value;
      const usedBytes = Number(card['VRAM Total Used Memory']);
      const totalBytes = Number(card['VRAM Total Memory']);
      gpus.push({
        index: Number.parseInt(key, 10),
        name: `AMD GPU ${key}`,
        tempC: num(temp === undefined ? undefined : String(temp)),
        utilPct: num(card['GPU use (%)'] === undefined ? undefined : String(card['GPU use (%)'])),
        powerW: num(
          card['Average Graphics Package Power'] === undefined
            ? undefined
            : String(card['Average Graphics Package Power']),
        ),
        fanPct: num(fan === undefined ? undefined : String(fan)),
        fanRpm: null,
        clockMhz: null,
        memClockMhz: null,
        memUsedMb: Number.isFinite(usedBytes) ? Math.round(usedBytes / 1048576) : null,
        memTotalMb: Number.isFinite(totalBytes) ? Math.round(totalBytes / 1048576) : null,
      });
    }
    return gpus.length > 0 ? gpus : null;
  } catch {
    return null;
  }
}


/** AMD VRAM/util z amdgpu sysfs — jediný zdroj, který má i RX 5600 XT. */
function amdSysfs(): { memUsedMb: number | null; memTotalMb: number | null; utilPct: number | null } {
  const out: { memUsedMb: number | null; memTotalMb: number | null; utilPct: number | null } = {
    memUsedMb: null,
    memTotalMb: null,
    utilPct: null,
  };
  if (process.platform !== 'linux') return out;
  try {
    for (const card of readdirSync('/sys/class/drm')) {
      if (!/^card\d+$/.test(card)) continue;
      const base = join('/sys/class/drm', card, 'device');
      let driver = '';
      try {
        driver = readFileSync(join(base, 'uevent'), 'utf8');
      } catch {
        continue;
      }
      if (!/DRIVER=amdgpu/.test(driver)) continue;
      const readNum = (name: string): number | null => {
        try {
          const n = Number(readFileSync(join(base, name), 'utf8').trim());
          return Number.isFinite(n) ? n : null;
        } catch {
          return null;
        }
      };
      const used = readNum('mem_info_vram_used');
      const total = readNum('mem_info_vram_total');
      const util = readNum('gpu_busy_percent');
      if (used != null) out.memUsedMb = Math.round(used / 1048576);
      if (total != null) out.memTotalMb = Math.round(total / 1048576);
      if (util != null) out.utilPct = util;
      break;
    }
  } catch {
    /* sysfs není —AMD telemetrie bude bez VRAM */
  }
  return out;
}

/**
 * AMD telemetrie z běžícího SRBMiner sidecaru (ADL je pro RX 5600 XT
 * autoritativní — stejná cesta jako referenční 3.2 agent).
 */
async function fromSrb(): Promise<GpuTelemetry[] | null> {
  try {
    const res = await fetch('http://127.0.0.1:21650/', { signal: AbortSignal.timeout(1500) });
    if (!res.ok) return null;
    const raw = (await res.json()) as {
      gpu_devices?: Array<{
        id?: number;
        model?: string;
        fan_speed_rpm?: number;
        core_clock?: number;
        memory_clock?: number;
        temperature?: number;
        asic_power?: number;
      }>;
    };
    const devices = raw.gpu_devices ?? [];
    if (devices.length === 0) return null;
    const sys = amdSysfs();
    return devices.map((d, i) => ({
      ...EMPTY,
      index: i,
      name: String(d.model || 'AMD GPU')
        .replace(/^amd[_-]/i, 'AMD ')
        .replace(/_/g, ' ')
        .replace(/\b\w/g, (c) => c.toUpperCase())
        .replace(/\bRx\b/g, 'RX')
        .replace(/\bXt\b/g, 'XT'),
      tempC: num(d.temperature === undefined ? undefined : String(d.temperature)),
      utilPct: sys.utilPct,
      powerW: num(d.asic_power === undefined ? undefined : String(d.asic_power)),
      fanPct: null,
      fanRpm: num(d.fan_speed_rpm === undefined ? undefined : String(d.fan_speed_rpm)),
      clockMhz: num(d.core_clock === undefined ? undefined : String(d.core_clock)),
      memClockMhz: num(d.memory_clock === undefined ? undefined : String(d.memory_clock)),
      memUsedMb: sys.memUsedMb,
      memTotalMb: sys.memTotalMb,
    }));
  } catch {
    return null;
  }
}

/** Přečte telemetrii; nikdy nehází (chybí nástroj = `unavailable`). */
export async function readTelemetry(): Promise<Telemetry> {
  // Vždy zkus oba světy: NVIDIA přes nvidia-smi a AMD přes SRBMiner API.
  // Dřív se vracel hned první zdroj, takže na rigs s oběma kartami zmizela AMD.
  const [nvidia, amd, rocm] = await Promise.all([
    process.platform === 'darwin' ? Promise.resolve(null) : fromNvidia(),
    fromSrb(),
    process.platform === 'darwin' ? Promise.resolve(null) : fromRocm(),
  ]);
  const amdCards = (amd ?? rocm)?.map((g, i) => ({
    ...g,
    // NVIDIA je #0..n; AMD dostane navazující index, ať se v UI nepřebíjí.
    index: (nvidia?.length ?? 0) + i,
  }));
  const gpus = [...(nvidia ?? []), ...(amdCards ?? [])];
  if (gpus.length > 0) {
    return {
      source: nvidia && amdCards ? 'mixed' : nvidia ? 'nvidia' : 'rocm',
      note: null,
      gpus,
      at: Date.now(),
    };
  }
  return {
    source: 'unavailable',
    note:
      process.platform === 'darwin'
        ? 'macOS nedává teploty GPU bez rootu (powermetrics) — hashrate a VRAM jsou v kartách výše.'
        : 'Teploty nejsou dostupné — chybí nvidia-smi / SRBMiner API.',
    gpus: [],
    at: Date.now(),
  };
}
