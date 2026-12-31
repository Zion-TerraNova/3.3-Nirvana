/**
 * `safeStorage` adaptér pro `WalletVault` — jediné místo v klientu, které ví
 * o Electronu. `WalletVault` i `@zion/sdk` dostávají jen funkce, takže jdou
 * testovat v Node bez Electronu.
 *
 * Tvrdá pravidla (stejná jako u licence):
 *   - bez dostupného šifrování se **odmítne zapečetit** tajemství,
 *   - Linux backend `basic_text` = jen base64 → odmítnout,
 *   - do rendereru se nikdy neposílá nic z tohoto modulu.
 */

import { safeStorage } from 'electron';
import type { KeychainCrypto } from '@zion/sdk';

export function electronKeychain(): KeychainCrypto {
  return {
    encrypt(plaintext: string): Uint8Array {
      if (!safeStorage.isEncryptionAvailable()) throw new Error('safe_storage_unavailable');
      if (typeof safeStorage.getSelectedStorageBackend === 'function') {
        if (safeStorage.getSelectedStorageBackend() === 'basic_text') {
          throw new Error('safe_storage_backend_basic_text');
        }
      }
      return safeStorage.encryptString(plaintext);
    },
    decrypt(payload: Uint8Array): string {
      return safeStorage.decryptString(Buffer.from(payload));
    },
  };
}
