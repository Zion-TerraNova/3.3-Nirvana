//! Dump kanonického JSON + output_hash pro N6-3 spec — slouží k vygenerování
//! golden constants pro `ncl_science_golden` test a Python verifieru.
//! Spuštění: `cargo test -p zion-miner --test science_golden_dump -- --ignored --nocapture`

#[test]
#[ignore = "dump only — generates golden values for verifier"]
fn dump_science_golden() {
    let input = zion_miner::ncl_science::spec_input_hash("alcubierre-ekam-scan")
        .expect("známý spec");
    let json = zion_miner::ncl_science::compute_science_result(&input)
        .expect("známý spec");
    let hash = zion_miner::ncl_science::compute_science_output(&input)
        .expect("známý spec");
    println!("INPUT_HASH={input}");
    println!("OUTPUT_HASH={hash}");
    println!("JSON={json}");
}
