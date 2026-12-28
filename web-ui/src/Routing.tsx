/*
 * The routing matrix: receivers are rows, senders are columns, both grouped by device. Only what is
 * visible is rendered, so its size doesn't matter much.
 */
import {
  createMemo,
  createSignal,
  For,
  onCleanup,
  onMount,
  Show,
} from "solid-js";
import { connect, disconnect } from "./actions";
import { byName, fullName, nameOf, state } from "./state";
import type { ReceiverView } from "./types/ReceiverView";
import type { RouteView } from "./types/RouteView";
import type { SenderView } from "./types/SenderView";

const CELL = 28;
/** Rendered beyond the visible area. */
const OVERSCAN = 4;

type Endpoint = SenderView | ReceiverView;

/**
 * A row or column is identified by a string, which makes for stable elements: `device/<id>` for the
 * heading of a device and `<id>` for a sender or receiver.
 */
const DEVICE = "device/";
const deviceOf = (key: string) =>
  key.startsWith(DEVICE) ? key.slice(DEVICE.length) : null;

const [collapsedRows, setCollapsedRows] = createSignal(new Set<string>());
const [collapsedColumns, setCollapsedColumns] = createSignal(new Set<string>());
const [rowFilter, setRowFilter] = createSignal("");
const [columnFilter, setColumnFilter] = createSignal("");
const [format, setFormat] = createSignal("");

const toggled = (all: Set<string>, id: string) => {
  const next = new Set(all);
  if (!next.delete(id)) {
    next.add(id);
  }
  return next;
};

/** The rows or columns, and the senders or receivers of each device among them. */
function lines(
  endpoints: Endpoint[],
  filter: string,
  collapsed: Set<string>,
): { keys: string[]; members: Map<string, string[]> } {
  const words = filter.toLowerCase().split(/\s+/).filter(Boolean);
  const devices = new Map<string, Endpoint[]>();
  for (const endpoint of endpoints) {
    const name = fullName(endpoint).toLowerCase();
    if (
      (format() && endpoint.format && endpoint.format !== format()) ||
      !words.every((word) => name.includes(word))
    ) {
      continue;
    }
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
  const members = new Map<string, string[]>();
  for (const [device, endpoints] of sorted) {
    const ids = endpoints.sort(byName).map((it) => it.id);
    members.set(device, ids);
    keys.push(DEVICE + device);
    if (!collapsed.has(device)) {
      keys.push(...ids);
    }
  }
  return { keys, members };
}

const deviceName = (id: string) => {
  const device = state.devices[id];
  return device ? nameOf(device) : id.slice(0, 8);
};

/** The sender that a crosspoint of a route belongs to. */
const shownSender = (route: RouteView) =>
  route.state === "connected" || route.state === "external"
    ? route.senderId
    : (route.targetId ?? route.senderId);

function warningOf(it: Endpoint): string | null {
  return it.fault ? `Faulty: ${it.fault}` : it.error;
}

type CellState = { class: string; symbol: string; hint: string };

function cellState(sender: SenderView, receiver: ReceiverView): CellState {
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
      default:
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
        return { class: "connected", symbol: "✓", hint: "Connected" };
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
  if (route?.state === "pending") {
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
  const rowIndex = createMemo(
    () => new Map(rows().keys.map((key, i) => [key, i])),
  );
  const columnIndex = createMemo(
    () => new Map(columns().keys.map((key, i) => [key, i])),
  );
  const top = (row: string) => `${(rowIndex().get(row) ?? 0) * CELL}px`;
  const left = (column: string) =>
    `${(columnIndex().get(column) ?? 0) * CELL}px`;

  let viewport!: HTMLDivElement;
  const [area, setArea] = createSignal({ x: 0, y: 0, width: 0, height: 0 });
  const measure = () =>
    setArea({
      x: viewport.scrollLeft,
      y: viewport.scrollTop,
      width: viewport.clientWidth,
      height: viewport.clientHeight,
    });
  onMount(() => {
    const observer = new ResizeObserver(measure);
    observer.observe(viewport);
    onCleanup(() => observer.disconnect());
  });
  const visible = (keys: string[], offset: number, size: number) =>
    keys.slice(
      Math.max(0, Math.floor(offset / CELL) - OVERSCAN),
      Math.ceil((offset + size) / CELL) + OVERSCAN,
    );
  const visibleRows = createMemo(() =>
    visible(rows().keys, area().y, area().height),
  );
  const visibleColumns = createMemo(() =>
    visible(columns().keys, area().x, area().width),
  );

  const [hover, setHover] = createSignal<{
    row: string;
    column: string;
  } | null>(null);

  /** The routes between two lines of which at least one is a device. */
  const routesBetween = (row: string, column: string) => {
    const device = deviceOf(row);
    const receivers = device ? (rows().members.get(device) ?? []) : [row];
    const sendingDevice = deviceOf(column);
    return receivers
      .map((id) => state.routes[id])
      .filter((route) => {
        const sender = route && shownSender(route);
        return (
          sender &&
          (sendingDevice
            ? state.senders[sender]?.deviceId === sendingDevice
            : sender === column)
        );
      });
  };

  const info = () => {
    const at = hover();
    const receiver = at && state.receivers[at.row];
    const sender = at && state.senders[at.column];
    if (!receiver || !sender) {
      return null;
    }
    return { sender, receiver, hint: cellState(sender, receiver).hint };
  };

  const formats = createMemo(() => [
    ...new Set(
      [...Object.values(state.receivers), ...Object.values(state.senders)]
        .map((it) => it.format)
        .filter((it) => it !== null),
    ),
  ]);

  const headingToggle = (kind: "row" | "column", device: string) =>
    (kind === "row" ? setCollapsedRows : setCollapsedColumns)((all) =>
      toggled(all, device),
    );

  const EndpointHeading = (props: { it: Endpoint | undefined }) => (
    <Show when={props.it}>
      {(it) => (
        <>
          <span
            class="dot"
            classList={{
              on: it().active === true,
              problem: !!warningOf(it()),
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
      it.summary,
      it.active === false ? "Inactive" : null,
      warningOf(it),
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
      <div
        class="matrix"
        ref={viewport}
        onScroll={measure}
        onMouseLeave={() => setHover(null)}
        style={{
          "--cell": `${CELL}px`,
          "--rows": rows().keys.length,
          "--columns": columns().keys.length,
        }}
      >
        <div class="corner">
          <span class="senders">Senders</span>
          <span class="receivers">Receivers</span>
        </div>
        <div class="column-headings">
          <For each={visibleColumns()}>
            {(key) => {
              const device = deviceOf(key);
              const sender = () => state.senders[key];
              return (
                <div
                  class="heading"
                  classList={{
                    device: !!device,
                    hover: hover()?.column === key,
                  }}
                  style={{ left: left(key) }}
                  title={device ? deviceName(device) : tooltip(sender())}
                >
                  <Show
                    when={device}
                    fallback={<EndpointHeading it={sender()} />}
                  >
                    {(id) => (
                      <button
                        aria-expanded={!collapsedColumns().has(id())}
                        onClick={() => headingToggle("column", id())}
                      >
                        <span class="chevron" />
                        <span class="name">{deviceName(id())}</span>
                      </button>
                    )}
                  </Show>
                </div>
              );
            }}
          </For>
        </div>
        <div class="row-headings">
          <For each={visibleRows()}>
            {(key) => {
              const device = deviceOf(key);
              const receiver = () => state.receivers[key];
              return (
                <div
                  class="heading"
                  classList={{ device: !!device, hover: hover()?.row === key }}
                  style={{ top: top(key) }}
                  title={device ? deviceName(device) : tooltip(receiver())}
                >
                  <Show
                    when={device}
                    fallback={
                      <>
                        <EndpointHeading it={receiver()} />
                        <Show when={state.routes[key]?.state === "external"}>
                          <span
                            class="tag"
                            title="Receives something that is not a sender in the registry"
                          >
                            external
                          </span>
                        </Show>
                      </>
                    }
                  >
                    {(id) => (
                      <button
                        aria-expanded={!collapsedRows().has(id())}
                        onClick={() => headingToggle("row", id())}
                      >
                        <span class="chevron" />
                        <span class="name">{deviceName(id())}</span>
                      </button>
                    )}
                  </Show>
                </div>
              );
            }}
          </For>
        </div>
        <div class="cells">
          {/* what is hovered may be gone or filtered out */}
          <Show when={rowIndex().has(hover()?.row ?? "")}>
            <div class="band row" style={{ top: top(hover()?.row ?? "") }} />
          </Show>
          <Show when={columnIndex().has(hover()?.column ?? "")}>
            <div
              class="band column"
              style={{ left: left(hover()?.column ?? "") }}
            />
          </Show>
          <For each={visibleRows()}>
            {(row) => (
              <For each={visibleColumns()}>
                {(column) => {
                  const position = () => ({ top: top(row), left: left(column) });
                  const enter = () => setHover({ row, column });
                  if (deviceOf(row) || deviceOf(column)) {
                    // with everything expanded, the crosspoints are what to look at
                    const count = createMemo(() => {
                      const hidden =
                        collapsedRows().has(deviceOf(row) ?? "") ||
                        collapsedColumns().has(deviceOf(column) ?? "");
                      return hidden ? routesBetween(row, column).length : 0;
                    });
                    return (
                      <div
                        class="cell group"
                        style={position()}
                        onMouseEnter={enter}
                      >
                        {count() || ""}
                      </div>
                    );
                  }
                  const cell = createMemo(() => {
                    const sender = state.senders[column];
                    const receiver = state.receivers[row];
                    return sender && receiver
                      ? cellState(sender, receiver)
                      : null;
                  });
                  const label = () => {
                    const sender = state.senders[column];
                    const receiver = state.receivers[row];
                    return sender && receiver
                      ? `${fullName(sender)} to ${fullName(receiver)}. ${cell()?.hint}`
                      : "";
                  };
                  return (
                    <button
                      class={`cell ${cell()?.class ?? ""}`}
                      style={position()}
                      title={cell()?.hint}
                      aria-label={label()}
                      aria-pressed={cell()?.class.startsWith("connected")}
                      onMouseEnter={enter}
                      onFocus={enter}
                      onClick={() => {
                        const sender = state.senders[column];
                        const receiver = state.receivers[row];
                        if (sender && receiver) {
                          onCellClick(sender, receiver);
                        }
                      }}
                    >
                      {cell()?.symbol}
                    </button>
                  );
                }}
              </For>
            )}
          </For>
        </div>
      </div>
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
