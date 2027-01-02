//! Offline Pearl PoUW native OpenCL benchmark + fast-vs-reference parity check.
//!
//! Measures attempts/s and SRBMiner-equivalent throughput
//! (`PEARL_GH_PER_ATTEMPT` = 6.9 GH per attempt).
//!
//! Usage:
//!   ZION_OCL_DEVICE_NAME=gfx1010 cargo run --release -p zion-miner \
//!     --features gpu-opencl --bin pearl_bench

use std::time::Instant;
use zion_miner::auxpow::gpu_opencl_full::ExtGpuMiner;
use zion_miner::auxpow::pearl::{
    PearlMineConfig, PearlPouwNativeInput, PearlSeedDerivation, PEARL_SEED_LABEL_A,
    PEARL_SEED_LABEL_B,
};
use zion_miner::stream::PEARL_GH_PER_ATTEMPT;

fn make_input<'a>(
    cfg: &PearlMineConfig,
    nonce: u64,
    job_key: [u8; 32],
    target: [u8; 32],
    ro: &'a [u32],
    co: &'a [u32],
    rb: &'a [u32],
    cb: &'a [u32],
) -> PearlPouwNativeInput<'a> {
    PearlPouwNativeInput {
        nonce,
        m: cfg.m,
        n: cfg.n,
        k: cfg.k,
        rank: cfg.rank,
        job_key,
        target,
        row_offsets: ro,
        col_offsets: co,
        rows_base: rb,
        cols_base: cb,
        seed_label_a: PEARL_SEED_LABEL_A,
        seed_label_b: PEARL_SEED_LABEL_B,
        seed_derivation: PearlSeedDerivation::Salted,
    }
}

fn main() -> anyhow::Result<()> {
    let mut miner = ExtGpuMiner::new()?;
    let cfg = PearlMineConfig::from_env()?;
    let header = [0x42u8; 76];
    let job_key = cfg.job_key(&header);
    let row_offsets = cfg.row_offsets();
    let col_offsets = cfg.col_offsets();
    let rows_base = cfg.rows_base();
    let cols_base = cfg.cols_base();
    let target = [0u8; 32]; // unreachable → full scan of every tile

    println!(
        "m={} n={} k={} rank={} row_off={} col_off={} tiles={} GH_per_attempt={}",
        cfg.m,
        cfg.n,
        cfg.k,
        cfg.rank,
        row_offsets.len(),
        col_offsets.len(),
        row_offsets.len() * col_offsets.len(),
        PEARL_GH_PER_ATTEMPT
    );

    // 1. Fast single attempt
    for n in 0..4u64 {
        let inp = make_input(
            &cfg,
            n,
            job_key,
            target,
            &row_offsets,
            &col_offsets,
            &rows_base,
            &cols_base,
        );
        let _ = miner.pearl_pouw_mine_fast(&inp)?;
    }
    let t0 = Instant::now();
    let mut n = 0u64;
    while t0.elapsed().as_secs_f64() < 4.0 {
        let inp = make_input(
            &cfg,
            100 + n,
            job_key,
            target,
            &row_offsets,
            &col_offsets,
            &rows_base,
            &cols_base,
        );
        let _ = miner.pearl_pouw_mine_fast(&inp)?;
        n += 1;
    }
    let el = t0.elapsed().as_secs_f64();
    let rate = n as f64 / el;
    println!(
        "FAST SINGLE: {:.1} att/s ({:.2} TH/s SRB-equiv), {:.3} ms/att",
        rate,
        rate * PEARL_GH_PER_ATTEMPT / 1000.0,
        1000.0 / rate
    );

    // 2. Fast batched
    for &bs in &[4usize, 8, 16, 32, 64] {
        {
            let inp = make_input(
                &cfg,
                50_000,
                job_key,
                target,
                &row_offsets,
                &col_offsets,
                &rows_base,
                &cols_base,
            );
            let _ = miner.pearl_pouw_mine_fast_batch(&inp, bs)?;
        }
        let t0 = Instant::now();
        let mut done = 0u64;
        while t0.elapsed().as_secs_f64() < 5.0 {
            let inp = make_input(
                &cfg,
                100_000 + done,
                job_key,
                target,
                &row_offsets,
                &col_offsets,
                &rows_base,
                &cols_base,
            );
            let (_, ran) = miner.pearl_pouw_mine_fast_batch(&inp, bs)?;
            done += ran as u64;
        }
        let el = t0.elapsed().as_secs_f64();
        let rate = done as f64 / el;
        println!(
            "FAST BATCH bs={:>2}: {:.1} att/s ({:.2} TH/s SRB-equiv), {:.3} ms/att",
            bs,
            rate,
            rate * PEARL_GH_PER_ATTEMPT / 1000.0,
            1000.0 / rate
        );
    }

    // 3. Ground-truth CPU verification of fast-path results (winner's exact
    // tile jackpot hash must equal CPU PoUW reference for that (tile, nonce)).
    let mut hits = 0u32;
    for i in 0..12u64 {
        let nonce = 777_000 + i * 17;
        // Very easy target (2^-6 of max → many tiles hit → exercises random tile IDs).
        let easy_target = {
            let mut t = [0xffu8; 32];
            t[0] = 0x04;
            t
        };
        let inp = make_input(
            &cfg,
            nonce,
            job_key,
            easy_target,
            &row_offsets,
            &col_offsets,
            &rows_base,
            &cols_base,
        );
        let r = miner
            .pearl_pouw_mine_fast(&inp)?
            .expect("easy target must hit");
        let cpu_h = cpu_tile_jackpot(
            &cfg,
            r.nonce,
            r.tile_index,
            job_key,
            &row_offsets,
            &col_offsets,
            &rows_base,
            &cols_base,
        );
        assert_eq!(
            r.jackpot_hash, cpu_h,
            "CPU jackpot mismatch on nonce {} tile {}",
            r.nonce, r.tile_index
        );
        hits += 1;
    }
    println!(
        "CPU GROUND-TRUTH PARITY: {}/12 returned hits match CPU reference exactly",
        hits
    );
    Ok(())
}

fn pcg32_ref(mut s: u64) -> u32 {
    let x = (((s >> 18) ^ s) as u32) >> 27;
    let r = (s >> 59) as u32;
    x.rotate_right(r)
}

fn gen_int7(nonce: u64, index: u32) -> i8 {
    let st = (nonce ^ ((index as u64) << 32))
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let st2 = st
        .wrapping_mul(6364136223846793005)
        .wrapping_add(nonce << 16)
        .wrapping_add(index as u64);
    ((pcg32_ref(st2) % 129) as i32 - 64) as i8
}

fn cpu_tile_jackpot(
    cfg: &PearlMineConfig,
    nonce: u64,
    tile: u32,
    job_key: [u8; 32],
    ro: &[u32],
    co: &[u32],
    rb: &[u32],
    cb: &[u32],
) -> [u8; 32] {
    let (m, n, k, rank) = (cfg.m, cfg.n, cfg.k, cfg.rank);
    let nco = co.len();
    let row_off = ro[tile as usize / nco] as usize;
    let col_off = co[tile as usize % nco] as usize;
    let a: Vec<u8> = (0..m * k)
        .map(|i| gen_int7(nonce, i as u32) as u8)
        .collect();
    let bt: Vec<u8> = (0..n * k)
        .map(|i| gen_int7(nonce.wrapping_add(1), i as u32) as u8)
        .collect();
    let ha = *blake3::keyed_hash(&job_key, &a).as_bytes();
    let hb = *blake3::keyed_hash(&job_key, &bt).as_bytes();
    // Salted v3 bind
    let bind = |root: &[u8; 32], dim: usize, salt: &[u8; 32]| {
        let mut m64 = [0u8; 64];
        m64[..32].copy_from_slice(root);
        m64[32..36].copy_from_slice(&(dim as u32).to_le_bytes());
        *blake3::keyed_hash(salt, &m64).as_bytes()
    };
    use zion_miner::auxpow::pearl::{PEARL_SEED_SALT_A, PEARL_SEED_SALT_B};
    let hba = bind(&ha, m, &PEARL_SEED_SALT_A);
    let hbb = bind(&hb, n, &PEARL_SEED_SALT_B);
    let mut msg = [0u8; 64];
    msg[..32].copy_from_slice(&job_key);
    msg[32..].copy_from_slice(&hbb);
    let b_seed = *blake3::hash(&msg).as_bytes();
    msg[..32].copy_from_slice(&b_seed);
    msg[32..].copy_from_slice(&hba);
    let a_seed = *blake3::hash(&msg).as_bytes();

    let get_rh = |idx: usize, label: &[u8; 32], key: &[u8; 32], prep: usize| -> [u8; 32] {
        let mut m64 = [0u8; 64];
        m64[prep * 4..prep * 4 + 4].copy_from_slice(&((idx + 1) as u32).to_le_bytes());
        m64[32..].copy_from_slice(label);
        *blake3::keyed_hash(key, &m64).as_bytes()
    };
    let e_row = |i: usize, key: &[u8; 32], label: &[u8; 32]| -> Vec<i32> {
        (0..rank)
            .map(|c| {
                let h = get_rh((i * rank + c) / 32, label, key, 0);
                ((h[(i * rank + c) % 32] & 63) as i32 - 32)
            })
            .collect()
    };
    let perm = |l: usize, key: &[u8; 32], label: &[u8; 32]| -> (usize, usize) {
        let h = get_rh(l / 8, label, key, 1);
        let u = u32::from_le_bytes([
            h[(l % 8) * 4],
            h[(l % 8) * 4 + 1],
            h[(l % 8) * 4 + 2],
            h[(l % 8) * 4 + 3],
        ]) as usize;
        let f = u & (rank - 1);
        let s = f ^ (1 + (((rank - 1) as u64 * u as u64) >> 32) as usize);
        (f, s)
    };
    // Compute noised rows/cols only for the tile's 4 rows and 8 cols
    let mut a2 = [[0i32; 2048]; 4];
    let mut b2 = [[0i32; 2048]; 8];
    for u in 0..4 {
        let ar = row_off + rb[u] as usize;
        let er = e_row(ar, &a_seed, &input_label_a());
        for l in 0..k {
            let (f, s) = perm(l, &a_seed, &input_label_a());
            a2[u][l] = gen_int7(nonce, (ar * k + l) as u32) as i32 + (er[f] - er[s]);
        }
    }
    for v in 0..8 {
        let bc = col_off + cb[v] as usize;
        let er = e_row(bc, &b_seed, &input_label_b());
        for l in 0..k {
            let (f, s) = perm(l, &b_seed, &input_label_b());
            b2[v][l] =
                gen_int7(nonce.wrapping_add(1), (bc * k + l) as u32) as i32 + (er[f] - er[s]);
        }
    }
    let mut jw = [0u32; 16];
    let mut tile_acc = [0i32; 32];
    let mut ll = rank;
    while ll <= k {
        for u in 0..4 {
            for v in 0..8 {
                let mut acc = 0i32;
                for l in (ll - rank)..ll {
                    acc += a2[u][l] * b2[v][l];
                }
                tile_acc[u * 8 + v] += acc;
            }
        }
        let mut x = 0u32;
        for &t in &tile_acc {
            x ^= t as u32;
        }
        let tid = (ll / rank - 1) % 16;
        jw[tid] = jw[tid].rotate_left(13) ^ x;
        ll += rank;
    }
    let mut jmsg = [0u8; 64];
    for (i, w) in jw.iter().enumerate() {
        jmsg[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    *blake3::keyed_hash(&a_seed, &jmsg).as_bytes()
}

fn input_label_a() -> [u8; 32] {
    PEARL_SEED_LABEL_A
}
fn input_label_b() -> [u8; 32] {
    PEARL_SEED_LABEL_B
}
