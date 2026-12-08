/** Advanced CLI compression: Node >=22; npm install tokenfold@0.6.2.
 * For native SDK fitting and fit receipts, start with sdk_fit.mjs instead. */
import { readFile } from "node:fs/promises";

const { compress, decode, inspect } = await import("tokenfold/cli").catch(() =>
  import(new URL("../packages/tokenfold/dist/cli.js", import.meta.url).href),
);
const here = (name) => new URL(name, import.meta.url);
const show = (label, report) => console.log(
  `== ${label} ==\ntokens: ${report.original_tokens} -> ${report.compressed_tokens} ` +
  `(${report.saved_tokens} saved, ${report.savings_pct.toFixed(1)}%)`,
);

const body = await readFile(here("openai_payload.json"));
const request = await compress(body, { format: "openai", preset: "balanced" });
show("OpenAI request", request.report);
console.log(`payload: ${request.payload.length} bytes\n`);

const data = await readFile(here("api_response.json"));
show("generic JSON preview", await inspect(data, { format: "json" }));

// Repeated fields give TOON useful savings even when the input JSON is compact.
const users = [1, 2, 3, 4].map((id) => ({ id, role: "member", active: true }));
const toonInput = Buffer.from(JSON.stringify({ users }));
const encoded = await compress(toonInput, { format: "json", encoding: "toon" });
const restored = await decode(encoded.payload, { from: "toon" });
if (JSON.stringify(JSON.parse(Buffer.from(restored))) !== JSON.stringify(JSON.parse(toonInput))) {
  throw new Error("TOON round trip changed the JSON value");
}
show("explicit TOON", encoded.report);
