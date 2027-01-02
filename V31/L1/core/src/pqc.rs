//! QZION hybrid PQC addresses and witness envelope (Q3-07, `qzion` branch).
//!
//! **Active consensus module (QZION mainnet, D-089/D-090/D-096).** Defines the
//! v2 `zpq1…` address and the hybrid Ed25519 + ML-DSA witness envelope used by
//! `utxo.rs`, `mempool.rs` and block validation. Mainnet is ML-DSA-65 only at
//! activation height 167000 (`pqc_activation_height`); scheme 87 is
//! fail-closed on mainnet. Testnet/regtest activation is height-gated per
//! network configuration.
//!
//! Wire format (see `QZION/spec/WITNESS-FORMAT.md`):
//!
//! ```text
//! address: zpq1 + NET + SCH + BODY(52) + CHECKSUM(7) = 66
//! witness: version(1) | scheme(1) | pk_len(2 LE) | ed_sig(64) |
//!          ml_sig_len(2 LE) | ml_sig | public_key
//! ```
//!
//! The output side carries only `BLAKE3("ZION_PQC_ADDRESS_V2\0" || net_id ||
//! scheme_id || u64le(len(pk)) || pk)`; the public key and signatures are
//! revealed in the witness at spend time.

use bip39::Mnemonic;
use ed25519_dalek::{Signature as EdSignature, Signer, SigningKey, Verifier, VerifyingKey};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

/// v2 address domain, shared with `QZION/testnet`, SDK and PoC.
pub const ADDRESS_V2_DOMAIN: &[u8] = b"ZION_PQC_ADDRESS_V2\0";
pub const ADDRESS_PREFIX: &str = "zpq1";
pub const ADDRESS_LEN: usize = 66;
/// FIPS 204 context used by the hybrid ML-DSA signature.
pub const PQC_CONTEXT: &[u8] = b"ZION_L1_PQC_V1";
/// Current witness envelope version.
pub const WITNESS_VERSION: u8 = 1;
/// Domain for deriving Ed25519/ML-DSA sub-seeds from one master seed.
pub const KEY_DERIVATION_DOMAIN: &[u8] = b"ZION_PQC_KEY_DERIVATION_V1\0";
/// Per-input witness cap (consensus limit, enforced by validation).
pub const MAX_WITNESS_BYTES: usize = 8_192;
/// Mainnet hybrid scheme selected by 👤 in D-089; 87 is fail-closed (D-090).
pub const MAINNET_SCHEME: Scheme = Scheme::MlDsa65;

const ZION_BASE32_ALPHABET: &[u8; 32] = b"023456789acdefghjklmnpqrstuvwxyz";
const ED25519_PK_LEN: usize = 32;
const ED25519_SIG_LEN: usize = 64;

/// Network is part of the v2 address and the commitment preimage (D-074).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    Mainnet,
    Testnet,
    Regtest,
}

impl Network {
    pub const fn id(self) -> u8 {
        match self {
            Self::Mainnet => 1,
            Self::Testnet => 2,
            Self::Regtest => 3,
        }
    }

    pub const fn code(self) -> char {
        match self {
            Self::Mainnet => 'm',
            Self::Testnet => 't',
            Self::Regtest => 'r',
        }
    }

    pub fn from_code(code: char) -> Option<Self> {
        match code {
            'm' => Some(Self::Mainnet),
            't' => Some(Self::Testnet),
            'r' => Some(Self::Regtest),
            _ => None,
        }
    }
}

/// Hybrid scheme selector (`SCH` in the address, `scheme_id` in the hash).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    MlDsa65,
    MlDsa87,
}

impl Scheme {
    pub const fn scheme_id(self) -> u8 {
        match self {
            Self::MlDsa65 => 2,
            Self::MlDsa87 => 1,
        }
    }

    pub const fn code(self) -> &'static str {
        match self {
            Self::MlDsa65 => "65",
            Self::MlDsa87 => "87",
        }
    }

    pub const fn pk_len(self) -> usize {
        match self {
            Self::MlDsa65 => ED25519_PK_LEN + 1_952,
            Self::MlDsa87 => ED25519_PK_LEN + 2_592,
        }
    }

    pub const fn ml_sig_len(self) -> usize {
        match self {
            Self::MlDsa65 => 3_309,
            Self::MlDsa87 => 4_627,
        }
    }

    pub const fn sig_len(self) -> usize {
        ED25519_SIG_LEN + self.ml_sig_len()
    }

    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "65" => Some(Self::MlDsa65),
            "87" => Some(Self::MlDsa87),
            _ => None,
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PqcError {
    #[error("invalid address length")]
    BadLength,
    #[error("invalid address prefix")]
    BadPrefix,
    #[error("unknown network code")]
    BadNetwork,
    #[error("unknown scheme code")]
    BadScheme,
    #[error("hybrid scheme disabled on this network: {0}")]
    SchemeDisabled(u8),
    #[error("invalid address alphabet")]
    BadAlphabet,
    #[error("address checksum mismatch")]
    BadChecksum,
    #[error("unsupported witness version: {0}")]
    UnsupportedWitnessVersion(u8),
    #[error("public key length does not match scheme")]
    PublicKeyLength,
    #[error("signature length does not match scheme")]
    SignatureLength,
    #[error("trailing witness bytes")]
    TrailingBytes,
    #[error("invalid hybrid signature")]
    BadSignature,
    #[error("invalid hybrid output script")]
    BadScript,
    #[error("witness commitment does not match output script")]
    BadCommitment,
    #[error("address does not match witness")]
    AddressMismatch,
}

/// 32-byte v2 commitment to a hybrid public key.
pub fn commitment(network: Network, scheme: Scheme, public_key: &[u8]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(ADDRESS_V2_DOMAIN);
    hasher.update(&[network.id()]);
    hasher.update(&[scheme.scheme_id()]);
    hasher.update(&(public_key.len() as u64).to_le_bytes());
    hasher.update(public_key);
    *hasher.finalize().as_bytes()
}

/// Derive a v2 `zpq1…` address for network + scheme + hybrid public key.
pub fn derive_address(network: Network, scheme: Scheme, public_key: &[u8]) -> String {
    assert_eq!(
        public_key.len(),
        scheme.pk_len(),
        "public key length must match scheme"
    );
    let body = base32_encode(&commitment(network, scheme, public_key));
    let checksum = address_checksum(network, scheme.code(), &body);
    format!(
        "{ADDRESS_PREFIX}{}{}{body}{checksum}",
        network.code(),
        scheme.code()
    )
}

/// Validate a v2 address for a specific network.
pub fn is_valid_address(address: &str, network: Network) -> bool {
    if !address.is_ascii() || address.len() != ADDRESS_LEN || !address.starts_with(ADDRESS_PREFIX) {
        return false;
    }
    let net = address.as_bytes()[4] as char;
    if Network::from_code(net) != Some(network) {
        return false;
    }
    let code = &address[5..7];
    if Scheme::from_code(code).is_none() {
        return false;
    }
    let rest = &address[7..];
    let (body, checksum) = rest.split_at(52);
    body.bytes().all(|b| ZION_BASE32_ALPHABET.contains(&b))
        && checksum.bytes().all(|b| ZION_BASE32_ALPHABET.contains(&b))
        && checksum == address_checksum(network, code, body)
}

/// Parse the network from a structurally valid v2 address.
pub fn address_network(address: &str) -> Option<Network> {
    if address.len() != ADDRESS_LEN || !address.starts_with(ADDRESS_PREFIX) {
        return None;
    }
    let network = Network::from_code(address.as_bytes()[4] as char)?;
    if is_valid_address(address, network) {
        Some(network)
    } else {
        None
    }
}

/// Hybrid output script tag: `0x02 || commitment(32)`.
pub const HYBRID_OUTPUT_SCRIPT_TAG: u8 = 0x02;
pub const HYBRID_OUTPUT_SCRIPT_LEN: usize = 1 + 32;

/// Build the on-chain hybrid output script (33 B; fits the 512 B limit).
pub fn hybrid_output_script(network: Network, scheme: Scheme, public_key: &[u8]) -> Vec<u8> {
    let mut script = Vec::with_capacity(HYBRID_OUTPUT_SCRIPT_LEN);
    script.push(HYBRID_OUTPUT_SCRIPT_TAG);
    script.extend_from_slice(&commitment(network, scheme, public_key));
    script
}

/// Build the 33-byte hybrid output script from a commitment.
pub fn hybrid_script_from_commitment(commitment: &[u8; 32]) -> Vec<u8> {
    let mut script = Vec::with_capacity(HYBRID_OUTPUT_SCRIPT_LEN);
    script.push(HYBRID_OUTPUT_SCRIPT_TAG);
    script.extend_from_slice(commitment);
    script
}

/// Extract the 32-byte commitment from a hybrid output script.
pub fn script_commitment(script: &[u8]) -> Option<[u8; 32]> {
    if script.len() != HYBRID_OUTPUT_SCRIPT_LEN || script[0] != HYBRID_OUTPUT_SCRIPT_TAG {
        return None;
    }
    script[1..].try_into().ok()
}

/// Verify a hybrid spend against an output (address + script) and the
/// transaction signing hash. This is the exact check `utxo.rs` will call
/// once activation is wired.
pub fn verify_spend(
    output_address: &str,
    output_script: &[u8],
    witness_bytes: &[u8],
    signing_hash: &[u8],
    network: Network,
) -> Result<(), PqcError> {
    let expected = script_commitment(output_script).ok_or(PqcError::BadScript)?;
    let witness = HybridWitness::decode(witness_bytes)?;
    if network == Network::Mainnet && witness.scheme != MAINNET_SCHEME {
        return Err(PqcError::SchemeDisabled(witness.scheme.scheme_id()));
    }
    if commitment(network, witness.scheme, &witness.public_key) != expected {
        return Err(PqcError::BadCommitment);
    }
    if witness.address(network) != output_address {
        return Err(PqcError::AddressMismatch);
    }
    if !witness.verify(signing_hash) {
        return Err(PqcError::BadSignature);
    }
    Ok(())
}

/// Decode the 32-byte commitment from a valid v2 address (network, scheme).
pub fn commitment_from_address(address: &str) -> Option<(Network, Scheme, [u8; 32])> {
    let network = address_network(address)?;
    let scheme = Scheme::from_code(&address[5..7])?;
    let commitment = base32_decode_32(&address[7..59])?;
    Some((network, scheme, commitment))
}

fn base32_decode_32(body: &str) -> Option<[u8; 32]> {
    if body.len() != 52 {
        return None;
    }
    let mut out = Vec::with_capacity(32);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for byte in body.bytes() {
        let idx = ZION_BASE32_ALPHABET.iter().position(|b| *b == byte)? as u32;
        buffer = (buffer << 5) | idx;
        bits += 5;
        if bits >= 8 {
            out.push(((buffer >> (bits - 8)) & 0xff) as u8);
            bits -= 8;
        }
    }
    // 52 base32 chars = 260 bits; 32 bytes consume 256, the last 4 must be 0.
    if bits >= 8 || (buffer & ((1u32 << bits) - 1)) != 0 {
        return None;
    }
    out.try_into().ok()
}

/// Deterministic hybrid keypair derived from one 32-byte master seed.
/// Matches `QZION/testnet`, SDK and PoC (same domains/labels), so the
/// testnet vectors are reproducible in L1.
#[allow(clippy::large_enum_variant)] // Box by změnil tvar typu pro volající bez přínosu
pub enum HybridKeypair {
    MlDsa65 {
        ed: SigningKey,
        ml: qp_rusty_crystals_dilithium::ml_dsa_65::Keypair,
    },
    MlDsa87 {
        ed: SigningKey,
        ml: qp_rusty_crystals_dilithium::ml_dsa_87::Keypair,
    },
}

impl HybridKeypair {
    pub fn from_seed(scheme: Scheme, master: [u8; 32]) -> Self {
        let mut ed_seed = derive_subseed(&master, b"ed25519");
        let ed = SigningKey::from_bytes(&ed_seed);
        ed_seed.fill(0);
        match scheme {
            Scheme::MlDsa65 => {
                let mut seed = derive_subseed(&master, b"ml-dsa-65");
                let mut entropy = qp_rusty_crystals_dilithium::SensitiveBytes32::new(&mut seed);
                let ml = qp_rusty_crystals_dilithium::ml_dsa_65::Keypair::generate(&mut entropy);
                Self::MlDsa65 { ed, ml }
            }
            Scheme::MlDsa87 => {
                let mut seed = derive_subseed(&master, b"ml-dsa-87");
                let mut entropy = qp_rusty_crystals_dilithium::SensitiveBytes32::new(&mut seed);
                let ml = qp_rusty_crystals_dilithium::ml_dsa_87::Keypair::generate(&mut entropy);
                Self::MlDsa87 { ed, ml }
            }
        }
    }

    /// BIP39 mnemonic → hybrid keypair (same first-32-byte seed rule as SDK).
    pub fn from_mnemonic(mnemonic: &str, scheme: Scheme) -> Result<Self, String> {
        let normalized = mnemonic.split_whitespace().collect::<Vec<_>>().join(" ");
        let parsed = Mnemonic::parse(normalized).map_err(|e| e.to_string())?;
        let mut seed = parsed.to_seed("");
        let mut master = [0u8; 32];
        master.copy_from_slice(&seed[..32]);
        seed.zeroize();
        let keypair = Self::from_seed(scheme, master);
        master.zeroize();
        Ok(keypair)
    }

    pub fn scheme(&self) -> Scheme {
        match self {
            Self::MlDsa65 { .. } => Scheme::MlDsa65,
            Self::MlDsa87 { .. } => Scheme::MlDsa87,
        }
    }

    pub fn public_key(&self) -> Vec<u8> {
        match self {
            Self::MlDsa65 { ed, ml } => {
                let mut out = ed.verifying_key().as_bytes().to_vec();
                out.extend_from_slice(&ml.public().to_bytes());
                out
            }
            Self::MlDsa87 { ed, ml } => {
                let mut out = ed.verifying_key().as_bytes().to_vec();
                out.extend_from_slice(&ml.public().to_bytes());
                out
            }
        }
    }

    pub fn address(&self, network: Network) -> String {
        derive_address(network, self.scheme(), &self.public_key())
    }

    /// Sign a 32-byte tx signing hash with both halves.
    pub fn sign_signing_hash(&self, signing_hash: &[u8]) -> HybridWitness {
        let mut signature = match self {
            Self::MlDsa65 { ed, .. } | Self::MlDsa87 { ed, .. } => {
                ed.sign(signing_hash).to_bytes().to_vec()
            }
        };
        match self {
            Self::MlDsa65 { ml, .. } => signature.extend_from_slice(
                &ml.sign(signing_hash, Some(PQC_CONTEXT), None)
                    .expect("ML-DSA-65 sign"),
            ),
            Self::MlDsa87 { ml, .. } => signature.extend_from_slice(
                &ml.sign(signing_hash, Some(PQC_CONTEXT), None)
                    .expect("ML-DSA-87 sign"),
            ),
        }
        HybridWitness::new(self.scheme(), self.public_key(), signature)
            .expect("hybrid witness lengths are valid")
    }
}

fn derive_subseed(master: &[u8; 32], label: &[u8]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(KEY_DERIVATION_DOMAIN);
    hasher.update(&(label.len() as u64).to_le_bytes());
    hasher.update(label);
    hasher.update(master);
    *hasher.finalize().as_bytes()
}

/// Hybrid witness: `ed25519_sig(64) || ml_dsa_sig`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HybridWitness {
    pub scheme: Scheme,
    pub public_key: Vec<u8>,
    pub signature: Vec<u8>,
}

impl HybridWitness {
    pub fn new(scheme: Scheme, public_key: Vec<u8>, signature: Vec<u8>) -> Result<Self, PqcError> {
        if public_key.len() != scheme.pk_len() {
            return Err(PqcError::PublicKeyLength);
        }
        if signature.len() != scheme.sig_len() {
            return Err(PqcError::SignatureLength);
        }
        Ok(Self {
            scheme,
            public_key,
            signature,
        })
    }

    /// Encode the versioned witness envelope.
    pub fn encode(&self) -> Vec<u8> {
        let (ed_sig, ml_sig) = self.signature.split_at(ED25519_SIG_LEN);
        let mut out = Vec::with_capacity(
            1 + 1 + 2 + ED25519_SIG_LEN + 2 + ml_sig.len() + self.public_key.len(),
        );
        out.push(WITNESS_VERSION);
        out.push(self.scheme.scheme_id());
        out.extend_from_slice(&(self.public_key.len() as u16).to_le_bytes());
        out.extend_from_slice(ed_sig);
        out.extend_from_slice(&(ml_sig.len() as u16).to_le_bytes());
        out.extend_from_slice(ml_sig);
        out.extend_from_slice(&self.public_key);
        out
    }

    /// Decode and validate lengths; trailing bytes are rejected.
    pub fn decode(bytes: &[u8]) -> Result<Self, PqcError> {
        if bytes.len() > MAX_WITNESS_BYTES {
            return Err(PqcError::BadLength);
        }
        let mut pos = 0usize;
        let version = *bytes.get(pos).ok_or(PqcError::BadLength)?;
        pos += 1;
        if version != WITNESS_VERSION {
            return Err(PqcError::UnsupportedWitnessVersion(version));
        }
        let scheme_id = *bytes.get(pos).ok_or(PqcError::BadLength)?;
        pos += 1;
        let scheme = match scheme_id {
            1 => Scheme::MlDsa87,
            2 => Scheme::MlDsa65,
            _ => return Err(PqcError::BadScheme),
        };
        let pk_len = read_u16(bytes, &mut pos)? as usize;
        if pk_len != scheme.pk_len() {
            return Err(PqcError::PublicKeyLength);
        }
        let ed_sig = bytes
            .get(pos..pos + ED25519_SIG_LEN)
            .ok_or(PqcError::BadLength)?;
        pos += ED25519_SIG_LEN;
        let ml_sig_len = read_u16(bytes, &mut pos)? as usize;
        if ml_sig_len != scheme.ml_sig_len() {
            return Err(PqcError::SignatureLength);
        }
        let ml_sig = bytes
            .get(pos..pos + ml_sig_len)
            .ok_or(PqcError::BadLength)?;
        pos += ml_sig_len;
        let public_key = bytes.get(pos..pos + pk_len).ok_or(PqcError::BadLength)?;
        pos += pk_len;
        if pos != bytes.len() {
            return Err(PqcError::TrailingBytes);
        }
        let mut signature = Vec::with_capacity(scheme.sig_len());
        signature.extend_from_slice(ed_sig);
        signature.extend_from_slice(ml_sig);
        Self::new(scheme, public_key.to_vec(), signature)
    }

    /// Verify Ed25519 **and** ML-DSA over the same message (logical AND).
    pub fn verify(&self, message: &[u8]) -> bool {
        if self.public_key.len() != self.scheme.pk_len()
            || self.signature.len() != self.scheme.sig_len()
        {
            return false;
        }
        let (ed_pk, ml_pk) = self.public_key.split_at(ED25519_PK_LEN);
        let (ed_sig, ml_sig) = self.signature.split_at(ED25519_SIG_LEN);
        let ed_pk: [u8; 32] = match ed_pk.try_into() {
            Ok(value) => value,
            Err(_) => return false,
        };
        let ed_pk = match VerifyingKey::from_bytes(&ed_pk) {
            Ok(value) => value,
            Err(_) => return false,
        };
        let ed_sig = EdSignature::from_bytes(match ed_sig.try_into() {
            Ok(value) => value,
            Err(_) => return false,
        });
        if ed_pk.verify(message, &ed_sig).is_err() {
            return false;
        }
        match self.scheme {
            Scheme::MlDsa65 => {
                let pk = match qp_rusty_crystals_dilithium::ml_dsa_65::PublicKey::from_bytes(ml_pk)
                {
                    Ok(value) => value,
                    Err(_) => return false,
                };
                pk.verify(message, ml_sig, Some(PQC_CONTEXT))
            }
            Scheme::MlDsa87 => {
                let pk = match qp_rusty_crystals_dilithium::ml_dsa_87::PublicKey::from_bytes(ml_pk)
                {
                    Ok(value) => value,
                    Err(_) => return false,
                };
                pk.verify(message, ml_sig, Some(PQC_CONTEXT))
            }
        }
    }

    /// Address this witness owns on the given network.
    pub fn address(&self, network: Network) -> String {
        derive_address(network, self.scheme, &self.public_key)
    }
}

fn read_u16(bytes: &[u8], pos: &mut usize) -> Result<u16, PqcError> {
    let raw = bytes.get(*pos..*pos + 2).ok_or(PqcError::BadLength)?;
    *pos += 2;
    Ok(u16::from_le_bytes([raw[0], raw[1]]))
}

fn base32_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() * 8).div_ceil(5));
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for byte in data {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            let idx = ((buffer >> (bits - 5)) & 0x1f) as usize;
            out.push(ZION_BASE32_ALPHABET[idx] as char);
            bits -= 5;
        }
    }
    if bits > 0 {
        let idx = ((buffer << (5 - bits)) & 0x1f) as usize;
        out.push(ZION_BASE32_ALPHABET[idx] as char);
    }
    out
}

fn address_checksum(network: Network, scheme_code: &str, body: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(ADDRESS_PREFIX.as_bytes());
    hasher.update([network.code() as u8]);
    hasher.update(scheme_code.as_bytes());
    hasher.update(body.as_bytes());
    let digest = hasher.finalize();
    base32_encode(&digest[..4])
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::Signer;
    use qp_rusty_crystals_dilithium::SensitiveBytes32;

    fn witness_for(scheme: Scheme, message: &[u8]) -> HybridWitness {
        let mut ed_seed = [3u8; 32];
        let ed = ed25519_dalek::SigningKey::from_bytes(&ed_seed);
        ed_seed.fill(0);

        let mut ml_seed = [7u8; 32];
        let mut entropy = SensitiveBytes32::new(&mut ml_seed);
        let (public_key, signature) = match scheme {
            Scheme::MlDsa65 => {
                let ml = qp_rusty_crystals_dilithium::ml_dsa_65::Keypair::generate(&mut entropy);
                let mut pk = ed.verifying_key().as_bytes().to_vec();
                pk.extend_from_slice(&ml.public().to_bytes());
                let mut sig = ed.sign(message).to_bytes().to_vec();
                sig.extend_from_slice(&ml.sign(message, Some(PQC_CONTEXT), None).expect("sign"));
                (pk, sig)
            }
            Scheme::MlDsa87 => {
                let ml = qp_rusty_crystals_dilithium::ml_dsa_87::Keypair::generate(&mut entropy);
                let mut pk = ed.verifying_key().as_bytes().to_vec();
                pk.extend_from_slice(&ml.public().to_bytes());
                let mut sig = ed.sign(message).to_bytes().to_vec();
                sig.extend_from_slice(&ml.sign(message, Some(PQC_CONTEXT), None).expect("sign"));
                (pk, sig)
            }
        };
        HybridWitness::new(scheme, public_key, signature).unwrap()
    }

    #[test]
    fn address_v2_roundtrip_and_network_binding() {
        for scheme in [Scheme::MlDsa65, Scheme::MlDsa87] {
            let witness = witness_for(scheme, b"address");
            let mainnet = witness.address(Network::Mainnet);
            let testnet = witness.address(Network::Testnet);
            assert_eq!(mainnet.len(), ADDRESS_LEN);
            assert!(mainnet.starts_with("zpq1m"));
            assert!(testnet.starts_with("zpq1t"));
            assert_ne!(mainnet, testnet);
            assert!(is_valid_address(&mainnet, Network::Mainnet));
            assert!(is_valid_address(&testnet, Network::Testnet));
            assert!(!is_valid_address(&testnet, Network::Mainnet));
            assert_eq!(address_network(&testnet), Some(Network::Testnet));

            let mut bad = mainnet.clone();
            let last = bad.pop().unwrap();
            bad.push(if last == '2' { '3' } else { '2' });
            assert!(!is_valid_address(&bad, Network::Mainnet));
            assert_eq!(address_network(&bad), None);
        }
    }

    #[test]
    fn hybrid_keypair_from_mnemonic_matches_sdk() {
        let mnemonic = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let kp87 = HybridKeypair::from_mnemonic(mnemonic, Scheme::MlDsa87).unwrap();
        let kp65 = HybridKeypair::from_mnemonic(mnemonic, Scheme::MlDsa65).unwrap();
        assert_eq!(
            kp87.address(Network::Mainnet),
            "zpq1m872r7hhca5dvv302tss0v9029w68qfentzmhk9q89fxqpgdxs6e7906zcavf0"
        );
        assert_eq!(
            kp65.address(Network::Mainnet),
            "zpq1m65de7u6zh2shqueqd40ja9and3c69x3hyznkr99mww3xfnm0m3jerj5fy4h9s"
        );
        assert!(HybridKeypair::from_mnemonic("not a mnemonic", Scheme::MlDsa87).is_err());
        let message = b"mnemonic-recovery";
        assert!(kp87.sign_signing_hash(message).verify(message));
    }

    #[test]
    fn hybrid_keypair_matches_sdk_mainnet_fixtures() {
        let master = [0x42u8; 32];
        let kp65 = HybridKeypair::from_seed(Scheme::MlDsa65, master);
        let kp87 = HybridKeypair::from_seed(Scheme::MlDsa87, master);
        assert_eq!(
            kp65.address(Network::Mainnet),
            "zpq1m6539n28ck3fdk4uml7yu307tp42kkh7q223ttygwaevpqv32wmqx90hlkq6s9"
        );
        assert_eq!(
            kp87.address(Network::Mainnet),
            "zpq1m87fy00w3745w0zwj89dk4l254pv2yamlquy5atngvd34wf0f6w4zs0wd5dtt9"
        );
        let message = b"qzion-l1-hybrid";
        assert!(kp87.sign_signing_hash(message).verify(message));
        assert!(kp65.sign_signing_hash(message).verify(message));
    }

    #[test]
    fn address_commitment_is_recoverable() {
        let witness = witness_for(Scheme::MlDsa87, b"commitment");
        let address = witness.address(Network::Testnet);
        let (network, scheme, commitment) = commitment_from_address(&address).unwrap();
        assert_eq!(network, Network::Testnet);
        assert_eq!(scheme, Scheme::MlDsa87);
        assert_eq!(
            commitment,
            self::commitment(network, scheme, &witness.public_key)
        );
        assert!(commitment_from_address(&address[..65]).is_none());
    }

    #[test]
    fn witness_roundtrip_and_logical_and() {
        for scheme in [Scheme::MlDsa65, Scheme::MlDsa87] {
            let message = b"qzion-witness";
            let witness = witness_for(scheme, message);
            assert!(witness.verify(message));
            assert!(!witness.verify(b"tampered"));

            let encoded = witness.encode();
            assert!(encoded.len() <= MAX_WITNESS_BYTES);
            let decoded = HybridWitness::decode(&encoded).unwrap();
            assert_eq!(decoded, witness);
            assert!(decoded.verify(message));

            // Ed25519 half alone must not verify.
            let ed_only = witness.signature[..ED25519_SIG_LEN].to_vec();
            let broken = HybridWitness::new(scheme, witness.public_key.clone(), ed_only);
            assert_eq!(broken, Err(PqcError::SignatureLength));
        }
    }

    #[test]
    fn witness_rejects_bad_version_lengths_and_trailing_bytes() {
        let witness = witness_for(Scheme::MlDsa87, b"x");
        let mut encoded = witness.encode();
        encoded[0] = 0x7f;
        assert!(matches!(
            HybridWitness::decode(&encoded),
            Err(PqcError::UnsupportedWitnessVersion(0x7f))
        ));

        let mut encoded = witness.encode();
        encoded.push(0);
        assert_eq!(
            HybridWitness::decode(&encoded),
            Err(PqcError::TrailingBytes)
        );

        let truncated = &witness.encode()[..witness.encode().len() - 1];
        assert!(matches!(
            HybridWitness::decode(truncated),
            Err(PqcError::BadLength)
        ));
    }

    #[test]
    fn hybrid_output_script_and_spend_verification() {
        for scheme in [Scheme::MlDsa65, Scheme::MlDsa87] {
            let message = b"qzion-spend";
            let witness = witness_for(scheme, message);
            let script = hybrid_output_script(Network::Testnet, scheme, &witness.public_key);
            let address = witness.address(Network::Testnet);
            assert_eq!(script.len(), HYBRID_OUTPUT_SCRIPT_LEN);
            assert_eq!(
                script_commitment(&script),
                Some(commitment(Network::Testnet, scheme, &witness.public_key))
            );

            let encoded = witness.encode();
            verify_spend(&address, &script, &encoded, message, Network::Testnet).unwrap();

            // Tampered script commitment, address and witness must fail.
            let mut bad_script = script.clone();
            bad_script[1] ^= 1;
            assert_eq!(
                verify_spend(&address, &bad_script, &encoded, message, Network::Testnet),
                Err(PqcError::BadCommitment)
            );
            let mut bad_address = address.clone();
            let last = bad_address.pop().unwrap();
            bad_address.push(if last == '2' { '3' } else { '2' });
            assert!(matches!(
                verify_spend(&bad_address, &script, &encoded, message, Network::Testnet),
                Err(PqcError::AddressMismatch)
            ));
            assert_eq!(
                verify_spend(&address, &script, &encoded, b"tampered", Network::Testnet),
                Err(PqcError::BadSignature)
            );
            let mainnet_err = verify_spend(&address, &script, &encoded, message, Network::Mainnet);
            if scheme == Scheme::MlDsa87 {
                // D-090: mainnet is fail-closed for 87 before commitment check.
                assert_eq!(mainnet_err, Err(PqcError::SchemeDisabled(1)));
            } else {
                assert_eq!(mainnet_err, Err(PqcError::BadCommitment));
            }
        }
    }

    #[test]
    fn mainnet_accepts_only_scheme_65() {
        let message = b"qzion-mainnet-scheme";
        let w65 = witness_for(Scheme::MlDsa65, message);
        let script65 = hybrid_output_script(Network::Mainnet, Scheme::MlDsa65, &w65.public_key);
        let addr65 = w65.address(Network::Mainnet);
        verify_spend(&addr65, &script65, &w65.encode(), message, Network::Mainnet).unwrap();

        let w87 = witness_for(Scheme::MlDsa87, message);
        let script87 = hybrid_output_script(Network::Mainnet, Scheme::MlDsa87, &w87.public_key);
        let addr87 = w87.address(Network::Mainnet);
        assert_eq!(
            verify_spend(&addr87, &script87, &w87.encode(), message, Network::Mainnet),
            Err(PqcError::SchemeDisabled(1))
        );

        // Testnet keeps both schemes for comparison and drills.
        let t87_script = hybrid_output_script(Network::Testnet, Scheme::MlDsa87, &w87.public_key);
        let t87_addr = w87.address(Network::Testnet);
        verify_spend(
            &t87_addr,
            &t87_script,
            &w87.encode(),
            message,
            Network::Testnet,
        )
        .unwrap();
    }

    #[test]
    fn address_scheme_must_match_public_key_length() {
        let witness = witness_for(Scheme::MlDsa87, b"x");
        assert_eq!(
            HybridWitness::new(Scheme::MlDsa65, witness.public_key, witness.signature),
            Err(PqcError::PublicKeyLength)
        );
    }
}
