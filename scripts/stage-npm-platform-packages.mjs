import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { createReadStream } from "node:fs";
import { cp, mkdir, open, readFile, stat, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import process from "node:process";

const [version, assetsArgument, outputArgument] = process.argv.slice(2);
if (!version || !assetsArgument || !outputArgument) {
  throw new Error("usage: node scripts/stage-npm-platform-packages.mjs VERSION ASSETS_DIR OUTPUT_DIR");
}

const cargoVersion = /version\s*=\s*"([^"]+)"/.exec(await readFile("Cargo.toml", "utf8"))?.[1];
if (cargoVersion !== version) throw new Error(`Cargo version ${cargoVersion} does not match ${version}`);

const assets = resolve(assetsArgument);
const output = resolve(outputArgument);
const license = resolve("LICENSE");
const packages = [
  ["darwin", "x64", "x86_64-apple-darwin"],
  ["darwin", "arm64", "aarch64-apple-darwin"],
  ["linux", "x64", "x86_64-unknown-linux-musl"],
  ["linux", "arm64", "aarch64-unknown-linux-musl"],
  ["win32", "x64", "x86_64-pc-windows-msvc"],
];

async function sha256(path) {
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(path)) hash.update(chunk);
  return hash.digest("hex");
}

for (const [os, cpu, target] of packages) {
  const packageDirectory = `cli-${os}-${cpu}`;
  const directory = join(output, packageDirectory);
  const archiveName = `tokenfold-${target}.tar.gz`;
  const archive = join(assets, archiveName);
  const expected = (await readFile(`${archive}.sha256`, "utf8")).trim().split(/\s+/)[0].toLowerCase();
  if (expected !== await sha256(archive)) throw new Error(`SHA-256 mismatch for ${archiveName}`);

  const ext = os === "win32" ? ".exe" : "";
  const binaries = [`tokenfold${ext}`, `tokenfold-proxy${ext}`];
  // GNU tar on Windows treats a drive-letter colon in -f as a remote archive.
  const members = execFileSync("tar", ["-tf", archiveName], { cwd: assets, encoding: "utf8" }).trimEnd().split(/\r?\n/);
  if (members.sort().join("\n") !== [...binaries].sort().join("\n")) {
    throw new Error(`${archiveName}: archive must contain ${binaries.join(" and ")}`);
  }

  await mkdir(join(directory, "bin"), { recursive: true });
  for (const name of binaries) {
    const binary = join(directory, "bin", name);
    // Stream bytes to a fixed destination; do not let tar create paths or links.
    const file = await open(binary, "wx", 0o755);
    try {
      execFileSync("tar", ["-xOf", archiveName, name], { cwd: assets, stdio: ["ignore", file.fd, "inherit"] });
    } finally {
      await file.close();
    }
    if ((await stat(binary)).size === 0) throw new Error(`${archiveName}: empty ${name}`);
    await writeFile(`${binary}.sha256`, `${await sha256(binary)}  ${name}\n`);
  }
  await cp(license, join(directory, "LICENSE"));
  await writeFile(join(directory, "package.json"), `${JSON.stringify({
    name: `@tokenfold/${packageDirectory}`,
    version,
    description: `Tokenfold CLI and proxy for ${os} ${cpu}`,
    license: "Apache-2.0",
    repository: "github:snchimata/tokenfold",
    engines: { node: ">=22" },
    os: [os],
    cpu: [cpu],
    bin: { "tokenfold-proxy": `bin/tokenfold-proxy${ext}` },
    files: ["bin", "LICENSE"],
    publishConfig: { access: "public", provenance: true },
  }, null, 2)}\n`);
}
