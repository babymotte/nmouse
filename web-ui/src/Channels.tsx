/*
 * The channel mapping of a device (IS-08): its output channels are rows, the input channels they can
 * get are columns. There is one page for the channels the device uses itself and one for those it
 * sends, or else the matrix would be large and mostly consist of impossible crosspoints.
 */
import { useNavigate, useParams } from "@solidjs/router";
import { createEffect, createMemo, createSignal, For, Show } from "solid-js";
import { changeMapping, refreshMapping } from "./api";
import { showError } from "./feedback";
import {
  isMapped,
  planMapping,
  planUnmapping,
  portsOf,
  type Direction,
} from "./mapping";
import Matrix, { type Cell, type Lines, type Position } from "./Matrix";
import { byName, compareNames, fullName, nameOf, state } from "./state";
import type { ChannelChange } from "./types/ChannelChange";
import type { InputView } from "./types/InputView";
import type { MappingView } from "./types/MappingView";
import type { OutputView } from "./types/OutputView";

/** Until the new state has certainly arrived, or else the old one would be shown for a moment. */
const SETTLE_MS = 200;

/** What the user chose on a page, kept while visiting others. */
function createView() {
  const [collapsedRows, setCollapsedRows] = createSignal(new Set<string>());
  const [collapsedColumns, setCollapsedColumns] = createSignal(
    new Set<string>(),
  );
  /** For receivers or senders. The device's own channels are few or merely numbered. */
  const [filter, setFilter] = createSignal("");
  return {
    collapsedRows,
    setCollapsedRows,
    collapsedColumns,
    setCollapsedColumns,
    filter,
    setFilter,
  };
}

const views: Record<Direction, ReturnType<typeof createView>> = {
  inputs: createView(),
  outputs: createView(),
};
/** Shown on both pages. */
const [lastDevice, setLastDevice] = createSignal<string>();
/** The ongoing changes by device, output and channel. */
const [pending, setPending] = createSignal(new Map<string, ChannelChange>());

type Port = InputView | OutputView;
type Channel<T> = { port: T; index: number };

const channelKey = (port: Port, index: number) => `${port.id}:${index}`;
const channelName = (port: Port, index: number) =>
  port.channels[index]?.trim() || `Channel ${index + 1}`;
const fullChannelName = (port: Port, index: number) =>
  `${port.name} / ${channelName(port, index)}`;

/** The sender whose stream an input has the channels of. */
export function senderOf(input: InputView) {
  const id = input.receiverId && state.routes[input.receiverId]?.senderId;
  return id ? state.senders[id] : undefined;
}

function inputName(input: InputView) {
  const sender = senderOf(input);
  return sender ? `${input.name} ← ${fullName(sender)}` : input.name;
}

/** The senders are only mentioned if the output isn't called the same. */
function outputName(output: OutputView) {
  const senders = output.senderIds
    .map((id) => state.senders[id])
    .filter((it) => it !== undefined)
    .map(nameOf)
    .filter((it) => it !== output.name);
  return [output.name, ...senders].join(" → ");
}

function lines<T extends Port>(
  device: string,
  ports: T[],
  name: (port: T) => string,
  filter: string,
  collapsed: Set<string>,
): Lines {
  const words = filter.toLowerCase().split(/\s+/).filter(Boolean);
  const result: Lines = { keys: [], headings: new Map(), grouped: new Set() };
  const sorted = [...ports].sort(
    (a, b) => compareNames(a.name, b.name) || a.id.localeCompare(b.id),
  );
  for (const port of sorted) {
    const title = name(port);
    const members = port.channels
      .map((_, i) => i)
      .filter((i) => {
        const text = `${title} ${channelName(port, i)}`.toLowerCase();
        return words.every((word) => text.includes(word));
      })
      .map((i) => channelKey(port, i));
    if (members.length > 0) {
      const id = `${device}/${port.id}`;
      result.keys.push(id);
      result.headings.set(id, { id, name: title, isGroup: false, members });
      if (!collapsed.has(id)) {
        result.keys.push(...members);
      }
    }
  }
  return result;
}

function channelsOf<T extends Port>(ports: T[]) {
  const channels = new Map<string, Channel<T>>();
  for (const port of ports) {
    port.channels.forEach((_, index) =>
      channels.set(channelKey(port, index), { port, index }),
    );
  }
  return channels;
}

async function change(device: string, changes: ChannelChange[]) {
  const key = (it: ChannelChange) => `${device}/${it.output}:${it.channel}`;
  setPending((all) => {
    const next = new Map(all);
    changes.forEach((it) => next.set(key(it), it));
    return next;
  });
  const done = () =>
    setPending((all) => {
      const next = new Map(all);
      changes.forEach((it) => next.delete(key(it)));
      return next;
    });
  try {
    await changeMapping(device, { changes });
    setTimeout(done, SETTLE_MS);
  } catch (e) {
    done();
    showError("Could not change the mapping", e);
  }
}

function Mapping(props: {
  mapping: MappingView;
  direction: Direction;
  onInfo: (it: Info) => void;
}) {
  const view = views[props.direction];
  const shown = createMemo(() => portsOf(props.mapping, props.direction));
  const device = () => props.mapping.deviceId;
  const rows = createMemo(() =>
    lines(
      device(),
      shown().outputs,
      outputName,
      props.direction === "outputs" ? view.filter() : "",
      view.collapsedRows(),
    ),
  );
  const columns = createMemo(() =>
    lines(
      device(),
      shown().inputs,
      inputName,
      props.direction === "inputs" ? view.filter() : "",
      view.collapsedColumns(),
    ),
  );
  const outputs = createMemo(() => channelsOf(props.mapping.outputs));
  const inputs = createMemo(() => channelsOf(props.mapping.inputs));
  const channels = (at: Position) => {
    const output = outputs().get(at.row);
    const input = inputs().get(at.column);
    return output && input ? { output, input } : null;
  };
  const pendingAt = (row: string) => pending().get(`${device()}/${row}`);

  const plan = (at: Position, following: boolean) => {
    const it = channels(at);
    if (!it) {
      return null;
    }
    const { output, input } = it;
    const all = props.mapping.inputs;
    return isMapped(output.port, output.index, input.port, input.index)
      ? planUnmapping(all, output.port, output.index, following)
      : planMapping(
          all,
          output.port,
          output.index,
          input.port,
          input.index,
          following,
        );
  };

  const cell = (at: Position): Cell | null => {
    const it = channels(at);
    if (!it) {
      return null;
    }
    const { output, input } = it;
    const mapped = isMapped(output.port, output.index, input.port, input.index);
    const change = pendingAt(at.row);
    const isTarget =
      change?.source?.input === input.port.id &&
      change.source.channel === input.index;
    if (change && (isTarget || (mapped && !change.source))) {
      return { class: "pending", symbol: "⋯", hint: "Changing …" };
    }
    const result = plan(at, false);
    const reason = result && "reason" in result ? result.reason : "";
    if (mapped) {
      return {
        class: "connected",
        symbol: "✓",
        hint: ["Mapped.", reason].filter(Boolean).join(" "),
      };
    }
    return reason
      ? { class: "incompatible", symbol: "", hint: reason }
      : { class: "", symbol: "", hint: "" };
  };

  const label = (at: Position) => {
    const it = channels(at);
    return it
      ? `${fullChannelName(it.input.port, it.input.index)} to ${fullChannelName(it.output.port, it.output.index)}`
      : "";
  };

  const onClick = (at: Position, extended: boolean) => {
    const result = plan(at, extended);
    if (!result || !("changes" in result) || result.changes.length === 0) {
      return;
    }
    const isBusy = result.changes.some((it) =>
      pendingAt(`${it.output}:${it.channel}`),
    );
    if (!isBusy) {
      void change(device(), result.changes);
    }
  };

  const onHover = (at: Position | null) =>
    props.onInfo(() => {
      const it = at && channels(at);
      return it
        ? {
            text: `${inputName(it.input.port)} / ${channelName(it.input.port, it.input.index)} → ${fullChannelName(it.output.port, it.output.index)}`,
            hint: cell(at)?.hint ?? "",
          }
        : null;
    });

  /** What an output channel gets, which may be out of sight. */
  const sourceName = (row: string) => {
    const it = outputs().get(row);
    const source = it?.port.map[it.index];
    if (!source) {
      return "nothing";
    }
    const input = inputs().get(`${source.input}:${source.channel}`);
    return input
      ? `${inputName(input.port)} / ${channelName(input.port, input.index)}`
      : `${source.input} / ${source.channel + 1}`;
  };

  return (
    <>
      <Matrix
        rows={{
          title: "To",
          lines: rows(),
          collapsed: view.collapsedRows(),
          setCollapsed: view.setCollapsedRows,
          heading: (key) => <ChannelHeading it={outputs().get(key)} />,
          tooltip: (key) => {
            const it = outputs().get(key);
            return it && `${fullChannelName(it.port, it.index)}\nGets ${sourceName(key)}`;
          },
        }}
        columns={{
          title: "From",
          lines: columns(),
          collapsed: view.collapsedColumns(),
          setCollapsed: view.setCollapsedColumns,
          heading: (key) => <ChannelHeading it={inputs().get(key)} />,
          tooltip: (key) => {
            const it = inputs().get(key);
            return it && fullChannelName(it.port, it.index);
          },
        }}
        cell={cell}
        label={label}
        connectedTo={(row) => {
          const it = outputs().get(row);
          const source = it?.port.map[it.index];
          return source && `${source.input}:${source.channel}`;
        }}
        onClick={onClick}
        onHover={onHover}
      />
      <Show when={rows().keys.length === 0 || columns().keys.length === 0}>
        <p class="empty">
          {shown().outputs.length === 0
            ? props.direction === "inputs"
              ? "This device has no channels of its own to map to."
              : "This device has no senders with channels that can be mapped."
            : "There are no channels to show."}
        </p>
      </Show>
    </>
  );
}

function ChannelHeading(props: { it: Channel<Port> | undefined }) {
  return (
    <span class="name">
      {props.it && channelName(props.it.port, props.it.index)}
    </span>
  );
}

type Info = () => { text: string; hint: string } | null;

const isTouch = window.matchMedia("(pointer: coarse)").matches;

export default function Channels(props: { direction: Direction }) {
  const view = views[props.direction];
  const filterName =
    props.direction === "inputs" ? "Filter receivers" : "Filter senders";
  const params = useParams<{ id?: string }>();
  const navigate = useNavigate();
  const [info, setInfo] = createSignal<Info>(() => null);
  const [refreshing, setRefreshing] = createSignal(false);
  const devices = createMemo(() =>
    Object.keys(state.mappings)
      .map((id) => state.devices[id])
      .filter((it) => it !== undefined)
      .sort(byName),
  );
  createEffect(() => params.id && setLastDevice(params.id));
  const selected = () => {
    const last = lastDevice();
    return (
      params.id ??
      (last && state.mappings[last] ? last : devices().at(0)?.id)
    );
  };
  const mapping = () => state.mappings[selected() ?? ""];
  const refresh = async (device: string) => {
    setRefreshing(true);
    await refreshMapping(device).catch((e) =>
      showError("Could not read the mapping", e),
    );
    setRefreshing(false);
  };
  return (
    <div class="routing">
      <div class="toolbar">
        <select
          aria-label="Device"
          onChange={(e) => 
            navigate(`/${props.direction}/${e.currentTarget.value}`)
          }
        >
          <For each={devices()}>
            {(it) => (
              <option value={it.id} selected={it.id === selected()}>
                {nameOf(it)}
              </option>
            )}
          </For>
        </select>
        <input
          type="search"
          placeholder={filterName}
          aria-label={filterName}
          value={view.filter()}
          onInput={(e) => view.setFilter(e.currentTarget.value)}
        />
        <button
          disabled={!mapping() || refreshing()}
          title="Reads the mapping again, in case the device didn't report a change"
          onClick={() => refresh(mapping().deviceId)}
        >
          Refresh
        </button>
        <p class="crosspoint-info">
          <Show
            when={info()()}
            fallback={
              <span class="faint">
                {isTouch
                  ? "Tap a crosspoint to map or unmap it, hold it to include the channels after it."
                  : "Click a crosspoint to map or unmap it, Shift-click to include the channels after it."}
              </span>
            }
          >
            {(it) => (
              <>
                {it().text} <span class="faint">{it().hint}</span>
              </>
            )}
          </Show>
        </p>
      </div>
      <Show
        when={mapping()}
        fallback={
          <p class="empty">
            {params.id
              ? "This device doesn't offer channel mapping."
              : "There are no devices that offer channel mapping (IS-08)."}
          </p>
        }
      >
        {(it) => (
          <Show
            when={it().error === null}
            fallback={<p class="empty problem">{it().error}</p>}
          >
            <Mapping
              mapping={it()}
              direction={props.direction}
              onInfo={(info) => setInfo(() => info)}
            />
          </Show>
        )}
      </Show>
    </div>
  );
}
