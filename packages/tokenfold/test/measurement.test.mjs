import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import * as tokenfold from "../dist/_legacy.js";

test("cross-SDK 1.x measurements retain known fields", async () => {
  let future;
  for (const [suffix, version, tokens] of [["", "1.0", 118], ["_1", "1.1", 11], ["_9", "1.9", 9]]) {
    const fixture = new URL(`../../../tests/fixtures/measurement_event_v1${suffix}.json`, import.meta.url);
    const file = await readFile(fixture);
    const event = tokenfold.parseMeasurementEvent(file);
    assert.deepEqual([event.schema_version, event.provider_usage.prompt_tokens], [version, tokens]);
    future = event;
  }
  assert.equal(future.auth_kind, "other");
  assert.equal(Object.hasOwn(future, "future_optional"), false);
  assert.equal(Object.hasOwn(future.provider_usage, "future_count"), false);
  for (const invalid of [new Uint8Array([255]), "{}", JSON.stringify({ ...future, schema_version: "2.0" }),
    JSON.stringify({ ...future, request_id: "x" }).replace('"x"', '"\ud800"')]) {
    assert.throws(() => tokenfold.parseMeasurementEvent(invalid), tokenfold.InvalidInputError);
  }
});

test("measurements never silently round a native token count", () => {
  const event = tokens => `{"schema_version":"1.1","request_id":"wide","attempt":1,"usage_disposition":"absent","completion":"completed","local_before_tokens":${tokens}}`;
  assert.equal(tokenfold.parseMeasurementEvent(event("9007199254740991")).local_before_tokens, Number.MAX_SAFE_INTEGER);
  assert.throws(() => tokenfold.parseMeasurementEvent(event("9007199254740993")), tokenfold.InvalidInputError);
});

test("measurement feature digests are additive in 1.1", async () => {
  const fixture = await readFile(new URL("../../../tests/fixtures/measurement_event_v1_1.json", import.meta.url));
  assert.equal(Object.hasOwn(tokenfold.parseMeasurementEvent(fixture), "feature_digest"), false);
  const digest = "01".repeat(32);
  assert.equal(tokenfold.parseMeasurementEvent(JSON.stringify({ ...JSON.parse(fixture), feature_digest: digest })).feature_digest, digest);
});

test("observe projections are additive and distinct from actual token counts", async () => {
  const fixture = await readFile(new URL("../../../tests/fixtures/measurement_event_v1_1.json", import.meta.url));
  assert.equal(Object.hasOwn(tokenfold.parseMeasurementEvent(fixture), "status"), false);
  const parsed = tokenfold.parseMeasurementEvent(JSON.stringify({
    ...JSON.parse(fixture), status: "observed", projected_saved_tokens: 7, local_before_tokens: 23, local_after_tokens: 23,
  }));
  assert.deepEqual([parsed.status, parsed.projected_saved_tokens, parsed.local_after_tokens], ["observed", 7, 23]);
});
