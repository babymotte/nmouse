/* Which channels a click on a crosspoint changes. The backend checks what the result is, too. */
import type { ChannelChange } from "./types/ChannelChange";
import type { InputChannelView } from "./types/InputChannelView";
import type { InputView } from "./types/InputView";
import type { OutputView } from "./types/OutputView";

type Source = InputChannelView | null;

/**
 * What a page shows: `inputs` has the channels the device uses itself, which usually come from its
 * receivers, `outputs` those it sends.
 */
export type Direction = "inputs" | "outputs";

export const directionOf = (output: OutputView): Direction =>
  output.hasSource ? "outputs" : "inputs";

/** The outputs of a direction and the inputs that at least one of them can get. */
export function portsOf(
  mapping: { inputs: InputView[]; outputs: OutputView[] },
  direction: Direction,
) {
  const outputs = mapping.outputs.filter((it) => directionOf(it) === direction);
  const inputs = mapping.inputs.filter(({ id }) =>
    outputs.some(
      (output) =>
        !output.routableInputs ||
        output.routableInputs.includes(id) ||
        // shouldn't happen, but must not go unnoticed
        output.map.some((source) => source?.input === id),
    ),
  );
  return { inputs, outputs };
}

/** What to change, or why it isn't possible. */
export type Plan = { changes: ChannelChange[] } | { reason: string };

const matches = (source: Source | undefined, input: string, channel: number) =>
  source?.input === input && source.channel === channel;

/**
 * The first output channel of a complete block of an input that the channel is part of, if the
 * block's channels are next to each other.
 */
function blockStart(output: OutputView, channel: number, size: number) {
  const source = output.map[channel];
  if (!source) {
    return null;
  }
  const offset = source.channel % size;
  const start = channel - offset;
  const isComplete = Array.from({ length: size }, (_, i) =>
    matches(output.map[start + i], source.input, source.channel - offset + i),
  ).every(Boolean);
  return isComplete ? start : null;
}

/** The changes that leave a channel, and what can only be mapped along with it, without an input. */
function release(
  output: OutputView,
  channel: number,
  inputs: InputView[],
): number[] {
  const source = output.map[channel];
  const size = inputs.find((it) => it.id === source?.input)?.blockSize ?? 1;
  if (!source || size === 1) {
    return [channel];
  }
  const start = blockStart(output, channel, size);
  if (start !== null) {
    return Array.from({ length: size }, (_, i) => start + i);
  }
  const block = Math.floor(source.channel / size);
  return output.map.flatMap((it, i) =>
    it?.input === source.input && Math.floor(it.channel / size) === block
      ? [i]
      : [],
  );
}

function toPlan(output: OutputView, next: Map<number, Source>): Plan {
  const changes = [...next]
    .filter(([channel, source]) => {
      const current = output.map[channel] ?? null;
      return source
        ? !matches(current, source.input, source.channel)
        : current !== null;
    })
    .sort(([a], [b]) => a - b)
    .map(([channel, source]) => ({ output: output.id, channel, source }));
  if (!output.unroutable && changes.some((it) => it.source === null)) {
    return { reason: `Every channel of ${output.name} needs an input.` };
  }
  return { changes };
}

export const isMapped = (
  output: OutputView,
  channel: number,
  input: InputView,
  inputChannel: number,
) => matches(output.map[channel], input.id, inputChannel);

/** Maps an input channel to an output channel, optionally also the ones after them. */
export function planMapping(
  inputs: InputView[],
  output: OutputView,
  channel: number,
  input: InputView,
  inputChannel: number,
  following: boolean,
): Plan {
  if (output.routableInputs && !output.routableInputs.includes(input.id)) {
    return { reason: `${output.name} can't get ${input.name}.` };
  }
  const size = input.blockSize;
  const first = inputChannel - (inputChannel % size);
  const start = channel - (inputChannel % size);
  const available = Math.min(
    input.channels.length - first,
    output.channels.length - start,
  );
  if (start < 0 || available < size) {
    return {
      reason: `The channels of ${input.name} can only be mapped in blocks of ${size}, which doesn't fit here.`,
    };
  }
  const count = following ? available - (available % size) : size;
  const next = new Map<number, Source>();
  for (let i = 0; i < count; i++) {
    // the rest of a block that is replaced in part
    release(output, start + i, inputs).forEach((it) => {
      if (!next.has(it)) {
        next.set(it, null);
      }
    });
  }
  for (let i = 0; i < count; i++) {
    next.set(start + i, { input: input.id, channel: first + i });
  }
  if (!input.reordering) {
    const isMoved = output.map.some(
      (source, i) =>
        !next.has(i) &&
        source?.input === input.id &&
        source.channel - i !== first - start,
    );
    if (isMoved) {
      return {
        reason: `The channels of ${input.name} can't be reordered, and others are already mapped differently.`,
      };
    }
  }
  return toPlan(output, next);
}

/** Unmaps an output channel, optionally also the ones after it that are mapped 1:1. */
export function planUnmapping(
  inputs: InputView[],
  output: OutputView,
  channel: number,
  following: boolean,
): Plan {
  const source = output.map[channel];
  const next = new Map<number, Source>();
  let i = 0;
  do {
    release(output, channel + i, inputs).forEach((it) => next.set(it, null));
    i++;
  } while (
    following &&
    source &&
    matches(output.map[channel + i], source.input, source.channel + i)
  );
  return toPlan(output, next);
}
