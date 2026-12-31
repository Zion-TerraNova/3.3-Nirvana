/**
 * Uživatelská nastavení klienta (samostatně od mining configu).
 *
 * Proč zvlášť: `mining.json` je plán těžby (streamy, coiny, vlákna) a mění se
 * při každém uložení v tabu Těžit. Tady jsou **chování aplikace** — spouštění
 * po přihlášení, minimalizace do tray, kanál aktualizací. Kdyby to bylo
 * v jednom souboru, uložení těžby by mohlo přepsat volbu kanálu.
 *
 * Zápis je atomický (tmp + fsync + rename), čtení tolerantní (rozbitý JSON =
 * defaulty, nikdy pád klienta).
 */

import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { writeFileAtomic } from '../shared/atomic';

export interface AppSettings {
  /** Spustit těžbu hned po otevření aplikace. */
  startMiningOnLaunch: boolean;
  /** Zavřením okna jen schovat do tray (těžba běží dál). */
  minimizeToTray: boolean;
  /** Kanál aktualizací (`stable` = výchozí). */
  updateChannel: 'stable' | 'beta';
  /** Zobrazit oznámení při nálezu bloku / chybě streamu. */
  notifications: boolean;
  /** Jazyk rendereru: `cs` (výchozí), `en`, `es`, `pt` nebo `fr`. */
  language: 'cs' | 'en' | 'es' | 'pt' | 'fr';
  /** Sdílený motiv se ZionEngine (D-103). */
  theme: 'dark' | 'parchment';
}

export const DEFAULT_SETTINGS: AppSettings = {
  startMiningOnLaunch: false,
  // Výchozí = schovat do tray: zavření okna nesmí tiše ukončit těžbu.
  minimizeToTray: true,
  updateChannel: 'stable',
  notifications: true,
  language: 'cs',
  theme: 'dark',
};

export class SettingsStore {
  private readonly file: string;

  constructor(userDataDir: string) {
    this.file = join(userDataDir, 'settings.json');
  }

  load(): AppSettings {
    if (!existsSync(this.file)) return { ...DEFAULT_SETTINGS };
    try {
      const raw = JSON.parse(readFileSync(this.file, 'utf8')) as Partial<AppSettings>;
      return {
        startMiningOnLaunch: raw.startMiningOnLaunch === true,
        minimizeToTray: raw.minimizeToTray !== false,
        updateChannel: raw.updateChannel === 'beta' ? 'beta' : 'stable',
        notifications: raw.notifications !== false,
        language: raw.language === 'en' || raw.language === 'es' || raw.language === 'pt' || raw.language === 'fr'
          ? raw.language
          : 'cs',
        theme: raw.theme === 'parchment' ? 'parchment' : 'dark',
      };
    } catch {
      return { ...DEFAULT_SETTINGS };
    }
  }

  save(patch: Partial<AppSettings>): AppSettings {
    const next: AppSettings = { ...this.load(), ...patch };
    next.updateChannel = next.updateChannel === 'beta' ? 'beta' : 'stable';
    if (next.language !== 'en' && next.language !== 'es' && next.language !== 'pt' && next.language !== 'fr') {
      next.language = 'cs';
    }
    next.theme = next.theme === 'parchment' ? 'parchment' : 'dark';
    writeFileAtomic(this.file, `${JSON.stringify(next, null, 2)}\n`);
    return next;
  }
}
