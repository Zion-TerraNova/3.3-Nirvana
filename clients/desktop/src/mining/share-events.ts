/**
 * Parser share/block událostí z stdout mineru → feed pro renderer (share log).
 *
 * Port z referenčního 3.2 agenta (`main.js::maybeEmitShareEvent`), zjednodušený
 * na formáty, které náš miner (`zion-miner` / SRBMiner lineage) reálně vypisuje:
 *  - `SHARE_ACCEPTED job=… height=… nonce=… algo=… latency_ms=…`
 *  - `SHARE_REJECTED job=… height=… nonce=… algo=… reason="…"`
 *  - `external_share_accepted coin=… status=…` / `external_share_rejected …`
 *  - `V3 Trinity: <COIN> share accepted|rejected job=… nonce=… height=…`
 *  - `BLOCK FOUND` / `block found` / `new block`
 *
 * Čistá funkce — žádný Electron, testovatelná s ukázkovými řádky.
 */

export interface ShareEvent {
  kind: 'accepted' | 'rejected' | 'block';
  coin: string;
  algo?: string;
  height?: number;
  latencyMs?: number;
  reason?: string;
  text: string;
  ts: number;
}

/** Odstraní ANSI escape sekvence (stejně jako 3.2). */
function stripAnsi(s: string): string {
  return s.replace(/\x1B\[[0-9;?]*[A-Za-z]/g, '');
}

/**
 * Zkusí z jedné logové řádky vytáhnout share/block událost.
 * Vrací `null`, když řádka není událost (běžný log mineru).
 */
export function parseShareLine(rawLine: string, now = Date.now()): ShareEvent | null {
  const line = stripAnsi(rawLine).trim();
  if (!line) return null;

  // ZION main stream
  const accM = line.match(
    /SHARE_ACCEPTED\s+job=(\d+)\s+height=(\d+)\s+nonce=(\d+)\s+algo=(\S+)\s+latency_ms=(\d+)/i,
  );
  if (accM) {
    return {
      kind: 'accepted',
      coin: 'ZION',
      algo: accM[4],
      height: Number(accM[2]),
      latencyMs: Number(accM[5]),
      text: `share accepted · job ${accM[1]} · h${accM[2]}`,
      ts: now,
    };
  }
  const rejM = line.match(
    /SHARE_REJECTED\s+job=(\d+)\s+height=(\d+)\s+nonce=(\d+)\s+algo=(\S+)\s+reason="([^"]+)"/i,
  );
  if (rejM) {
    return {
      kind: 'rejected',
      coin: 'ZION',
      algo: rejM[4],
      height: Number(rejM[2]),
      reason: rejM[5],
      text: `share rejected · ${rejM[5]}`,
      ts: now,
    };
  }

  // Boost streamy (externí share reporting)
  const extAccM = line.match(/external_share_accepted\s+coin=(\S+)\s+status=(\S+)/i);
  if (extAccM) {
    return {
      kind: 'accepted',
      coin: extAccM[1].toUpperCase(),
      text: `share accepted · ${extAccM[1].toUpperCase()}`,
      ts: now,
    };
  }
  const extRejM = line.match(/external_share_rejected\s+coin=(\S+)\s+status=(\S+)/i);
  if (extRejM) {
    return {
      kind: 'rejected',
      coin: extRejM[1].toUpperCase(),
      reason: extRejM[2],
      text: `share rejected · ${extRejM[1].toUpperCase()} · ${extRejM[2]}`,
      ts: now,
    };
  }

  // V3 Trinity per-stream
  const trinityAccM = line.match(
    /V3\s+Trinity:\s+(\S+)\s+share\s+accepted\s+job=(\d+)\s+nonce=(\d+)\s+height=(\d+)/i,
  );
  if (trinityAccM) {
    return {
      kind: 'accepted',
      coin: trinityAccM[1].toUpperCase(),
      height: Number(trinityAccM[4]),
      text: `${trinityAccM[1].toUpperCase()} share accepted · h${trinityAccM[4]}`,
      ts: now,
    };
  }
  const trinityRejM = line.match(
    /V3\s+Trinity:\s+(\S+)\s+share\s+rejected\s+job=(\d+)\s+nonce=(\d+)\s+height=(\d+)(?:\s+reason="([^"]+)")?/i,
  );
  if (trinityRejM) {
    return {
      kind: 'rejected',
      coin: trinityRejM[1].toUpperCase(),
      height: Number(trinityRejM[4]),
      reason: trinityRejM[5] || 'rejected',
      text: `${trinityRejM[1].toUpperCase()} share rejected · ${trinityRejM[5] || 'rejected'}`,
      ts: now,
    };
  }

  // Nález bloku (různé formáty minerů)
  if (/\b(block\s+found|found\s+(a\s+)?block|new\s+block|BLOCK\s+FOUND)\b/i.test(line)) {
    const coin = line.match(/\b(ZION|QTU|VRSC|ZANO|KAS|ALPH|RVN|ERGO|QTC|PRL)\b/i)?.[1]?.toUpperCase() ?? '';
    const height = line.match(/height[=:\s]+(\d+)/i)?.[1];
    return {
      kind: 'block',
      coin: coin || 'ZION',
      height: height ? Number(height) : undefined,
      text: line.length > 120 ? `${line.slice(0, 117)}…` : line,
      ts: now,
    };
  }

  return null;
}

/** Ring buffer posledních událostí (main proces je drží, renderer čte). */
export class ShareEventLog {
  private events: ShareEvent[] = [];

  constructor(private readonly limit = 100) {}

  push(line: string): ShareEvent | null {
    const event = parseShareLine(line);
    if (!event) return null;
    this.events.push(event);
    if (this.events.length > this.limit) this.events.splice(0, this.events.length - this.limit);
    return event;
  }

  tail(n = 50): ShareEvent[] {
    return this.events.slice(-n);
  }

  clear(): void {
    this.events = [];
  }
}
