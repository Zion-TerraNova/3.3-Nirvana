/**
 * HTTP helpers shared by server routes (no DOM / fetch dependency — `HeadersLike`
 * works for both standard `Headers` and NextRequest headers).
 */

export interface HeadersLike {
  get(name: string): string | null;
}

/**
 * Client IP for per-IP rate limits and upstream proxy headers behind our nginx.
 *
 * - `X-Real-IP` is overwritten by nginx with `$remote_addr` — safest when present.
 * - `X-Forwarded-For` is built by nginx with `$proxy_add_x_forwarded_for`, which
 *   **appends** the direct peer to the client-supplied chain. Taking the first
 *   entry (`split(',')[0]`) therefore trusts an attacker-supplied header; take
 *   the **last** (rightmost) non-empty entry — the IP seen by our nginx.
 * - Direct clients talking straight to Next (no nginx) can forge both headers;
 *   production Next services must bind `127.0.0.1` (enforced by deploy drop-ins
 *   and systemd units).
 */
export function clientIpFromHeaders(headers: HeadersLike): string {
  const real = headers.get('x-real-ip')?.trim();
  if (real) return real.slice(0, 128);

  const forwarded = headers.get('x-forwarded-for');
  if (forwarded) {
    const parts = forwarded
      .split(',')
      .map((part) => part.trim())
      .filter(Boolean);
    const last = parts[parts.length - 1];
    if (last) return last.slice(0, 128);
  }
  return 'unknown';
}

/**
 * Bounded in-memory rate-limit bucket guard. Call after pruning expired entries:
 * existing keys keep being tracked, while brand-new keys fail closed once the map
 * is full (prevents unbounded memory growth from key rotation).
 */
export function rateMapHasCapacity(map: Map<string, unknown>, key: string, maxEntries: number): boolean {
  return map.has(key) || map.size < maxEntries;
}

/**
 * Bounded in-memory sliding-window rate limiter (stores timestamps per key).
 * Prunes expired timestamps and caps total distinct keys so spoofed keys cannot
 * grow memory unboundedly. Returns `true` when the request is allowed.
 */
export function slidingWindowAllow(
  map: Map<string, number[]>,
  key: string,
  windowMs: number,
  maxPerWindow: number,
  maxKeys = 512,
  now: number = Date.now(),
): boolean {
  const recent = (map.get(key) ?? []).filter((t) => now - t < windowMs);
  if (recent.length >= maxPerWindow) {
    if (recent.length) map.set(key, recent);
    else map.delete(key);
    return false;
  }
  if (!map.has(key) || map.get(key)?.length === 0) {
    // Prune keys with no live timestamps before capacity check.
    if (map.size >= maxKeys) {
      for (const [k, stamps] of map) {
        if (!stamps.some((t) => now - t < windowMs)) map.delete(k);
      }
    }
    if (!map.has(key) && map.size >= maxKeys) return false;
  }
  recent.push(now);
  map.set(key, recent);
  return true;
}
