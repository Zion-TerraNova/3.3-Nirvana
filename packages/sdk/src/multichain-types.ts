/**
 * Multichain shared types (fáze C, non-custodial scope).
 * Používá se pro EVM adresy a budoucí L2 wallet/DEX/bridge typy.
 * Bez exekuční logiky — swap/bridge/deposit/withdraw klienti nejsou
 * v scope (👤 rozhodnutí 2026-11-22: non-custodial subset).
 */

/** Podporovaná rodina blockchainů. */
export type ChainFamily = 'evm' | 'bitcoin' | 'zion-l1' | 'solana' | 'cosmos' | 'polkadot' | 'cardano';

/** Identifikuje chain v rámci rodiny (např. ethereum, base, bitcoin-mainnet). */
export interface ChainId {
  name: string;
  family: ChainFamily;
}

/** On-chain identifikátor assetu (nativní coin nebo token contract). */
export interface AssetId {
  chain: string;
  ticker: string;
  /** Contract / token adresa pro non-nativní assety. */
  contract?: string;
}

/** Obchodovatelný asset s metadaty. */
export interface Asset {
  id: AssetId;
  decimals: number;
  name: string;
}

/** u128 částka jako decimal string (žádná precision loss). */
export interface Amount {
  raw: string;
}

/** Položka zůstatku pro jeden asset. */
export interface Balance {
  assetKey: string;
  amount: string;
  decimals: number;
  ticker: string;
  chain: string;
}

/** Odvozená deposit adresa pro daný chain. */
export interface DepositAddress {
  chain: string;
  address: string;
  publicKey?: string;
  derivationPath: string;
  purpose: string;
}

/** DEX quote pro swap. */
export interface Quote {
  from: Asset;
  to: Asset;
  amountIn: string;
  expectedOut: string;
  route: string[];
  feeBps: number;
  slippageBps: number;
}

/** Parametry pro swap. */
export interface SwapParams {
  from: Asset;
  to: Asset;
  amount: string;
  minAmountOut?: string;
  recipient?: string;
}

/** Výsledek swap exekuce. */
export interface SwapResult {
  orderId: string;
  status: string;
  amountOut: string;
  txHash?: string;
  route: string[];
}

/** Parametry pro výběr na externí adresu. */
export interface WithdrawParams {
  asset: string;
  amount: string;
  recipient: string;
}

/** Výsledek withdrawal requestu. */
export interface WithdrawResult {
  withdrawalId: string;
  status: string;
}

/** Parametry pro cross-chain bridge transfer. */
export interface BridgeParams {
  from: string;
  to: string;
  amount: string;
  recipient: string;
}

/** Výsledek bridge transferu. */
export interface BridgeResult {
  transferId: string;
  status: string;
}

/** Plný snapshot multichain wallet stavu. */
export interface WalletSnapshot {
  userId: string;
  addresses: DepositAddress[];
  balances: Balance[];
  orders: unknown[];
  deposits: unknown[];
  withdrawals: unknown[];
}

/** Informace o liquidity poolu pro AMM pár. */
export interface PoolInfo {
  pairAddress: string;
  token0: string;
  token1: string;
  reserve0: string;
  reserve1: string;
  feeBps: number;
}
