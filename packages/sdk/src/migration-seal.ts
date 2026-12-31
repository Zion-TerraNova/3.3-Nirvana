// D-093/Q1-02 — sealed seed envelope shared by the offline factory and ZIS.
//
// No key and no mnemonic is ever stored here. The AES-256-GCM key is supplied
// by the caller (offline env / ZIS secret); the AAD binds the envelope to one
// order and one exact old→new address pair, so envelopes cannot be swapped.

import { createCipheriv, createDecipheriv, randomBytes } from 'node:crypto';
import { ed25519 } from '@noble/curves/ed25519.js';

export interface SealedSeedEnvelope {
  version: 1;
  alg: 'aes-256-gcm';
  keyId: string;
  iv: string;
  ciphertext: string;
  tag: string;
  aad: string;
  createdAt: string;
}

export class SeedEnvelopeError extends Error {
  constructor(public readonly code: 'BAD_ENVELOPE' | 'DECRYPT_FAILED', message: string) {
    super(message);
    this.name = 'SeedEnvelopeError';
  }
}

/** Hex env key → 32 bytes. Never accept a short/guessable key. */
export function parseSealKey(keyHex: string | undefined, keyId: string): Uint8Array {
  if (!keyHex || !/^[0-9a-fA-F]{64}$/.test(keyHex)) {
    throw new SeedEnvelopeError('BAD_ENVELOPE', `${keyId}: seal key must be 32 bytes hex`);
  }
  return Buffer.from(keyHex, 'hex');
}

export function seedEnvelopeAad(meta: {
  orderId: string;
  oldAddress: string;
  newAddress: string;
}): string {
  return `${meta.orderId}|${meta.oldAddress}|${meta.newAddress}`;
}

/** Seal a mnemonic. Plaintext exists only in the returned caller's memory. */
export function sealSeed(
  mnemonic: string,
  key: Uint8Array,
  keyId: string,
  meta: { orderId: string; oldAddress: string; newAddress: string },
  now = new Date(),
): SealedSeedEnvelope {
  try {
    const iv = randomBytes(12);
    const aad = seedEnvelopeAad(meta);
    const cipher = createCipheriv('aes-256-gcm', key, iv);
    cipher.setAAD(Buffer.from(aad, 'utf8'));
    const ciphertext = Buffer.concat([cipher.update(mnemonic, 'utf8'), cipher.final()]);
    return {
      version: 1,
      alg: 'aes-256-gcm',
      keyId,
      iv: iv.toString('hex'),
      ciphertext: ciphertext.toString('hex'),
      tag: cipher.getAuthTag().toString('hex'),
      aad,
      createdAt: now.toISOString(),
    };
  } catch (err) {
    throw new SeedEnvelopeError('BAD_ENVELOPE', `sealing failed: ${(err as Error).message}`);
  }
}

/** Open for the recovery drill / one-time delivery. Fails closed on tamper. */
export function openSeed(
  envelope: SealedSeedEnvelope,
  key: Uint8Array,
  meta: { orderId: string; oldAddress: string; newAddress: string },
): string {
  try {
    if (envelope.version !== 1 || envelope.alg !== 'aes-256-gcm') {
      throw new SeedEnvelopeError('BAD_ENVELOPE', 'unsupported envelope');
    }
    if (envelope.aad !== seedEnvelopeAad(meta)) {
      throw new SeedEnvelopeError('BAD_ENVELOPE', 'envelope bound to a different target');
    }
    const decipher = createDecipheriv('aes-256-gcm', key, Buffer.from(envelope.iv, 'hex'));
    decipher.setAAD(Buffer.from(envelope.aad, 'utf8'));
    decipher.setAuthTag(Buffer.from(envelope.tag, 'hex'));
    return Buffer.concat([
      decipher.update(Buffer.from(envelope.ciphertext, 'hex')),
      decipher.final(),
    ]).toString('utf8');
  } catch (err) {
    if (err instanceof SeedEnvelopeError) throw err;
    throw new SeedEnvelopeError('DECRYPT_FAILED', `cannot open envelope: ${(err as Error).message}`);
  }
}

// ── Two-person approval (Q1-02) ────────────────────────────────────────────

export interface ApprovalSigner {
  id: string;
  publicKeyHex: string; // 32-byte Ed25519 public key
  signatureHex: string; // signature over the raw 32-byte manifest digest
}

export interface ApprovalRecord {
  schema: 'qzion-migrate-approval/v1';
  digest: string;
  signers: ApprovalSigner[];
  createdAt: string;
}

export class ApprovalError extends Error {
  constructor(public readonly code: 'BAD_APPROVAL', message: string) {
    super(message);
    this.name = 'ApprovalError';
  }
}

/** An operator allowed to approve a migration: stable id + Ed25519 pubkey. */
export interface MigrationApprover {
  id: string;
  publicKeyHex: string;
}

/**
 * Parse `ZION_MIGRATION_APPROVERS` = `id:pubkeyhex,id2:pubkeyhex2`.
 * At least two distinct operators are required — an empty/malformed list
 * fails closed, so no import can pass without a configured allowlist.
 */
export function parseApproverAllowlist(raw: string | undefined): MigrationApprover[] {
  const entries = (raw ?? '')
    .split(',')
    .map((entry) => entry.trim())
    .filter(Boolean);
  if (entries.length < 2) {
    throw new ApprovalError('BAD_APPROVAL', 'at least two approvers must be configured');
  }

  const approvers: MigrationApprover[] = [];
  const ids = new Set<string>();
  const keys = new Set<string>();
  for (const entry of entries) {
    const separator = entry.indexOf(':');
    if (separator <= 0) {
      throw new ApprovalError('BAD_APPROVAL', `malformed approver entry: ${entry.slice(0, 32)}`);
    }
    const id = entry.slice(0, separator).trim();
    const publicKeyHex = entry.slice(separator + 1).trim().toLowerCase();
    if (!id || !/^[0-9a-f]{64}$/.test(publicKeyHex)) {
      throw new ApprovalError('BAD_APPROVAL', `malformed approver key for ${id.slice(0, 32)}`);
    }
    if (ids.has(id) || keys.has(publicKeyHex)) {
      throw new ApprovalError('BAD_APPROVAL', 'duplicate approver id or key');
    }
    ids.add(id);
    keys.add(publicKeyHex);
    approvers.push({ id, publicKeyHex });
  }
  return approvers;
}

/**
 * Exactly two DISTINCT, allowlisted operators must sign the exact manifest
 * digest. `allowed` is mandatory: a valid signature from an unconfigured key
 * must never authorize a money/key operation (D-093, Q1-02).
 */
export function verifyApproval(record: ApprovalRecord, digest: string, allowed: MigrationApprover[]): void {
  if (record.schema !== 'qzion-migrate-approval/v1' || record.digest !== digest) {
    throw new ApprovalError('BAD_APPROVAL', 'approval does not match this manifest');
  }
  const ids = new Set(record.signers.map((s) => s.id));
  const keys = new Set(record.signers.map((s) => s.publicKeyHex.toLowerCase()));
  if (record.signers.length !== 2 || ids.size !== 2 || keys.size !== 2) {
    throw new ApprovalError('BAD_APPROVAL', 'two distinct signers are required');
  }
  const message = Buffer.from(digest, 'hex');
  for (const signer of record.signers) {
    const isAllowed = allowed.some(
      (approver) => approver.id === signer.id && approver.publicKeyHex === signer.publicKeyHex.toLowerCase(),
    );
    if (!isAllowed) {
      throw new ApprovalError('BAD_APPROVAL', `signer ${signer.id} is not an authorized approver`);
    }
    try {
      const pk = Buffer.from(signer.publicKeyHex, 'hex');
      const sig = Buffer.from(signer.signatureHex, 'hex');
      if (pk.length !== 32 || sig.length !== 64 || !ed25519.verify(sig, message, pk)) {
        throw new Error('bad signature');
      }
    } catch (err) {
      throw new ApprovalError('BAD_APPROVAL', `invalid signature from ${signer.id}: ${(err as Error).message}`);
    }
  }
}
