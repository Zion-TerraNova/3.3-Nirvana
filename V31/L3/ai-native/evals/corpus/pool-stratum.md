# Mining pool ZIONu

Horníci se připojují k poolu přes Stratum protokol na portu 3333
(stratum+tcp). Pool server běží jako samostatná služba; jeho HTTP API na
portu 8080 poskytuje statistiky hashrate, seznam minerů, payouty a historii
bloků.

Pool hlídá sessiony workerů, eviduje submitted share a organizuje payouty
podle politiky coinů. Externí miner musí mít na každé nativní legě
alespoň jednoho externího účastníka, aby payout cesta byla považována za
ověřenou (gate V33-9).
