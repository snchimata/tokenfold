import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { execFileSync, execSync, spawn } from "node:child_process";
import { copyFile, lstat, mkdtemp, mkdir, readFile, readdir, rm, stat, unlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { once } from "node:events";
import { createInterface } from "node:readline";
import { setTimeout } from "node:timers/promises";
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

const packages = [
  "cli-darwin-x64",
  "cli-darwin-arm64",
  "cli-linux-x64",
  "cli-linux-arm64",
  "cli-win32-x64",
];
const host = "cli-" + process.platform + "-" + process.arch;

async function digest(path) {
  return createHash("sha256").update(await readFile(path)).digest("hex");
}

async function measureProxy(executable, cwd, binaryBytes) {
  const config = join(cwd, "empty.toml");
  await writeFile(config, "");
  const started = performance.now();
  const child = spawn(executable, [
    "--config", config, "--bind", "127.0.0.1:0", "--launch-stdio", "--stateless",
    "--no-env-proxy", "--upstream", "https://example.invalid",
  ], { cwd, timeout: 20000, killSignal: "SIGKILL", stdio: ["pipe", "pipe", "inherit"] });
  const closed = once(child, "close");
  try {
    const lines = createInterface({ input: child.stdout });
    const [line] = await Promise.race([once(lines, "line"), closed]);
    assert.equal(typeof line, "string", "proxy exited before readiness");
    const { bind } = JSON.parse(line);
    assert.match(bind, /^127\.0\.0\.1:\d+$/);
    const response = await fetch("http://" + bind + "/readyz", {
      redirect: "error", signal: AbortSignal.timeout(5000), headers: { Connection: "close" },
    });
    assert.equal(response.status, 200);
    const ready = await response.json();
    const startupMs = performance.now() - started;
    assert.equal(ready.ready, true);
    assert.equal(ready.version, version);
    await setTimeout(1000);
    let rssBytes;
    if (process.platform === "linux") {
      const status = await readFile(`/proc/${child.pid}/status`, "utf8");
      rssBytes = Number(/^VmRSS:\s+(\d+) kB$/m.exec(status)?.[1]) * 1024;
    } else {
      rssBytes = process.platform === "win32"
        ? Number(execFileSync("powershell.exe", ["-NoProfile", "-Command", `(Get-Process -Id ${child.pid}).WorkingSet64`]))
        : Number(execFileSync("ps", ["-o", "rss=", "-p", String(child.pid)])) * 1024;
    }
    assert.ok(Number.isSafeInteger(rssBytes) && rssBytes > 0);
    console.log("Installed proxy footprint:", JSON.stringify({ host, version, binaryBytes, startupMs, rssBytes }));
  } finally {
    child.stdin.end();
    const [code] = await closed;
    assert.equal(code, 0);
  }
}

async function fixture(nativeDir) {
  const nativeAsset = nativeDir && assetNames[packages.indexOf(host)];
  const directory = await mkdtemp(join(tmpdir(), "tokenfold-npm-stage-"));
  const assets = join(directory, "assets");
  const output = join(directory, "output");
  await mkdir(assets);
  for (const name of assetNames) {
    const ext = name.endsWith(".exe") ? ".exe" : "";
    const archive = `${name.slice(0, name.length - ext.length)}.tar.gz`;
    const members = [`tokenfold${ext}`, `tokenfold-proxy${ext}`];
    for (const member of members) {
      const destination = join(directory, member);
      if (name === nativeAsset) {
        await copyFile(join(nativeDir, member), destination);
      } else await writeFile(destination, `fixture:${name}:${member}`);
    }
    execFileSync("tar", ["-czf", `assets/${archive}`, ...members], { cwd: directory });
    const checksum = await digest(join(assets, archive));
    await writeFile(join(assets, `${archive}.sha256`), `${checksum}  ${archive}\n`);
  }
  return { assets, directory, output };
}

test("stages five exact-version platform packages with verified checksums", async () => {
  const { assets, directory, output } = await fixture();
  try {
    execFileSync(process.execPath, [script, version, assets, output], { cwd: root });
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
  const nativeDir = process.env.TOKENFOLD_TEST_NPM_BIN_DIR;
  const { assets, directory, output } = await fixture(nativeDir);
  try {
    const sidecars = (await readdir(assets)).filter(name => name.endsWith(".sha256"));
    const sums = await Promise.all(sidecars.map(name => readFile(join(assets, name), "utf8")));
    await writeFile(join(assets, "SHA256SUMS"), sums.join(""));
    for (const name of sidecars) await unlink(join(assets, name));
    execFileSync(process.execPath, [script, version, assets, output], { cwd: root, stdio: "pipe" });
    assert.equal((await readdir(output)).length, 5);
    if (!nativeDir) return;
    assert.ok(packages.includes(host));
    const cwd = join(directory, "smoke");
    await mkdir(cwd);
    await writeFile(join(cwd, "package.json"), '{"private":true}');
    execSync("npm install --offline --ignore-scripts --install-links --omit=optional --no-audit --no-fund ../output/" + host, { cwd });
    const installed = join(cwd, "node_modules", "@tokenfold", host);
    assert.ok((await lstat(installed)).isDirectory(), "expected a packed copy, not a link");
    assert.equal(JSON.parse(await readFile(join(installed, "package.json"))).version, version);
    const windows = process.platform === "win32";
    const binaryBytes = {};
    for (const name of ["tokenfold", "tokenfold-proxy"]) {
      const file = windows ? name + ".exe" : name;
      const expected = await digest(join(nativeDir, file));
      assert.equal(await digest(join(installed, "bin", file)), expected);
      assert.equal(await readFile(join(installed, "bin", file + ".sha256"), "utf8"), expected + "  " + file + "\n");
      binaryBytes[name] = (await stat(join(installed, "bin", file))).size;
      console.log(host, file, expected);
    }
    await measureProxy(join(installed, "bin", windows ? "tokenfold-proxy.exe" : "tokenfold-proxy"), cwd, binaryBytes);
    const shim = windows ? "node_modules\\.bin\\tokenfold-proxy.cmd" : "./node_modules/.bin/tokenfold-proxy";
    assert.equal(execSync(shim + " --version", { cwd, encoding: "utf8" }).trim(), "tokenfold-proxy " + version);
    console.log("Installed native npm proxy verified:", host, version);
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
