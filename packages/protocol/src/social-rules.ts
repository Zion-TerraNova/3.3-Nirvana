/**
 * Čistá pravidla sociální vrstvy ZIS (S0 · kontrakt, bez 👤 rozhodnutí).
 *
 * Jediný sdílený zdroj bezpečnostních invariantů z
 * `docs/architecture/ZIS-SOCIAL-NETWORK.md` (§4, §5, §7) a
 * `docs/archive/plans/3.4/ZION-3.4-Terra-Nova-Roadmap-2027.md` (§ZIS, archiv D-104):
 *   - identita vždy přichází ze serveru, nikdy z těla zprávy (AGENTS §7),
 *   - blok je absolutní a převáží ostatní hrany v obou směrech,
 *   - žádost o přátelství není přátelství,
 *   - soukromí je fail-closed (neznámá politika = odepřít),
 *   - sdílení jen přes bílou listinu typů/fieldů, žádné URL ani HTML,
 *   - žádný DB, WS, HTTP, React, peníze, klíče ani E2EE (otevřené 👤).
 *
 * Funkce jsou deterministické a nemají žádné vedlejší účinky.
 */

/* ---------- sociální graf a politiky ---------- */

export const SOCIAL_EDGE_KINDS = ["FRIEND_REQUEST", "FRIEND", "FOLLOW", "BLOCK"] as const;
export type SocialEdgeKind = (typeof SOCIAL_EDGE_KINDS)[number];

export const SOCIAL_EDGE_STATES = ["pending", "accepted", "declined"] as const;
export type SocialEdgeState = (typeof SOCIAL_EDGE_STATES)[number];

export const SOCIAL_VISIBILITIES = ["public", "friends", "private"] as const;
export type SocialVisibility = (typeof SOCIAL_VISIBILITIES)[number];

export const DM_POLICIES = ["everyone", "friends", "none"] as const;
export type DmPolicy = (typeof DM_POLICIES)[number];

export const PRESENCE_VISIBILITIES = ["public", "friends", "private"] as const;
export type PresenceVisibility = (typeof PRESENCE_VISIBILITIES)[number];

/** Hrana sociálního grafu (návrh modelu `SocialEdge`, ZIS-SOCIAL-NETWORK §4). */
export interface SocialEdge {
  fromUserId: string;
  toUserId: string;
  kind: SocialEdgeKind;
  state?: SocialEdgeState;
}

/**
 * Politiky cílového profilu. Neobsahují výchozí hodnoty — výchozí soukromí je
 * otevřené rozhodnutí 👤 (ZIS-SOCIAL-NETWORK §9.7); neznámá hodnota vždy
 * znamená fail-closed (false).
 */
export interface SocialProfilePolicy {
  visibility: SocialVisibility;
  presenceVisibility: PresenceVisibility;
  allowDmFrom: DmPolicy;
}

/** ID uživatele: neprázdné, bez mezer, řídicích znaků a HTML značek. */
const SOCIAL_ID_RE = /^[^\s\u0000-\u001f\u007f<>]{1,128}$/;

function isSocialId(value: unknown): value is string {
  return typeof value === "string" && SOCIAL_ID_RE.test(value);
}

function isProfilePolicy(value: unknown): value is SocialProfilePolicy {
  if (!value || typeof value !== "object") return false;
  const policy = value as Record<string, unknown>;
  return (
    (SOCIAL_VISIBILITIES as readonly string[]).includes(policy.visibility as string) &&
    (PRESENCE_VISIBILITIES as readonly string[]).includes(policy.presenceVisibility as string) &&
    (DM_POLICIES as readonly string[]).includes(policy.allowDmFrom as string)
  );
}

/** True, pokud existuje BLOCK hrana v kterémkoli směru (blok je absolutní). */
export function isBlockedBetween(
  viewerId: string,
  targetId: string,
  edges: readonly SocialEdge[],
): boolean {
  if (!Array.isArray(edges) || typeof viewerId !== "string" || typeof targetId !== "string") {
    return false;
  }
  return edges.some(
    (edge) =>
      !!edge &&
      edge.kind === "BLOCK" &&
      ((edge.fromUserId === viewerId && edge.toUserId === targetId) ||
        (edge.fromUserId === targetId && edge.toUserId === viewerId)),
  );
}

/**
 * Přátelství je symetrická hrana `FRIEND` (ne `FRIEND_REQUEST`); aby se
 * nepočítalo odmítnuté/pending přátelství, platí jen `accepted` nebo absence
 * `state`.
 */
export function hasFriendEdge(
  viewerId: string,
  targetId: string,
  edges: readonly SocialEdge[],
): boolean {
  if (!Array.isArray(edges) || typeof viewerId !== "string" || typeof targetId !== "string") {
    return false;
  }
  return edges.some(
    (edge) =>
      !!edge &&
      edge.kind === "FRIEND" &&
      (edge.state === undefined || edge.state === "accepted") &&
      ((edge.fromUserId === viewerId && edge.toUserId === targetId) ||
        (edge.fromUserId === targetId && edge.toUserId === viewerId)),
  );
}

/**
 * Důkaz přednosti bloku: true, pokud pro nějaký pár existuje současně BLOCK
 * hrana (v libovolném směru) a hrana `FRIEND` / `FRIEND_REQUEST` / `FOLLOW`.
 * Všechny níže uvedené funkce konzultují `isBlockedBetween` před ostatními
 * hranami i politikami, proto takový blok vždy vyhrává.
 */
export function isBlockPrecedent(edges: readonly SocialEdge[]): boolean {
  if (!Array.isArray(edges)) return false;
  const activeKinds: readonly SocialEdgeKind[] = ["FRIEND", "FRIEND_REQUEST", "FOLLOW"];
  return edges.some((block) => {
    if (!block || block.kind !== "BLOCK") return false;
    const { fromUserId: a, toUserId: b } = block;
    return edges.some(
      (edge) =>
        !!edge &&
        activeKinds.includes(edge.kind) &&
        ((edge.fromUserId === a && edge.toUserId === b) ||
          (edge.fromUserId === b && edge.toUserId === a)),
    );
  });
}

function validPair(
  viewerId: unknown,
  targetId: unknown,
  edges: unknown,
  profile: unknown,
): profile is SocialProfilePolicy {
  return (
    isSocialId(viewerId) &&
    isSocialId(targetId) &&
    viewerId !== targetId &&
    Array.isArray(edges) &&
    isProfilePolicy(profile)
  );
}

/* ---------- rozhodnutí o oprávněních ---------- */

/**
 * DM: blok v obou směrech vždy vyhrává; self = false; dále rozhoduje
 * `allowDmFrom` cílového profilu, kde `friends` vyžaduje `FRIEND` hranu
 * (`FRIEND_REQUEST` ani `FOLLOW` nestačí).
 */
export function canSendDm(
  viewerId: string,
  targetId: string,
  edges: readonly SocialEdge[],
  targetProfile: SocialProfilePolicy,
): boolean {
  if (!validPair(viewerId, targetId, edges, targetProfile)) return false;
  if (isBlockedBetween(viewerId, targetId, edges)) return false;
  switch (targetProfile.allowDmFrom) {
    case "everyone":
      return true;
    case "friends":
      return hasFriendEdge(viewerId, targetId, edges);
    case "none":
      return false;
    default:
      return false;
  }
}

/**
 * Follow: blok v obou směrech vždy vyhrává; self = false; `private` zakazuje,
 * `public` i `friends` povolují (follow nevyžaduje přátelství).
 */
export function canFollow(
  viewerId: string,
  targetId: string,
  edges: readonly SocialEdge[],
  targetProfile: SocialProfilePolicy,
): boolean {
  if (!validPair(viewerId, targetId, edges, targetProfile)) return false;
  if (isBlockedBetween(viewerId, targetId, edges)) return false;
  return targetProfile.visibility !== "private";
}

/**
 * Přítomnost: self vždy true; u cizího uživatele blok vždy vyhrává;
 * `private` → jen self, `friends` → `FRIEND` hrana, `public` → true.
 */
export function canSeePresence(
  viewerId: string,
  targetId: string,
  edges: readonly SocialEdge[],
  targetProfile: SocialProfilePolicy,
): boolean {
  if (
    !isSocialId(viewerId) ||
    !isSocialId(targetId) ||
    !Array.isArray(edges) ||
    !isProfilePolicy(targetProfile)
  ) {
    return false;
  }
  if (viewerId === targetId) return true;
  if (isBlockedBetween(viewerId, targetId, edges)) return false;
  switch (targetProfile.presenceVisibility) {
    case "public":
      return true;
    case "friends":
      return hasFriendEdge(viewerId, targetId, edges);
    case "private":
      return false;
    default:
      return false;
  }
}

/**
 * Profil: self vždy true; u cizího uživatele blok vždy vyhrává;
 * `private` → jen self, `friends` → `FRIEND` hrana, `public` → true.
 */
export function canViewProfile(
  viewerId: string,
  targetId: string,
  edges: readonly SocialEdge[],
  targetProfile: SocialProfilePolicy,
): boolean {
  if (
    !isSocialId(viewerId) ||
    !isSocialId(targetId) ||
    !Array.isArray(edges) ||
    !isProfilePolicy(targetProfile)
  ) {
    return false;
  }
  if (viewerId === targetId) return true;
  if (isBlockedBetween(viewerId, targetId, edges)) return false;
  switch (targetProfile.visibility) {
    case "public":
      return true;
    case "friends":
      return hasFriendEdge(viewerId, targetId, edges);
    case "private":
      return false;
    default:
      return false;
  }
}

/* ---------- sdílení (bílá listina, žádné URL/HTML) ---------- */

export const SHARE_KINDS = ["world", "room", "invite", "profile"] as const;
export type ShareKind = (typeof SHARE_KINDS)[number];

export const SHARE_FIELD_MAX_LEN = 64;
export const SHARE_TOKEN_MAX_LEN = 128;
export const SOCIAL_TEXT_MAX_LEN = 2000;

export interface WorldShareTarget {
  kind: "world";
  worldId: string;
  /** Volitelné souřadnice `x,y,z` pro deep link `/world/<id>?at=x,y,z`. */
  at?: string;
}
export interface RoomShareTarget {
  kind: "room";
  roomId: string;
}
export interface InviteShareTarget {
  kind: "invite";
  roomId: string;
  toUserId?: string;
}
export interface ProfileShareTarget {
  kind: "profile";
  userId: string;
}
export type ShareTarget =
  | WorldShareTarget
  | RoomShareTarget
  | InviteShareTarget
  | ProfileShareTarget;

export interface ShareLink {
  token: string;
  target: unknown;
  expiresAt: number;
  revokedAt?: number | null;
  userId?: string;
  kind?: ShareKind;
}

const SAFE_ID_RE = /^[A-Za-z0-9_-]{1,64}$/;
const SAFE_ROOM_RE = /^[a-z0-9][a-z0-9-]{0,23}$/;
const SAFE_COORDS_RE =
  /^-?\d{1,3}(?:\.\d{1,4})?,-?\d{1,3}(?:\.\d{1,4})?,-?\d{1,3}(?:\.\d{1,4})?$/;
const SAFE_TOKEN_RE = /^[A-Za-z0-9_-]{1,128}$/;

const SHARE_ALLOWED_KEYS: Record<ShareKind, readonly string[]> = {
  world: ["kind", "worldId", "at"],
  room: ["kind", "roomId"],
  invite: ["kind", "roomId", "toUserId"],
  profile: ["kind", "userId"],
};

function boundedField(value: unknown, re: RegExp, maxLen = SHARE_FIELD_MAX_LEN): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  if (trimmed.length === 0 || trimmed.length > maxLen) return null;
  return re.test(trimmed) ? trimmed : null;
}

/**
 * Přísná normalizace cíle sdílení. Povolí jen bílou listinu `kind` a jejích
 * fieldů s omezenou délkou; cokoli jiného (neznámé klíče, URL, HTML, skripty,
 * delší řetězce) vrátí `null`. Nikdy nevyhazuje.
 */
export function normalizeShareTarget(target: unknown): ShareTarget | null {
  if (!target || typeof target !== "object" || Array.isArray(target)) return null;
  const raw = target as Record<string, unknown>;
  const kind = raw.kind;
  if (typeof kind !== "string" || !(SHARE_KINDS as readonly string[]).includes(kind)) return null;
  const shareKind = kind as ShareKind;
  const allowed = SHARE_ALLOWED_KEYS[shareKind];
  for (const key of Object.keys(raw)) {
    if (!allowed.includes(key)) return null;
  }

  switch (shareKind) {
    case "world": {
      const worldId = boundedField(raw.worldId, SAFE_ID_RE);
      if (!worldId) return null;
      if (raw.at === undefined) return { kind: "world", worldId };
      const at = boundedField(raw.at, SAFE_COORDS_RE);
      return at ? { kind: "world", worldId, at } : null;
    }
    case "room": {
      const roomId = boundedField(raw.roomId, SAFE_ROOM_RE);
      return roomId ? { kind: "room", roomId } : null;
    }
    case "invite": {
      const roomId = boundedField(raw.roomId, SAFE_ROOM_RE);
      if (!roomId) return null;
      if (raw.toUserId === undefined) return { kind: "invite", roomId };
      const toUserId = boundedField(raw.toUserId, SAFE_ID_RE);
      return toUserId ? { kind: "invite", roomId, toUserId } : null;
    }
    case "profile": {
      const userId = boundedField(raw.userId, SAFE_ID_RE);
      return userId ? { kind: "profile", userId } : null;
    }
    default:
      return null;
  }
}

/** Krátký ověřený sdílecí odkaz: neprázdný token/cíl, neodvolaný, neprošlý. */
export function isShareLinkValid(link: ShareLink, nowMs: number): boolean {
  if (!link || typeof link !== "object" || Array.isArray(link)) return false;
  if (typeof nowMs !== "number" || !Number.isFinite(nowMs)) return false;
  const raw = link as unknown as Record<string, unknown>;
  if (typeof raw.token !== "string" || !SAFE_TOKEN_RE.test(raw.token.trim())) return false;
  if (raw.revokedAt !== undefined && raw.revokedAt !== null) return false;
  if (typeof raw.expiresAt !== "number" || !Number.isFinite(raw.expiresAt)) return false;
  if (raw.expiresAt <= nowMs) return false;
  return normalizeShareTarget(raw.target) !== null;
}

/* ---------- text ---------- */

/**
 * Sanitizace textu zpráv: odstraní řídicí znaky a `<`/`>` (žádné HTML),
 * srovná mezery, sloučí >2 nové řádky na 2 a ořízne na `SOCIAL_TEXT_MAX_LEN`.
 * Vrací `""` pro neřetězec / prázdný vstup; nikdy nevyhazuje.
 */
export function sanitizeSocialText(text: unknown): string {
  if (typeof text !== "string") return "";
  return text
    .replace(/\r\n?/g, "\n")
    // eslint-disable-next-line no-control-regex
    .replace(/[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F-\u009F\u2028\u2029<>]/g, "")
    .replace(/\t/g, " ")
    .replace(/[ ]{2,}/g, " ")
    .replace(/\n{3,}/g, "\n\n")
    .slice(0, SOCIAL_TEXT_MAX_LEN)
    .trim();
}
