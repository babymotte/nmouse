/* Collects changes of connections and shows those that are to be made later on. */
import { createMemo, createSignal, For, Show } from "solid-js";
import { ApiFailure, cancelSwitch, switchConnections } from "./api";
import { type Changes } from "./draft";
import { confirm, showError } from "./feedback";
import { fullName, state } from "./state";
import type { SwitchRequest } from "./types/SwitchRequest";
import type { SwitchView } from "./types/SwitchView";

/** The changes that are being collected, `null` if clicks take effect immediately. */
export const [draft, setDraft] = createSignal<Changes | null>(null);

export const nameOfEndpoint = (
  it: { id: string; label: string; deviceId: string } | undefined,
  id: string,
) => (it ? fullName(it) : id.slice(0, 8));

const describe = (changes: SwitchView["changes"]) =>
  Object.entries(changes)
    .map(([receiver, sender]) => {
      const name = nameOfEndpoint(state.receivers[receiver], receiver);
      return sender
        ? `${nameOfEndpoint(state.senders[sender], sender)} → ${name}`
        : `${name}: disconnect`;
    })
    .join("\n");

export const count = (n: number) => (n === 1 ? "1 change" : `${n} changes`);

export function formatTime(at: number) {
  const date = new Date(at);
  return date.toDateString() === new Date().toDateString()
    ? date.toLocaleTimeString()
    : date.toLocaleString();
}

/** Those that are not completed, the next one first. */
export const switches = createMemo(() =>
  Object.values(state.switches).sort((a, b) => (a.at ?? 0) - (b.at ?? 0)),
);

const isOver = (it: SwitchView) =>
  it.state === "failed" || it.state === "incomplete";

/** The switch that is going to change a receiver next. */
export const plannedFor = (receiver: string) =>
  switches().find((it) => !isOver(it) && receiver in it.changes);

/** Whether a receiver can't be changed otherwise because it is about to be switched. */
export const isAboutToSwitch = (receiver: string) =>
  switches().some(
    (it) =>
      (it.state === "preparing" || it.state === "scheduled") &&
      receiver in it.changes,
  );

type Changing = Omit<SwitchRequest, "at" | "enableSenders">;

/** Makes changes, as soon as possible if there is no time. Returns whether that's settled. */
export async function submit(request: Changing, at?: number) {
  const timed = { ...request, ...(at !== undefined && { at }) };
  try {
    try {
      await switchConnections(timed);
    } catch (e) {
      if (!(e instanceof ApiFailure && e.code === "sender_inactive")) {
        throw e;
      }
      const enable = await confirm(
        "Some senders are inactive",
        "Make sure that their addresses aren't used by other senders before enabling them.",
        at === undefined ? "Enable and switch" : "Enable them then",
      );
      if (!enable) {
        return false;
      }
      await switchConnections({ ...timed, enableSenders: true });
    }
    return true;
  } catch (e) {
    const isIncomplete = e instanceof ApiFailure && e.code === "incomplete";
    const title = isIncomplete
      ? "Not everything was changed"
      : at === undefined
        ? "Nothing was switched"
        : "Could not schedule this";
    showError(title, e);
    return isIncomplete;
  }
}

/** The buttons to make changes now or later, or not at all. */
export function SwitchActions(props: {
  disabled: boolean;
  cancel: string;
  /** Returns whether it is settled. */
  onSwitch: (at?: number) => Promise<boolean>;
  onCancel: () => void;
}) {
  const [time, setTime] = createSignal("");
  const [isBusy, setBusy] = createSignal(false);
  const run = async (at?: number) => {
    setBusy(true);
    const isSettled = await props.onSwitch(at);
    setBusy(false);
    if (isSettled) {
      props.onCancel();
    }
  };
  return (
    <div class="actions">
      <button
        class="primary"
        disabled={props.disabled || isBusy()}
        onClick={() => void run()}
      >
        Switch now
      </button>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void run(new Date(time()).getTime());
        }}
      >
        <input
          type="datetime-local"
          step="1"
          required
          aria-label="When to switch"
          value={time()}
          onInput={(e) => setTime(e.currentTarget.value)}
        />
        <button disabled={props.disabled || !time() || isBusy()}>
          Schedule
        </button>
      </form>
      <button disabled={isBusy()} onClick={() => props.onCancel()}>
        {props.cancel}
      </button>
    </div>
  );
}

/** Completes, schedules or discards what was collected. */
function DraftBar(props: { changes: Changes }) {
  const size = () => Object.keys(props.changes).length;
  return (
    <div class="switch draft">
      <span title={describe(props.changes)}>
        {size() === 0
          ? "Click crosspoints to collect changes."
          : `${count(size())} to be made at the same time`}
      </span>
      <SwitchActions
        disabled={size() === 0}
        cancel="Discard"
        onSwitch={(at) =>
          submit(
            {
              changes: Object.entries(props.changes).map(
                ([receiverId, senderId]) => ({ receiverId, senderId }),
              ),
            },
            at,
          )
        }
        onCancel={() => setDraft(null)}
      />
    </div>
  );
}

const STATES: Record<SwitchView["state"], string> = {
  waiting: "",
  preparing: "Preparing …",
  scheduled: "About to switch",
  failed: "Nothing was switched",
  incomplete: "Not everything was changed",
};

function SwitchBar(props: { it: SwitchView }) {
  const hasFailed = () => isOver(props.it);
  const details = () => {
    const connections = Object.keys(props.it.changes).length;
    const mappings = props.it.mappings.length;
    return [
      props.it.name,
      connections > 0 && count(connections),
      mappings === 1 && "1 channel mapping",
      mappings > 1 && `${mappings} channel mappings`,
    ]
      .filter(Boolean)
      .join(", ");
  };
  const cancel = () =>
    cancelSwitch(props.it.id).catch((e) =>
      showError("Could not cancel the change", e),
    );
  return (
    <div class="switch" classList={{ failed: hasFailed() }}>
      <span title={describe(props.it.changes)}>
        ⏲ <strong>{props.it.at === null ? "Now" : formatTime(props.it.at)}</strong>{" "}
        {details()}{" "}
        <span class="faint">{STATES[props.it.state]}</span>
        <Show when={props.it.error}>{(error) => <p>{error()}</p>}</Show>
      </span>
      <div class="actions">
        <button onClick={() => void cancel()}>
          {hasFailed() ? "Dismiss" : "Cancel"}
        </button>
      </div>
    </div>
  );
}

/** What is to be changed later on, and what went wrong. */
export function SwitchList() {
  const ids = createMemo(() => switches().map((it) => it.id));
  return (
    <For each={ids()}>
      {(id) => (
        <Show when={state.switches[id]}>{(it) => <SwitchBar it={it()} />}</Show>
      )}
    </For>
  );
}

export default function Switches() {
  return (
    <div class="switches">
      <Show when={draft()}>{(changes) => <DraftBar changes={changes()} />}</Show>
      <SwitchList />
    </div>
  );
}
