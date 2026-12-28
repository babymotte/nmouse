import assert from "node:assert/strict";
import { test } from "node:test";
import { markOf, toggle } from "../src/draft.ts";

test("clicking the same crosspoint twice changes nothing", () => {
  const connect = toggle({}, "r", "a", null);
  assert.deepEqual(connect, { r: "a" });
  assert.deepEqual(toggle(connect, "r", "a", null), {});
  const disconnect = toggle({}, "r", "a", "a");
  assert.deepEqual(disconnect, { r: null });
  assert.deepEqual(toggle(disconnect, "r", "a", "a"), {});
});

test("a receiver has a single change, others are kept", () => {
  const changes = toggle({ other: null, r: "a" }, "r", "b", "c");
  assert.deepEqual(changes, { other: null, r: "b" });
  // clicking the current connection keeps it
  assert.deepEqual(toggle(changes, "r", "c", "c"), { other: null });
});

test("both the old and the new connection are marked", () => {
  const changes = { r: "b" };
  assert.equal(markOf(changes, "r", "b", "a"), "connect");
  assert.equal(markOf(changes, "r", "a", "a"), "disconnect");
  assert.equal(markOf(changes, "r", "c", "a"), null);
  assert.equal(markOf({ r: null }, "r", "a", "a"), "disconnect");
  assert.equal(markOf({}, "r", "a", "a"), null);
});
