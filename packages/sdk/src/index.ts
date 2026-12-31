export { isQzionAddress } from "./qzion-address";

export {
  deriveZionAddress,
  generateMnemonic,
  generateWallet,
  isValidZionAddress,
  signBytes,
  verifyBytes,
  walletFromMnemonic,
  walletFromSecretKey,
  bytesToHex,
  hexToBytes,
  type ZionKeyOnly,
  type ZionWallet,
} from "./wallet";

export {
  generateQzionWallet,
  walletFromSecretAuto,
  type ZionSecretWallet,
  type ZionWalletScheme,
  type ZionWalletChainType,
} from "./wallet-secret";
export {
  deriveHybridPqcKeypairFromMasterSeed,
  deriveHybridPqcKeypairFromMnemonic,
  hybridPqcSign,
  hybridPqcSignRaw,
  hybridPqcVerify,
  hybridPqcVerifyRaw,
  hybridOutputScriptFromPublicKey,
  hybridOutputScriptFromAddress,
  encodeHybridWitness,
  hybridPqcSigningDigest,
  derivePqcAddress,
  derivePqcAddressForScheme,
  isValidPqcAddress,
  pqcAddressNetwork,
  PQC_ADDRESS_LEN,
  PQC_HYBRID_PK_LEN,
  PQC_HYBRID_SIG_LEN,
  PQC_HYBRID_PK_LEN_65,
  PQC_HYBRID_SIG_LEN_65,
  PQC_SIZES,
  PQC_SIZES_65,
  PQC_ADDRESS_PREFIX,
  PQC_HYBRID_SCHEME_ID,
  PQC_HYBRID_SCHEME_65,
  PQC_HYBRID_SCHEME_87,
  type HybridPqcKeypair,
  type PqcScheme,
  type PqcNetwork,
} from "./pqc";

export {
  buildAndSign,
  buildAndSignHybrid,
  buildAndSignHybridConsolidation,
  estimateTxSize,
  minimumFee,
  minimumFeeForSize,
  maxTxInputs,
  maxHybridTxInputs,
  signingHash,
  transactionId,
  transactionToRpcPayload,
  InsufficientFundsError,
  MIN_TX_FEE,
  MIN_FEE_FLOWERS,
  FLOWERS_PER_ZION,
  type BuildParams,
  type HybridBuildParams,
  type HybridConsolidationParams,
  type DraftOutput,
  type RpcInput,
  type RpcOutput,
  type RpcTransaction,
  type SignedTransaction,
  type SpendableUtxo,
} from "./tx";

export {
  buildAccountTransaction,
  generateAccountTxId,
  ACCOUNT_DEFAULT_FEE_FLOWERS,
  type AccountTransaction,
  type BuildAccountParams,
} from "./account-tx";

export {
  UtxoCollector,
  amountToFlowers,
  UTXO_PAGE_SIZE,
  UTXO_MAX_PAGES,
} from "./utxo-paging";

export {
  MemoryStorage,
  WebStorage,
  type StorageInterface,
  type WalletData,
} from "./storage";

export {
  KeychainSecretBox,
  PasswordSecretBox,
  type KeychainCrypto,
  type SecretBox,
} from "./secret-box";

export {
  CURRENT_PBKDF2_ITERATIONS,
  LEGACY_PBKDF2_ITERATIONS,
  decrypt,
  encrypt,
  isEncryptedPayload,
  upgradeEncryption,
  type EncryptOptions,
  type EncryptedPayload,
} from "./wallet-crypto";

export {
  HARDWARE_KEY_TYPES,
  isHardwareKeyType,
  toPublicView,
  type Wallet,
  type WalletPublicView,
} from "./wallet-record";

export {
  WalletManager,
  type CreateWalletOptions,
  type ImportMnemonicOptions,
  type ImportPrivateKeyOptions,
  type SendOptions,
  type WalletManagerOptions,
} from "./wallet-manager";

export type {
  WalletBalanceBreakdown,
  WalletRpcPort,
  WalletUtxo,
} from "./rpc-port";

// ─── Fáze C: EVM / SIWE / hardware / multichain typy (non-custodial) ───

export { EvmWallet } from "./evm-wallet";

export { SiweHelper, type SiweMessageFields } from "./siwe";

export {
  DEFAULT_TREZOR_PATH,
  TrezorWallet,
  type TrezorAddressResult,
  type TrezorManifest,
} from "./trezor-wallet";

export {
  DEFAULT_LEDGER_PATH,
  LedgerWallet,
  type LedgerAddressResult,
} from "./ledger-wallet";

export {
  GenericHIDWallet,
  HIDWalletRegistry,
  type GenericAddressResult,
  type GenericHIDWalletOptions,
  type HIDDeviceInfo,
} from "./generic-hid-wallet";

export type {
  Amount,
  Asset,
  AssetId,
  Balance,
  BridgeParams,
  BridgeResult,
  ChainFamily,
  ChainId,
  DepositAddress,
  PoolInfo,
  Quote,
  SwapParams,
  SwapResult,
  WalletSnapshot,
  WithdrawParams,
  WithdrawResult,
} from "./multichain-types";
