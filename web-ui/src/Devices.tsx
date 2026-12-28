import { A, useParams } from "@solidjs/router";
import { createMemo, createSignal, For, Show, type JSX } from "solid-js";
import { disconnect } from "./actions";
import { changeSender, fetchResource, resetStatus } from "./api";
import { confirm, showError } from "./feedback";
import {
  countersOf,
  DOMAIN,
  hasHistory,
  HEALTH,
  problemOf,
} from "./health";
import { directionOf } from "./mapping";
import { byGroup, byName, fullName, nameOf, state } from "./state";
import type { Health as HealthValue } from "./types/Health";
import type { DeviceView } from "./types/DeviceView";
import type { LegView } from "./types/LegView";
import type { NodeView } from "./types/NodeView";
import type { ReceiverView } from "./types/ReceiverView";
import type { RouteView } from "./types/RouteView";
import type { SenderView } from "./types/SenderView";

const CONTROL: Record<DeviceView["control"], string> = {
  available: "",
  unreachable: "Unreachable",
  none: "No connection management",
};

const address = (leg: LegView) =>
  leg.destinationIp ? `${leg.destinationIp}:${leg.destinationPort ?? "?"}` : "–";

function Row(props: { name: string; children: JSX.Element }) {
  return (
    <>
      <dt>{props.name}</dt>
      <dd>{props.children}</dd>
    </>
  );
}

function Group(props: { it: SenderView | ReceiverView }) {
  return (
    <Show when={props.it.group}>
      {(group) => (
        <Row name="Group">
          {group().name} <span class="faint">as {group().role}</span>
        </Row>
      )}
    </Show>
  );
}

function Problem(props: { text: string | null }) {
  return (
    <Show when={props.text}>
      <p class="problem">{props.text}</p>
    </Show>
  );
}

/** The resource as the registry has it, loaded when opened. */
function Raw(props: { kind: string; id: string }) {
  const [json, setJson] = createSignal("");
  const load = () =>
    fetchResource(props.kind, props.id)
      .then((it) => setJson(JSON.stringify(it, null, 2)))
      .catch((e) => setJson(String(e)));
  return (
    <details onToggle={(e) => e.currentTarget.open && load()}>
      <summary>NMOS resource</summary>
      <pre>{json()}</pre>
    </details>
  );
}

function Activity(props: { active: boolean | null }) {
  return (
    <span class="tag" classList={{ on: props.active === true }}>
      {props.active === null
        ? "state unknown"
        : props.active
          ? "active"
          : "inactive"}
    </span>
  );
}

const healthClass = (health: HealthValue) => ({
  on: health === "healthy",
  warn: health === "partiallyHealthy",
  severe: health === "unhealthy",
});

/** What the device reports about a sender or receiver, if it does. */
function Health(props: { it: SenderView | ReceiverView }) {
  const [busy, setBusy] = createSignal(false);
  const reset = async () => {
    setBusy(true);
    await resetStatus(props.it.id).catch((e) =>
      showError(`Could not reset the status of ${fullName(props.it)}`, e),
    );
    setBusy(false);
  };
  return (
    <Show when={state.statuses[props.it.id]}>
      {(status) => (
        <section class="health">
          <h4>
            Health{" "}
            <span class="tag" classList={healthClass(status().health)}>
              {HEALTH[status().health]}
            </span>
            <Show when={hasHistory(status())}>
              <button
                disabled={busy()}
                title="Resets the messages and counters"
                onClick={reset}
              >
                Reset
              </button>
            </Show>
          </h4>
          <dl>
            <For
              each={status().domains.filter((it) => it.health !== "inactive")}
            >
              {(it) => (
                <Row name={DOMAIN[it.domain]}>
                  <span
                    classList={{
                      problem: it.health === "partiallyHealthy",
                      "severe-text": it.health === "unhealthy",
                    }}
                  >
                    {HEALTH[it.health]}
                  </span>
                  <Show when={it.transitions > 0}>
                    <span
                      class="faint"
                      title="How often the status got worse since the last reset"
                    >
                      , got worse {it.transitions}×
                    </span>
                  </Show>
                  <Show
                    when={
                      it.domain === "synchronization" &&
                      it.health !== "notUsed" &&
                      status().synchronizationSource
                    }
                  >
                    {(source) => <div class="faint">{source()}</div>}
                  </Show>
                  <Show when={it.message}>
                    <div class="faint">{it.message}</div>
                  </Show>
                </Row>
              )}
            </For>
            <For each={countersOf(status())}>
              {(it) => (
                <Row name={it.name}>
                  <span title={it.details}>{it.value}</span>
                </Row>
              )}
            </For>
          </dl>
        </section>
      )}
    </Show>
  );
}

function AddressForm(props: { sender: SenderView; close: () => void }) {
  // not reactive, so that an update doesn't overwrite what is being typed
  const legs = props.sender.legs.map((leg) => ({ ...leg }));
  const submit = async (e: SubmitEvent) => {
    e.preventDefault();
    const data = new FormData(e.currentTarget as HTMLFormElement);
    try {
      await changeSender(props.sender.id, {
        legs: legs.map((_, i) => ({
          destinationIp: String(data.get(`ip${i}`)).trim(),
          destinationPort: Number(data.get(`port${i}`)),
        })),
      });
      props.close();
    } catch (e) {
      showError(`Could not change ${fullName(props.sender)}`, e);
    }
  };
  return (
    <form class="address" onSubmit={submit}>
      <For each={legs}>
        {(leg, i) => (
          <div>
            <label>
              {legs.length > 1 ? `Address ${i() + 1}` : "Address"}
              <input
                name={`ip${i()}`}
                required
                placeholder="239.0.0.1"
                value={leg.destinationIp ?? ""}
              />
            </label>
            <label>
              Port
              <input
                name={`port${i()}`}
                type="number"
                min="1"
                max="65535"
                required
                value={leg.destinationPort ?? 5004}
              />
            </label>
          </div>
        )}
      </For>
      <div class="buttons">
        <button type="button" onClick={props.close}>
          Cancel
        </button>
        <button class="primary">Apply</button>
      </div>
    </form>
  );
}

function Sender(props: { sender: SenderView }) {
  const receivers = createMemo(() =>
    Object.values(state.routes)
      .filter((route) => route.senderId === props.sender.id)
      .map((route) => state.receivers[route.receiverId])
      .filter((it) => it !== undefined)
      .sort(byName),
  );
  const [editing, setEditing] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const toggle = async () => {
    const active = !props.sender.active;
    if (!active && receivers().length > 0) {
      const ok = await confirm(
        `Disable ${nameOf(props.sender)}?`,
        `${receivers().length} connected receiver(s) will lose their signal.`,
        "Disable",
      );
      if (!ok) {
        return;
      }
    }
    setBusy(true);
    await changeSender(props.sender.id, { active }).catch((e) =>
      showError(`Could not change ${fullName(props.sender)}`, e),
    );
    setBusy(false);
  };
  return (
    <section class="card">
      <h3>
        {nameOf(props.sender)} <Activity active={props.sender.active} />
      </h3>
      <Problem text={props.sender.fault} />
      <Problem text={props.sender.error} />
      <dl>
        <Show when={props.sender.description}>
          <Row name="Description">{props.sender.description}</Row>
        </Show>
        <Group it={props.sender} />
        <Row name="Format">
          {props.sender.summary || props.sender.format || "unknown"}
        </Row>
        <Show when={props.sender.channels.length > 0}>
          <Row name="Channels">{props.sender.channels.join(", ")}</Row>
        </Show>
        <Row name="Transport">{props.sender.transport}</Row>
        <For each={props.sender.legs}>
          {(leg, i) => (
            <Row name={i() === 0 ? "Sends to" : "and to"}>
              {address(leg)}
              <Show when={!leg.enabled}>
                <span class="faint"> disabled</span>
              </Show>
            </Row>
          )}
        </For>
        <Row name="Receivers">
          <For each={receivers()} fallback="none">
            {(it) => (
              <A class="chip" href={`/devices/${it.deviceId}`}>
                {fullName(it)}
              </A>
            )}
          </For>
        </Row>
      </dl>
      <Health it={props.sender} />
      <Show
        when={!editing()}
        fallback={
          <AddressForm sender={props.sender} close={() => setEditing(false)} />
        }
      >
        <div class="buttons">
          <Show when={props.sender.legs.length > 0}>
            <button onClick={() => setEditing(true)}>Change address</button>
          </Show>
          <button
            disabled={busy() || props.sender.active === null}
            onClick={toggle}
          >
            {props.sender.active ? "Disable" : "Enable"}
          </button>
        </div>
      </Show>
      <Raw kind="senders" id={props.sender.id} />
    </section>
  );
}

function routeText(route: RouteView | undefined): string {
  switch (route?.state) {
    case undefined:
      return "not connected";
    case "external":
      return "something that is not a sender in the registry";
    case "pending":
      return "changing …";
    case "failed":
      return `failed: ${route.error}`;
    case "unconfirmed":
      return "not confirmed by the registry";
    case "waiting":
      return "to be restored when the sender is available";
    case "connected":
      return route.stale ? "outdated, the sender's address changed" : "";
  }
}

/** The outputs that get channels of a receiver, if its device offers channel mapping. */
function MappedTo(props: { receiver: ReceiverView }) {
  const outputs = createMemo(() => {
    const mapping = state.mappings[props.receiver.deviceId];
    const inputs = mapping?.inputs
      .filter((it) => it.receiverId === props.receiver.id)
      .map((it) => it.id);
    return inputs?.length
      ? mapping.outputs.filter((output) =>
          output.map.some((source) => source && inputs.includes(source.input)),
        )
      : null;
  });
  return (
    <Show when={outputs()}>
      {(outputs) => (
        <Row name="Mapped to">
          <For
            each={outputs()}
            fallback={
              <A
                href={`/inputs/${props.receiver.deviceId}`}
                class={state.routes[props.receiver.id] ? "problem" : "faint"}
              >
                nothing
              </A>
            }
          >
            {(it) => (
              <A
                class="chip"
                href={`/${directionOf(it)}/${props.receiver.deviceId}`}
              >
                {it.name}
              </A>
            )}
          </For>
        </Row>
      )}
    </Show>
  );
}

function Receiver(props: { receiver: ReceiverView }) {
  const route = () => state.routes[props.receiver.id];
  const sender = () => {
    const id = route()?.senderId ?? route()?.targetId;
    return id ? state.senders[id] : undefined;
  };
  return (
    <section class="card">
      <h3>
        {nameOf(props.receiver)} <Activity active={props.receiver.active} />
      </h3>
      <Problem text={props.receiver.fault} />
      <Problem text={props.receiver.error} />
      <dl>
        <Show when={props.receiver.description}>
          <Row name="Description">{props.receiver.description}</Row>
        </Show>
        <Group it={props.receiver} />
        <Row name="Accepts">
          {[props.receiver.format, props.receiver.summary]
            .filter(Boolean)
            .join(": ")}
        </Row>
        <Row name="Transport">{props.receiver.transport}</Row>
        <For each={props.receiver.legs.filter((leg) => leg.destinationIp)}>
          {(leg, i) => (
            <Row name={i() === 0 ? "Listens to" : "and to"}>
              {address(leg)}
              <Show when={!leg.enabled}>
                <span class="faint"> disabled</span>
              </Show>
            </Row>
          )}
        </For>
        <Row name="Sender">
          <Show when={sender()}>
            {(it) => (
              <A class="chip" href={`/devices/${it().deviceId}`}>
                {fullName(it())}
              </A>
            )}
          </Show>
          <span classList={{ faint: !!sender() }}>{routeText(route())}</span>
        </Row>
        <MappedTo receiver={props.receiver} />
      </dl>
      <Health it={props.receiver} />
      <Show when={route() && route()?.state !== "pending"}>
        <div class="buttons">
          <button onClick={() => disconnect(props.receiver)}>Disconnect</button>
        </div>
      </Show>
      <Raw kind="receivers" id={props.receiver.id} />
    </section>
  );
}

function Node(props: { node: NodeView }) {
  return (
    <section class="card">
      <h3>
        Node <span class="faint">{nameOf(props.node)}</span>
      </h3>
      <Problem text={props.node.fault} />
      <dl>
        <Show when={props.node.hostname}>
          <Row name="Host">{props.node.hostname}</Row>
        </Show>
        <Row name="Address">
          <a href={props.node.href} target="_blank" rel="noreferrer">
            {props.node.href}
          </a>
        </Row>
        <For each={props.node.clocks}>
          {(clock) => (
            <Row name={`Clock ${clock.name}`}>
              {clock.grandmaster
                ? `PTP ${clock.grandmaster}, ${clock.locked ? "locked" : "not locked"}`
                : "internal"}
            </Row>
          )}
        </For>
        <For each={props.node.interfaces}>
          {(it) => <Row name={it.name}>{it.portId}</Row>}
        </For>
        <Row name="NMOS IS-04">{props.node.apiVersion}</Row>
      </dl>
      <Raw kind="nodes" id={props.node.id} />
    </section>
  );
}

function Device(props: { device: DeviceView }) {
  const mine = <T extends SenderView | ReceiverView>(all: Record<string, T>) =>
    Object.values(all)
      .filter((it) => it.deviceId === props.device.id)
      .sort(byGroup);
  const senders = createMemo(() => mine(state.senders));
  const receivers = createMemo(() => mine(state.receivers));
  return (
    <article>
      <h2>{nameOf(props.device)}</h2>
      <Show when={props.device.description}>
        <p class="faint">{props.device.description}</p>
      </Show>
      <Problem text={props.device.fault} />
      <Problem text={props.device.controlError ?? CONTROL[props.device.control]} />
      <Problem
        text={
          props.device.monitoringError &&
          `The health of its senders and receivers is unknown. ${props.device.monitoringError}`
        }
      />
      <Show when={state.mappings[props.device.id]}>
        <p>
          Channel mapping:{" "}
          <A class="chip" href={`/inputs/${props.device.id}`}>
            Inputs
          </A>
          <A class="chip" href={`/outputs/${props.device.id}`}>
            Outputs
          </A>
        </p>
      </Show>
      <h4>Senders</h4>
      <div class="cards">
        <For each={senders()} fallback={<p class="faint">none</p>}>
          {(it) => <Sender sender={it} />}
        </For>
      </div>
      <h4>Receivers</h4>
      <div class="cards">
        <For each={receivers()} fallback={<p class="faint">none</p>}>
          {(it) => <Receiver receiver={it} />}
        </For>
      </div>
      <h4>Hardware</h4>
      <div class="cards">
        <Show when={state.nodes[props.device.nodeId]}>
          {(node) => <Node node={node()} />}
        </Show>
      </div>
      <Raw kind="devices" id={props.device.id} />
    </article>
  );
}

export default function Devices() {
  const params = useParams<{ id?: string }>();
  const [filter, setFilter] = createSignal("");
  const counts = createMemo(() => {
    const result = new Map<string, { senders: number; receivers: number }>();
    const count = (device: string, what: "senders" | "receivers") => {
      const it = result.get(device) ?? { senders: 0, receivers: 0 };
      it[what]++;
      result.set(device, it);
    };
    Object.values(state.senders).forEach((s) => count(s.deviceId, "senders"));
    Object.values(state.receivers).forEach((r) =>
      count(r.deviceId, "receivers"),
    );
    return result;
  });
  /** The numbers of senders and receivers with problems. */
  const problems = createMemo(() => {
    const result = new Map<string, { severe: number; others: number }>();
    for (const it of [
      ...Object.values(state.senders),
      ...Object.values(state.receivers),
    ]) {
      const problem = problemOf(it.id);
      if (problem) {
        const count = result.get(it.deviceId) ?? { severe: 0, others: 0 };
        count[problem.isSevere ? "severe" : "others"]++;
        result.set(it.deviceId, count);
      }
    }
    return result;
  });
  const devices = createMemo(() =>
    Object.values(state.devices)
      .filter((it) => nameOf(it).toLowerCase().includes(filter().toLowerCase()))
      .sort(byName),
  );
  const selected = () =>
    params.id ? state.devices[params.id] : devices().at(0);
  return (
    <div class="devices">
      <nav aria-label="Devices">
        <input
          type="search"
          placeholder="Filter devices"
          aria-label="Filter devices"
          value={filter()}
          onInput={(e) => setFilter(e.currentTarget.value)}
        />
        <For
          each={devices()}
          fallback={<p class="faint">There are no devices to show.</p>}
        >
          {(it) => (
            <A
              href={`/devices/${it.id}`}
              classList={{ selected: selected()?.id === it.id }}
            >
              <span>{nameOf(it)}</span>
              <span class="faint">
                {counts().get(it.id)?.senders ?? 0} out,{" "}
                {counts().get(it.id)?.receivers ?? 0} in
              </span>
              <Show when={it.fault ? "Faulty" : CONTROL[it.control]}>
                {(problem) => <span class="problem">{problem()}</span>}
              </Show>
              <Show when={problems().get(it.id)?.severe}>
                {(count) => (
                  <span class="problem severe-text">{count()} unhealthy</span>
                )}
              </Show>
              <Show when={problems().get(it.id)?.others}>
                {(count) => (
                  <span class="problem">{count()} partially healthy</span>
                )}
              </Show>
            </A>
          )}
        </For>
      </nav>
      <Show
        when={selected()}
        fallback={
          <Show when={params.id}>
            <p class="empty">This device is not in the registry.</p>
          </Show>
        }
      >
        {(device) => <Device device={device()} />}
      </Show>
    </div>
  );
}
