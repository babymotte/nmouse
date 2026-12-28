import { ApiFailure, connectReceiver, disconnectReceiver } from "./api";
import { confirm, showError } from "./feedback";
import { fullName, nameOf } from "./state";
import type { ReceiverView } from "./types/ReceiverView";
import type { SenderView } from "./types/SenderView";

/** Connects a receiver. Depending on the preferences, an inactive sender takes a confirmation. */
export async function connect(sender: SenderView, receiver: ReceiverView) {
  const connection = { senderId: sender.id, receiverId: receiver.id };
  const failed = (e: unknown) =>
    showError(`Could not connect ${fullName(receiver)}`, e);
  try {
    await connectReceiver(connection);
  } catch (e) {
    if (!(e instanceof ApiFailure && e.code === "sender_inactive")) {
      failed(e);
      return;
    }
    const enable = await confirm(
      `${nameOf(sender)} is inactive`,
      `The sender ${fullName(sender)} is not sending. Make sure that its address isn't used by another sender before enabling it.`,
      "Enable and connect",
    );
    if (enable) {
      await connectReceiver({ ...connection, enableSender: true }).catch(
        failed,
      );
    }
  }
}

export async function disconnect(receiver: ReceiverView) {
  await disconnectReceiver(receiver.id).catch((e) =>
    showError(`Could not disconnect ${fullName(receiver)}`, e),
  );
}
