# Jednotky ZIONu a flowers

Základní jednotka sítě ZION se jmenuje ZION. Pro interní accounting a
jemné částky síť používá flowers — miniaturní jednotku pevně svázanou s
hlavní měnou:

- 1 ZION = 1 000 000 flowers (1e6).
- Flowers nejsou samostatná měna ani token — je to interní jednotka,
  pomocí které se vyjadřují poplatky, odměny a zůstatky v řetězci.

Při převodu na ZION se flowers dělí milionem. Veškeré on-chain částky se
v evidence uvádějí v flowers, aby se předešlo ztrátě přesnosti u zlomků
ZIONu.
