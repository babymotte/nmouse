/*
 * The routing matrix: receivers are rows, senders are columns, both grouped by device and by the
 * natural groups within it.
 */
import { createMemo, createSignal, For, Show } from "solid-js";
import { connect, disconnect } from "./actions";
import { markOf, toggle } from "./draft";
import { problemOf } from "./health";
import Matrix, {
  type Cell,
  type Heading,
  type Lines,
  type Position,
} from "./Matrix";
import { byGroup, byName, fullName, nameOf, state } from "./state";
import Switches, {
  draft,
  formatTime,
  isAboutToSwitch,
  plannedFor,
  setDraft,
} from "./Switches";
import type { ReceiverView } from "./types/ReceiverView";
import type { RouteView } from "./types/RouteView";
import type { SenderView } from "./types/SenderView";

type Endpoint = SenderView | ReceiverView;

const [collapsedRows, setCollapsedRows] = createSignal(new Set<string>());
const [collapsedColumns, setCollapsedColumns] = createSignal(new Set<string>());
const [rowFilter, setRowFilter] = createSignal("");
const [columnFilter, setColumnFilter] = createSignal("");
const [format, setFormat] = createSignal("");

/**
 * Whether the groups of a device tell its senders or receivers apart. They don't if there is only
 * one that all of them belong to.
 */
const hasGroups = (endpoints: Endpoint[]) =>
  endpoints.some((it) => it.group?.id !== endpoints[0].group?.id);

function lines(
  endpoints: Endpoint[],
  filter: string,
  collapsed: Set<string>,
): Lines {
  const words = filter.toLowerCase().split(/\s+/).filter(Boolean);
  const isShown = (it: Endpoint) => {
    const name = `${fullName(it)} ${groupName(it)}`.toLowerCase();
    return (
      (!format() || !it.format || it.format === format()) &&
      words.every((word) => name.includes(word))
    );
  };
  const devices = new Map<string, Endpoint[]>();
  for (const endpoint of endpoints) {
    const members = devices.get(endpoint.deviceId);
    if (members) {
      members.push(endpoint);
    } else {
      devices.set(endpoint.deviceId, [endpoint]);
    }
  }
  const sorted = [...devices].sort(([a], [b]) =>
    byName(
      state.devices[a] ?? { id: a, label: "" },
      state.devices[b] ?? { id: b, label: "" },
    ),
  );
  const keys: string[] = [];
  const headings: Lines["headings"] = new Map();
  const inGroup: Lines["grouped"] = new Set();
  const add = (key: string, heading: Omit<Heading, "members">) => {
    const added = { ...heading, members: [] as string[] };
    keys.push(key);
    headings.set(key, added);
    return added;
  };
  for (const [device, all] of sorted) {
    const shown = all.filter(isShown).sort(byGroup);
    if (shown.length === 0) {
      continue;
    }
    const heading = add(`device/${device}`, {
      id: device,
      name: deviceName(device),
      isGroup: false,
    });
    heading.members.push(...shown.map((it) => it.id));
    if (collapsed.has(device)) {
      continue;
    }
    const grouped = hasGroups(all);
    let current: Heading | null = null;
    for (const { id, group } of shown) {
      if (grouped && group) {
        if (current?.id !== group.id) {
          current = add(`group/${device}/${group.id}`, {
            id: group.id,
            name: group.name,
            isGroup: true,
          });
        }
        current.members.push(id);
        inGroup.add(id);
      }
      if (!current || !collapsed.has(current.id)) {
        keys.push(id);
      }
    }
  }
  return { keys, headings, grouped: inGroup };
}

const deviceName = (id: string) => {
  const device = state.devices[id];
  return device ? nameOf(device) : id.slice(0, 8);
};

const groupName = (it: Endpoint) =>
  it.group ? `${it.group.name}: ${it.group.role}` : "";

/** The sender that a crosspoint of a route belongs to. */
const shownSender = (route: RouteView) =>
  route.state === "connected" || route.state === "external"
    ? route.senderId
    : (route.targetId ?? route.senderId);

function warningOf(it: Endpoint): string | null {
  return it.fault ? `Faulty: ${it.fault}` : it.error;
}

/** The sender that a receiver is connected to in a way that doesn't have to be renewed. */
const currentSender = (receiver: ReceiverView) => {
  const route = state.routes[receiver.id];
  return route && !route.stale ? route.senderId : null;
};

/** A crosspoint including what is going to happen to it. */
function markedCell(sender: SenderView, receiver: ReceiverView): Cell {
  const cell = cellState(sender, receiver);
  const markWith = (
    changes: Parameters<typeof markOf>[0] | null | undefined,
    symbol: string | null,
    when: string,
  ): Cell | null => {
    const current = currentSender(receiver);
    const mark =
      changes && markOf(changes, receiver.id, sender.id, current);
    return mark
      ? {
          class: cell.class,
          mark,
          symbol: symbol ?? (mark === "connect" ? "+" : "−"),
          hint: `To be ${mark}ed ${when}. ${cell.hint}`.trim(),
        }
      : null;
  };
  const collected = markWith(draft(), null, "with the other changes");
  if (collected) {
    return collected;
  }
  const planned = plannedFor(receiver.id);
  const when = planned?.at ? `at ${formatTime(planned.at)}` : "now";
  return markWith(planned?.changes, "⏲", when) ?? cell;
}

function cellState(sender: SenderView, receiver: ReceiverView): Cell {
  const route = state.routes[receiver.id];
  if (route && shownSender(route) === sender.id) {
    switch (route.state) {
      case "pending":
        return { class: "pending", symbol: "⋯", hint: "Changing …" };
      case "unconfirmed":
        return {
          class: "warn",
          symbol: "?",
          hint: "The device accepted the change, but the registry didn't report it.",
        };
      case "failed":
        return { class: "failed", symbol: "!", hint: route.error ?? "Failed" };
      case "waiting":
        return {
          class: "warn",
          symbol: "⏲",
          hint: "To be connected when the sender is available.",
        };
      default: {
        if (route.stale) {
          return {
            class: "connected warn",
            symbol: "↻",
            hint: "Outdated: the sender's address changed since. Click to connect again.",
          };
        }
        if (sender.active === false) {
          return {
            class: "connected warn",
            symbol: "✓",
            hint: "Connected, but the sender is inactive.",
          };
        }
        const problem = problemOf(receiver.id);
        if (problem) {
          return {
            class: problem.isSevere ? "connected failed" : "connected warn",
            symbol: problem.isSevere ? "!" : "✓",
            hint: `Connected. ${problem.text}`,
          };
        }
        return { class: "connected", symbol: "✓", hint: "Connected" };
      }
    }
  }
  const reason = receiver.incompatible[sender.signature];
  if (reason) {
    return { class: "incompatible", symbol: "", hint: reason };
  }
  return { class: "", symbol: "", hint: "" };
}

function onCellClick(sender: SenderView, receiver: ReceiverView) {
  const route = state.routes[receiver.id];
  const changes = draft();
  if (changes) {
    const current = currentSender(receiver);
    if (sender.id === current || !receiver.incompatible[sender.signature]) {
      setDraft(toggle(changes, receiver.id, sender.id, current));
    }
    return;
  }
  if (route?.state === "pending" || isAboutToSwitch(receiver.id)) {
    return;
  }
  const waiting = route?.state === "waiting" && route.targetId === sender.id;
  if (waiting || (route?.senderId === sender.id && !route.stale)) {
    void disconnect(receiver);
  } else if (!receiver.incompatible[sender.signature]) {
    void connect(sender, receiver);
  }
}

export default function Routing() {
  const rows = createMemo(() =>
    lines(Object.values(state.receivers), rowFilter(), collapsedRows()),
  );
  const columns = createMemo(() =>
    lines(Object.values(state.senders), columnFilter(), collapsedColumns()),
  );
  const [hover, setHover] = createSignal<Position | null>(null);

  const endpoints = ({ row, column }: Position) => {
    const receiver = state.receivers[row];
    const sender = state.senders[column];
    return sender && receiver ? { sender, receiver } : null;
  };
  const cell = (at: Position) => {
    const it = endpoints(at);
    return it && markedCell(it.sender, it.receiver);
  };
  const info = () => {
    const at = hover();
    const it = at && endpoints(at);
    return it && { ...it, hint: markedCell(it.sender, it.receiver).hint };
  };

  const formats = createMemo(() => [
    ...new Set(
      [...Object.values(state.receivers), ...Object.values(state.senders)]
        .map((it) => it.format)
        .filter((it) => it !== null),
    ),
  ]);

  const EndpointHeading = (props: { it: Endpoint | undefined }) => (
    <Show when={props.it}>
      {(it) => (
        <>
          <span
            class="dot"
            classList={{
              on: it().active === true,
              problem: !!(warningOf(it()) ?? problemOf(it().id)),
              severe: problemOf(it().id)?.isSevere,
            }}
          />
          <span class="name">{nameOf(it())}</span>
        </>
      )}
    </Show>
  );

  const tooltip = (it: Endpoint | undefined) =>
    it &&
    [
      fullName(it),
      groupName(it),
      it.summary,
      it.active === false ? "Inactive" : null,
      warningOf(it),
      problemOf(it.id)?.text,
    ]
      .filter(Boolean)
      .join("\n");

  return (
    <div class="routing">
      <div class="toolbar">
        <input
          type="search"
          placeholder="Filter senders"
          aria-label="Filter senders"
          value={columnFilter()}
          onInput={(e) => setColumnFilter(e.currentTarget.value)}
        />
        <input
          type="search"
          placeholder="Filter receivers"
          aria-label="Filter receivers"
          value={rowFilter()}
          onInput={(e) => setRowFilter(e.currentTarget.value)}
        />
        <select
          aria-label="Format"
          value={format()}
          onChange={(e) => setFormat(e.currentTarget.value)}
        >
          <option value="">All formats</option>
          <For each={formats()}>{(it) => <option value={it}>{it}</option>}</For>
        </select>
        <button
          aria-pressed={draft() !== null}
          title="Collect several changes and make them at exactly the same time, now or later"
          disabled={draft() !== null}
          onClick={() => setDraft({})}
        >
          Switch together …
        </button>
        <p class="crosspoint-info">
          <Show
            when={info()}
            fallback={
              <span class="faint">
                Click a crosspoint to connect or disconnect it.
              </span>
            }
          >
            {(it) => (
              <>
                {fullName(it().sender)} → {fullName(it().receiver)}{" "}
                <span class="faint">{it().hint || it().sender.summary}</span>
              </>
            )}
          </Show>
        </p>
      </div>
      <Switches />
      <Matrix
        rows={{
          title: "Receivers",
          lines: rows(),
          collapsed: collapsedRows(),
          setCollapsed: setCollapsedRows,
          heading: (id) => (
            <>
              <EndpointHeading it={state.receivers[id]} />
              <Show when={state.routes[id]?.state === "external"}>
                <span
                  class="tag"
                  title="Receives something that is not a sender in the registry"
                >
                  external
                </span>
              </Show>
            </>
          ),
          tooltip: (id) => tooltip(state.receivers[id]),
        }}
        columns={{
          title: "Senders",
          lines: columns(),
          collapsed: collapsedColumns(),
          setCollapsed: setCollapsedColumns,
          heading: (id) => <EndpointHeading it={state.senders[id]} />,
          tooltip: (id) => tooltip(state.senders[id]),
        }}
        cell={cell}
        label={(at) => {
          const it = endpoints(at);
          return it ? `${fullName(it.sender)} to ${fullName(it.receiver)}` : "";
        }}
        connectedTo={(id) => state.routes[id] && shownSender(state.routes[id])}
        onClick={(at) => {
          const it = endpoints(at);
          if (it) {
            onCellClick(it.sender, it.receiver);
          }
        }}
        onHover={setHover}
      />
      <Show when={rows().keys.length === 0 || columns().keys.length === 0}>
        <p class="empty">
          {rows().keys.length === 0 && columns().keys.length === 0
            ? "There are no senders or receivers to show."
            : rows().keys.length === 0
              ? "There are no receivers to show."
              : "There are no senders to show."}
        </p>
      </Show>
    </div>
  );
}
