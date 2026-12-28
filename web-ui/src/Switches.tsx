/* Collects changes of connections and shows those that are to be made later on. */
import { createMemo, createSignal, For, Show } from "solid-js";
import { ApiFailure, cancelSwitch, switchConnections } from "./api";
import { type Changes } from "./draft";
import { confirm, showError } from "./feedback";
import { fullName, state } from "./state";
import type { SwitchView } from "./types/SwitchView";

/** The changes that are being collected, `null` if clicks take effect immediately. */
export const [draft, setDraft] = createSignal<Changes | null>(null);
const [time, setTime] = createSignal("");
const [isBusy, setBusy] = createSignal(false);

const nameOfEndpoint = (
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

const count = (n: number) => (n === 1 ? "1 change" : `${n} changes`);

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

/** The switch that is going to change a receiver next. */
export const plannedFor = (receiver: string) =>
  switches().find((it) => it.state !== "failed" && receiver in it.changes);

/** Whether a receiver can't be changed otherwise because it is about to be switched. */
export const isAboutToSwitch = (receiver: string) =>
  switches().some(
    (it) =>
      (it.state === "preparing" || it.state === "scheduled") &&
      receiver in it.changes,
  );

/** Changes everything that was collected, as soon as possible if there is no time. */
async function submit(changes: Changes, at?: number) {
  const request = {
    changes: Object.entries(changes).map(([receiverId, senderId]) => ({
      receiverId,
      senderId,
    })),
    ...(at !== undefined && { at }),
  };
  setBusy(true);
  try {
    try {
      await switchConnections(request);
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
        return;
      }
      await switchConnections({ ...request, enableSenders: true });
    }
    setDraft(null);
    setTime("");
  } catch (e) {
    showError(
      at === undefined ? "Nothing was switched" : "Could not schedule this",
      e,
    );
  } finally {
    setBusy(false);
  }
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
      <div class="actions">
        <button
          class="primary"
          disabled={size() === 0 || isBusy()}
          onClick={() => void submit(props.changes)}
        >
          Switch now
        </button>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void submit(props.changes, new Date(time()).getTime());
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
          <button disabled={size() === 0 || !time() || isBusy()}>
            Schedule
          </button>
        </form>
        <button disabled={isBusy()} onClick={() => setDraft(null)}>
          Discard
        </button>
      </div>
    </div>
  );
}

const STATES: Record<SwitchView["state"], string> = {
  waiting: "",
  preparing: "Preparing …",
  scheduled: "About to switch",
  failed: "Nothing was switched",
};

function SwitchBar(props: { it: SwitchView }) {
  const hasFailed = () => props.it.state === "failed";
  const cancel = () =>
    cancelSwitch(props.it.id).catch((e) =>
      showError("Could not cancel the change", e),
    );
  return (
    <div class="switch" classList={{ failed: hasFailed() }}>
      <span title={describe(props.it.changes)}>
        ⏲ <strong>{props.it.at === null ? "Now" : formatTime(props.it.at)}</strong>{" "}
        {count(Object.keys(props.it.changes).length)}{" "}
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

export default function Switches() {
  const ids = createMemo(() => switches().map((it) => it.id));
  return (
    <div class="switches">
      <Show when={draft()}>{(changes) => <DraftBar changes={changes()} />}</Show>
      <For each={ids()}>
        {(id) => (
          <Show when={state.switches[id]}>{(it) => <SwitchBar it={it()} />}</Show>
        )}
      </For>
    </div>
  );
}
