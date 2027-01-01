/**
 * Update flow (F9e).
 *
 * Rozhodnutí D-019: VIP = **licence-gated** (update-server) + GitHub fallback,
 * Public = jen GitHub Releases, kanál `stable`. Offline grace **30 dní** bez
 * licence (žádný trial, žádné mazání dat).
 *
 * Tento modul je rozhodovací logika **bez Electronu** — `electron-updater`
 * volá až `applyUpdate()` z main procesu. Je tedy testovatelný bez sítě.
 */

import { LICENCE_GRACE_MS, type LicenceState } from './licence';
import type { EditionConfig } from '../shared/contract';

export type UpdateChannel = 'stable' | 'beta';

export interface UpdateCandidate {
  version: string;
  channel: UpdateChannel;
  url?: string;
  notes?: string;
}

export type UpdateDecision =
  | { action: 'none'; reason: string }
  | { action: 'update'; candidate: UpdateCandidate; from: string }
  | { action: 'blocked-licence'; reason: string; graceEndsAt: number | null };

/** Porovná semver (`1.2.3` vs `1.10.0`; `-beta` se ignoruje). */
export function compareVersions(a: string, b: string): number {
  const norm = (v: string) =>
    v
      .trim()
      .replace(/^v/i, '')
      .split('-')[0]
      .split('.')
      .map((n) => Number.parseInt(n, 10) || 0);
  const va = norm(a);
  const vb = norm(b);
  for (let i = 0; i < Math.max(va.length, vb.length); i += 1) {
    const diff = (va[i] ?? 0) - (vb[i] ?? 0);
    if (diff !== 0) return diff < 0 ? -1 : 1;
  }
  return 0;
}

/** Je licence v grace období (30 dní od posledního validního ověření)? */
export function inLicenceGrace(licence: LicenceState, now = Date.now()): boolean {
  if (!licence.key || !licence.valid || licence.validatedAt === null) return false;
  return now - licence.validatedAt <= LICENCE_GRACE_MS;
}

/** Kdy vyprší grace (ms) — null, když licence nikdy nebyla validní. */
export function graceEndsAt(licence: LicenceState): number | null {
  if (!licence.key || !licence.valid || licence.validatedAt === null) return null;
  return licence.validatedAt + LICENCE_GRACE_MS;
}

/**
 * Rozhodne, co s aktualizací udělat.
 *
 * - Public (github) → vždy se stahuje z GitHubu, kanál `stable`.
 * - VIP (licence-gated) → bez platné licence (a mimo grace) se **nestahuje**;
 *   v grace se stahuje, i když je offline.
 * - Kanál: `beta` se nikdy nenabízí, pokud klient nemá beta kanál zapnutý.
 */
export function decideUpdate(params: {
  edition: EditionConfig;
  licence: LicenceState;
  currentVersion: string;
  candidate: UpdateCandidate | null;
  channel: UpdateChannel;
  now?: number;
}): UpdateDecision {
  const { edition, licence, currentVersion, candidate, channel } = params;
  const now = params.now ?? Date.now();
  if (!candidate) return { action: 'none', reason: 'žádný kandidát na aktualizaci' };
  if (candidate.channel !== channel) {
    return { action: 'none', reason: `kanál ${candidate.channel} ≠ ${channel}` };
  }
  if (compareVersions(candidate.version, currentVersion) <= 0) {
    return { action: 'none', reason: `aktuální verze ${currentVersion} je novější` };
  }
  if (edition.updateChannel === 'licence-gated' && !inLicenceGrace(licence, now)) {
    return {
      action: 'blocked-licence',
      reason: 'licence není platná a grace vypršel',
      graceEndsAt: graceEndsAt(licence),
    };
  }
  return { action: 'update', candidate, from: currentVersion };
}

/**
 * Název kanálu pro `electron-updater` (= předpona manifestu `<kanál>.yml`).
 *
 * GitHub release nese `latest*.yml`; se `stable` hledal klient neexistující
 * `stable.yml` a Public aktualizace od 3.3.7 tiše končily na 404. Update-server
 * (VIP) manifesty `stable*.yml` servíruje.
 */
export function updaterChannel(edition: EditionConfig, channel: UpdateChannel): string {
  return edition.updateChannel === 'github' && channel === 'stable' ? 'latest' : channel;
}

/** Hlavičky pro feed — VIP posílá licenci, Public nic. */
export function feedHeaders(edition: EditionConfig, licence: LicenceState): Record<string, string> {
  const headers: Record<string, string> = { accept: 'application/json' };
  if (edition.updateChannel === 'licence-gated' && licence.key) headers['X-License-Key'] = licence.key;
  return headers;
}

/** Feed URL pro danou edici a kanál. */
export function feedUrl(edition: EditionConfig, channel: UpdateChannel): string {
  const base =
    edition.updateChannel === 'github'
      ? 'https://github.com/Zion-TerraNova/3.3-Nirvana/releases/latest'
      : 'https://updates.zionterranova.com/api/releases';
  const url = new URL(base);
  if (channel === 'beta') url.searchParams.set('channel', 'beta');
  return url.toString();
}
