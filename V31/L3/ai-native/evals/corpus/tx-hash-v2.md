# tx-hash v2 a BLAKE3 Merkle body root

Nový řetězec ZIONu používá tx-hash verze 2 a BLAKE3 Merkle body root od
úplného genesisu — v produkčním buildu (bez feature
testnet_fork_rehearsal) jsou aktivační výšky
TX_HASH_V2_ACTIVATION_HEIGHT a BODY_ROOT_V2_ACTIVATION_HEIGHT rovny 0,
tedy od prvního bloku.

Rehearsal testnet Dosahuje týchž výšek přes cargo feature
testnet_fork_rehearsal a sdílenou konečnou výšku v deeksha.rs. Ostatní
konsensusové pečetě (např. CHv4.2 dual-spin) mohou zůstat na u64::MAX,
dokud je neaktivuje governance — dormant mechanismus je součást
návrhu.
