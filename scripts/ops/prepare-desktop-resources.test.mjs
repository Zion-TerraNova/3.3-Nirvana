import assert from 'node:assert/strict';
import test from 'node:test';

import {
  BINARY_SPECS,
  minerFeaturesForTarget,
  resolveBuildId,
  runtimeLibraries,
  targetInfo,
  targetsCompatible,
  versionHasBuildId,
} from './prepare-desktop-resources.mjs';

test('desktop resource pipeline requires exactly the four V31 binaries', () => {
  assert.deepEqual(
    BINARY_SPECS.map((spec) => spec.name),
    ['zion-miner', 'zion-node', 'zion', 'derive_addr'],
  );
  assert.equal(BINARY_SPECS.find((spec) => spec.name === 'derive_addr').supportsVersion, false);
});

test('Linux and Windows public miners use OpenCL without Metal or CUDA', () => {
  for (const target of ['x86_64-unknown-linux-gnu', 'x86_64-pc-windows-msvc']) {
    const features = minerFeaturesForTarget(target, 'public').split(',');
    assert.ok(features.includes('auxpow'));
    assert.ok(features.includes('native-all'));
    assert.ok(features.includes('gpu-opencl'));
    assert.ok(features.includes('public_build'));
    assert.ok(!features.includes('gpu-metal'));
    assert.ok(!features.includes('gpu-cuda'));
  }
});

test('--cuda adds gpu-cuda on Linux/Windows but never on macOS', () => {
  for (const target of ['x86_64-unknown-linux-gnu', 'x86_64-pc-windows-msvc']) {
    const features = minerFeaturesForTarget(target, 'public', true).split(',');
    assert.ok(features.includes('gpu-opencl'));
    assert.ok(features.includes('gpu-cuda'));
    assert.ok(features.includes('public_build'));
  }
  for (const target of ['aarch64-apple-darwin', 'x86_64-apple-darwin']) {
    const features = minerFeaturesForTarget(target, 'public', true).split(',');
    assert.ok(features.includes('gpu-metal'));
    assert.ok(!features.includes('gpu-cuda'));
  }
});

test('macOS public miners use Metal and OpenCL on both supported architectures', () => {
  for (const target of ['aarch64-apple-darwin', 'x86_64-apple-darwin']) {
    const features = minerFeaturesForTarget(target, 'public').split(',');
    assert.ok(features.includes('gpu-metal'));
    assert.ok(features.includes('gpu-opencl'));
    assert.ok(features.includes('public_build'));
    assert.ok(!features.includes('gpu-cuda'));
  }
});

test('VIP omits public_build and target metadata uses host executable naming', () => {
  assert.ok(!minerFeaturesForTarget('x86_64-unknown-linux-gnu', 'vip').split(',').includes('public_build'));
  assert.equal(targetInfo('x86_64-pc-windows-msvc').extension, '.exe');
  assert.equal(targetInfo('aarch64-apple-darwin').extension, '');
  assert.throws(() => targetInfo('aarch64-pc-windows-msvc'), /x86_64/);
});

test('Linux packages ship the OpenCL loader', () => {
  assert.deepEqual(runtimeLibraries('linux'), ['libOpenCL.so.1']);
  assert.deepEqual(runtimeLibraries('windows'), []);
  assert.deepEqual(runtimeLibraries('macos'), []);
});

test('cross-build je povolený jen mezi macOS architekturami (Apple clang)', () => {
  assert.equal(targetsCompatible('aarch64-apple-darwin', 'aarch64-apple-darwin'), true);
  assert.equal(targetsCompatible('aarch64-apple-darwin', 'x86_64-apple-darwin'), true);
  assert.equal(targetsCompatible('x86_64-apple-darwin', 'aarch64-apple-darwin'), true);
  assert.equal(targetsCompatible('aarch64-apple-darwin', 'x86_64-pc-windows-msvc'), false);
  assert.equal(targetsCompatible('aarch64-apple-darwin', 'x86_64-unknown-linux-gnu'), false);
  assert.equal(targetsCompatible('x86_64-unknown-linux-gnu', 'x86_64-pc-windows-msvc'), false);
});

test('build id comes from explicit input or CI environment without git', () => {
  const sha = 'ABCDEF0123456789ABCDEF0123456789ABCDEF01';
  assert.deepEqual(resolveBuildId(undefined, { GITHUB_SHA: sha }), {
    commit: sha.toLowerCase(),
    dirty: false,
    buildId: sha.toLowerCase(),
  });
  assert.deepEqual(resolveBuildId(`${sha}-dirty`, {}), {
    commit: sha.toLowerCase(),
    dirty: true,
    buildId: `${sha.toLowerCase()}-dirty`,
  });
  assert.throws(() => resolveBuildId(undefined, {}), /missing/);
  assert.throws(() => resolveBuildId('not-a-commit', {}), /invalid source build id/);
});

test('build id accepts SHA-1 and SHA-256 commits', () => {
  for (const length of [7, 40, 64]) {
    assert.equal(resolveBuildId('', { GITHUB_SHA: 'a'.repeat(length) }).buildId, 'a'.repeat(length));
  }
  assert.throws(() => resolveBuildId('', { GITHUB_SHA: 'a'.repeat(65) }));
});

test('version provenance check requires an exact build-id token', () => {
  const id = '0123456789ab';
  assert.equal(versionHasBuildId(`zion 3.3.0 build ${id}`, id), true);
  assert.equal(versionHasBuildId(`zion 3.3.0 build ${id}-dirty`, id), false);
  assert.equal(versionHasBuildId(`zion 3.3.0 build ${id}0`, id), false);
  assert.equal(versionHasBuildId('zion 3.3.0 build unknown', id), false);
});
