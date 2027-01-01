/**
 * Update + licence (F9e).
 *
 * Rozhodnutí D-019: `update-server` se přenáší, VIP update = **licence-gated**
 * + GitHub fallback; Public = jen GitHub feed, jen `stable`.
 * Offline grace: **30 dní bez licence** (žádný trial, žádné mazání dat).
 *
 * Skeleton: kanály + grace počítání; `update-server` kontrakt (`X-License-Key`,
 * `latest.yml`) se doladí při nasazení serveru.
 */

import { EDITIONS, type EditionConfig } from '../shared/contract';

export const LICENCE_GRACE_MS = 30 * 24 * 60 * 60 * 1000;

export interface LicenceState {
  key: string | null;
  validatedAt: number | null;
  valid: boolean;
}

export function updateFeedUrl(edition: EditionConfig): string {
  // Public: GitHub Releases feed. VIP: update-server (licence) → GitHub fallback.
  return edition.updateChannel === 'github'
    ? 'https://github.com/Zion-TerraNova/3.3-Nirvana/releases/latest'
    : 'https://updates.zionterranova.com/api/releases';
}

/** Má klient právo na auto-update? Licence-gated jen pro VIP. */
export function canAutoUpdate(edition: EditionConfig, licence: LicenceState, now = Date.now()): boolean {
  if (edition.updateChannel !== 'licence-gated') return true;
  if (!licence.key || !licence.valid) return false;
  if (licence.validatedAt === null) return false;
  return now - licence.validatedAt <= LICENCE_GRACE_MS;
}

export function defaultLicenceState(edition: EditionConfig): LicenceState {
  return edition.updateChannel === 'licence-gated'
    ? { key: null, validatedAt: null, valid: false }
    : { key: null, validatedAt: null, valid: true };
}

export const editionFrom = EDITIONS;
