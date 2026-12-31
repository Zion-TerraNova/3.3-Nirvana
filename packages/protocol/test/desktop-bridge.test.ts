import test from "node:test";
import assert from "node:assert/strict";

import {
  bridgeMiningWallet,
  bridgeReactorHashrate,
  isDesktopTheme,
  isPlausibleZionPayout,
  isZionStream,
  planBridgeStart,
  summarizeLocalMining,
} from "../src/desktop-bridge";

test("theme a syntaktický předfiltr payout adres", () => {
  assert.equal(isDesktopTheme("dark"), true);
  assert.equal(isDesktopTheme("parchment"), true);
  assert.equal(isDesktopTheme("light"), false);

  assert.equal(isPlausibleZionPayout("zion1h57524j20334r0m4s8l545c7k0e695j4h5727m7"), true);
  assert.equal(isPlausibleZionPayout("zpq1m65l3ap20xn2kdj4he4ud9xfgen5gyjqsw4u9w0jfrssk2cdw7rzgp026njth0"), true);
  assert.equal(isPlausibleZionPayout("zion1abc…xyz"), false);
  assert.equal(isPlausibleZionPayout("0x1234"), false);
});

test("ZION stream se počítá zvlášť od aux/boost QTU", () => {
  assert.equal(isZionStream({ coin: "ZION" }), true);
  assert.equal(isZionStream({ coin: "QTU" }), false);
  assert.equal(isZionStream({ coin: "", algo: "ekam_deeksha", engine: "srbminer" }), false);
  assert.equal(isZionStream({ coin: "", algo: "ekam_deeksha", engine: "zion-miner" }), true);

  const sum = summarizeLocalMining({
    minerState: "running",
    streams: [
      { coin: "ZION", algo: "ekam_deeksha", hashrate: 420_000, wallet: "zion1h57524j20334r0m4s8l545c7k0e695j4h5727m7" },
      { coin: "QTU", algo: "quantus", hashrate: 70_000_000, wallet: "qzjoHwaJ2GfiRSHyYkYcpoJFbHct9pb9EAbs7sE51Uhj8r2zb" },
    ],
  });
  assert.equal(sum.zionHashrateHps, 420_000, "QTU H/s nesmí započíst do ZION reaktoru");
  assert.equal(sum.zionWallet, "zion1h57524j20334r0m4s8l545c7k0e695j4h5727m7");
  assert.equal(sum.activeStreams, 2);
});

test("bridgeReactorHashrate: lokální přednost jen při running, jinak pool fallback", () => {
  const running = { minerState: "running", stats: { zionHashrate: 12_345 } } as never;
  const idle = { minerState: "idle", stats: { zionHashrate: 99_999 } } as never;
  assert.equal(bridgeReactorHashrate(running), 12_345);
  assert.equal(bridgeReactorHashrate(idle), null);
  assert.equal(bridgeReactorHashrate(null), null);
});

test("bridgeMiningWallet: preferuje ZION stream, fallback na config", () => {
  const s = {
    config: { walletAddress: "zion1h57524j20334r0m4s8l545c7k0e695j4h5727m7" },
    stats: {
      streams: [
        { coin: "QTU", wallet: "qtz-address-not-zion-0000000000000000000" },
        { coin: "ZION", wallet: "zpq1m65l3ap20xn2kdj4he4ud9xfgen5gyjqsw4u9w0jfrssk2cdw7rzgp026njth0" },
      ],
    },
  } as never;
  assert.equal(bridgeMiningWallet(s), "zpq1m65l3ap20xn2kdj4he4ud9xfgen5gyjqsw4u9w0jfrssk2cdw7rzgp026njth0");
});

test("planBridgeStart: bez argumentu použije vault[0] nebo current a nevyžaduje dialog", () => {
  const plan = planBridgeStart({
    edition: "public",
    vaultAddresses: ["zion1h57524j20334r0m4s8l545c7k0e695j4h5727m7"],
    currentWallet: "",
  });
  assert.deepEqual(plan, { action: "start", payload: {}, needsConfirm: false });

  const none = planBridgeStart({ edition: "public", vaultAddresses: [], currentWallet: "" });
  assert.equal(none.action, "error");
  assert.equal(none.action === "error" ? none.code : "", "NO_WALLET");
});

test("planBridgeStart: Public nepustí externí payout mimo vault, VIP vyžaduje nativní potvrzení", () => {
  const external = "zpq1m65l3ap20xn2kdj4he4ud9xfgen5gyjqsw4u9w0jfrssk2cdw7rzgp026njth0";
  const pub = planBridgeStart({ requestedWallet: external, edition: "public", vaultAddresses: [], currentWallet: "" });
  assert.equal(pub.action, "error");
  assert.equal(pub.action === "error" ? pub.code : "", "PUBLIC_VAULT_REQUIRED");

  const vip = planBridgeStart({ requestedWallet: external, edition: "vip", vaultAddresses: [], currentWallet: "" });
  assert.equal(vip.action, "start");
  if (vip.action === "start") {
    assert.equal(vip.needsConfirm, true);
    assert.equal(vip.confirmAddress, external);
  }

  const repeat = planBridgeStart({ requestedWallet: external, edition: "vip", vaultAddresses: [], currentWallet: external });
  assert.equal(repeat.action, "start");
  if (repeat.action === "start") assert.equal(repeat.needsConfirm, false, "stejná adresa jako aktuální neotravuje dialogem");
});
