#!/usr/bin/env node
/**
 * Build the native V31 resources required by a self-contained desktop release.
 *
 * Run from the repository root:
 *   ZION_GIT_SHA=<commit> node scripts/ops/prepare-desktop-resources.mjs --edition public
 *   ZION_GIT_SHA=<commit> node scripts/ops/prepare-desktop-resources.mjs --edition public --dry-run
 *
 * GitHub Actions provides GITHUB_SHA, so the release workflow only needs:
 *   node scripts/ops/prepare-desktop-resources.mjs --edition public
 *
 * The script deliberately performs no git operations. The caller supplies the
 * source commit through --build-id, ZION_GIT_SHA or GITHUB_SHA. Append
 * "-dirty" to ZION_GIT_SHA when building modified V31 sources locally.
 */

import { execFileSync } from 'node:child_process';
import {
  createHash,
  randomUUID,
} from 'node:crypto';
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
export const REPO_ROOT = resolve(HERE, '../..');
const V31_ROOT = join(REPO_ROOT, 'V31');
const RESOURCES_DIR = join(REPO_ROOT, 'clients', 'desktop', 'resources');
const MIN_NODE_VERSION = [22, 13, 0];

export const BINARY_SPECS = Object.freeze([
  {
    name: 'zion-miner',
    package: 'zion-miner',
    bin: 'zion-miner',
    manifest: 'L1/miner/Cargo.toml',
    source: 'L1/miner/src/bin/zion-miner.rs',
    supportsVersion: true,
  },
  {
    name: 'zion-node',
    package: 'zion-core',
    bin: 'zion-node',
    manifest: 'L1/core/Cargo.toml',
    source: 'L1/core/src/bin/node.rs',
    supportsVersion: true,
  },
  {
    name: 'zion',
    package: 'zion-cli',
    bin: 'zion',
    manifest: 'cli/Cargo.toml',
    source: 'cli/src/main.rs',
    supportsVersion: true,
  },
  {
    // Cargo auto-discovers src/bin/derive_addr.rs in zion-multichain.
    name: 'derive_addr',
    package: 'zion-multichain',
    bin: 'derive_addr',
    manifest: 'L2/multichain/Cargo.toml',
    source: 'L2/multichain/src/bin/derive_addr.rs',
    supportsVersion: false,
  },
]);

const USAGE = `Usage:
  node scripts/ops/prepare-desktop-resources.mjs [--edition public|vip] [--dry-run]

Options:
  --edition <public|vip>  Desktop edition (default: public)
  --build-id <sha[-dirty]>  Explicit source id (otherwise ZION_GIT_SHA/GITHUB_SHA)
  --target <triple>      Same as host target, or macOS aarch64 <-> x86_64 (Apple clang cross)
  --out <dir>            Install staged resources into <dir> instead of clients/desktop/resources (isolated build)
  --cuda                 Add gpu-cuda on Linux/Windows (NVIDIA plug-and-play, no nvcc needed)
  --dry-run              Validate tools, sources and feature matrix without building/writing
  --help                 Show this help

Environment:
  ZION_GIT_SHA / GITHUB_SHA   Source commit (7-40 hex characters, optional -dirty)
  ZION_FORCE_CUDA=1           Same as --cuda (Linux/Windows)
  CARGO_TARGET_DIR            Optional Cargo output directory (relative to V31/)
  ZION_CPU_TARGET             Optional native C baseline (release default is portable)
`;

function fail(message) {
  throw new Error(message);
}

function parseArgs(args) {
  const options = {
    edition: process.env.ZION_DESKTOP_EDITION || 'public',
    buildId: undefined,
    target: undefined,
    outDir: undefined,
    cuda: process.env.ZION_FORCE_CUDA === '1',
    dryRun: false,
    help: false,
  };
  for (let index = 0; index < args.length; index += 1) {
    const arg = args[index];
    if (arg === '--edition' || arg === '--build-id' || arg === '--target' || arg === '--out') {
      const value = args[index + 1];
      if (!value || value.startsWith('--')) fail(`${arg} requires a value`);
      if (arg === '--edition') options.edition = value.toLowerCase();
      if (arg === '--build-id') options.buildId = value;
      if (arg === '--target') options.target = value;
      if (arg === '--out') options.outDir = resolve(value);
      index += 1;
    } else if (arg === '--cuda') {
      options.cuda = true;
    } else if (arg === '--dry-run') {
      options.dryRun = true;
    } else if (arg === '--help') {
      options.help = true;
    } else {
      fail(`unknown argument: ${arg}`);
    }
  }
  if (!['public', 'vip'].includes(options.edition)) {
    fail(`unsupported edition "${options.edition}" (expected public|vip)`);
  }
  return options;
}

function assertNodeVersion() {
  const actual = process.versions.node.split('.').map(Number);
  const tooOld = actual[0] < MIN_NODE_VERSION[0]
    || (actual[0] === MIN_NODE_VERSION[0] && actual[1] < MIN_NODE_VERSION[1])
    || (actual[0] === MIN_NODE_VERSION[0]
      && actual[1] === MIN_NODE_VERSION[1]
      && actual[2] < MIN_NODE_VERSION[2]);
  if (tooOld) {
    fail(`Node >= ${MIN_NODE_VERSION.join('.')} is required; found ${process.versions.node}`);
  }
}

export function resolveBuildId(explicit, env = process.env) {
  const raw = String(explicit || env.ZION_GIT_SHA || env.GITHUB_SHA || '').trim();
  if (!raw) {
    fail('source build id is missing: set --build-id, ZION_GIT_SHA or GITHUB_SHA');
  }
  // The public repo uses SHA-256 object names, 64 characters long.
  const match = raw.match(/^([0-9a-f]{7,64})(-dirty)?$/i);
  if (!match) {
    fail(`invalid source build id "${raw}": expected 7-64 hex characters, optionally followed by -dirty`);
  }
  const commit = match[1].toLowerCase();
  const dirty = Boolean(match[2]);
  return { commit, dirty, buildId: `${commit}${dirty ? '-dirty' : ''}` };
}

export function targetInfo(target) {
  let platform;
  if (target.includes('apple-darwin')) platform = 'macos';
  else if (target.includes('windows')) platform = 'windows';
  else if (target.includes('linux')) platform = 'linux';
  else fail(`unsupported host target "${target}" (expected Linux, Windows or macOS)`);

  const arch = target.split('-')[0];
  if (!['x86_64', 'aarch64'].includes(arch)) {
    fail(`unsupported host architecture "${arch}" in "${target}"`);
  }
  if (platform === 'windows' && arch !== 'x86_64') {
    fail(`Windows desktop packages currently require an x86_64 host, found "${target}"`);
  }
  return { platform, arch, extension: platform === 'windows' ? '.exe' : '' };
}

export function minerFeaturesForTarget(target, edition = 'public', cuda = false) {
  if (!['public', 'vip'].includes(edition)) fail(`unsupported edition "${edition}"`);
  const { platform } = targetInfo(target);
  const features = ['auxpow', 'native-all'];
  if (platform === 'macos') features.push('gpu-metal', 'gpu-opencl');
  else {
    features.push('gpu-opencl');
    // CUDA potřebuje jen libcuda ovladač, ne nvcc (cudarc tiny bindings).
    // Zapnutím obou backendů dostane uživatel plug-and-play na NVIDIA i AMD.
    if (cuda) features.push('gpu-cuda');
  }
  if (edition === 'public') features.push('public_build');
  return features.join(',');
}

export function versionHasBuildId(version, buildId) {
  const escaped = buildId.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  return new RegExp(`(?:^|\\s)build ${escaped}(?=\\s|$)`).test(String(version));
}

function capture(command, args, options = {}) {
  return execFileSync(command, args, {
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
    ...options,
  });
}

function detectHostTarget() {
  let output;
  try {
    output = capture('rustc', ['-vV']);
  } catch (error) {
    fail(`rustc is required: ${error.message}`);
  }
  const host = output.split('\n').find((line) => line.startsWith('host:'))?.slice(5).trim();
  if (!host) fail('could not determine rustc host target');
  return host;
}

function featureNames(manifestPath) {
  const text = readFileSync(manifestPath, 'utf8');
  const names = new Set();
  let inFeatures = false;
  for (const line of text.split('\n')) {
    if (/^\[features\]\s*$/.test(line.trim())) {
      inFeatures = true;
      continue;
    }
    if (inFeatures && /^\[/.test(line.trim())) break;
    const match = inFeatures && line.match(/^([A-Za-z0-9_-]+)\s*=/);
    if (match) names.add(match[1]);
  }
  return names;
}

function validateSources(features) {
  for (const relative of ['Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml']) {
    const file = join(V31_ROOT, relative);
    if (!existsSync(file)) fail(`missing V31 configuration: ${file}`);
  }
  const available = featureNames(join(V31_ROOT, 'L1/miner/Cargo.toml'));
  for (const feature of features.split(',')) {
    if (!available.has(feature)) fail(`zion-miner does not define required feature "${feature}"`);
  }
  for (const spec of BINARY_SPECS) {
    for (const relative of [spec.manifest, spec.source]) {
      const file = join(V31_ROOT, relative);
      if (!existsSync(file) || !statSync(file).isFile()) {
        fail(`missing V31 source for ${spec.name}: ${file}`);
      }
    }
  }
}

function cargoTargetRoot() {
  const configured = process.env.CARGO_TARGET_DIR?.trim();
  // Cargo resolves a relative CARGO_TARGET_DIR against its working directory (V31).
  return configured ? resolve(V31_ROOT, configured) : join(V31_ROOT, 'target');
}

function portableCpuTarget(info) {
  if (process.env.ZION_CPU_TARGET !== undefined) return process.env.ZION_CPU_TARGET;
  return info.arch === 'aarch64' ? 'armv8-a+crypto' : 'x86-64';
}

/**
 * Stejný host target, nebo macOS cross (Apple Silicon ↔ Intel). Apple clang +
 * SDK umí `-arch x86_64` z arm64 Macu i naopak; ostatní cross-buildy (zejména
 * Windows/Linux z macOS) zůstávají zamítnuté — chybí jim cílový linker/SDK.
 */
export function targetsCompatible(hostTarget, target) {
  if (target === hostTarget) return true;
  return hostTarget.endsWith('-apple-darwin') && target.endsWith('-apple-darwin');
}

function buildPlan(options, hostTarget, source) {
  if (options.target && !targetsCompatible(hostTarget, options.target)) {
    fail(
      `--target "${options.target}" cannot be cross-built from "${hostTarget}" ` +
        '(supported: same target, or macOS aarch64 <-> x86_64)',
    );
  }
  const target = options.target || hostTarget;
  const info = targetInfo(target);
  const features = minerFeaturesForTarget(target, options.edition, options.cuda);
  const targetRoot = cargoTargetRoot();
  const releaseDir = join(targetRoot, target, 'release');
  const commands = BINARY_SPECS.map((spec) => {
    const command = [
      'build', '--release', '--locked', '--target', target,
      '-p', spec.package, '--bin', spec.bin,
    ];
    if (spec.name === 'zion-miner') command.push('--features', features);
    return command;
  });
  return {
    target,
    info,
    features,
    targetRoot,
    releaseDir,
    commands,
    source,
    cpuTarget: portableCpuTarget(info),
  };
}

function runCargoBuilds(plan, options) {
  const env = {
    ...process.env,
    ZION_GIT_SHA: plan.source.buildId,
    ZION_DESKTOP_EDITION: options.edition,
    CARGO_TARGET_DIR: plan.targetRoot,
    ZION_CPU_TARGET: plan.cpuTarget,
    // Native hashers must not depend on a separately installed OpenMP runtime.
    ZION_ENABLE_OPENMP: '0',
  };
  if (plan.info.platform === 'windows') {
    // Static C runtime: a clean Windows has no Visual C++ Redistributable.
    env.RUSTFLAGS = `${process.env.RUSTFLAGS ?? ''} -C target-feature=+crt-static`.trim();
  }
  for (const command of plan.commands) {
    console.log(`[desktop-resources] cargo ${command.join(' ')}`);
    execFileSync('cargo', command, { cwd: V31_ROOT, stdio: 'inherit', env });
  }
}

function sha256(file) {
  return createHash('sha256').update(readFileSync(file)).digest('hex');
}

function verifyVersion(file, spec, buildId) {
  if (!spec.supportsVersion) {
    return {
      version: null,
      verified: false,
      note: 'known limitation: derive_addr does not implement --version; runtime build-id verification is unavailable',
    };
  }
  let version;
  try {
    version = capture(file, ['--version'], { timeout: 60_000 }).trim();
  } catch (error) {
    fail(`--version failed for ${spec.name}: ${error.message}`);
  }
  if (!versionHasBuildId(version, buildId)) {
    fail(`provenance mismatch for ${spec.name}: --version="${version}" does not contain "build ${buildId}"`);
  }
  return { version, verified: true, note: null };
}

function stageAndVerify(plan, stageDir) {
  const results = [];
  for (const spec of BINARY_SPECS) {
    const fileName = `${spec.name}${plan.info.extension}`;
    const source = join(plan.releaseDir, fileName);
    if (!existsSync(source) || !statSync(source).isFile() || statSync(source).size === 0) {
      fail(`Cargo did not produce required binary: ${source}`);
    }
    const staged = join(stageDir, fileName);
    copyFileSync(source, staged);
    if (plan.info.platform !== 'windows') chmodSync(staged, 0o755);
    const version = verifyVersion(staged, spec, plan.source.buildId);
    const result = {
      ...spec,
      fileName,
      staged,
      sizeBytes: statSync(staged).size,
      sha256: sha256(staged),
      ...version,
    };
    results.push(result);
    console.log(
      `[desktop-resources] ${fileName}: ${result.sizeBytes} bytes | `
      + (result.verified ? result.version : result.note),
    );
  }
  return results;
}

/**
 * zion-miner links the OpenCL loader, which many Linux desktops lack. Ship it
 * next to the binary (rpath $ORIGIN). GPU drivers are still found by the loader
 * through /etc/OpenCL/vendors.
 */
export function runtimeLibraries(platform) {
  return platform === 'linux' ? ['libOpenCL.so.1'] : [];
}

function stageRuntimeLibraries(plan, stageDir) {
  return runtimeLibraries(plan.info.platform).map((fileName) => {
    const dirs = [`/usr/lib/${plan.info.arch}-linux-gnu`, '/usr/lib64', '/usr/lib'];
    const source = dirs.map((dir) => join(dir, fileName)).find((file) => existsSync(file));
    if (!source) fail(`missing ${fileName}: install ocl-icd-libopencl1 (or ocl-icd-opencl-dev)`);
    const staged = join(stageDir, fileName);
    copyFileSync(source, staged);
    return { fileName, staged, sha256: sha256(staged) };
  });
}

function buildInfoText(plan, options, results, rustcVersion, cargoVersion, builtAt) {
  const lines = [
    'format_version: 1',
    'builder: scripts/ops/prepare-desktop-resources.mjs',
    `built_at: ${builtAt}`,
    `edition: ${options.edition}`,
    `build_id: ${plan.source.buildId}`,
    `commit: ${plan.source.commit}`,
    `dirty: ${plan.source.dirty ? 'true' : 'false'}`,
    'source: V31',
    `target: ${plan.target}`,
    `platform: ${plan.info.platform}`,
    `arch: ${plan.info.arch}`,
    `features: ${plan.features}`,
    `cpu_target: ${plan.cpuTarget || '(compiler default)'}`,
    `node_version: ${process.version}`,
    `rustc_version: ${rustcVersion}`,
    `cargo_version: ${cargoVersion}`,
    'version_policy: zion-miner, zion-node and zion must report the exact build_id',
    'known_limitations: derive_addr does not implement --version; its build id cannot be checked at runtime',
    '',
  ];
  for (const result of results) {
    lines.push(
      `binary.${result.name}.file: ${result.fileName}`,
      `binary.${result.name}.package: ${result.package}`,
      `binary.${result.name}.size_bytes: ${result.sizeBytes}`,
      `binary.${result.name}.sha256: ${result.sha256}`,
      `binary.${result.name}.version_verified: ${result.verified ? 'true' : 'false'}`,
      `binary.${result.name}.version: ${result.version?.replace(/\s+/g, ' ') || '(unsupported)'}`,
      `binary.${result.name}.note: ${result.note || 'verified'}`,
      '',
    );
  }
  return `${lines.join('\n')}\n`;
}

function atomicCopy(source, destination, executable = true) {
  const temporary = join(
    dirname(destination),
    `.${basename(destination)}.${process.pid}.${randomUUID()}.tmp`,
  );
  try {
    copyFileSync(source, temporary);
    if (executable && process.platform !== 'win32') chmodSync(temporary, 0o755);
    try {
      renameSync(temporary, destination);
    } catch (error) {
      // Windows does not consistently replace an existing destination via rename.
      // Keep the previous binary until the replacement rename has succeeded.
      if (process.platform !== 'win32' || !existsSync(destination)) throw error;
      const backup = `${destination}.bak-${randomUUID()}`;
      renameSync(destination, backup);
      try {
        renameSync(temporary, destination);
      } catch (replaceError) {
        try {
          renameSync(backup, destination);
        } catch {
          // Preserve the original replacement error; the backup path is logged.
          console.error(`[desktop-resources] existing binary kept at ${backup}`);
        }
        throw replaceError;
      }
      rmSync(backup, { force: true });
    }
  } finally {
    rmSync(temporary, { force: true });
  }
}

function installResources(plan, stageDir, results, libraries, resourcesDir = RESOURCES_DIR) {
  mkdirSync(resourcesDir, { recursive: true });
  const expectedFiles = new Set(results.map((result) => result.fileName));

  // Remove only stale variants of binaries managed by this script. Preserve
  // unrelated resources such as srbminer/ and operator-created backups.
  for (const spec of BINARY_SPECS) {
    for (const fileName of [spec.name, `${spec.name}.exe`]) {
      if (expectedFiles.has(fileName)) continue;
      const stale = join(resourcesDir, fileName);
      if (existsSync(stale)) {
        rmSync(stale, { force: true });
        console.log(`[desktop-resources] removed stale ${fileName}`);
      }
    }
  }

  for (const result of results) {
    atomicCopy(result.staged, join(resourcesDir, result.fileName));
    const installed = join(resourcesDir, result.fileName);
    if (sha256(installed) !== result.sha256) fail(`checksum changed while installing ${result.fileName}`);
    verifyVersion(installed, result, plan.source.buildId);
  }
  for (const library of libraries) {
    atomicCopy(library.staged, join(resourcesDir, library.fileName), false);
  }
  for (const fileName of ['BUILD-INFO.txt', 'SHA256SUMS']) {
    atomicCopy(join(stageDir, fileName), join(resourcesDir, fileName), false);
  }
  // Superseded metadata from the older miner-only builder must not be packaged.
  const legacySums = join(resourcesDir, 'SHA256SUMS.txt');
  if (existsSync(legacySums)) rmSync(legacySums, { force: true });
}

export function main(args = process.argv.slice(2)) {
  const options = parseArgs(args);
  if (options.help) {
    console.log(USAGE);
    return null;
  }
  assertNodeVersion();
  const source = resolveBuildId(options.buildId);
  const hostTarget = detectHostTarget();
  const plan = buildPlan(options, hostTarget, source);
  validateSources(plan.features);

  if (options.dryRun) {
    try {
      capture('cargo', ['--version']);
    } catch (error) {
      fail(`cargo is required: ${error.message}`);
    }
    console.log(JSON.stringify({
      mode: 'dry-run',
      edition: options.edition,
      cuda: plan.features.includes('gpu-cuda'),
      build_id: plan.source.buildId,
      host_target: hostTarget,
      target: plan.target,
      platform: plan.info.platform,
      arch: plan.info.arch,
      features: plan.features,
      cpu_target: plan.cpuTarget,
      cargo_target_dir: plan.targetRoot,
      resources_dir: options.outDir ?? RESOURCES_DIR,
      binaries: BINARY_SPECS.map((spec) => ({
        name: spec.name,
        file: `${spec.name}${plan.info.extension}`,
        package: spec.package,
        version_check: spec.supportsVersion ? 'required' : 'unsupported (known limitation)',
      })),
      commands: plan.commands.map((command) => ({
        command: ['cargo', ...command],
        cwd: V31_ROOT,
        env: {
          ZION_GIT_SHA: plan.source.buildId,
          ZION_DESKTOP_EDITION: options.edition,
          CARGO_TARGET_DIR: plan.targetRoot,
          ZION_CPU_TARGET: plan.cpuTarget,
          ZION_ENABLE_OPENMP: '0',
        },
      })),
      writes: false,
      builds: false,
    }, null, 2));
    return plan;
  }

  console.log(
    `[desktop-resources] edition=${options.edition} target=${plan.target} `
    + `build_id=${plan.source.buildId} cuda=${options.cuda} features=${plan.features}`,
  );
  runCargoBuilds(plan, options);
  // Read versions from V31 after Cargo has selected its rust-toolchain.toml.
  const cargoVersion = capture('cargo', ['--version'], { cwd: V31_ROOT }).trim();
  const rustcVersion = capture('rustc', ['--version'], { cwd: V31_ROOT }).trim();
  const stageDir = mkdtempSync(join(tmpdir(), 'zion-desktop-resources-'));
  try {
    const libraries = stageRuntimeLibraries(plan, stageDir);
    const results = stageAndVerify(plan, stageDir);
    const builtAt = new Date().toISOString();
    writeFileSync(
      join(stageDir, 'BUILD-INFO.txt'),
      buildInfoText(plan, options, results, rustcVersion, cargoVersion, builtAt),
    );
    writeFileSync(
      join(stageDir, 'SHA256SUMS'),
      `${[...results, ...libraries].map((result) => `${result.sha256}  ${result.fileName}`).join('\n')}\n`,
    );
    installResources(plan, stageDir, results, libraries, options.outDir ?? RESOURCES_DIR);
  } finally {
    rmSync(stageDir, { recursive: true, force: true });
  }

  console.log(`[desktop-resources] OK → ${options.outDir ?? RESOURCES_DIR}`);
  console.log('[desktop-resources] BUILD-INFO.txt + SHA256SUMS created; all supported --version checks passed');
  return plan;
}

const invokedDirectly = process.argv[1]
  && resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (invokedDirectly) {
  try {
    main();
  } catch (error) {
    console.error(`[desktop-resources] ERROR: ${error.message}`);
    process.exitCode = 1;
  }
}
