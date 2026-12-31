/**
 * SRBMiner sidecar — čisté plánování, parser API a merge do snapshotu.
 * Bez GPU, bez sítě, bez Electronu.
 */

import test from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { EventEmitter } from "node:events";

import {
  buildSrbArgs,
  buildSrbLaunchSpecs,
  canonicalSrbCoin,
  normalizeSrbPool,
  parseSrbGpuIds,
  planSrb,
  sanitizeSrbWorker,
  srbAlgoForCoin,
  SRB_API_PORT_BASE,
  SRB_DEFAULT_QTU_WALLET,
  REVENUE_BOOST_WORKER_SUFFIX,
} from "../src/mining/srb-config";
import {
  EMPTY_SRB_SNAPSHOT,
  mergeSrbSnapshot,
  parseSrbApi,
  SrbSidecar,
  verifySrbIntegrity,
} from "../src/mining/srb-sidecar";
import { EMPTY_SNAPSHOT, type MinerSnapshot } from "../src/mining/stats";

const PLAN_INPUT = {
  gpuCoin: "QTU",
  gpu2Coin: "",
  gpuEnabled: true,
  gpu2Enabled: false,
  poolAddr: "207.180.217.100:8444",
  walletAddress: "qztestwallet",
  workerName: "dest-zion@g=zion",
  config: { enabled: true, engine: "auto" as const },
};

test("coin → SRBMiner algoritmus (QTU/QTC alias, PRL alias)", () => {
  assert.equal(canonicalSrbCoin("QTU"), "QTU");
  assert.equal(canonicalSrbCoin("qtc"), "QTU");
  assert.equal(canonicalSrbCoin("Quantus"), "QTU");
  assert.equal(canonicalSrbCoin("PRL"), "PRL");
  assert.equal(canonicalSrbCoin("pearlhash"), "PRL");
  assert.equal(canonicalSrbCoin("VRSC"), null);
  assert.equal(srbAlgoForCoin("QTU"), "quantus");
  assert.equal(srbAlgoForCoin("PRL"), "pearlhash");
  assert.equal(srbAlgoForCoin("ZION"), null);
});

test("GPU id parsing a sanitizace workeru", () => {
  assert.deepEqual(parseSrbGpuIds("0,1"), ["0", "1"]);
  assert.deepEqual(parseSrbGpuIds(["0", " 2 "]), ["0", "2"]);
  assert.equal(parseSrbGpuIds("auto"), null);
  assert.equal(parseSrbGpuIds(""), null);
  assert.equal(sanitizeSrbWorker("dest-zion@g=zion"), "dest-zion");
  assert.equal(sanitizeSrbWorker(" ěščř !!"), "desktop");
});

test("pool dostane explicitní stratum scheme", () => {
  assert.equal(normalizeSrbPool("207.180.217.100:8444"), "stratum+tcp://207.180.217.100:8444");
  assert.equal(normalizeSrbPool("stratum+tcp://host:1"), "stratum+tcp://host:1");
  assert.equal(normalizeSrbPool(""), null);
});

test("planSrb: QTU stream → jeden plán, gpu2 stejný coin se neduplikuje", () => {
  const plans = planSrb({ ...PLAN_INPUT, gpu2Coin: "QTC", gpu2Enabled: true });
  assert.equal(plans.length, 1);
  assert.equal(plans[0].coin, "QTU");
  assert.equal(plans[0].streamId, "gpu");
  assert.equal(plans[0].algo, "quantus");
  assert.equal(plans[0].pool, "stratum+tcp://207.180.217.100:8444");
  assert.equal(plans[0].wallet, SRB_DEFAULT_QTU_WALLET);
  assert.equal(plans[0].apiPortBase, SRB_API_PORT_BASE);
});

test("planSrb: ZION payout adresa se pro QTU nikdy nepoužije", () => {
  const plans = planSrb({
    ...PLAN_INPUT,
    walletAddress: "zion1s6m204400290l660k622r3r0c6u040g5j6cu2x5",
    config: { enabled: true, engine: "auto", wallet: "" },
  });
  assert.equal(plans.length, 1);
  assert.match(plans[0].wallet, /^qz/);
  assert.notEqual(plans[0].wallet, "zion1s6m204400290l660k622r3r0c6u040g5j6cu2x5");
});

test("planSrb: Public revenue boost má dot-free worker s revenue tagem, VIP vyžaduje vlastní coin wallet", () => {
  const pub = planSrb({ ...PLAN_INPUT, edition: "public" })[0];
  assert.equal(pub.revenueMode, true);
  const spec = buildSrbLaunchSpecs(pub, "user.rig@bad", "/tmp/logs")[0];
  assert.ok(spec.worker.endsWith(REVENUE_BOOST_WORKER_SUFFIX));
  assert.equal(spec.worker.includes("."), false, "revenue worker nesmí mít tečku (QTU login wallet)");

  // VIP bez vlastního qz walletu nesmí těžit na operátorskou wallet sidecarem
  const vipNoOwn = planSrb({
    ...PLAN_INPUT,
    edition: "vip",
    walletAddress: "zion1s6m204400290l660k622r3r0c6u040g5j6cu2x5",
    config: { enabled: true, engine: "auto", wallet: "" },
  });
  assert.equal(vipNoOwn.length, 0);
  // VIP s vlastním qz walletem → platí jeho adresa a revenueMode=false (nativní PPLNS payout na jeho wallet)
  const vipOwn = planSrb({
    ...PLAN_INPUT,
    edition: "vip",
    config: { enabled: true, engine: "auto", wallet: SRB_DEFAULT_QTU_WALLET },
  });
  assert.equal(vipOwn.length, 1);
  assert.equal(vipOwn[0].revenueMode, false);
  const vipSpecs = buildSrbLaunchSpecs(vipOwn[0], "vip-rig", "/tmp/logs")[0];
  assert.equal(vipSpecs.worker, "vip-rig");
  // Pearl sidecar podpora (pearlhash)
  const pearl = planSrb({ ...PLAN_INPUT, edition: "public", gpuCoin: "PRL" })[0];
  assert.equal(pearl.algo, "pearlhash");
  assert.equal(pearl.coin, "PRL");
});

test("planSrb: vypnutý engine / stream / nepodporovaný coin = žádný plán", () => {
  assert.equal(planSrb({ ...PLAN_INPUT, config: { enabled: false } }).length, 0);
  assert.equal(planSrb({ ...PLAN_INPUT, config: { engine: "internal" } }).length, 0);
  assert.equal(planSrb({ ...PLAN_INPUT, gpuEnabled: false }).length, 0);
  assert.equal(planSrb({ ...PLAN_INPUT, gpuCoin: "VRSC" }).length, 0);
  assert.equal(planSrb({ ...PLAN_INPUT, walletAddress: "" }).length, 0);
});

test("plán pro víc GPU = jeden proces a API port na kartu", () => {
  const plan = planSrb({ ...PLAN_INPUT, config: { gpuIds: ["0", "1"] } })[0];
  const specs = buildSrbLaunchSpecs(plan, "dest-zion", "/tmp/logs");
  assert.equal(specs.length, 2);
  assert.equal(specs[0].gpuId, "0");
  assert.equal(specs[0].apiPort, SRB_API_PORT_BASE);
  assert.equal(specs[1].gpuId, "1");
  assert.equal(specs[1].apiPort, SRB_API_PORT_BASE + 1);
  assert.match(specs[0].logPath, /srbminer-gpu0\.log$/);

  const auto = planSrb({ ...PLAN_INPUT, config: { gpuIds: null } })[0];
  const autoSpecs = buildSrbLaunchSpecs(auto, "dest-zion", "/tmp/logs");
  assert.equal(autoSpecs.length, 1);
  assert.equal(autoSpecs[0].gpuId, null);
});

test("buildSrbArgs: povinné přepínače, gpu-id a extra args", () => {
  const plan = planSrb({ ...PLAN_INPUT, config: { gpuIds: ["0"] } })[0];
  const spec = buildSrbLaunchSpecs(plan, "dest-zion", "/tmp/logs")[0];
  const args = buildSrbArgs(spec, "--gpu-intensity 30 --no-watchdog");
  assert.deepEqual(args.slice(0, 6), [
    "--algorithm", "quantus",
    "--pool", "stratum+tcp://207.180.217.100:8444",
    "--wallet", SRB_DEFAULT_QTU_WALLET,
  ]);
  assert.ok(args.includes("--disable-cpu"));
  assert.deepEqual(args.slice(args.indexOf("--gpu-id"), args.indexOf("--gpu-id") + 2), ["--gpu-id", "0"]);
  assert.deepEqual(args.slice(-3), ["--gpu-intensity", "30", "--no-watchdog"]);
  assert.ok(args.includes("--no-watchdog"));
});

test("parseSrbApi: hashrate, shares a per-GPU telemetrie", () => {
  const raw = {
    algorithms: [
      {
        hashrate: { gpu: { gpu0: 70_210_000, total: 70_210_000 }, total: 70_210_000 },
        shares: { accepted: 51, rejected: 0 },
      },
    ],
    gpu_devices: [
      {
        id: 0,
        model: "Radeon_RX_5600_XT",
        temperature: 63,
        fan_speed_rpm: 867,
        asic_power: 79.7,
        core_clock: 1410,
        memory_clock: 875,
      },
    ],
  };
  const parsed = parseSrbApi(raw, { coin: "QTU", algo: "quantus", pool: "p", wallet: "w" })!;
  assert.equal(parsed.hashrate, 70_210_000);
  assert.equal(parsed.accepted, 51);
  assert.equal(parsed.rejected, 0);
  assert.equal(parsed.gpus[0].model, "Radeon RX 5600 XT");
  assert.equal(parsed.gpus[0].tempC, 63);
  assert.equal(parsed.gpus[0].powerW, 79.7);
});

test("mergeSrbSnapshot: nahradí stream 1 (GPU) a přepočítá total", () => {
  const base: MinerSnapshot = {
    ...EMPTY_SNAPSHOT,
    reachable: true,
    totalHashrate: 8_000_000,
    streams: [
      { id: 0, algo: "ekam", coin: "ZION", hashrate: 2_000_000, accepted: 10, rejected: 0, pool: "p", wallet: "w" },
      { id: 1, algo: "qpow", coin: "QTU", hashrate: 0, accepted: 0, rejected: 0, pool: "p", wallet: "w" },
      { id: 2, algo: "verushash", coin: "VRSC", hashrate: 6_000_000, accepted: 20, rejected: 1, pool: "p", wallet: "w" },
    ],
    gpuHashrate: { gpu0: 0 },
  };
  const merged = mergeSrbSnapshot(base, {
    ...EMPTY_SRB_SNAPSHOT,
    running: true,
    reachable: true,
    totalHashrate: 70_000_000,
    accepted: 51,
    rejected: 0,
    at: Date.now(),
    streams: [
      {
        streamId: "gpu",
        id: 1,
        coin: "QTU",
        algo: "quantus",
        hashrate: 70_000_000,
        accepted: 51,
        rejected: 0,
        pool: "stratum+tcp://p",
        wallet: "w",
        engine: "srbminer",
      },
    ],
    gpus: [
      { index: 0, model: "RX 5600 XT", hashrate: 70_000_000, tempC: 63, fanRpm: 867, powerW: 79.7, coreClockMhz: 1410, memClockMhz: 875 },
    ],
  });
  assert.equal(merged.streams.length, 3);
  const qtu = merged.streams.find((s) => s.id === 1)!;
  assert.equal(qtu.engine, "srbminer");
  assert.equal(qtu.hashrate, 70_000_000);
  assert.equal(merged.totalHashrate, 78_000_000);
  assert.equal(merged.gpuHashrate.gpu0, 70_000_000);
});

test("mergeSrbSnapshot: prázdný sidecar nechá base beze změny", () => {
  const base: MinerSnapshot = { ...EMPTY_SNAPSHOT, reachable: true, totalHashrate: 123 };
  assert.equal(mergeSrbSnapshot(base, null), base);
  assert.equal(mergeSrbSnapshot(base, { ...EMPTY_SRB_SNAPSHOT }), base);
});

test("verifySrbIntegrity: SHA256 z VERSION.txt", () => {
  const dir = mkdtempSync(join(tmpdir(), "srb-integrity-"));
  try {
    const bin = join(dir, "SRBMiner-MULTI");
    writeFileSync(bin, "fake-binary");
    // SHA256("fake-binary")
    const sha = "8f5d5c0d3a4f8a2a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f708192";
    writeFileSync(join(dir, "VERSION.txt"), `Binary SHA256: ${sha}\n`);
    const result = verifySrbIntegrity(bin);
    assert.equal(result.ok, false);
    assert.equal(result.reason, "sha256_mismatch");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

/** Minimální fake ChildProcess pro test životního cyklu. */
class FakeChild extends EventEmitter {
  pid = 4242;
  exitCode: number | null = null;
  stdout = new EventEmitter();
  stderr = new EventEmitter();
  killed = false;
  kill(): boolean {
    this.killed = true;
    return true;
  }
}

test("SrbSidecar: start → poll → snapshot → stop", async () => {
  const spawned: { cmd: string; args: string[] }[] = [];
  const children: FakeChild[] = [];
  const sidecar = new SrbSidecar({
    binaryPath: process.execPath,
    logDir: "/tmp",
    spawnFn: (cmd, args) => {
      spawned.push({ cmd, args });
      const child = new FakeChild();
      children.push(child);
      return child;
    },
    fetchJson: async () => ({
      algorithms: [{ hashrate: { gpu: { gpu0: 70_000_000, total: 70_000_000 } }, shares: { accepted: 5, rejected: 0 } }],
      gpu_devices: [{ id: 0, model: "Radeon_RX_5600_XT", temperature: 63, asic_power: 79.7 }],
    }),
    setIntervalFn: () => 1,
    clearIntervalFn: () => undefined,
    setTimeoutFn: () => 1,
    clearTimeoutFn: () => undefined,
  });
  const plans = planSrb(PLAN_INPUT);
  const result = sidecar.start(plans, "dest-zion", "--gpu-intensity 30");
  assert.equal(result.started, true);
  assert.equal(spawned.length, 1);
  assert.ok(spawned[0].args.includes("--gpu-intensity"));

  const snap = await sidecar.poll();
  assert.equal(snap.running, true);
  assert.equal(snap.reachable, true);
  assert.equal(snap.streams[0].coin, "QTU");
  assert.equal(snap.streams[0].hashrate, 70_000_000);
  assert.equal(snap.gpus[0].tempC, 63);

  sidecar.stop();
  assert.equal(sidecar.running, false);
  assert.equal(children[0].killed, true);
});
