/* Presets: saves the current connections and channel mappings, and recalls them. */
import { createMemo, createSignal, For, Show } from "solid-js";
import { deletePreset, overwritePreset, renamePreset, savePreset } from "./api";
import { confirm, showError } from "./feedback";
import { byName, compareNames, nameOf, state } from "./state";
import {
  nameOfEndpoint,
  submit,
  SwitchActions,
  SwitchList,
} from "./Switches";
import type { ChannelChange } from "./types/ChannelChange";
import type { ConnectionDifference } from "./types/ConnectionDifference";
import type { MappingDifference } from "./types/MappingDifference";
import type { PresetView } from "./types/PresetView";

const plural = (n: number, one: string, many: string) =>
  `${n} ${n === 1 ? one : many}`;

const receiverName = (id: string) => nameOfEndpoint(state.receivers[id], id);

const deviceName = (id: string) => {
  const device = state.devices[id];
  return device ? nameOf(device) : id.slice(0, 8);
};

/** E.g. "Speakers 3 ← Mics 1". */
function describeChannel(device: string, change: ChannelChange) {
  const mapping = state.mappings[device];
  const channelName = (
    ports: { id: string; name: string; channels: string[] }[] | undefined,
    id: string,
    channel: number,
  ) => {
    const port = ports?.find((it) => it.id === id);
    return `${port?.name ?? id}: ${port?.channels[channel] || channel + 1}`;
  };
  const { source } = change;
  return `${channelName(mapping?.outputs, change.output, change.channel)} ← ${
    source
      ? channelName(mapping?.inputs, source.input, source.channel)
      : "nothing"
  }`;
}

function SaveForm(props: { onClose: () => void }) {
  const [name, setName] = createSignal("");
  const [excluded, setExcluded] = createSignal(new Set<string>());
  const [isBusy, setBusy] = createSignal(false);
  /** Those that have something to save. */
  const devices = createMemo(() => {
    const ids = new Set([
      ...Object.values(state.receivers).map((it) => it.deviceId),
      ...Object.keys(state.mappings),
    ]);
    return Object.values(state.devices)
      .filter((it) => ids.has(it.id))
      .sort(byName);
  });
  const chosen = () => devices().filter((it) => !excluded().has(it.id));
  const save = async () => {
    setBusy(true);
    try {
      const deviceIds = chosen().map((it) => it.id);
      await savePreset({
        name: name(),
        // includes devices that are added later on when it is overwritten
        ...(deviceIds.length < devices().length && { deviceIds }),
      });
      props.onClose();
    } catch (e) {
      showError("Could not save the preset", e);
    } finally {
      setBusy(false);
    }
  };
  return (
    <form
      class="card save"
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <label>
        Name{" "}
        <input
          ref={(input) => queueMicrotask(() => input.focus())}
          required
          value={name()}
          onInput={(e) => setName(e.currentTarget.value)}
        />
      </label>
      <fieldset>
        <legend>Devices</legend>
        <For each={devices()}>
          {(device) => (
            <label class="row">
              <input
                type="checkbox"
                checked={!excluded().has(device.id)}
                onChange={() => setExcluded((all) => toggled(all, device.id))}
              />
              <span>
                {nameOf(device)}
                <Show when={state.mappings[device.id]?.error}>
                  <span class="problem">
                    {" "}
                    Its channel mapping is not known and won't be saved.
                  </span>
                </Show>
              </span>
            </label>
          )}
        </For>
      </fieldset>
      <div class="buttons">
        <button type="button" onClick={() => props.onClose()}>
          Cancel
        </button>
        <button
          class="primary"
          disabled={isBusy() || !name().trim() || chosen().length === 0}
        >
          Save
        </button>
      </div>
    </form>
  );
}

const toggled = (all: Set<string>, id: string) => {
  const next = new Set(all);
  if (!next.delete(id)) {
    next.add(id);
  }
  return next;
};

/** Shows what recalling a preset changes, and does it. */
function Recall(props: { preset: PresetView; onClose: () => void }) {
  const [excluded, setExcluded] = createSignal(new Set<string>());
  const [disconnects, setDisconnects] = createSignal(false);
  const [oneByOne, setOneByOne] = createSignal(false);
  const isChosen = (id: string) => !excluded().has(id);

  const connections = createMemo(() =>
    [...props.preset.connectionDifferences].sort((a, b) =>
      compareNames(receiverName(a.receiverId), receiverName(b.receiverId)),
    ),
  );
  const toConnect = () => connections().filter((it) => it.senderId !== null);
  const toDisconnect = () => connections().filter((it) => it.senderId === null);
  const changes = () =>
    [...toConnect(), ...(disconnects() ? toDisconnect() : [])].filter((it) =>
      isChosen(it.receiverId),
    );
  const mappings = () =>
    props.preset.mappingDifferences.filter((it) => isChosen(it.deviceId));

  const Row = (row: { id: string; text: string; details?: string[] }) => (
    <label class="row">
      <input
        type="checkbox"
        checked={isChosen(row.id)}
        onChange={() => setExcluded((all) => toggled(all, row.id))}
      />
      <span title={row.details?.join("\n")}>{row.text}</span>
    </label>
  );
  const connectionText = (it: ConnectionDifference) => {
    const current = state.routes[it.receiverId]?.senderId ?? null;
    const name = (id: string | null) =>
      id ? nameOfEndpoint(state.senders[id], id) : "not connected";
    const change =
      current === it.senderId
        ? `${name(current)}, whose address changed since`
        : `${name(current)} → ${name(it.senderId)}`;
    return `${receiverName(it.receiverId)}: ${change}`;
  };
  const mappingText = (it: MappingDifference) =>
    `${deviceName(it.deviceId)}: ${plural(it.changes.length, "channel", "channels")}`;

  return (
    <div class="recall">
      <Show when={toConnect().length > 0}>
        <h3>Connections</h3>
        <For each={toConnect()}>
          {(it) => <Row id={it.receiverId} text={connectionText(it)} />}
        </For>
      </Show>
      <Show when={toDisconnect().length > 0}>
        <label class="row heading-row">
          <input
            type="checkbox"
            checked={disconnects()}
            onChange={(e) => setDisconnects(e.currentTarget.checked)}
          />
          <span>
            Also disconnect{" "}
            {plural(toDisconnect().length, "receiver", "receivers")} that{" "}
            {toDisconnect().length === 1 ? "was" : "were"} not connected
          </span>
        </label>
        <Show when={disconnects()}>
          <For each={toDisconnect()}>
            {(it) => <Row id={it.receiverId} text={connectionText(it)} />}
          </For>
        </Show>
      </Show>
      <Show when={props.preset.mappingDifferences.length > 0}>
        <h3>Channel mappings</h3>
        <For each={props.preset.mappingDifferences}>
          {(it) => (
            <>
              <Row id={it.deviceId} text={mappingText(it)} />
              <details>
                <summary>Channels</summary>
                <ul>
                  <For each={it.changes}>
                    {(change) => <li>{describeChannel(it.deviceId, change)}</li>}
                  </For>
                </ul>
              </details>
            </>
          )}
        </For>
      </Show>
      <Show
        when={
          connections().length === 0 &&
          props.preset.mappingDifferences.length === 0
        }
      >
        <p>There is nothing to change.</p>
      </Show>
      <Show when={props.preset.skipped.length > 0}>
        <h3>Left alone</h3>
        <ul class="faint">
          <For each={props.preset.skipped}>
            {(it) => (
              <li>
                {it.name}: {it.reason}
              </li>
            )}
          </For>
        </ul>
      </Show>
      <Show when={changes().length > 0}>
        <label class="row heading-row">
          <input
            type="checkbox"
            checked={!oneByOne()}
            onChange={(e) => setOneByOne(!e.currentTarget.checked)}
          />
          <span>
            Change all connections at the same time, or none if a device refuses
            <span class="faint">
              Without this, they are changed one after the other. Some devices
              only support that.
            </span>
          </span>
        </label>
      </Show>
      <SwitchActions
        disabled={changes().length === 0 && mappings().length === 0}
        cancel="Close"
        onSwitch={(at) =>
          submit(
            {
              changes: changes(),
              mappings: mappings(),
              oneByOne: oneByOne(),
              name: props.preset.name,
            },
            at,
          )
        }
        onCancel={() => props.onClose()}
      />
    </div>
  );
}

function Preset(props: { it: PresetView }) {
  const [isOpen, setOpen] = createSignal(false);
  const [newName, setNewName] = createSignal<string | null>(null);
  const differences = () =>
    props.it.connectionDifferences.length + props.it.mappingDifferences.length;
  const content = () =>
    [
      props.it.receivers > 0 &&
        plural(props.it.receivers, "receiver", "receivers"),
      props.it.mappings > 0 &&
        plural(props.it.mappings, "channel mapping", "channel mappings"),
      `saved ${new Date(props.it.savedAt).toLocaleString()}`,
    ]
      .filter(Boolean)
      .join(", ");

  const overwrite = async () => {
    const isSure = await confirm(
      `Overwrite ${props.it.name}?`,
      "It gets the current connections and channel mappings of the same devices. Those that aren't available now are removed from it.",
      "Overwrite",
    );
    if (isSure) {
      await overwritePreset(props.it.id).catch((e) =>
        showError(`Could not overwrite ${props.it.name}`, e),
      );
    }
  };
  const remove = async () => {
    const isSure = await confirm(
      `Delete ${props.it.name}?`,
      "Connections and scheduled changes stay as they are.",
      "Delete",
    );
    if (isSure) {
      await deletePreset(props.it.id).catch((e) =>
        showError(`Could not delete ${props.it.name}`, e),
      );
    }
  };
  const rename = async (name: string) => {
    try {
      await renamePreset(props.it.id, name);
      setNewName(null);
    } catch (e) {
      showError(`Could not rename ${props.it.name}`, e);
    }
  };

  return (
    <section class="card preset">
      <div class="preset-header">
        <div>
          <Show
            when={newName() !== null}
            fallback={<h2>{props.it.name}</h2>}
          >
            <form
              onSubmit={(e) => {
                e.preventDefault();
                void rename(newName() ?? "");
              }}
            >
              <input
                ref={(input) => queueMicrotask(() => input.select())}
                aria-label="New name"
                required
                value={newName() ?? ""}
                onInput={(e) => setNewName(e.currentTarget.value)}
              />
              <button class="primary">Rename</button>
              <button type="button" onClick={() => setNewName(null)}>
                Cancel
              </button>
            </form>
          </Show>
          <p class="faint">{content()}</p>
        </div>
        <span
          class="tag"
          classList={{ on: differences() === 0 }}
          title={
            props.it.skipped.length > 0
              ? `${props.it.skipped.length} can't be compared`
              : undefined
          }
        >
          {differences() === 0
            ? "Current"
            : plural(differences(), "difference", "differences")}
        </span>
        <div class="buttons">
          <button
            class="primary"
            aria-expanded={isOpen()}
            onClick={() => setOpen((it) => !it)}
          >
            Recall …
          </button>
          <button onClick={() => void overwrite()}>Overwrite</button>
          <button onClick={() => setNewName(props.it.name)}>Rename</button>
          <button onClick={() => void remove()}>Delete</button>
        </div>
      </div>
      <Show when={isOpen()}>
        <Recall preset={props.it} onClose={() => setOpen(false)} />
      </Show>
    </section>
  );
}

export default function Presets() {
  const [isSaving, setSaving] = createSignal(false);
  const ids = createMemo(() =>
    Object.values(state.presets)
      .sort((a, b) => compareNames(a.name, b.name))
      .map((it) => it.id),
  );
  return (
    <div class="presets">
      <SwitchList />
      <Show
        when={isSaving()}
        fallback={
          <button onClick={() => setSaving(true)}>Save current state …</button>
        }
      >
        <SaveForm onClose={() => setSaving(false)} />
      </Show>
      <For each={ids()}>
        {(id) => (
          <Show when={state.presets[id]}>{(it) => <Preset it={it()} />}</Show>
        )}
      </For>
      <Show when={ids().length === 0 && !isSaving()}>
        <p class="empty">
          A preset keeps the connections and channel mappings as they are now,
          so that you can go back to them.
        </p>
      </Show>
    </div>
  );
}
