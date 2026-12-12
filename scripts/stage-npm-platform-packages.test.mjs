import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { mkdtemp, mkdir, readFile, readdir, rm, stat, unlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

const root = resolve(import.meta.dirname, "..");
const version = JSON.parse(await readFile(join(root, "packages/tokenfold/package.json"))).version;
const script = join(root, "scripts", "stage-npm-platform-packages.mjs");
const assetNames = [
  "tokenfold-x86_64-apple-darwin",
  "tokenfold-aarch64-apple-darwin",
  "tokenfold-x86_64-unknown-linux-musl",
  "tokenfold-aarch64-unknown-linux-musl",
  "tokenfold-x86_64-pc-windows-msvc.exe",
];

async function fixture() {
  const directory = await mkdtemp(join(tmpdir(), "tokenfold-npm-stage-"));
  const assets = join(directory, "assets");
  const output = join(directory, "output");
  await mkdir(assets);
  for (const name of assetNames) {
    const ext = name.endsWith(".exe") ? ".exe" : "";
    const archive = `${name.slice(0, name.length - ext.length)}.tar.gz`;
    const members = [`tokenfold${ext}`, `tokenfold-proxy${ext}`];
    for (const member of members) await writeFile(join(directory, member), `fixture:${name}:${member}`);
    execFileSync("tar", ["-czf", `assets/${archive}`, ...members], { cwd: directory });
    const checksum = createHash("sha256").update(await readFile(join(assets, archive))).digest("hex");
    await writeFile(join(assets, `${archive}.sha256`), `${checksum}  ${archive}\n`);
  }
  return { assets, directory, output };
}

test("stages five exact-version platform packages with verified checksums", async () => {
  const { assets, directory, output } = await fixture();
  try {
    execFileSync(process.execPath, [script, version, assets, output], { cwd: root });
    const packages = [
      "cli-darwin-x64",
      "cli-darwin-arm64",
      "cli-linux-x64",
      "cli-linux-arm64",
      "cli-win32-x64",
    ];
    for (const [index, packageDirectory] of packages.entries()) {
      const manifest = JSON.parse(await readFile(join(output, packageDirectory, "package.json")));
      assert.equal(manifest.version, version);
      assert.equal(manifest.publishConfig.provenance, true);
      const asset = assetNames[index];
      const ext = asset.endsWith(".exe") ? ".exe" : "";
      assert.deepEqual(manifest.bin, { "tokenfold-proxy": `bin/tokenfold-proxy${ext}` });
      for (const member of [`tokenfold${ext}`, `tokenfold-proxy${ext}`]) {
        const path = join(output, packageDirectory, "bin", member);
        const contents = `fixture:${asset}:${member}`;
        assert.equal(await readFile(path, "utf8"), contents);
        const digest = createHash("sha256").update(contents).digest("hex");
        assert.equal(await readFile(`${path}.sha256`, "utf8"), `${digest}  ${member}\n`);
        if (process.platform !== "win32" && !ext) assert.notEqual((await stat(path)).mode & 0o111, 0);
      }
    }
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
});

test("rejects a mismatched platform checksum", async () => {
  const { assets, directory, output } = await fixture();
  try {
    await writeFile(join(assets, `${assetNames[0]}.tar.gz.sha256`), `${"0".repeat(64)}  bad\n`);
    assert.throws(
      () => execFileSync(process.execPath, [script, version, assets, output], {
        cwd: root,
        stdio: "pipe",
      }),
      error => /SHA-256 mismatch for tokenfold-x86_64-apple-darwin\.tar\.gz/.test(error.stderr),
    );
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
});

test("stages the five platforms from one manifest with no public archive sidecars", async () => {
  const { assets, directory, output } = await fixture();
  try {
    const sidecars = (await readdir(assets)).filter(name => name.endsWith(".sha256"));
    const sums = await Promise.all(sidecars.map(name => readFile(join(assets, name), "utf8")));
    await writeFile(join(assets, "SHA256SUMS"), sums.join(""));
    for (const name of sidecars) await unlink(join(assets, name));
    execFileSync(process.execPath, [script, version, assets, output], { cwd: root, stdio: "pipe" });
    assert.equal((await readdir(output)).length, 5);
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
});

test("a present checksum manifest never falls back to archive sidecars", async () => {
  const { assets, directory, output } = await fixture();
  try {
    const sidecars = (await readdir(assets)).filter(name => name.endsWith(".sha256"));
    const sums = await Promise.all(sidecars.map(name => readFile(join(assets, name), "utf8")));
    for (const [contents, error] of [
      [[...sums, sums[0]].join(""), /duplicate SHA-256 entry/],
      [sums.slice(1).join(""), /missing SHA-256 entry for tokenfold-/],
      [sums.join("").replace(/^[a-f0-9]{64}/, "0".repeat(64)), /SHA-256 mismatch for tokenfold-/],
      [sums.join("") + "invalid\n", /invalid SHA-256 entry/],
    ]) {
      await writeFile(join(assets, "SHA256SUMS"), contents);
      assert.throws(() => execFileSync(process.execPath, [script, version, assets, output], {
        cwd: root,
        stdio: "pipe",
      }), err => error.test(err.stderr));
    }
    await assert.rejects(stat(output), { code: "ENOENT" });
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
});

test("rejects a checksummed archive missing its proxy", async () => {
  const { assets, directory, output } = await fixture();
  try {
    const name = "tokenfold-aarch64-apple-darwin.tar.gz";
    const archive = join(assets, name);
    execFileSync("tar", ["-czf", `assets/${name}`, "tokenfold"], { cwd: directory });
    const checksum = createHash("sha256").update(await readFile(archive)).digest("hex");
    await writeFile(`${archive}.sha256`, `${checksum}  ${name}\n`);
    assert.throws(() => execFileSync(process.execPath, [script, version, assets, output], {
      cwd: root,
      stdio: "pipe",
    }), error => /archive must contain tokenfold and tokenfold-proxy/.test(error.stderr));
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
});

test("rejects missing arguments and version drift", () => {
  assert.throws(() => execFileSync(process.execPath, [script], { cwd: root, stdio: "pipe" }));
  assert.throws(() => execFileSync(process.execPath, [script, "9.9.9", ".", "."], {
    cwd: root,
    stdio: "pipe",
  }));
});
