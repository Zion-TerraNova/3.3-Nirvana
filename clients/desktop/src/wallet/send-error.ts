/**
 * Srozumitelná chyba odeslání pro roztříštěnou peněženku.
 *
 * Těžař dostává výplaty jako mnoho malých UTXO a jedna QZION transakce jich
 * unese jen pár (velký ML-DSA-65 podpis × limit 100 KB). SDK pak hlásí
 * `insufficient_funds`, i když je zůstatek dost velký — tady se ty dva případy
 * rozliší a uživatel dostane návod.
 */

import { InsufficientFundsError } from '@zion/sdk';

const zion = (flowers: bigint): string =>
  (Number(flowers) / 1_000_000).toLocaleString('cs-CZ', { maximumFractionDigits: 6 });

export function describeSendError(
  error: unknown,
  utxos: ReadonlyArray<{ amount: string }>,
  maxInputs: number,
): string {
  if (!(error instanceof InsufficientFundsError)) return `send failed: ${String(error)}`;
  const amounts = utxos.map((u) => BigInt(u.amount)).sort((a, b) => (a === b ? 0 : a > b ? -1 : 1));
  const total = amounts.reduce((sum, a) => sum + a, 0n);
  if (total < error.needed) {
    return `nedostatek prostředků: potřeba ${zion(error.needed)} ZION včetně poplatku, k dispozici ${zion(total)} ZION`;
  }
  const reachable = amounts.slice(0, maxInputs).reduce((sum, a) => sum + a, 0n);
  return (
    `zůstatek stačí, ale je rozdělený do ${amounts.length} malých plateb a jedna transakce jich pojme ${maxInputs}. ` +
    `Klikni na „Konsolidovat“ (i opakovaně) a zkus to znovu, nebo pošli méně než ${zion(reachable)} ZION`
  );
}
