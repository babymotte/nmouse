import assert from "node:assert/strict";
import { test } from "node:test";
import { planMapping, planUnmapping, portsOf, type Plan } from "../src/mapping.ts";
import type { InputView } from "../src/types/InputView.ts";
import type { OutputView } from "../src/types/OutputView.ts";

const labels = (count: number) =>
  Array.from({ length: count }, (_, i) => `${i + 1}`);

const input = (id: string, count: number, other?: Partial<InputView>) => ({
  id,
  name: id,
  description: "",
  receiverId: null,
  channels: labels(count),
  reordering: true,
  blockSize: 1,
  ...other,
});

/** The map is given like "a0 a1 - b0". */
const output = (map: string, other?: Partial<OutputView>): OutputView => {
  const channels = map.split(" ");
  return {
    id: "out",
    name: "out",
    description: "",
    hasSource: false,
    senderIds: [],
    channels: labels(channels.length),
    routableInputs: null,
    unroutable: true,
    map: channels.map((it) =>
      it === "-" ? null : { input: it[0], channel: Number(it.slice(1)) },
    ),
    ...other,
  };
};

const text = (plan: Plan) =>
  "reason" in plan
    ? "impossible"
    : plan.changes
        .map((it) => {
          assert.equal(it.output, "out");
          const source = it.source;
          return `${it.channel}:${source ? source.input + source.channel : "-"}`;
        })
        .join(" ");

const single = input("a", 4);
const pairs = input("b", 4, { blockSize: 2 });
const fixed = input("c", 4, { reordering: false });
const inputs = [single, pairs, fixed];
const map = (
  out: OutputView,
  channel: number,
  from: InputView,
  inputChannel: number,
  following = false,
) => text(planMapping(inputs, out, channel, from, inputChannel, following));
const unmap = (out: OutputView, channel: number, following = false) =>
  text(planUnmapping(inputs, out, channel, following));

test("single channels", () => {
  assert.equal(map(output("- - - -"), 1, single, 3), "1:a3");
  assert.equal(map(output("a0 a1 - -"), 0, single, 1), "0:a1");
  assert.equal(unmap(output("a0 a1 - -"), 1), "1:-");
});

test("following channels", () => {
  assert.equal(map(output("- - - -"), 1, single, 0, true), "1:a0 2:a1 3:a2");
  assert.equal(map(output("- - - -"), 0, single, 2, true), "0:a2 1:a3");
  // what is already there isn't changed
  assert.equal(map(output("a0 - a2 -"), 0, single, 0, true), "1:a1 3:a3");
  assert.equal(unmap(output("a0 a1 a2 a1"), 1, true), "1:- 2:-");
});

test("blocks", () => {
  assert.equal(map(output("- - - -"), 0, pairs, 0), "0:b0 1:b1");
  assert.equal(map(output("- - - -"), 2, pairs, 1), "1:b0 2:b1");
  assert.equal(map(output("- - - -"), 0, pairs, 1), "impossible");
  assert.equal(map(output("- - - -"), 3, pairs, 0), "impossible");
  assert.equal(map(output("- - - - -"), 1, pairs, 0, true), "1:b0 2:b1 3:b2 4:b3");
  assert.equal(map(output("- - - -"), 1, pairs, 0, true), "1:b0 2:b1");
  assert.equal(unmap(output("b0 b1 b2 b3"), 1), "0:- 1:-");
  assert.equal(unmap(output("b0 b1 b2 b3"), 1, true), "0:- 1:- 2:- 3:-");
  // only one of several copies, unless it isn't clear what belongs together
  assert.equal(unmap(output("b0 b1 b0 b1"), 3), "2:- 3:-");
  assert.equal(unmap(output("b1 b0 - -"), 0), "0:- 1:-");
});

test("the rest of a replaced block is unmapped", () => {
  assert.equal(map(output("b0 b1 - -"), 1, single, 0), "0:- 1:a0");
  assert.equal(map(output("- b0 b1 -"), 0, pairs, 2), "0:b2 1:b3 2:-");
  const needsInput = output("b0 b1 - -", { unroutable: false });
  assert.equal(map(needsInput, 1, single, 0), "impossible");
});

test("restrictions", () => {
  assert.equal(unmap(output("a0", { unroutable: false }), 0), "impossible");
  const restricted = output("- -", { routableInputs: ["b"] });
  assert.equal(map(restricted, 0, single, 0), "impossible");
  assert.equal(map(restricted, 0, pairs, 0), "0:b0 1:b1");
  // the offset has to be the same for all channels
  assert.equal(map(output("- c0 - -"), 2, fixed, 1), "2:c1");
  assert.equal(map(output("- c0 - -"), 2, fixed, 2), "impossible");
  assert.equal(map(output("- c0 - -"), 1, fixed, 1), "1:c1");
});

test("directions only have the inputs that are of use", () => {
  const ports = (outputs: OutputView[], direction: "inputs" | "outputs") => {
    const shown = portsOf({ inputs, outputs }, direction);
    return [shown.outputs.length, shown.inputs.map((it) => it.id).join("")];
  };
  const local = output("a0", { routableInputs: ["b"] });
  const sent = output("-", { hasSource: true, routableInputs: ["c"] });
  assert.deepEqual(ports([local, sent], "inputs"), [1, "ab"]);
  assert.deepEqual(ports([local, sent], "outputs"), [1, "c"]);
  assert.deepEqual(ports([output("-"), sent], "inputs"), [1, "abc"]);
  assert.deepEqual(ports([sent], "inputs"), [0, ""]);
});
