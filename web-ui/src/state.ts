/*
 * What the backend publishes in worterbuch. It is read-only here, changes are requested via REST.
 */
import { createSignal } from "solid-js";
import { createStore, produce, reconcile } from "solid-js/store";
import { connect, type Value, type Worterbuch } from "worterbuch-js";
import { fetchToken } from "./api";
import type { DeviceView } from "./types/DeviceView";
import type { MappingView } from "./types/MappingView";
import type { NodeView } from "./types/NodeView";
import type { ReceiverView } from "./types/ReceiverView";
import type { RegistryView } from "./types/RegistryView";
import type { RouteView } from "./types/RouteView";
import type { SenderView } from "./types/SenderView";
import type { StatusView } from "./types/StatusView";
import type { PresetView } from "./types/PresetView";
import type { SwitchView } from "./types/SwitchView";
import type { Settings } from "./types/Settings";

type ById<T> = Record<string, T>;

export type State = {
  registry: RegistryView | null;
  settings: Settings | null;
  nodes: ById<NodeView>;
  devices: ById<DeviceView>;
  senders: ById<SenderView>;
  receivers: ById<ReceiverView>;
  /** by receiver */
  routes: ById<RouteView>;
  /** The channel mappings by device, only of those that offer it. */
  mappings: ById<MappingView>;
  /** By sender or receiver, only of those whose device reports it. */
  statuses: ById<StatusView>;
  /** Connections that are changed together, only those that are not completed. */
  switches: ById<SwitchView>;
  presets: ById<PresetView>;
};

const empty = (): State => ({
  registry: null,
  settings: null,
  nodes: {},
  devices: {},
  senders: {},
  receivers: {},
  routes: {},
  mappings: {},
  statuses: {},
  switches: {},
  presets: {},
});

const COLLECTIONS = [
  "nodes",
  "devices",
  "senders",
  "receivers",
  "routes",
  "mappings",
  "statuses",
  "switches",
  "presets",
] as const;

const [state, setState] = createStore<State>(empty());
const [online, setOnline] = createSignal(false);
export { online, state };

type Change = { key: string; value?: unknown };

/** Applies a change to a plain object or to the draft of the store. */
function apply(target: State, { key, value }: Change, set: Setter) {
  const [, section, name, id] = key.split("/");
  if (section === "config") {
    if (name === "settings") {
      set(target, "settings", value ?? null);
    }
  } else if (name === "registry") {
    set(target, "registry", value ?? null);
  } else {
    const collection = COLLECTIONS.find((it) => it === name);
    if (collection && id) {
      set(target[collection], id, value);
    }
  }
}

type Setter = (target: object, key: string, value: unknown) => void;

const assign: Setter = (target, key, value) => {
  const record = target as Record<string, unknown>;
  if (value === undefined) {
    delete record[key];
  } else {
    record[key] = value;
  }
};

const RETRY_MS = 1000;

async function open(): Promise<Worterbuch> {
  const { protocol, host } = window.location;
  const token = await fetchToken();
  return connect(
    `${protocol === "https:" ? "wss" : "ws"}://${host}/ws`,
    token,
  );
}

/** Keeps the state up to date for as long as the page is open. */
export function start() {
  const retry = () => {
    setOnline(false);
    setTimeout(start, RETRY_MS);
  };
  open()
    .then((wb) => {
      wb.onclose = retry;
      let initial = true;
      wb.pSubscribe<Value>(
        "nmouse/#",
        (event) => {
          const changes: Change[] = [
            ...(event.deleted ?? []).map(({ key }) => ({ key })),
            ...(event.keyValuePairs ?? []),
          ];
          if (initial) {
            // replaces what was known before the connection was lost
            initial = false;
            const next = empty();
            changes.forEach((change) => apply(next, change, assign));
            setState(reconcile(next));
            setOnline(true);
          } else {
            setState(
              produce((draft) =>
                changes.forEach((change) => apply(draft, change, assign)),
              ),
            );
          }
        },
        false,
      );
    })
    .catch((e) => {
      console.error("Could not connect to the backend:", e);
      retry();
    });
}

const collator = new Intl.Collator(undefined, {
  numeric: true,
  sensitivity: "base",
});

export const compareNames = (a: string, b: string) => collator.compare(a, b);

/** The label of a resource. They may be empty and don't have to be unique. */
export const nameOf = (it: { id: string; label: string }) =>
  it.label.trim() || it.id.slice(0, 8);

export function byName(
  a: { id: string; label: string },
  b: { id: string; label: string },
) {
  return collator.compare(nameOf(a), nameOf(b)) || a.id.localeCompare(b.id);
}

/** Senders or receivers of a device: those without a group first, then by group and role. */
export function byGroup(
  a: SenderView | ReceiverView,
  b: SenderView | ReceiverView,
) {
  if (a.group && b.group) {
    return (
      collator.compare(a.group.name, b.group.name) ||
      a.group.id.localeCompare(b.group.id) ||
      collator.compare(a.group.role, b.group.role) ||
      byName(a, b)
    );
  }
  return Number(!!a.group) - Number(!!b.group) || byName(a, b);
}

/** The name of a sender or receiver including that of its device. */
export function fullName(it: {
  id: string;
  label: string;
  deviceId: string;
}): string {
  const device = state.devices[it.deviceId];
  return device ? `${nameOf(it)} @ ${nameOf(device)}` : nameOf(it);
}
