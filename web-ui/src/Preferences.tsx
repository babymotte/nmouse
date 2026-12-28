import { For, Show } from "solid-js";
import { saveSettings } from "./api";
import { showError } from "./feedback";
import { state } from "./state";
import { setTheme, theme, type Theme } from "./theme";
import type { Settings } from "./types/Settings";

function Choice<T extends string>(props: {
  name: string;
  value: T;
  options: [T, string, string?][];
  onChange: (value: T) => void;
}) {
  return (
    <For each={props.options}>
      {([value, label, hint]) => (
        <label class="choice">
          <input
            type="radio"
            name={props.name}
            checked={props.value === value}
            onChange={() => props.onChange(value)}
          />
          <span>
            {label}
            <Show when={hint}>
              <span class="faint">{hint}</span>
            </Show>
          </span>
        </label>
      )}
    </For>
  );
}

export default function Preferences() {
  const save = (settings: Settings, change: Partial<Settings>) =>
    saveSettings({ ...settings, ...change }).catch((e) =>
      showError("Could not save the preferences", e),
    );
  return (
    <div class="preferences">
      <Show when={state.settings}>
        {(settings) => (
          <>
            <fieldset>
              <legend>When connecting to an inactive sender</legend>
              <Choice
                name="idle-sender"
                value={settings().idleSender}
                options={[
                  ["ask", "Ask whether to enable it"],
                  [
                    "enable",
                    "Enable it",
                    "It starts sending to the address it is configured for, even if another sender uses it.",
                  ],
                  [
                    "never",
                    "Leave it inactive",
                    "Many devices only provide what is needed to connect to them while they are active.",
                  ],
                ]}
                onChange={(idleSender) => save(settings(), { idleSender })}
              />
            </fieldset>
            <fieldset>
              <legend>When a receiver comes back without its connection</legend>
              <Choice
                name="restore"
                value={settings().restoreRoutes ? "on" : "off"}
                options={[
                  ["off", "Leave it disconnected"],
                  [
                    "on",
                    "Restore the connection",
                    "Changes made by other controllers are respected. An inactive sender is only enabled if that's the choice above.",
                  ],
                ]}
                onChange={(value) =>
                  save(settings(), { restoreRoutes: value === "on" })
                }
              />
            </fieldset>
            <fieldset>
              <legend>Registry</legend>
              <form
                class="registry"
                onSubmit={(e) => {
                  e.preventDefault();
                  const url = new FormData(e.currentTarget).get("url");
                  void save(settings(), { registryUrl: String(url) || null });
                }}
              >
                <input
                  name="url"
                  aria-label="Registry URL"
                  placeholder="Found automatically"
                  value={settings().registryUrl ?? ""}
                />
                <button>Apply</button>
              </form>
              <p class="faint">
                For example http://registry:80. Leave it empty to find the
                registry via DNS-SD.
              </p>
            </fieldset>
          </>
        )}
      </Show>
      <fieldset>
        <legend>Appearance in this browser</legend>
        <Choice<Theme>
          name="theme"
          value={theme()}
          options={[
            ["system", "Like the system"],
            ["light", "Light"],
            ["dark", "Dark"],
          ]}
          onChange={setTheme}
        />
      </fieldset>
    </div>
  );
}
