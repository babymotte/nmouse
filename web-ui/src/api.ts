/* The REST API of the backend. Failed requests throw an `ApiFailure` with a message for the user. */
import type { ApiError } from "./types/ApiError";
import type { ConnectionRequest } from "./types/ConnectionRequest";
import type { MappingRequest } from "./types/MappingRequest";
import type { SenderRequest } from "./types/SenderRequest";
import type { Session } from "./types/Session";
import type { PresetRequest } from "./types/PresetRequest";
import type { SwitchRequest } from "./types/SwitchRequest";
import type { Settings } from "./types/Settings";

export class ApiFailure extends Error {
  readonly code: string;

  constructor(code: string, message: string) {
    super(message);
    this.code = code;
  }
}

async function request(method: string, path: string, body?: unknown) {
  let response: Response;
  try {
    response = await fetch(`/api/v1/${path}`, {
      method,
      ...(body !== undefined && {
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      }),
    });
  } catch {
    throw new ApiFailure("offline", "nmouse can't be reached.");
  }
  if (!response.ok) {
    const text = await response.text();
    let error: ApiError;
    try {
      error = JSON.parse(text) as ApiError;
    } catch {
      error = { code: "http", message: text || response.statusText };
    }
    throw new ApiFailure(error.code, error.message);
  }
  return response;
}

/** There is none if worterbuch can be accessed without, as in debug builds. */
export async function fetchToken(): Promise<string | undefined> {
  const response = await request("GET", "session");
  return ((await response.json()) as Session).token ?? undefined;
}

export const connectReceiver = (connection: ConnectionRequest) =>
  request("POST", "connections", connection);

export const disconnectReceiver = (receiverId: string) =>
  request("DELETE", `connections/${receiverId}`);

/** Changes several connections at exactly the same time. */
export const switchConnections = (change: SwitchRequest) =>
  request("POST", "switches", change);

/** Cancels a scheduled change or dismisses one that failed. */
export const cancelSwitch = (id: string) =>
  request("DELETE", `switches/${id}`);

/** Saves the current state. */
export const savePreset = (preset: PresetRequest) =>
  request("POST", "presets", preset);

export const renamePreset = (id: string, name: string) =>
  request("PATCH", `presets/${id}`, { name });

/** Replaces the content of a preset by the current state. */
export const overwritePreset = (id: string) =>
  request("POST", `presets/${id}/overwrite`);

export const deletePreset = (id: string) => request("DELETE", `presets/${id}`);

export const changeSender = (id: string, change: SenderRequest) =>
  request("PATCH", `senders/${id}`, change);

export const changeMapping = (deviceId: string, change: MappingRequest) =>
  request("POST", `devices/${deviceId}/mapping`, change);

export const refreshMapping = (deviceId: string) =>
  request("POST", `devices/${deviceId}/mapping/refresh`);

/** Resets the messages and counters of a sender or receiver. */
export const resetStatus = (id: string) =>
  request("POST", `statuses/${id}/reset`);

export const saveSettings = (settings: Settings) =>
  request("PUT", "settings", settings);

export async function fetchResource(kind: string, id: string) {
  const response = await request("GET", `resources/${kind}/${id}`);
  return (await response.json()) as unknown;
}
