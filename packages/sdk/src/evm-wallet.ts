/**
 * EVM Wallet — read-only + podpis zpráv (non-custodial scope, 👤 2026-11-22).
 *
 * Port z 3.2apps/zion-wallet-sdk/src/evm/evm-wallet.ts.
 * `sendTransaction`/`sendToken` (přesun peněz) záměrně nejsou portovány —
 * money-path vyžaduje samostatný sign-off a paritní běh.
 */

import {
  Wallet,
  JsonRpcProvider,
  HDNodeWallet,
  Mnemonic,
  Contract,
  formatUnits,
  getAddress,
} from 'ethers';

// Minimální ERC-20 ABI (jen čtení — balanceOf/decimals/symbol).
const ERC20_ABI = [
  'function balanceOf(address owner) view returns (uint256)',
  'function decimals() view returns (uint8)',
  'function symbol() view returns (string)',
] as const;

export class EvmWallet {
  private wallet: Wallet;

  private constructor(wallet: Wallet) {
    this.wallet = wallet;
  }

  /** Odvodí EVM wallet z BIP39 mnemonicu a derivation path. */
  static fromMnemonic(mnemonic: string, path: string, rpcUrl: string): EvmWallet {
    const provider = new JsonRpcProvider(rpcUrl);
    const hd = HDNodeWallet.fromMnemonic(Mnemonic.fromPhrase(mnemonic.trim()), path);
    const wallet = new Wallet(hd.privateKey, provider);
    return new EvmWallet(wallet);
  }

  /** Vytvoří EVM wallet z raw private key. */
  static fromPrivateKey(pk: string, rpcUrl: string): EvmWallet {
    const provider = new JsonRpcProvider(rpcUrl);
    const wallet = new Wallet(pk, provider);
    return new EvmWallet(wallet);
  }

  /** Checksummed EVM adresa. */
  get address(): string {
    return this.wallet.address;
  }

  /** ethers provider. */
  get provider(): JsonRpcProvider {
    return this.wallet.provider as JsonRpcProvider;
  }

  /** Nativní zůstatek (wei). */
  async getBalance(): Promise<bigint> {
    const balance = await this.provider.getBalance(this.wallet.address);
    return balance;
  }

  /** Nativní zůstatek formátovaný v ETH. */
  async getBalanceEth(): Promise<string> {
    return formatUnits(await this.getBalance(), 18);
  }

  /** ERC-20 zůstatek tokenu (nejmenší jednotky). */
  async getTokenBalance(tokenAddress: string): Promise<bigint> {
    const token = new Contract(getAddress(tokenAddress), ERC20_ABI, this.provider);
    const balance: bigint = (await token.balanceOf(this.wallet.address)) as bigint;
    return balance;
  }

  /** Podpíše libovolnou UTF-8 zprávu (EIP-191 personal_sign). */
  async signMessage(message: string): Promise<string> {
    return this.wallet.signMessage(message);
  }
}
