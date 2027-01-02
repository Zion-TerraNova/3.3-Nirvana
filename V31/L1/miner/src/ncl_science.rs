//! N6-3 vědecký pilot — deterministické NCL job kernely (opt-in, default OFF).
//!
//! Místo placeholder `blake3(input_hash)` umí miner pro **známé** job specy
//! spočítat skutečnou vědeckou funkci a ohlásit `blake3(výsledek)`. Pilotní
//! spec je [`docs/desci/ncl-pilot-spec-v1.txt`] — scan wall-gradient
//! funkcionálu z draftu `01-alcubierre-ekam-metric-draft.md` (HYPOTÉZA).
//!
//! ## Jak to funguje
//!
//! - `input_hash` jobu = `blake3(spec_bytes)`. Spec bytes jsou **jeden
//!   soubor v repu** — `include_str!` ho vkládá do binárky, takže spec a
//!   kernel nemohou driftovat (když se soubor změní, build se změní).
//! - Workeři s kernelém spočítají stejný deterministický výsledek →
//!   `output_hash` je navzájem ověřitelný: kdokoli může spec znovu
//!   projít a porovnat hash. To je verifiable-computing pilot, ne payout.
//! - **Neznámé hash → `None`** → worker padne na placeholder cestu
//!   (`blake3(input_hash)`), spike chování se nemění.
//! - **Stále žádná odměna**: `reward_flowers` se jen loguje; modul nedrží
//!   klíč, nepodepisuje tx. Zapnuto je navíc jen s `ZION_NCL_ENABLED=1`.
//!
//! ## Determinismus
//!
//! - IEEE-754 f64, fixní grid `n = 200_001`, trapezoid + centrální
//!   diference — deterministické na dané platformě.
//! - `tanh`/`cos` z libm se můžou lišit v posledním ulpu napříč platformami;
//!   výstup se formátuje `%.12e` (13 sign. číslic), což ulp rozdíly pohltí.
//! - Referenční cross-check: `docs/desci/alcubierre_ekam_energy.py`
//!   (numpy) — hodnoty se mají shodovat do ~1e-6 relativně (diskretizace).

use std::collections::BTreeMap;

use blake3::Hasher;

/// Kanonické specy pilotu. `bytes` = obsah souboru v `docs/desci/` —
/// `input_hash` jobu je `blake3` těchto bytů.
struct ScienceSpec {
    name: &'static str,
    bytes: &'static str,
}

const SPEC_ALCUBIERRE_EKAM_V1: &str = include_str!("../../../../docs/desci/ncl-pilot-spec-v1.txt");

const SPECS: &[ScienceSpec] = &[ScienceSpec {
    name: "alcubierre-ekam-scan",
    bytes: SPEC_ALCUBIERRE_EKAM_V1,
}];

/// Zlatý řez — ladder i šířky cascade stěny.
// `consts::GOLDEN_RATIO` je novější než toolchain release buildů (1.97).
#[allow(clippy::approx_constant)]
const PHI: f64 = 1.618033988749895;

/// Grid funkcionálu: `r ∈ [0, 4]`, `n = 200_001` (spec §GRID).
const GRID_N: usize = 200_001;
const GRID_R_MAX: f64 = 4.0;

const SIGMAS: [f64; 3] = [4.0, 8.0, 16.0];
const THICK_LEVERS: [f64; 2] = [2.0, 4.0];
const EKAM_EPS: [f64; 4] = [0.05, 0.10, 0.15, 0.30];
const K_GRID: [usize; 3] = [3, 5, 8];

fn grid() -> Vec<f64> {
    let h = GRID_R_MAX / (GRID_N as f64 - 1.0);
    (0..GRID_N).map(|i| i as f64 * h).collect()
}

/// Kanonický `f_std` — Alcubierre tvar funkce, `R = 1`.
fn f_std_at(r: f64, sigma: f64) -> f64 {
    0.5 * ((sigma * (r + 1.0)).tanh() - (sigma * (r - 1.0)).tanh()) / sigma.tanh()
}

/// `np.gradient` ekvivalent: 2. řád centrální uvnitř, 2. řád
/// jednostranný na okrajích (uniform grid).
fn gradient(f: &[f64], h: f64) -> Vec<f64> {
    let n = f.len();
    let mut out = vec![0.0; n];
    if n < 3 {
        return out;
    }
    out[0] = (-3.0 * f[0] + 4.0 * f[1] - f[2]) / (2.0 * h);
    for i in 1..n - 1 {
        out[i] = (f[i + 1] - f[i - 1]) / (2.0 * h);
    }
    out[n - 1] = (3.0 * f[n - 1] - 4.0 * f[n - 2] + f[n - 3]) / (2.0 * h);
    out
}

/// `Phi[f] = ∫ (df/dr)^2 r^2 dr` — trapezoid.
fn phi_functional(r: &[f64], f: &[f64]) -> f64 {
    let n = r.len();
    let h = r[1] - r[0];
    let df = gradient(f, h);
    let mut acc =
        0.5 * df[0] * df[0] * r[0] * r[0] + 0.5 * df[n - 1] * df[n - 1] * r[n - 1] * r[n - 1];
    for i in 1..n - 1 {
        acc += df[i] * df[i] * r[i] * r[i];
    }
    acc * h
}

/// Maska pásma stěny: `|f'| > 1e-4` SLOŽENO s `r ∈ (1 - 6/σ, 1 + 6/σ)`.
fn wall_band(r: &[f64], f: &[f64], sigma: f64) -> Vec<bool> {
    let h = r[1] - r[0];
    let df = gradient(f, h);
    let lo = 1.0 - 6.0 / sigma;
    let hi = 1.0 + 6.0 / sigma;
    r.iter()
        .zip(df.iter())
        .map(|(&ri, &di)| di.abs() > 1e-4 || (ri > lo && ri < hi))
        .collect()
}

/// Ekam tvár (bez eps): rms-normalizovaný součet K kosinů na
/// Phi-násobcích frekvencí, okenní na pásmu stěny. `out[i] = 0` mimo band.
fn ekam_shape(r: &[f64], f0: &[f64], sigma: f64, k_lines: usize) -> Vec<f64> {
    let band = wall_band(r, f0, sigma);
    let rb: Vec<f64> = r
        .iter()
        .zip(band.iter())
        .filter(|(_, &b)| b)
        .map(|(&v, _)| v)
        .collect();
    if rb.is_empty() {
        return vec![0.0; r.len()];
    }
    let width = rb[rb.len() - 1] - rb[0];
    let nu0 = 2.0 * std::f64::consts::PI * 4.0 / width;

    let mut s = vec![0.0f64; r.len()];
    let mut norm = 0.0f64;
    for k in 0..k_lines {
        let nu = nu0 * PHI.powi(k as i32);
        let a = PHI.powf(-(k as f64) / 2.0);
        norm += a * a;
        for (i, &ri) in r.iter().enumerate() {
            if band[i] {
                s[i] += a * (nu * ri + 0.7 * k as f64).cos();
            }
        }
    }
    let scale = (norm / k_lines.max(1) as f64).sqrt();
    if scale > 0.0 {
        for v in s.iter_mut() {
            *v /= scale;
        }
    }

    // okno: 8 % šířky pásma na každém kraji (lineární ramp)
    let edge = 0.08 * width;
    let mut out = vec![0.0f64; r.len()];
    for (i, &ri) in r.iter().enumerate() {
        if !band[i] {
            continue;
        }
        let w1 = ((ri - rb[0]) / edge).clamp(0.0, 1.0);
        let w2 = ((rb[rb.len() - 1] - ri) / edge).clamp(0.0, 1.0);
        out[i] = s[i] * w1 * w2;
    }
    out
}

fn f_ekam_at(f0: f64, shape: f64, eps: f64) -> f64 {
    f0 * (1.0 + eps * shape)
}

/// Self-similar cascade zeď: K vnořených tanh ramp o Phi-měřítkových
/// šířkách, klipnuto do [0, 1].
fn f_cascade_at(r: f64, sigma: f64, k_levels: usize) -> f64 {
    let w0 = 2.0 / sigma;
    let dsum: f64 = (0..k_levels).map(|j| PHI.powi(-(j as i32))).sum();
    let mut acc = 0.0f64;
    for j in 0..k_levels {
        let wj = w0 * PHI.powi(-(j as i32));
        let sj = 2.0 / wj;
        let centre = 1.0 - 0.1 * w0 * j as f64;
        let ramp = 0.5 * (1.0 + (sj * (centre - r)).tanh());
        acc += (PHI.powi(-(j as i32)) / dsum) * ramp;
    }
    acc.clamp(0.0, 1.0)
}

/// Kanonický JSON výsledku pro známý spec (`None` pro neznámý hash).
/// Exponováno pro nezávislý verifier (`docs/desci/ncl_pilot_verify.py`)
/// a debugging — `compute_science_output` ho(hash)je.
pub fn compute_science_result(input_hash: &str) -> Option<String> {
    let spec = compute_spec_match(input_hash)?;
    match spec.name {
        "alcubierre-ekam-scan" => Some(alcubierre_ekam_scan()),
        _ => None,
    }
}

/// Spustí `alcubierre-ekam-scan` kernel. Vrací `Some(output_hash)` pro
/// známý spec, `None` pro neznámý `input_hash`.
pub fn compute_science_output(input_hash: &str) -> Option<String> {
    let result = compute_science_result(input_hash)?;
    let mut h = Hasher::new();
    h.update(result.as_bytes());
    Some(h.finalize().to_hex().to_string())
}

/// `input_hash` pro submittera: `blake3` bytes specifikovaného specu.
/// Slouží k sestavení jobu (`POST /jobs`) i testům — submitter nemusí
/// počítat hash ručně.
pub fn spec_input_hash(name: &str) -> Option<String> {
    SPECS
        .iter()
        .find(|s| s.name == name)
        .map(|s| blake3::hash(s.bytes.as_bytes()).to_hex().to_string())
}

/// Rychlý test „je to science job?" — počítá hash speců (µs), aby caller
/// mohl `spawn_blocking` jen tam, kde se vyplatí.
pub fn is_science_job(input_hash: &str) -> bool {
    compute_spec_match(input_hash).is_some()
}

fn compute_spec_match(input_hash: &str) -> Option<&'static ScienceSpec> {
    SPECS
        .iter()
        .find(|s| spec_input_hash(s.name).as_deref() == Some(input_hash))
}

/// Kanonický JSON výsledků — klíče seřazené (BTreeMap), floaty `%.10e`
/// (spec v1.1: 11 sign. číslic — absorbuje i cross-stack acumulační šum,
/// ověřeno nezávislým numpy verifierem).
fn canonical_result(entries: &BTreeMap<String, f64>) -> String {
    let mut out = String::with_capacity(entries.len() * 48 + 64);
    out.push_str("{\"job\":\"alcubierre-ekam-scan\",\"results\":{");
    for (i, (k, v)) in entries.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!("\"{k}\":{v:.10e}"));
    }
    out.push_str("},\"v\":1}");
    out
}

fn alcubierre_ekam_scan() -> String {
    let r = grid();
    let n = r.len();
    let mut results: BTreeMap<String, f64> = BTreeMap::new();

    for &sigma in &SIGMAS {
        let f0: Vec<f64> = r.iter().map(|&ri| f_std_at(ri, sigma)).collect();
        results.insert(
            format!("sigma={sigma};profile=std"),
            phi_functional(&r, &f0),
        );

        for &s in &THICK_LEVERS {
            let se = sigma / s;
            let ft: Vec<f64> = r.iter().map(|&ri| f_std_at(ri, se)).collect();
            results.insert(
                format!("sigma={sigma};profile=thick{s}"),
                phi_functional(&r, &ft),
            );
        }

        // tvar ekam se počítá jednou na (sigma, K), eps se aplikuje levně
        for &k in &K_GRID {
            let shape = ekam_shape(&r, &f0, sigma, k);
            for &eps in &EKAM_EPS {
                let fe: Vec<f64> = (0..n).map(|i| f_ekam_at(f0[i], shape[i], eps)).collect();
                results.insert(
                    format!("sigma={sigma};profile=ekam;eps={eps};K={k}"),
                    phi_functional(&r, &fe),
                );
            }
        }

        for &k in &K_GRID {
            let fc: Vec<f64> = r.iter().map(|&ri| f_cascade_at(ri, sigma, k)).collect();
            results.insert(
                format!("sigma={sigma};profile=cascade;K={k}"),
                phi_functional(&r, &fc),
            );
        }
    }

    canonical_result(&results)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Referenční bod z Python cross-checku (`alcubierre_ekam_energy.py`,
    /// n=2M): phi_std(sigma=8) = 2.680104. Při našem gridu n=200_001
    /// musí sedět do ~1e-3 relativně.
    #[test]
    fn phi_std_matches_python_reference() {
        let r = grid();
        let f0: Vec<f64> = r.iter().map(|&ri| f_std_at(ri, 8.0)).collect();
        let phi = phi_functional(&r, &f0);
        assert!((phi - 2.680104).abs() / 2.680104 < 1e-3, "phi={phi}");
    }

    /// Ekam modulace na sigma=8/eps=0.15/K=5 dává ~11.36× std (Python).
    #[test]
    fn ekam_modulation_increases_functional() {
        let r = grid();
        let f0: Vec<f64> = r.iter().map(|&ri| f_std_at(ri, 8.0)).collect();
        let base = phi_functional(&r, &f0);
        let shape = ekam_shape(&r, &f0, 8.0, 5);
        let fe: Vec<f64> = (0..r.len())
            .map(|i| f_ekam_at(f0[i], shape[i], 0.15))
            .collect();
        let ratio = phi_functional(&r, &fe) / base;
        assert!((ratio - 11.36).abs() / 11.36 < 5e-2, "ratio={ratio}");
    }

    #[test]
    fn spec_hash_is_stable() {
        let mut h = Hasher::new();
        h.update(SPEC_ALCUBIERRE_EKAM_V1.as_bytes());
        let hex = h.finalize().to_hex().to_string();
        // modifikace spec souboru změní tento test — záměr (spec = contract)
        assert_eq!(hex.len(), 64);
        assert!(is_science_job(&hex));
        assert!(!is_science_job(blake3::hash(b"unknown").to_hex().as_ref()));
    }

    #[test]
    fn science_output_is_deterministic() {
        let mut h = Hasher::new();
        h.update(SPEC_ALCUBIERRE_EKAM_V1.as_bytes());
        let input = h.finalize().to_hex().to_string();
        let a = compute_science_output(&input).expect("známý spec");
        let b = compute_science_output(&input).expect("známý spec");
        assert_eq!(a, b);
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn unknown_hash_returns_none() {
        let unknown = blake3::hash(b"not-a-spec").to_hex().to_string();
        assert!(compute_science_output(&unknown).is_none());
    }

    /// Golden contract (spec v1.1, 2026-11-22): input_hash = blake3(spec
    /// bytes), output_hash = blake3(canonical JSON @ %.10e). Ověřeno
    /// nezávislou numpy implementací `docs/desci/ncl_pilot_verify.py`.
    /// Jakákoli změna spec souboru NEBO kernelu tento test zlomí —
    /// to je záměr: hash je verifies-computing contract.
    #[test]
    fn golden_hashes_match_spec_v11() {
        let input = spec_input_hash("alcubierre-ekam-scan").unwrap();
        assert_eq!(
            input, "de2f84efec4b377e9827779fb22f876482d37c9ed36e3c64b4d142e32515fa17",
            "spec bytes changed — bump spec version + regenerate goldens"
        );
        let out = compute_science_output(&input).unwrap();
        assert_eq!(
            out, "2c0080f199ccea09a15272084a65f4acba8c786ebf216c4c01f9b8e5d3edff6a",
            "kernel output drifted from golden contract"
        );
    }
}
