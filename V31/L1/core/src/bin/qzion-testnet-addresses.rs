//! Print the isolated QZION testnet genesis allocations.
//! Test-only addresses derived from public labels; no value, no secrets.

fn main() {
    for output in zion_core::genesis::testnet_allocations() {
        println!(
            "{}\t{}\tZION",
            output.address.encoded,
            output.amount.0 / 1_000_000
        );
    }
    let kp =
        zion_core::pqc::HybridKeypair::from_seed(zion_core::pqc::Scheme::MlDsa87, [0x42u8; 32]);
    println!(
        "{}\thybrid-test-master-0x42\tTESTONLY",
        kp.address(zion_core::pqc::Network::Testnet)
    );
}
