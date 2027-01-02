/**
 * Jediný zdroj pravdy pro veřejné downloady desktop klienta a mineru.
 *
 * Dřív se verze a asset jména duplikovaly v apps/portal, apps/oasis,
 * apps/onboard a v 3.2 zdroji (3.3.6 / 3.3.4 / 3.2.0 / 3.0.6 / `latest`).
 * Odkazy níže jsou sondované proti GitHub Releases (15. 12. 2026).
 *
 * `state: "planned"` = asset ještě není publikovaný → stránka place instead
 * rozkliknutelné tlačítko a nabídne zálozní starší vydání. Po publikaci
 * (`PUBLIC_RELEASE_TOKEN`, workflow `desktop-release.yml`) stačí v tomto
 * souboru doplnit `href`, změnit `state` na `current` a smazat `fallbackHref`.
 *
 * Jediné veřejné repo je `3.3-Nirvana` (od 3.3.9). Starší vydání zůstala ve
 * starém repu, které je od 2. 1. 2027 soukromé (D-115), takže se na ně
 * neodkazuje. Klienti 3.3.7 a 3.3.8 hledali aktualizace tam a sami se už
 * neaktualizují.
 */

export const RELEASES_BASE = "https://github.com/Zion-TerraNova/3.3-Nirvana/releases";
export const CURRENT_TAG = "v3.3.11-desktop";
export const PREVIOUS_TAG = "v3.3.10-desktop";
export const CLIENT_VERSION = "3.3.11";
export const PUBLIC_MINING_LAUNCH_DATE = "31. 12. 2026";

/** Kanonický stratum koncový bod (DNS, ne IP — přežije migraci EDGE). */
export const POOL_STRATUM = "stratum.zionterranova.com:8444";
export const POOL_TLS = "stratum.zionterranova.com:8445";

export function assetUrl(tag: string, file: string): string {
  return `${RELEASES_BASE}/download/${tag}/${file}`;
}

export function releaseUrl(tag: string): string {
  return `${RELEASES_BASE}/tag/${tag}`;
}

export type PlatformState = "current" | "previous" | "planned" | "legacy";

export interface DownloadPlatform {
  id: string;
  os: string;
  icon: string;
  gpu: string;
  version: string;
  state: PlatformState;
  /** Popisek souboru v UI. */
  label: { cs: string; en: string };
  /** Fungující odkaz na stažení; `null` = čeká na publikaci assetu. */
  href: string | null;
  /** Očekávaný název assetu 3.3.6 (podle electron-builder artifactName). */
  plannedAsset?: string;
  /** Zálozní odkaz na poslední publikované vydání, než vyjde 3.3.6. */
  fallbackHref?: string;
  /** Odkaz na SHA256SUMS daného vydání. */
  checksumHref: string;
}

const sums = (tag: string, file: string) => assetUrl(tag, file);

export const PLATFORMS: readonly DownloadPlatform[] = [
  {
    id: "mac-arm64",
    os: "macOS Apple Silicon",
    icon: "",
    gpu: "Metal",
    version: "3.3.11",
    state: "current",
    label: {
      cs: "DMG (arm64) · QZION beta (Metal)",
      en: "DMG (arm64) · QZION beta (Metal)",
    },
    href: assetUrl(CURRENT_TAG, "zion-boost-miner-3.3.11-mac-arm64.dmg"),
    checksumHref: sums(CURRENT_TAG, "SHA256SUMS.txt"),
  },
  {
    id: "mac-x64",
    os: "macOS Intel",
    icon: "",
    gpu: "Metal · OpenCL",
    version: "3.3.11",
    state: "current",
    label: {
      cs: "DMG (x86_64) · QZION beta (Metal)",
      en: "DMG (x86_64) · QZION beta (Metal)",
    },
    href: assetUrl(CURRENT_TAG, "zion-boost-miner-3.3.11-mac-x64.dmg"),
    checksumHref: sums(CURRENT_TAG, "SHA256SUMS.txt"),
  },
  {
    id: "win-x64",
    os: "Windows x86_64",
    icon: "⊞",
    gpu: "OpenCL · CUDA (NVIDIA)",
    version: "3.3.11",
    state: "current",
    label: {
      cs: "Instalátor (NSIS) + portable ZIP · QZION beta (OpenCL + CUDA)",
      en: "Installer (NSIS) + portable ZIP · QZION beta (OpenCL + CUDA)",
    },
    href: assetUrl(CURRENT_TAG, "zion-boost-miner-3.3.11-win-x64.exe"),
    checksumHref: sums(CURRENT_TAG, "SHA256SUMS.txt"),
  },
  {
    id: "linux-x64",
    os: "Linux x86_64",
    icon: "🐧",
    gpu: "OpenCL · CUDA (NVIDIA)",
    version: "3.3.11",
    state: "current",
    label: {
      cs: "AppImage + .deb · QZION beta (OpenCL + CUDA)",
      en: "AppImage + .deb · QZION beta (OpenCL + CUDA)",
    },
    href: assetUrl(CURRENT_TAG, "zion-boost-miner-3.3.11-linux-x86_64.AppImage"),
    checksumHref: sums(CURRENT_TAG, "SHA256SUMS.txt"),
  },
];

/** Stavová značka u platformy. */
export const STATE_LABEL: Record<PlatformState, { cs: string; en: string }> = {
  current: { cs: "aktuální", en: "current" },
  previous: { cs: "předchozí", en: "previous" },
  planned: { cs: "připravujeme", en: "planned" },
  legacy: { cs: "starší vydání", en: "older release" },
};
