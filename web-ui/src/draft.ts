/* Changes of connections that are collected to be made at the same time. */

/** The senders to connect to by receiver, `null` to disconnect it. */
export type Changes = Readonly<Record<string, string | null>>;

/** What becomes of the collected changes when a crosspoint is clicked. */
export function toggle(
  changes: Changes,
  receiver: string,
  sender: string,
  /** The sender that the receiver is connected to. */
  current: string | null,
): Changes {
  const { [receiver]: planned, ...others } = changes;
  if (planned === sender || (planned !== undefined && current === sender)) {
    // as if nothing had been clicked
    return others;
  }
  return { ...others, [receiver]: current === sender ? null : sender };
}

export type Mark = "connect" | "disconnect";

/** What changes do to a crosspoint. */
export function markOf(
  changes: Changes,
  receiver: string,
  sender: string,
  current: string | null,
): Mark | null {
  const planned = changes[receiver];
  if (planned === undefined) {
    return null;
  }
  if (planned === sender) {
    return "connect";
  }
  return current === sender ? "disconnect" : null;
}
