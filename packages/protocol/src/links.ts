/**
 * Kanonické veřejné URL ekosystému (D-100 F5, D-102, D-031, D-058, D-097).
 * Jediný sdílený zdroj pro odkazy napříč appkami — žádné rozcházející se kopie
 * `PUBLIC_URLS` (Brána web vs. 3D ZionEngine na apexu, GitHub repozitář).
 */
export const ZION_LINKS = {
  /** Obsahová Brána (`apps/onboard`, D-100 F5 flip). */
  onboard: "https://onboard.zionterranova.com",
  /** Nativní 3D vesmír ZionEngine (`ZionEngine/`, D-100; host `oasis.` od D-108). */
  engine: "https://oasis.zionterranova.com",
  /** Nativní OASIS zóna uvnitř ZionEngine (D-102, jediná hratelná OASIS cesta). */
  engineOasis: "https://oasis.zionterranova.com/oasis",
  /** Nativní Nirvana zóna uvnitř ZionEngine (D-066/D-102, vstup serverově za ZION Passem). */
  engineNirvana: "https://oasis.zionterranova.com/nirvana",
  /** Portál — explorer, dokumentace, archiv, peněženka (`apps/portal`). */
  portal: "https://app.zionterranova.com",
  dao: "https://dao.zionterranova.com",
  dex: "https://dex.zionterranova.com",
  pool: "https://pool.zionterranova.com",
  market: "https://market.zionterranova.com",
  kingdom: "https://kingdom.zionterranova.com",
  auth: "https://auth.zionterranova.com",
  ops: "https://dashboard.zionterranova.com",
  /** Starý plný web 2.9 dApp (do paritních portů, D-045/D-097 fallback). */
  legacyDapp: "https://dapp.zionterranova.com",
  /** Veřejný open-source git repozitář / release mirror (interní Yose144/Zion-3.3Nirvana není pro veřejnost dostupné). */
  github: "https://github.com/Zion-TerraNova/v3-Mainnet",
} as const;

/** Fallback Brána URL: prázdný, relativní `/` nebo starý apex root → onboard. subdoména. */
export function canonicalGateUrl(href: string): string {
  const trimmed = href.trim();
  if (!trimmed || trimmed === "/") return trimmed || ZION_LINKS.onboard;
  if (/^https?:\/\/(www\.)?zionterranova\.com\/?$/i.test(trimmed)) return ZION_LINKS.onboard;
  return trimmed;
}
