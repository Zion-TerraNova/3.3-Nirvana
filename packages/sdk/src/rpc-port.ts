/**
 * Minimální RPC port pro `WalletManager`.
 *
 * Rozhodnutí: `packages/sdk` **nepřevádí** celý `ZionRPC` z 3.2 (cache,
 * failover, ~15 metod). Místo toho definuje úzké rozhraní, které plní
 * app-level klient (RPC helper v appce, `clients/desktop`) nebo budoucí
 * `@zion/sdk/rpc` — SDK tím zůstává bez síťové politiky a testy nepotřebují
 * HTTP.
 *
 * Pole jsou v camelCase (3.2 měl snake_case) — mapování dělá adaptér, ne
 * business logika peněženky.
 */

import type { AccountTransaction } from "./account-tx";
import type { RpcTransaction } from "./tx";

/** UTXO ve tvaru, který přijímá `buildAndSign`. */
export interface WalletUtxo {
  tx_hash: string;
  output_index: number;
  amount: string;
}

/** Hybridní zůstatek (account ledger + UTXO) — vše v flowers jako string. */
export interface WalletBalanceBreakdown {
  totalZion: number;
  accountZion: number;
  utxoZion: number;
  accountFlowers: string;
  utxoFlowers: string;
  utxoCount: number;
}

export interface WalletRpcPort {
  /** Celkový zůstatek v ZION (account + UTXO). */
  getBalance(address: string): Promise<number>;

  getBalanceBreakdown(address: string): Promise<WalletBalanceBreakdown>;

  /**
   * Načte UTXO po stránkách, dokud vybrané vstupy nepokryjí `amountFlowers`
   * (+ fee) nebo se sada nevyčerpá. Nikdy nestahuje celou sadu whale walletu.
   */
  fetchUtxosForAmount(address: string, amountFlowers: bigint, inputCap: number): Promise<WalletUtxo[]>;

  /** `submitUtxoTransaction` → tx id. */
  broadcastTransaction(tx: RpcTransaction): Promise<string>;

  /** `submitAccountTransaction` → tx id. */
  broadcastAccountTransaction(tx: AccountTransaction): Promise<string>;

  /** Historie pro UI; volitelná (wallet umí fungovat i bez ní). */
  getTransactionHistory?(address: string, limit?: number): Promise<unknown[]>;
}
