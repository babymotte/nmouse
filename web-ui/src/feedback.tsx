/* Messages and questions on top of the current page. */
import { createSignal, For, Show } from "solid-js";

type Message = { id: number; title: string; text: string };

const [messages, setMessages] = createSignal<Message[]>([]);
let nextId = 0;

const dismiss = (id: number) =>
  setMessages((all) => all.filter((it) => it.id !== id));

export function showError(title: string, error: unknown) {
  const id = nextId++;
  const text = error instanceof Error ? error.message : String(error);
  setMessages((all) => [...all.slice(-3), { id, title, text }]);
  setTimeout(() => dismiss(id), 10_000);
}

type Question = {
  title: string;
  text: string;
  action: string;
  answer: (confirmed: boolean) => void;
};

const [question, setQuestion] = createSignal<Question | null>(null);

/** Asks the user to confirm an action. */
export function confirm(title: string, text: string, action: string) {
  question()?.answer(false);
  return new Promise<boolean>((resolve) => {
    setQuestion({
      title,
      text,
      action,
      answer: (confirmed) => {
        setQuestion(null);
        resolve(confirmed);
      },
    });
  });
}

export function Feedback() {
  return (
    <>
      <div class="messages" role="status">
        <For each={messages()}>
          {(message) => (
            <div class="message">
              <div>
                <strong>{message.title}</strong>
                <p>{message.text}</p>
              </div>
              <button aria-label="Dismiss" onClick={() => dismiss(message.id)}>
                ×
              </button>
            </div>
          )}
        </For>
      </div>
      <Show when={question()} keyed>
        {(it) => (
          <dialog
            ref={(dialog) => queueMicrotask(() => dialog.showModal())}
            onCancel={(e) => {
              e.preventDefault();
              it.answer(false);
            }}
          >
            <h2>{it.title}</h2>
            <p>{it.text}</p>
            <div class="buttons">
              <button onClick={() => it.answer(false)}>Cancel</button>
              <button class="primary" autofocus onClick={() => it.answer(true)}>
                {it.action}
              </button>
            </div>
          </dialog>
        )}
      </Show>
    </>
  );
}
