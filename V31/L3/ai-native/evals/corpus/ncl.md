# NCL — Neural Compute Layer

NCL (Neural Compute Layer) je L3 výpočetní dráha pro AI joby. Model je
job → worker → complete: klient podá job, scheduler přiřadí workerovi,
worker výsledek dokončí a reputace se aktualizuje.

Worker si joby stahuje pull-modelem (GET /jobs/next/:worker_id); miner
může NCL joby odebírat jako opt-in spike přes ZION_NCL_* proměnné
(default OFF, reward jen v regtestu). Pricing engine počítá cenu podle
backendu (ONNX, WASM, TFLite, custom) a dělí ji 90 % worker / 10 %
protokol.

NCL daemon má SQLite persistence a unit testy; v produkci běží jako součást
zion-ai-native pod cestou /ncl.
